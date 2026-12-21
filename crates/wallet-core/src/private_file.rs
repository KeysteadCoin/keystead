//! Files only the user's own account may open (pentest F-20): the family
//! recovery pages, which together are the recovery phrase.
//!
//! On Unix the file is created with mode 0o600. On Windows it is created
//! with a protected access list naming only the current user, set by the
//! same call that creates the file, so there is no moment when another
//! account could open it (a handle opened in such a gap would keep its
//! access after the list changed). It inherits nothing from the folder.
//!
//! A similar Windows helper is being added to `crates/node` for the RPC
//! cookie (pentest F-1); the two should be merged into `crates/common`
//! once both have landed.

use std::fs::File;
use std::io;
use std::path::Path;

/// Creates `path`, never replacing a file already there (the error is then
/// [`io::ErrorKind::AlreadyExists`]), open for writing, readable and
/// writable only by the current user.
/// Makes a rename into `dir` durable: on Unix the folder's own entry is
/// flushed, so a power cut can't bring back the file the rename replaced
/// (ADR 0086 #17: the rollback pin is written after the safety file, and
/// an older file come back would read as a rollback). Windows has no such
/// call for folders; NTFS journals the rename.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

pub fn create_new_private(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        windows::create_new_private(path)
    }
    #[cfg(not(windows))]
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    }
}

/// Whether only the current user can open `path`: on Unix, no permission
/// bits for the group or others; on Windows, a protected access list whose
/// every entry is for the current user. For tests and checks.
pub fn is_private(path: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        windows::is_private(path)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(false)
    }
}

/// What one entry of a Windows access list means for [`is_private`].
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum AceCheck {
    /// Doesn't grant anything on this file: a deny entry, or one that only
    /// passes down to children (inherit-only).
    Skip,
    /// A plain allow entry: private only if it names the current user.
    CheckUser,
    /// Any other entry type, including object, callback and compound
    /// allows, whose SID sits elsewhere or whose grant depends on a
    /// condition: not proven private, so refused.
    Refuse,
}

/// Classifies an ACE by its header's type and flags (review L4).
#[cfg(any(windows, test))]
fn classify_ace(ace_type: u8, flags: u8) -> AceCheck {
    /// `INHERIT_ONLY_ACE`: the entry applies to children, not the object.
    const INHERIT_ONLY: u8 = 0x08;
    /// `ACCESS_ALLOWED_ACE_TYPE`.
    const ALLOWED: u8 = 0;
    /// `ACCESS_DENIED_ACE_TYPE`, `_OBJECT_`, `_CALLBACK_`, `_CALLBACK_OBJECT_`.
    const DENIED: [u8; 4] = [1, 6, 10, 12];
    if flags & INHERIT_ONLY != 0 {
        return AceCheck::Skip;
    }
    match ace_type {
        ALLOWED => AceCheck::CheckUser,
        t if DENIED.contains(&t) => AceCheck::Skip,
        _ => AceCheck::Refuse,
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetAce, GetSecurityDescriptorControl, GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE,
        ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(Some(0)).collect()
    }

    /// A SID as text ("S-1-5-21-…").
    ///
    /// # Safety
    /// `sid` must point to a valid SID.
    unsafe fn sid_text(sid: PSID) -> io::Result<String> {
        let mut text: PWSTR = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(out)
    }

    /// The current user's SID, as text.
    fn user_sid() -> io::Result<String> {
        // SAFETY: every pointer passed is to a live local or to `buffer`,
        // sized as the system asked; the token is closed on every path.
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let result = (|| {
                let mut len = 0u32;
                // Fails by design, saying how big the answer is.
                GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
                if len == 0 {
                    return Err(io::Error::last_os_error());
                }
                // u64s, so the TOKEN_USER read from it is aligned.
                let mut buffer = vec![0u64; (len as usize).div_ceil(8)];
                if GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), len, &mut len)
                    == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
                sid_text(user.User.Sid)
            })();
            CloseHandle(token);
            result
        }
    }

    pub(super) fn create_new_private(path: &Path) -> io::Result<File> {
        let sid = user_sid()?;
        // D:P: a protected list, so nothing is inherited from the folder;
        // one entry: full access for this user.
        let sddl = wide(OsStr::new(&format!("D:P(A;;FA;;;{sid})")));
        let name = wide(path.as_os_str());
        // SAFETY: `sddl` and `name` are NUL-terminated and outlive the
        // calls; the descriptor is freed once the file is created, which
        // copies it.
        unsafe {
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let handle = CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            // Read before LocalFree, which may change it.
            let error = io::Error::last_os_error();
            LocalFree(descriptor);
            if handle == INVALID_HANDLE_VALUE {
                return Err(error);
            }
            Ok(File::from_raw_handle(handle))
        }
    }

    pub(super) fn is_private(path: &Path) -> io::Result<bool> {
        let user = user_sid()?;
        let name = wide(path.as_os_str());
        // SAFETY: `name` is NUL-terminated; the DACL points into the
        // descriptor, read only before the descriptor is freed; each ACE
        // is read within the DACL as GetAce gives it.
        unsafe {
            let mut dacl: *mut ACL = null_mut();
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            let status = GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            let result = (|| {
                let mut control = 0u16;
                let mut revision = 0u32;
                if GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) == 0 {
                    return Err(io::Error::last_os_error());
                }
                // No list at all means everyone may open it.
                if dacl.is_null() || control & SE_DACL_PROTECTED == 0 {
                    return Ok(false);
                }
                let count = (*dacl).AceCount;
                if count == 0 {
                    return Ok(false);
                }
                for index in 0..u32::from(count) {
                    let mut ace = null_mut();
                    if GetAce(dacl, index, &mut ace) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    // Every ACE starts with the same header; the SID is
                    // read only for a plain allow entry, where it follows.
                    let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
                    let header = (*ace).Header;
                    match super::classify_ace(header.AceType, header.AceFlags) {
                        super::AceCheck::Skip => continue,
                        super::AceCheck::Refuse => return Ok(false),
                        super::AceCheck::CheckUser => {}
                    }
                    let sid = std::ptr::addr_of_mut!((*ace).SidStart).cast();
                    if sid_text(sid)? != user {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            LocalFree(descriptor);
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review L4: only plain allow entries were checked; an object or
    /// callback allow for another account passed as private. Now any allow
    /// other than a plain one is refused, and inherit-only entries, which
    /// grant nothing on the file itself, are skipped.
    #[test]
    fn only_plain_allow_entries_for_the_user_count_as_private() {
        assert_eq!(classify_ace(0, 0), AceCheck::CheckUser);
        // Object, callback, callback-object and compound allows.
        for allow in [5, 9, 11, 4] {
            assert_eq!(classify_ace(allow, 0), AceCheck::Refuse, "{allow}");
        }
        // Denies grant nothing.
        for deny in [1, 6, 10, 12] {
            assert_eq!(classify_ace(deny, 0), AceCheck::Skip, "{deny}");
        }
        // Inherit-only, whatever it is: for children, not this file.
        assert_eq!(classify_ace(0, 0x08 | 0x02), AceCheck::Skip);
        assert_eq!(classify_ace(5, 0x08), AceCheck::Skip);
        // Inheritable but not inherit-only still applies to the file.
        assert_eq!(classify_ace(5, 0x02), AceCheck::Refuse);
        // Unknown types are refused, never skipped.
        assert_eq!(classify_ace(0x7f, 0), AceCheck::Refuse);
    }

    #[test]
    fn a_private_file_is_open_only_to_its_user_and_never_replaces_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("page.html");
        {
            use std::io::Write;
            let mut file = create_new_private(&path).unwrap();
            file.write_all(b"secret").unwrap();
            file.sync_all().unwrap();
        }
        assert!(is_private(&path).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        assert_eq!(
            create_new_private(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        // An ordinary file in the same folder inherits the folder's list,
        // so it is not private: the check tells the two apart. (On Unix
        // that depends on the umask, so it is checked on Windows only.)
        #[cfg(windows)]
        {
            let plain = dir.path().join("plain.html");
            std::fs::write(&plain, b"x").unwrap();
            assert!(!is_private(&plain).unwrap());
        }
    }
}
