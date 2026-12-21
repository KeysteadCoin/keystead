//! The OS keychain that holds the wallet's rollback pins
//! (ADR 0086 #17; the pins themselves are `keystead_wallet_core::rollback`):
//! Windows Credential Manager, the macOS Keychain, or the Secret Service
//! on Linux, through the `keyring` crate. Only counters, epochs and an
//! install ID are kept there, never a key.
//!
//! Where none answers (a Linux machine without a Secret Service, a locked
//! keyring that doesn't answer in time), the pins go in a folder of the
//! user's own outside the wallet folder (ADR 0086 #17's fallback), and the
//! user is told once that rollback protection is weaker on this computer.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use keystead_wallet_core::rollback::{
    FilePins, PinError, PinStore, Protection, INSTALL_ACCOUNT, SERVICE,
};

/// How long a keychain call may take. A locked Linux keyring can wait on an
/// unlock prompt; past this the call counts as failed (the wallet then runs
/// on its folder's own pin for that session, never blocked).
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// The account that records that the fallback was explained.
pub(crate) const WEAKER_SAID: &str = "weaker-said";

/// The OS keychain.
pub struct OsKeychain {
    service: String,
    /// A call is on its way (review M1): at most one at a time, so a
    /// keychain that never answers holds one thread, not one per call.
    busy: Arc<AtomicBool>,
}

impl OsKeychain {
    pub fn new(service: &str) -> Self {
        Self {
            service: service.to_string(),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Runs `call` on its own thread, giving up after [`KEYCHAIN_TIMEOUT`]
/// (the thread is left to finish on its own, and until it has, `busy`
/// turns every other call away at once).
fn in_time<T: Send + 'static>(
    busy: &Arc<AtomicBool>,
    call: impl FnOnce() -> Result<T, PinError> + Send + 'static,
) -> Result<T, PinError> {
    if busy.swap(true, Ordering::SeqCst) {
        return Err(PinError::TimedOut);
    }
    let (tx, rx) = mpsc::channel();
    let done = Arc::clone(busy);
    let spawned = std::thread::Builder::new()
        .name("keychain".into())
        .spawn(move || {
            let answer = call();
            done.store(false, Ordering::SeqCst);
            let _ = tx.send(answer);
        });
    if let Err(e) = spawned {
        busy.store(false, Ordering::SeqCst);
        return Err(PinError::Unavailable(e.to_string()));
    }
    rx.recv_timeout(KEYCHAIN_TIMEOUT)
        .map_err(|_| PinError::TimedOut)?
}

impl PinStore for OsKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, PinError> {
        let (service, account) = (self.service.clone(), account.to_string());
        in_time(&self.busy, move || {
            let entry = keyring::Entry::new(&service, &account)
                .map_err(|e| PinError::Unavailable(e.to_string()))?;
            match entry.get_password() {
                Ok(value) => Ok(Some(value)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(PinError::Unavailable(e.to_string())),
            }
        })
    }

    fn set(&self, account: &str, value: &str) -> Result<(), PinError> {
        let (service, account, value) =
            (self.service.clone(), account.to_string(), value.to_string());
        in_time(&self.busy, move || {
            keyring::Entry::new(&service, &account)
                .and_then(|entry| entry.set_password(&value))
                .map_err(|e| PinError::Unavailable(e.to_string()))
        })
    }

    fn protection(&self) -> Protection {
        Protection::Keychain
    }
}

/// The pin store for this computer: the OS keychain where there is one, the
/// fallback folder where there is none. A keychain that is there but slow
/// to answer (a locked keyring waiting on its prompt) is kept (review L1):
/// a session it fails runs on the wallet folder's own pin, and the next
/// one tries it again, rather than splitting the pins between two stores.
///
/// Each store knows the other's install ID (re-review N3), so a computer
/// that switches between them (Linux, with the Secret Service there one
/// day and not the next) isn't taken for another computer: the keychain's
/// ID is copied into the fallback folder whenever the keychain answers.
pub fn system_store(wallet_dir: &Path) -> Arc<dyn PinStore> {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let fallback = fallback_dir(wallet_dir, env).map(|dir| FilePins::new(&dir));
    // Only where `keyring` has a real backend: elsewhere it would keep pins
    // in memory, silently lost at exit.
    if cfg!(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "linux"
    )) {
        let keychain = OsKeychain::new(SERVICE);
        match keychain.get(INSTALL_ACCOUNT) {
            Ok(id) => {
                let mut others = Vec::new();
                if let Some(fallback) = &fallback {
                    if let Ok(Some(other)) = fallback.get(INSTALL_ACCOUNT) {
                        others.push(other);
                    }
                    if let Some(id) = id {
                        let _ = fallback.set(KEYCHAIN_INSTALL, &id);
                    }
                }
                return Arc::new(Local {
                    inner: Box::new(keychain),
                    others,
                });
            }
            Err(PinError::TimedOut) => {
                // Slow, not absent: still this computer's other store's ID
                // (a local file, no wait), so a file it last pinned isn't
                // taken for another computer's (third review).
                let others = fallback
                    .as_ref()
                    .and_then(|f| f.get(INSTALL_ACCOUNT).ok().flatten())
                    .into_iter()
                    .collect();
                return Arc::new(Local {
                    inner: Box::new(keychain),
                    others,
                });
            }
            Err(PinError::Unavailable(_)) => {}
        }
    }
    match fallback {
        Some(fallback) => {
            let others = fallback
                .get(KEYCHAIN_INSTALL)
                .ok()
                .flatten()
                .into_iter()
                .collect();
            Arc::new(Local {
                inner: Box::new(fallback),
                others,
            })
        }
        // No keychain and nowhere apart from the wallet folder to keep a
        // file (re-review L-b: not a temporary folder anyone may clear or
        // pre-create): no pins; the session runs on the folder's own.
        None => Arc::new(NoPins),
    }
}

/// The account in the fallback folder holding the keychain's install ID.
const KEYCHAIN_INSTALL: &str = "install-keychain";

/// A store that also names this computer's other store's install.
struct Local {
    inner: Box<dyn PinStore>,
    others: Vec<String>,
}

impl PinStore for Local {
    fn get(&self, account: &str) -> Result<Option<String>, PinError> {
        self.inner.get(account)
    }

    fn set(&self, account: &str, value: &str) -> Result<(), PinError> {
        self.inner.set(account, value)
    }

    fn protection(&self) -> Protection {
        self.inner.protection()
    }

    fn other_local_installs(&self) -> Vec<String> {
        self.others.clone()
    }
}

/// No keychain and no folder for the fallback: pins can't be kept.
struct NoPins;

impl PinStore for NoPins {
    fn get(&self, _: &str) -> Result<Option<String>, PinError> {
        Err(PinError::Unavailable(
            "no keychain, and no settings folder apart from the wallet's".into(),
        ))
    }

    fn set(&self, account: &str, _: &str) -> Result<(), PinError> {
        self.get(account).map(|_| ())
    }

    fn protection(&self) -> Protection {
        Protection::Fallback
    }
}

/// The fallback folder: the user's settings folder, apart from where the
/// wallet keeps its data, and never inside it or around it (review L4): a
/// copy of the wallet folder must not carry the pins with it.
fn fallback_dir(wallet_dir: &Path, env: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let env = |name: &str| env(name).filter(|p| p.is_absolute());
    let base = if cfg!(target_os = "windows") {
        env("LOCALAPPDATA").map(|p| p.join("Keystead").join("Pins"))
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|p| p.join("Library").join("Preferences").join("Keystead Pins"))
    } else {
        env("XDG_CONFIG_HOME")
            .or_else(|| env("HOME").map(|p| p.join(".config")))
            .map(|p| p.join("keystead").join("pins"))
    };
    let apart = |dir: &Path| !dir.starts_with(wallet_dir) && !wallet_dir.starts_with(dir);
    if let Some(dir) = base.filter(|d| apart(d)) {
        return Some(dir);
    }
    // Beside the wallet folder, as a sibling of its own.
    let name = wallet_dir
        .file_name()
        .map(|n| format!("{}-pins", n.to_string_lossy()))
        .unwrap_or_else(|| "keystead-pins".into());
    match wallet_dir.parent() {
        Some(parent) if apart(&parent.join(&name)) => Some(parent.join(name)),
        // A wallet folder at a drive's root, and no settings folder: none.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_call_times_out_and_holds_off_the_next_one() {
        let busy = Arc::new(AtomicBool::new(false));
        let slow = in_time(&busy, || {
            std::thread::sleep(KEYCHAIN_TIMEOUT + Duration::from_secs(1));
            Ok(())
        });
        assert_eq!(slow, Err(PinError::TimedOut));
        // Still waiting: the next call is turned away at once, no thread.
        let started = std::time::Instant::now();
        assert_eq!(in_time(&busy, || Ok(1)), Err(PinError::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Once the slow one ends, calls go through again.
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(in_time(&busy, || Ok(7)), Ok(7));
    }

    #[test]
    fn the_fallback_is_never_inside_or_around_the_wallet_folder() {
        let root = std::env::temp_dir().join("kc-test");
        let wallet = root.join("keystead").join("regtest").join("wallet");
        let none = |_: &str| None;
        // No settings folder known: a sibling of the wallet folder.
        let dir = fallback_dir(&wallet, none).unwrap();
        assert_eq!(
            dir,
            root.join("keystead").join("regtest").join("wallet-pins")
        );
        // A settings folder that holds the wallet folder isn't taken.
        let around = root.clone();
        let all = move |_: &str| Some(around.clone());
        let dir = fallback_dir(&wallet, all).unwrap();
        assert!(
            !wallet.starts_with(&dir) && !dir.starts_with(&wallet),
            "{dir:?}"
        );
        // One apart from it is.
        let elsewhere = std::env::temp_dir().join("kc-settings");
        let other = elsewhere.clone();
        let apart = move |_: &str| Some(other.clone());
        assert!(fallback_dir(&wallet, apart)
            .unwrap()
            .starts_with(&elsewhere));
        // A wallet folder at a root, with no settings folder: none at all,
        // never a temporary folder.
        let at_root = wallet.ancestors().last().unwrap().to_path_buf();
        assert_eq!(fallback_dir(&at_root, |_: &str| None), None);
    }

    /// The real keychain of the machine running the tests, under a test
    /// service name, cleaned up after. Ignored by default: it touches the
    /// user's keychain (run it by hand on each platform).
    #[test]
    #[ignore]
    fn the_os_keychain_round_trips() {
        let service = "Keystead test (safe to delete)";
        let k = OsKeychain::new(service);
        assert!(k.get(INSTALL_ACCOUNT).is_ok(), "no keychain here");
        k.set("probe", "1").unwrap();
        assert_eq!(k.get("probe").unwrap().as_deref(), Some("1"));
        assert_eq!(k.get("absent").unwrap(), None);
        let _ = keyring::Entry::new(service, "probe").and_then(|e| e.delete_credential());
        let _ = keyring::Entry::new(service, INSTALL_ACCOUNT).and_then(|e| e.delete_credential());
    }
}
