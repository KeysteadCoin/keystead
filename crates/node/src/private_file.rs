//! Files only this account may read: the RPC cookie and the node key
//! (pentest 2026-10, F-1), and the data folder that holds them (ADR 0086
//! item 10).
//!
//! On Unix that is mode 0600. On Windows a file normally inherits its
//! folder's access list, and a data folder on a non-system drive (or one
//! under the working directory) often grants `Authenticated Users` or
//! `Users`: every account on the PC. So on Windows each file is created
//! with a protected access list of its own (no inherited entries) that
//! names only the current user, and the node key is refused when its list
//! lets anyone else in, as it is on Unix when others can read it.
//!
//! The access list is set when the file is created, never afterwards: a
//! process that opened the file in between would keep its handle, and
//! with it the contents written later.
//!
//! An access list says nothing about who made the file, and its owner can
//! rewrite it at will. In a folder another account can write to, that
//! account could put a `node_key` of its own there, owned by it, with an
//! access list naming only us, and so know the node's identity key. So an
//! existing cookie or node key must also be owned by this account (or by
//! `SYSTEM`/`Administrators`, or root, who could read it anyway), and a
//! data folder others can write to is refused outright (review of ADR 0086
//! item 10).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// Creates `path`, which must not exist yet, readable and writable by
/// this account only. Fails with `AlreadyExists` if it is there.
pub fn create_new(path: &Path) -> io::Result<File> {
    imp::create_new(path)
}

/// Puts `contents` in `path`, replacing any file there, readable by this
/// account only. An old file is removed first rather than rewritten: it
/// keeps its own permissions (and anyone's open handle to it) otherwise.
/// An old file another account owns is refused, not removed: someone else
/// put it there.
pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    match File::open(path) {
        Ok(old) => imp::check_owner(&old, path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = create_new(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// What [`prepare_dir`] found.
#[derive(Debug)]
pub enum DirState {
    /// Made now, for this account only.
    Created,
    /// There already, for this account only.
    Private,
    /// There already, and other accounts can look inside but not change
    /// anything: a warning (the error says how to close it). The files
    /// that matter in it, the cookie and the node key, are private
    /// themselves; the chain is not secret.
    ReadableByOthers(io::Error),
    /// There already, and another account can add, replace or delete what
    /// is in it (or owns it, and so can change its access at will): the
    /// node must not start there. The error says how to fix it.
    WritableByOthers(io::Error),
}

/// Makes sure the data folder `path` exists: a new one is made readable
/// by this account only (mode 0700; on Windows a protected access list
/// naming only this account, which what is made inside it inherits), its
/// parents as usual; an existing one is checked, never changed.
pub fn prepare_dir(path: &Path) -> io::Result<DirState> {
    if !path.is_dir() {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        match imp::create_dir(path) {
            Ok(()) => return Ok(DirState::Created),
            // Made in between by someone else: checked like any other.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {}
            Err(e) => return Err(e),
        }
    }
    imp::check_dir(path)
}

/// Refuses `file` (opened from `path`) if accounts other than this one can
/// read or change it, or if another account owns it. On Windows, `SYSTEM`
/// and `Administrators` are allowed, as root is on Unix: they can read
/// every file anyway.
pub fn check(file: &File, path: &Path) -> io::Result<()> {
    imp::check_owner(file, path)?;
    imp::check(file, path)
}

/// How far accounts other than this one (and the trusted system ones) can
/// get into a file or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Others {
    None,
    Read,
    Write,
}

fn not_owned(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "{} is owned by another account, which could have put it there or can change \
             who may read it; delete it (this account then makes a new one), or check who \
             else uses this computer",
            path.display()
        ),
    )
}

#[cfg(unix)]
mod imp {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{not_owned, DirState, Others};

    pub fn create_new(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        // The umask can only take bits away from 0600, but say it outright
        // rather than rely on that.
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }

    pub fn create_dir(path: &Path) -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)?;
        // As for files: the umask can only take bits away, but say it.
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    }

    /// Others' access from the group and other bits.
    pub(super) fn others(mode: u32) -> Others {
        if mode & 0o022 != 0 {
            Others::Write
        } else if mode & 0o055 != 0 {
            Others::Read
        } else {
            Others::None
        }
    }

    pub fn check_dir(path: &Path) -> io::Result<DirState> {
        // No owner check here: a folder another user owns can only be used
        // by us through its group or other bits, which `others` reads.
        let mode = fs::metadata(path)?.permissions().mode();
        Ok(match others(mode) {
            Others::None => DirState::Private,
            Others::Read => DirState::ReadableByOthers(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the data folder {} can be read (not changed) by other users; to make \
                     it this user's only: chmod 700 {}",
                    path.display(),
                    path.display()
                ),
            )),
            Others::Write => DirState::WritableByOthers(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the data folder {} can be changed by other users, who could put a node \
                     key of their own in it; make it this user's only (chmod 700 {}) or \
                     choose another with --datadir",
                    path.display(),
                    path.display()
                ),
            )),
        })
    }

    /// This process's effective user, without `libc` (not a dependency
    /// here): the owner of a file it has just made, in `dir`.
    fn current_uid(dir: &Path) -> io::Result<u32> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let probe = dir.join(format!(
            ".owner-probe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = create_new(&probe)?;
        let uid = file.metadata().map(|m| m.uid());
        drop(file);
        let _ = fs::remove_file(&probe);
        uid
    }

    /// Whether `owner` may own our private files: us, or root.
    pub(super) fn owner_trusted(owner: u32, us: u32) -> bool {
        owner == us || owner == 0
    }

    pub fn check_owner(file: &File, path: &Path) -> io::Result<()> {
        let owner = file.metadata()?.uid();
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if owner_trusted(owner, current_uid(dir)?) {
            Ok(())
        } else {
            Err(not_owned(path))
        }
    }

    pub fn check(file: &File, path: &Path) -> io::Result<()> {
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} can be read by other users; make it readable by this user only (chmod 600)",
                    path.display()
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, AddAccessAllowedAceEx, EqualSid, GetAce, GetAclInformation,
        GetLengthSid, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
        IsWellKnownSid, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        ACL_REVISION, ACL_SIZE_INFORMATION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION,
        INHERIT_ONLY_ACE, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, CREATE_NEW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_BACKUP_SEMANTICS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use super::{not_owned, DirState, Others};

    /// `ACCESS_ALLOWED_ACE_TYPE` and `ACCESS_DENIED_ACE_TYPE` (winnt.h);
    /// written out rather than pulling in the large `SystemServices`
    /// bindings for two constants.
    const ACCESS_ALLOWED: u8 = 0;
    const ACCESS_DENIED: u8 = 1;
    /// `SECURITY_DESCRIPTOR_REVISION` (winnt.h), as above.
    const SD_REVISION: u32 = 1;
    /// Access bits that change a file or a folder's contents, its access
    /// list or its owner (winnt.h): write data / add file, append data /
    /// add subfolder, write extended attributes, delete child, write
    /// attributes, delete, write DAC, write owner, generic all, generic
    /// write. Anything else only reads.
    const WRITE_BITS: u32 = 0x0002
        | 0x0004
        | 0x0010
        | 0x0040
        | 0x0100
        | 0x0001_0000
        | 0x0004_0000
        | 0x0008_0000
        | 0x1000_0000
        | 0x4000_0000;

    /// The account this process runs as: its `TOKEN_USER`, held in a
    /// buffer aligned for it, with the SID inside the same buffer.
    struct User {
        buf: Vec<u64>,
    }

    impl User {
        fn current() -> io::Result<User> {
            let mut token: HANDLE = null_mut();
            // SAFETY: the current-process pseudo-handle needs no closing;
            // `token` receives a handle we close below.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let result = (|| {
                let mut len = 0u32;
                // SAFETY: a size query (null buffer, length 0); it fails
                // with "insufficient buffer" and sets `len`.
                unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
                if (len as usize) < size_of::<TOKEN_USER>() {
                    return Err(io::Error::last_os_error());
                }
                let mut buf = vec![0u64; (len as usize).div_ceil(8)];
                let size = u32::try_from(buf.len() * 8).map_err(io::Error::other)?;
                // SAFETY: `buf` is writable for `size` bytes and 8-aligned.
                if unsafe {
                    GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), size, &mut len)
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(User { buf })
            })();
            // SAFETY: `token` is the open handle from above, closed once.
            unsafe { CloseHandle(token) };
            result
        }

        /// The SID, pointing into `self.buf`: valid while `self` lives.
        fn sid(&self) -> PSID {
            // SAFETY: `buf` holds a `TOKEN_USER` written by
            // `GetTokenInformation`, aligned (u64 buffer) and at least its
            // size (checked in `current`).
            unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }

        /// Whether `sid` is this account, `SYSTEM` or `Administrators`:
        /// the accounts that may own or read our private files. An
        /// ordinary account can make itself a file's owner, never another
        /// account, so an owner of these three wasn't set by a stranger.
        ///
        /// # Safety
        /// `sid` must point to a valid SID.
        unsafe fn trusts(&self, sid: PSID) -> bool {
            // SAFETY: `sid` is valid (the caller's promise), as is ours.
            unsafe {
                EqualSid(sid, self.sid()) != 0
                    || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            }
        }
    }

    /// Runs `make` with security attributes whose protected access list
    /// gives this account full access and no one else any: the parent
    /// folder's inheritable entries are not added. With `inherit`, the
    /// entry is inherited by what is made inside (a folder's contents).
    fn with_private_attributes<R>(
        inherit: bool,
        make: impl FnOnce(&SECURITY_ATTRIBUTES) -> R,
    ) -> io::Result<R> {
        let user = User::current()?;
        let sid = user.sid();
        // An access list with one entry: full access for this account.
        // SAFETY: `sid` is the valid SID inside `user`.
        let sid_len = unsafe { GetLengthSid(sid) } as usize;
        let acl_len =
            size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + sid_len;
        // u32 words: an ACL must be DWORD-aligned.
        let mut acl = vec![0u32; acl_len.div_ceil(4)];
        let acl_size = u32::try_from(acl.len() * 4).map_err(io::Error::other)?;
        let acl_ptr: *mut ACL = acl.as_mut_ptr().cast();
        let flags = if inherit {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        let mut sd = SECURITY_DESCRIPTOR::default();
        let sd_ptr: *mut c_void = (&mut sd as *mut SECURITY_DESCRIPTOR).cast();
        // SAFETY: `acl` is writable for `acl_size` bytes and outlives the
        // descriptor's use below, as do `sd` and `user`.
        let built = unsafe {
            InitializeAcl(acl_ptr, acl_size, ACL_REVISION) != 0
                && AddAccessAllowedAceEx(acl_ptr, ACL_REVISION, flags, FILE_ALL_ACCESS, sid) != 0
                && InitializeSecurityDescriptor(sd_ptr, SD_REVISION) != 0
                && SetSecurityDescriptorDacl(sd_ptr, 1, acl_ptr, 0) != 0
                // Protected: the folder's inheritable entries are not added.
                && SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0
        };
        if !built {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd_ptr,
            bInheritHandle: 0,
        };
        Ok(make(&attributes))
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn create_new(path: &Path) -> io::Result<File> {
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated; `attributes` and what it points
        // to are alive for the call. Not shared while we hold it.
        let handle = with_private_attributes(false, |attributes| unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                0,
                attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        })?;
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle we own, handed to `File` to close.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    pub fn create_dir(path: &Path) -> io::Result<()> {
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated; `attributes` and what it points
        // to are alive for the call.
        let made = with_private_attributes(true, |attributes| unsafe {
            CreateDirectoryW(wide.as_ptr(), attributes)
        })?;
        if made == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The account's name for an `icacls` grant of `rights`, written out
    /// so the command works as typed in cmd and PowerShell alike
    /// (`%USERNAME%` expands only in cmd); both shells' forms if the name
    /// isn't known.
    fn grant(rights: &str) -> String {
        match std::env::var("USERNAME") {
            Ok(name) if !name.is_empty() && !name.contains('"') => format!("\"{name}:{rights}\""),
            _ => format!(
                "\"%USERNAME%:{rights}\" in cmd, \"${{env:USERNAME}}:{rights}\" in PowerShell"
            ),
        }
    }

    pub fn check_dir(path: &Path) -> io::Result<DirState> {
        use std::os::windows::fs::OpenOptionsExt;
        // A folder opens only with backup semantics; reading includes
        // READ_CONTROL, which reading its access list and owner needs.
        let folder = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let (owner_trusted, others) = examine(&folder)?;
        // (OI)(CI) so the folder's contents inherit the grant.
        let fix = format!(
            "icacls \"{}\" /inheritance:r /grant:r {}",
            path.display(),
            grant("(OI)(CI)F")
        );
        if !owner_trusted {
            return Ok(DirState::WritableByOthers(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the data folder {} is owned by another account, which can change who \
                     may use it and put a node key of its own in it; choose another with \
                     --datadir",
                    path.display()
                ),
            )));
        }
        Ok(match others {
            Others::None => DirState::Private,
            Others::Read => DirState::ReadableByOthers(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the data folder {} can be read (not changed) by other accounts on this \
                     PC; to make it this account's only: {fix}",
                    path.display()
                ),
            )),
            Others::Write => DirState::WritableByOthers(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the data folder {} can be changed by other accounts on this PC, who \
                     could put a node key of their own in it; make it this account's only \
                     ({fix}) or choose another with --datadir",
                    path.display()
                ),
            )),
        })
    }

    pub fn check_owner(file: &File, path: &Path) -> io::Result<()> {
        if examine(file)?.0 {
            Ok(())
        } else {
            Err(not_owned(path))
        }
    }

    pub fn check(file: &File, path: &Path) -> io::Result<()> {
        if examine(file)?.1 == Others::None {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} can be read by other accounts on this PC; make it readable by this \
                 account only (icacls \"{}\" /inheritance:r /grant:r {})",
                path.display(),
                path.display(),
                grant("F")
            ),
        ))
    }

    /// Whether `file`'s owner is trusted, and how far its access list lets
    /// other accounts in (the highest of its entries for them).
    fn examine(file: &File) -> io::Result<(bool, Others)> {
        let user = User::current()?;
        let mut owner: PSID = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: `file`'s handle is open with read access (which includes
        // READ_CONTROL); the outputs are written by the call and point
        // into the descriptor, freed below.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = (|| {
            // SAFETY: `owner`, when set, points into `descriptor`.
            let owner_trusted = !owner.is_null() && unsafe { user.trusts(owner) };
            Ok((owner_trusted, others_in(dacl, &user)?))
        })();
        // SAFETY: allocated by `GetSecurityInfo`, freed once.
        unsafe { LocalFree(descriptor) };
        result
    }

    /// The highest access `dacl` gives accounts `user` doesn't trust.
    fn others_in(dacl: *mut ACL, user: &User) -> io::Result<Others> {
        // No access list at all lets everyone in.
        if dacl.is_null() {
            return Ok(Others::Write);
        }
        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` points into a live security descriptor.
        if unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut worst = Others::None;
        for index in 0..info.AceCount {
            let mut ace: *mut c_void = null_mut();
            // SAFETY: `index` is below the list's entry count.
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every entry starts with an ACE_HEADER.
            let header = unsafe { ace.cast::<ACE_HEADER>().read_unaligned() };
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue; // Applies to children, not to this object.
            }
            match header.AceType {
                ACCESS_DENIED => continue,
                ACCESS_ALLOWED => {
                    // SAFETY: an access-allowed entry is an
                    // ACCESS_ALLOWED_ACE whose SID starts at `SidStart`.
                    let allowed = unsafe { ace.cast::<ACCESS_ALLOWED_ACE>().read_unaligned() };
                    if allowed.Mask == 0 {
                        continue;
                    }
                    let sid_offset = size_of::<ACE_HEADER>() + size_of::<u32>();
                    // SAFETY: the SID follows the header and mask, inside
                    // the entry (`AceSize` covers it).
                    let sid: PSID = unsafe { ace.cast::<u8>().add(sid_offset) }.cast();
                    // SAFETY: `sid` is the entry's SID, within the ACL.
                    if unsafe { user.trusts(sid) } {
                        continue;
                    }
                    let access = if allowed.Mask & WRITE_BITS != 0 {
                        Others::Write
                    } else {
                        Others::Read
                    };
                    worst = worst.max(access);
                }
                // Any other kind of entry may grant anything: assume the
                // worst rather than guess.
                _ => return Ok(Others::Write),
            }
        }
        Ok(worst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_private_file_passes_the_check_and_cannot_be_made_twice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        let mut file = create_new(&path).unwrap();
        file.write_all(b"x").unwrap();
        drop(file);
        check(&File::open(&path).unwrap(), &path).unwrap();
        assert_eq!(
            create_new(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    /// F-1 (Unix): an existing cookie others could read keeps its mode when
    /// rewritten in place; replacing it makes it 0600.
    #[cfg(unix)]
    #[test]
    fn replacing_a_readable_cookie_makes_it_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".cookie");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        check(&File::open(&path).unwrap(), &path).unwrap();
    }

    /// Review of ADR 0086 item 10 (Unix): only this user or root may own
    /// our private files; others' bits are read and write apart.
    #[cfg(unix)]
    #[test]
    fn owners_and_modes_are_judged_apart() {
        assert!(imp::owner_trusted(1000, 1000));
        assert!(imp::owner_trusted(0, 1000));
        assert!(!imp::owner_trusted(1001, 1000));
        assert_eq!(imp::others(0o700), Others::None);
        assert_eq!(imp::others(0o750), Others::Read);
        assert_eq!(imp::others(0o755), Others::Read);
        assert_eq!(imp::others(0o770), Others::Write);
        assert_eq!(imp::others(0o707), Others::Write);
    }

    /// F-1 (Windows): in a folder that lets every account read, a file
    /// written the ordinary way inherits that and is refused; a private
    /// one, and a cookie replaced there, are not.
    #[cfg(windows)]
    #[test]
    fn in_a_folder_every_account_can_read_only_private_files_pass() {
        let dir = tempfile::tempdir().unwrap();
        open_to_users(dir.path(), "RX");
        let plain = dir.path().join("plain");
        fs::write(&plain, b"x").unwrap();
        let e = check(&File::open(&plain).unwrap(), &plain).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("icacls"), "{e}");
        // The account's name is written out, so the command works in
        // PowerShell too (where `%USERNAME%` doesn't expand).
        if let Ok(name) = std::env::var("USERNAME") {
            assert!(e.to_string().contains(&format!("\"{name}:F\"")), "{e}");
            assert!(!e.to_string().contains("%USERNAME%"), "{e}");
        }

        let cookie = dir.path().join(".cookie");
        fs::write(&cookie, b"old").unwrap();
        replace(&cookie, b"new").unwrap();
        assert_eq!(fs::read(&cookie).unwrap(), b"new");
        check(&File::open(&cookie).unwrap(), &cookie).unwrap();
    }

    /// Review of ADR 0086 item 10 (Windows): a file owned by another
    /// account is refused by `check` and by `replace`, whatever its access
    /// list says. Making a file owned by another account takes a privilege
    /// tests don't have, so the owner is changed only if `icacls /setowner`
    /// succeeds (an elevated run); otherwise only our own files are shown
    /// to pass.
    #[cfg(windows)]
    #[test]
    fn a_file_another_account_owns_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node_key");
        create_new(&path).unwrap();
        check(&File::open(&path).unwrap(), &path).unwrap();
        // "Users" as the owner: no ordinary account could set that.
        let set = std::process::Command::new("icacls")
            .arg(&path)
            .args(["/setowner", "*S-1-5-32-545"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        if !set.success() {
            eprintln!("can't change a file's owner here (not elevated): owner refusal not run");
            return;
        }
        let e = check(&File::open(&path).unwrap(), &path).unwrap_err();
        assert!(e.to_string().contains("owned by another account"), "{e}");
        let e = replace(&path, b"new").unwrap_err();
        assert!(e.to_string().contains("owned by another account"), "{e}");
        assert!(path.exists(), "a stranger's file is refused, not removed");
    }

    /// ADR 0086 item 10: a new data folder (and its missing parents) is
    /// made for this account only, and what is written inside it the
    /// ordinary way is private too (inherited on Windows, 0700 on Unix
    /// keeps others out of the folder). A second start finds it private.
    #[test]
    fn a_new_data_folder_is_private_and_so_is_what_goes_in_it() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        open_to_users(dir.path(), "RX");
        let data = dir.path().join("Keystead").join("node").join("regtest");
        assert!(matches!(prepare_dir(&data).unwrap(), DirState::Created));
        assert!(data.is_dir());
        assert!(matches!(prepare_dir(&data).unwrap(), DirState::Private));
        #[cfg(windows)]
        {
            let plain = data.join("chain-file");
            fs::write(&plain, b"x").unwrap();
            check(&File::open(&plain).unwrap(), &plain).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&data).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    /// ADR 0086 item 10: an existing folder others can only read is a
    /// warning that says so and how to close it, and is left as it is.
    #[test]
    fn an_existing_readable_data_folder_is_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        // Start from a folder only this account can use, whatever the
        // temp folder's drive grants: under the root of a drive other than
        // C:, a new folder inherits "Authenticated Users: Modify", so it
        // would read as writable by others, not readable.
        #[cfg(windows)]
        own_only(&data);
        #[cfg(windows)]
        open_to_users(&data, "RX");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let DirState::ReadableByOthers(e) = prepare_dir(&data).unwrap() else {
            panic!("a readable folder wasn't reported as readable");
        };
        let fix = if cfg!(windows) { "icacls" } else { "chmod 700" };
        assert!(e.to_string().contains(fix), "{e}");
        assert!(e.to_string().contains("read (not changed)"), "{e}");
        assert!(data.is_dir());
    }

    /// Review of ADR 0086 item 10: a folder other accounts can change (as
    /// the root of a non-system drive lets `Authenticated Users` do) is
    /// reported as such, for the node to refuse.
    #[test]
    fn an_existing_writable_data_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        #[cfg(windows)]
        open_to_users(&data, "M");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&data, fs::Permissions::from_mode(0o777)).unwrap();
        }
        let DirState::WritableByOthers(e) = prepare_dir(&data).unwrap() else {
            panic!("a writable folder wasn't reported as writable");
        };
        assert!(e.to_string().contains("can be changed by other"), "{e}");
        let fix = if cfg!(windows) { "icacls" } else { "chmod 700" };
        assert!(e.to_string().contains(fix), "{e}");
    }

    /// Drops every inherited entry from `dir`'s access list and grants
    /// this account full control alone, so a test starts from a folder it
    /// controls wherever the temp folder is.
    #[cfg(windows)]
    pub(crate) fn own_only(dir: &Path) {
        let name = std::env::var("USERNAME").unwrap();
        let status = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/inheritance:r", "/grant:r", &format!("{name}:(OI)(CI)F")])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Gives the folder an inheritable "Users" entry with `rights` (`RX`
    /// to read, as the root of a non-system drive has; `M` to change).
    #[cfg(windows)]
    pub(crate) fn open_to_users(dir: &Path, rights: &str) {
        let status = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/grant", &format!("*S-1-5-32-545:(OI)(CI){rights}")])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }
}
