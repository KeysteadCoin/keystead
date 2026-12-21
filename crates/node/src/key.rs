//! The node's long-term P2P key (ADR 0040): its identity on encrypted
//! connections, which wallets pin. Made once, kept in the data folder in a
//! file only the node's user can read, and never logged or printed.

use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use keystead_transport::StaticKey;
use zeroize::Zeroizing;

/// The key's file in the data folder.
pub const NODE_KEY_FILE: &str = "node_key";

/// The node's key from `dir`, made (and saved) on first start.
///
/// - A damaged file is an error and is kept, never replaced: replacing it
///   would change the node's identity under every wallet that pinned it.
/// - An empty file is taken as never written (a crash on first start
///   before the key was saved): no wallet can have pinned it.
/// - A file other accounts can read is refused (on Windows: one whose
///   access list lets in anyone but this account, SYSTEM and
///   Administrators).
/// - Two starts at once on one folder end up with the same key.
pub fn load_or_create(dir: &Path) -> io::Result<StaticKey> {
    let path = dir.join(NODE_KEY_FILE);
    sweep(dir);
    for _ in 0..4 {
        if let Some(key) = read_key(&path)? {
            return Ok(key);
        }
        match create(dir, &path) {
            // Read back: what is on disk is the key (another start may have
            // put its own in place first).
            Ok(()) => continue,
            // Another start made it meanwhile: read that one.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(format!(
        "{} keeps changing; is another node using this data folder?",
        path.display()
    )))
}

/// The key in `path`; `None` when there is none yet (no file, or an empty
/// one).
fn read_key(path: &Path) -> io::Result<Option<StaticKey>> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Zeroizing::new(Vec::new());
    Read::by_ref(&mut file).take(33).read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    let private: Zeroizing<[u8; 32]> =
        Zeroizing::new(bytes.as_slice().try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{} is damaged (it should hold 32 bytes); move it aside to give this node a new identity",
                    path.display()
                ),
            )
        })?);
    // Others able to read it may have copied it (pentest F-1): refused on
    // Unix and Windows alike, never silently fixed.
    crate::private_file::check(&file, path)?;
    Ok(Some(StaticKey::from_private(&private)))
}

/// Clears keys a crash left half way into place (written under a name of
/// their own, never linked in, so never anyone's identity). Only ones older
/// than a minute: a start in progress keeps its own.
fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{NODE_KEY_FILE}.new-");
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 60);
        if stale && entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Makes a key and puts it in place whole: written and synced under a
/// name of its own, then linked in, which never replaces a key that is
/// there (`AlreadyExists`). Only an empty file (never a key) is replaced.
fn create(dir: &Path, path: &Path) -> io::Result<()> {
    let key = StaticKey::generate().map_err(io::Error::other)?;
    let tag: String = key.public()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let temp = dir.join(format!("{NODE_KEY_FILE}.new-{tag}"));
    {
        // Private from the moment it exists (0600 on Unix, an access list
        // naming only this account on Windows); linking keeps that.
        let mut file = crate::private_file::create_new(&temp)?;
        file.write_all(key.private())?;
        file.sync_all()?;
    }
    let placed = match fs::hard_link(&temp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::metadata(path).map(|m| m.len() == 0).unwrap_or(false) {
                fs::rename(&temp, path)
            } else {
                Err(e)
            }
        }
        // A drive without links (FAT32, exFAT): moved in instead, only if
        // nothing is there.
        Err(_) if !path.exists() => fs::rename(&temp, path),
        Err(e) => Err(e),
    };
    // Ours alone, and in place now (or not needed).
    let _ = fs::remove_file(&temp);
    placed?;
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path()).unwrap();
        let again = load_or_create(dir.path()).unwrap();
        assert_eq!(first.public(), again.public());
        assert_eq!(fs::read(dir.path().join(NODE_KEY_FILE)).unwrap().len(), 32);
        // Nothing left over beside it.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(NODE_KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Another folder, another identity.
        let other = tempfile::tempdir().unwrap();
        assert_ne!(
            load_or_create(other.path()).unwrap().public(),
            first.public()
        );
    }

    #[test]
    fn a_damaged_key_file_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NODE_KEY_FILE);
        for bad in [vec![1u8; 31], vec![1u8; 33]] {
            fs::write(&path, &bad).unwrap();
            let e = load_or_create(dir.path()).unwrap_err();
            assert!(e.to_string().contains("damaged"), "{e}");
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
    }

    #[test]
    fn an_empty_file_from_a_crash_on_first_start_gets_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NODE_KEY_FILE);
        fs::write(&path, b"").unwrap();
        let key = load_or_create(dir.path()).unwrap();
        assert_eq!(fs::read(&path).unwrap(), key.private());
        assert_eq!(load_or_create(dir.path()).unwrap().public(), key.public());
    }

    #[test]
    fn a_half_placed_key_left_by_a_crash_is_cleared_once_old() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir
            .path()
            .join(format!("{NODE_KEY_FILE}.new-0011223344556677"));
        fs::write(&left, [3u8; 32]).unwrap();
        // Recent: perhaps another start's, so kept.
        load_or_create(dir.path()).unwrap();
        assert!(left.exists());
        // Old: cleared, and never taken for the key.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3_600);
        fs::File::options()
            .write(true)
            .open(&left)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let key = load_or_create(dir.path()).unwrap();
        assert!(!left.exists());
        assert_ne!(key.private(), &[3u8; 32]);
    }

    #[test]
    fn two_starts_at_once_get_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let starts: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || load_or_create(&path).unwrap().public())
            })
            .collect();
        let keys: Vec<[u8; 32]> = starts.into_iter().map(|s| s.join().unwrap()).collect();
        assert!(keys.iter().all(|k| *k == keys[0]));
    }

    #[cfg(unix)]
    #[test]
    fn a_key_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        load_or_create(dir.path()).unwrap();
        let path = dir.path().join(NODE_KEY_FILE);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let e = load_or_create(dir.path()).unwrap_err();
        assert!(e.to_string().contains("chmod 600"), "{e}");
    }

    /// F-1: on Windows a key file inherited its folder's access list, so
    /// in a folder every account can read (a non-system drive's root
    /// grants `Users` read) others could copy it. A key made there is now
    /// private, and one written the ordinary way is refused, as on Unix.
    #[cfg(windows)]
    #[test]
    fn a_key_other_accounts_can_read_is_refused_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("icacls")
            .arg(dir.path())
            .args(["/grant", "*S-1-5-32-545:(OI)(CI)RX"])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        let made = load_or_create(dir.path()).unwrap();
        assert_eq!(load_or_create(dir.path()).unwrap().public(), made.public());

        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(NODE_KEY_FILE), [7u8; 32]).unwrap();
        let e = load_or_create(&other).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        assert!(e.to_string().contains("icacls"), "{e}");
        // Kept as it was: the operator decides.
        assert_eq!(fs::read(other.join(NODE_KEY_FILE)).unwrap(), [7u8; 32]);
    }
}
