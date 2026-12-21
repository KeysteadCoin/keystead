//! The encrypted wallet file. It holds the recovery phrase's entropy,
//! encrypted under a key stretched from the user's password:
//!
//! - Argon2id turns the password into a 256-bit key. It is deliberately slow
//!   and memory-hungry so guessing passwords is expensive.
//! - XChaCha20-Poly1305 encrypts and authenticates. A wrong password or a
//!   tampered file fails cleanly instead of yielding garbage keys.
//!
//! **Format 2** is format 1 with one promise (ADR 0052): a wallet file of
//! format 2 has always had a safety file beside it, from the moment it was
//! written. The version is authenticated, so the promise can't be removed
//! without the password: a missing safety file then means a reset, even if
//! the database that otherwise remembers it was deleted too. Format 1 files
//! still open, and keep relying on the database.

use std::fs;
use std::io::Write;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use keystead_consensus::Network;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::phrase::RecoveryPhrase;

/// The newest format this build reads.
const FORMAT_VERSION: u32 = 3;
/// The first format that promises a safety file.
const SAFETY_MARKED: u32 = 2;
/// The first format that says the wallet's history beside it is encrypted
/// at rest (ADR 0122): a plain history store is then not this
/// wallet's. The format is bound into the associated data, so it can't be
/// lowered without the password.
const HISTORY_SEALED: u32 = 3;

const MIN_PASSWORD_LEN: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum KeystoreError {
    #[error("the password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooShort,
    #[error("wrong password, or the wallet file is damaged")]
    WrongPasswordOrCorrupt,
    #[error("a wallet already exists here; refusing to overwrite it")]
    AlreadyExists,
    #[error("wallet file is for {found}, but this is {expected}")]
    WrongNetwork { found: String, expected: String },
    #[error("wallet file format {0} is not supported by this version")]
    UnsupportedVersion(u32),
    #[error("wallet file is malformed: {0}")]
    Malformed(String),
    #[error("the operating system's random number generator failed")]
    Rng,
    #[error("could not read or write the wallet file: {0}")]
    Io(#[from] std::io::Error),
}

/// Argon2id cost settings, stored in the file so they can be raised later
/// without breaking existing wallets.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct KdfParams {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl Default for KdfParams {
    /// 64 MiB, 3 passes: OWASP's recommended Argon2id strength, about half
    /// a second on a desktop.
    fn default() -> Self {
        KdfParams {
            memory_kib: 64 * 1024,
            iterations: 3,
            parallelism: 1,
        }
    }
}

impl KdfParams {
    /// Refuses absurd values from a tampered file before allocating memory.
    fn check(&self) -> Result<(), KeystoreError> {
        let sane = (8..=4 * 1024 * 1024).contains(&self.memory_kib)
            && (1..=64).contains(&self.iterations)
            && (1..=16).contains(&self.parallelism);
        if sane {
            Ok(())
        } else {
            Err(KeystoreError::Malformed(
                "key-stretching settings out of range".into(),
            ))
        }
    }
}

#[derive(Serialize, Deserialize)]
struct KeystoreFile {
    version: u32,
    network: String,
    kdf: String,
    kdf_params: KdfParams,
    salt: String,
    cipher: String,
    nonce: String,
    ciphertext: String,
}

/// Also the helper node's encrypted key file's stretching
/// (`service_key`, ADR 0109 #75).
pub(crate) fn derive_key(
    password: &str,
    salt: &[u8],
    params: KdfParams,
) -> Result<Zeroizing<[u8; 32]>, KeystoreError> {
    params.check()?;
    let argon_params = Params::new(
        params.memory_kib,
        params.iterations,
        params.parallelism,
        Some(32),
    )
    .map_err(|e| KeystoreError::Malformed(e.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|e| KeystoreError::Malformed(e.to_string()))?;
    Ok(key)
}

/// Binds the ciphertext to its header, so nobody can swap in weaker
/// settings, relabel a mainnet wallet as a test one, or turn a format-2
/// file back into format 1 (dropping its safety-file promise).
fn associated_data(version: u32, network: &str, params: KdfParams) -> Vec<u8> {
    format!(
        "keystead-keystore-v{version}|{network}|{}|{}|{}",
        params.memory_kib, params.iterations, params.parallelism
    )
    .into_bytes()
}

/// A wallet file opened with its password.
pub struct Unlocked {
    pub phrase: RecoveryPhrase,
    /// The file promises a safety file beside it (format 2, ADR 0052).
    pub safety_marked: bool,
    /// The file says the history beside it is encrypted at rest (format 3).
    pub history_sealed: bool,
}

/// Encrypts `phrase` under `password` and writes a new wallet file.
pub fn create(
    path: &Path,
    phrase: &RecoveryPhrase,
    password: &str,
    network: Network,
    params: KdfParams,
) -> Result<(), KeystoreError> {
    create_as(path, phrase, password, network, params, SAFETY_MARKED)
}

/// [`create`], promising also that the history beside it is encrypted at
/// rest (format 3). Only the wallet makes these, and only a
/// build that encrypts history; other users of this file (the exchange's
/// seed) keep format 2.
pub fn create_with_history_sealed(
    path: &Path,
    phrase: &RecoveryPhrase,
    password: &str,
    network: Network,
    params: KdfParams,
) -> Result<(), KeystoreError> {
    if !crate::at_rest::ENABLED {
        return Err(KeystoreError::Malformed(
            "this build can't encrypt the wallet's history".into(),
        ));
    }
    create_as(path, phrase, password, network, params, HISTORY_SEALED)
}

fn create_as(
    path: &Path,
    phrase: &RecoveryPhrase,
    password: &str,
    network: Network,
    params: KdfParams,
    version: u32,
) -> Result<(), KeystoreError> {
    let json = sealed(phrase, password, network, params, version)?;
    if path.exists() {
        return Err(KeystoreError::AlreadyExists);
    }
    // Written beside it first, flushed, then put in place (pentest F-21):
    // a crash mid-write used to leave a cut-off wallet file that could
    // never be opened and had to be deleted by hand. A file left here by
    // such a crash is from a wallet whose words were never shown: replaced.
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".creating");
    let temporary = std::path::PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    let written = (|| -> Result<(), KeystoreError> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(json.as_bytes())?;
        // The wallet must survive a power cut right after creation.
        out.sync_all()?;
        drop(out);
        place_new(&temporary, path)
    })();
    // Linked in place or not, the temporary name goes.
    let _ = fs::remove_file(&temporary);
    written
}

/// Puts the finished file `from` at `to`, never replacing a wallet there:
/// a hard link fails if `to` exists, where a rename would replace it.
/// Where the file system has no hard links (FAT, say), a rename after the
/// check above. Then the folder is flushed where the system allows it.
fn place_new(from: &Path, to: &Path) -> Result<(), KeystoreError> {
    match fs::hard_link(from, to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(KeystoreError::AlreadyExists)
        }
        Err(_) => {
            if to.exists() {
                return Err(KeystoreError::AlreadyExists);
            }
            fs::rename(from, to)?;
        }
    }
    #[cfg(not(windows))]
    {
        let folder = to.parent().filter(|p| !p.as_os_str().is_empty());
        // Best effort, as in `replace_durably`: the file itself is flushed.
        if let Ok(dir) = fs::File::open(folder.unwrap_or(Path::new("."))) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// The wallet file's JSON: `phrase` encrypted under `password`, sealed as
/// file format `version` (the version is bound into the associated data).
fn sealed(
    phrase: &RecoveryPhrase,
    password: &str,
    network: Network,
    params: KdfParams,
    version: u32,
) -> Result<String, KeystoreError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(KeystoreError::PasswordTooShort);
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    getrandom::getrandom(&mut salt).map_err(|_| KeystoreError::Rng)?;
    getrandom::getrandom(&mut nonce).map_err(|_| KeystoreError::Rng)?;

    let key = derive_key(password, &salt, params)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let entropy = phrase.entropy();
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: entropy.as_slice(),
                aad: &associated_data(version, network.name(), params),
            },
        )
        .map_err(|_| KeystoreError::Malformed("encryption failed".into()))?;

    let file = KeystoreFile {
        version,
        network: network.name().to_string(),
        kdf: "argon2id".into(),
        kdf_params: params,
        salt: hex::encode(salt),
        cipher: "xchacha20poly1305".into(),
        nonce: hex::encode(nonce),
        ciphertext: hex::encode(ciphertext),
    };
    serde_json::to_string_pretty(&file).map_err(|e| KeystoreError::Malformed(e.to_string()))
}

/// Re-encrypts the wallet file under `new_password` (`wallet-safety.md`:
/// a password change). `old_password` must open it first. The same
/// recovery phrase, a fresh salt and nonce, the file's own format kept
/// (format 2 promises a safety file beside it, ADR 0052). Written to a new
/// file beside it, flushed, then renamed over it: a crash leaves the old
/// file or the new one, never half of either.
pub fn change_password(
    path: &Path,
    old_password: &str,
    new_password: &str,
    network: Network,
    params: KdfParams,
) -> Result<(), KeystoreError> {
    if new_password.chars().count() < MIN_PASSWORD_LEN {
        return Err(KeystoreError::PasswordTooShort);
    }
    let text = fs::read_to_string(path)?;
    let file: KeystoreFile =
        serde_json::from_str(&text).map_err(|e| KeystoreError::Malformed(e.to_string()))?;
    let unlocked = open(path, old_password, network)?;
    let json = sealed(
        &unlocked.phrase,
        new_password,
        network,
        params,
        file.version,
    )?;
    write_beside_then_replace(path, &json)
}

/// Writes `json` to a new file beside `path`, flushed, then renamed over
/// it: a crash leaves the old file or the new one, never half of either.
fn write_beside_then_replace(path: &Path, json: &str) -> Result<(), KeystoreError> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let temporary = std::path::PathBuf::from(temporary);
    let written = (|| -> Result<(), KeystoreError> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(json.as_bytes())?;
        out.sync_all()?;
        drop(out);
        replace_durably(&temporary, path)?;
        Ok(())
    })();
    // No second copy of the sealed words left behind on failure.
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Puts `from` in place of `to`, then asks the system to put the change
/// on disk, so a power cut is unlikely to bring the old file back and let
/// the old password work again (review, 2026-10-24). std's rename is kept
/// (on Windows it handles long paths and files antivirus holds open). Then
/// the new file is flushed (on Windows, `FlushFileBuffers`, which commits
/// NTFS's log with the rename in practice; Windows documents no stronger
/// guarantee for a rename), and elsewhere the folder too. Once the rename
/// has happened the new password is in force, so a failed flush is not
/// reported as a failed change.
fn replace_durably(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::rename(from, to)?;
    let flush = || -> std::io::Result<()> {
        fs::OpenOptions::new().write(true).open(to)?.sync_all()?;
        #[cfg(not(windows))]
        {
            let folder = to.parent().filter(|p| !p.as_os_str().is_empty());
            fs::File::open(folder.unwrap_or(Path::new(".")))?.sync_all()?;
        }
        Ok(())
    };
    // Best effort: see above.
    let _ = flush();
    Ok(())
}

/// Decrypts the wallet file. A wrong password and a damaged file are
/// indistinguishable by design.
pub fn unlock(
    path: &Path,
    password: &str,
    network: Network,
) -> Result<RecoveryPhrase, KeystoreError> {
    Ok(open(path, password, network)?.phrase)
}

/// [`unlock`], also saying whether the file promises a safety file.
pub fn open(path: &Path, password: &str, network: Network) -> Result<Unlocked, KeystoreError> {
    let text = fs::read_to_string(path)?;
    let file: KeystoreFile =
        serde_json::from_str(&text).map_err(|e| KeystoreError::Malformed(e.to_string()))?;
    if !(1..=FORMAT_VERSION).contains(&file.version) {
        return Err(KeystoreError::UnsupportedVersion(file.version));
    }
    if file.kdf != "argon2id" || file.cipher != "xchacha20poly1305" {
        return Err(KeystoreError::Malformed("unknown algorithm".into()));
    }
    if file.network != network.name() {
        return Err(KeystoreError::WrongNetwork {
            found: file.network,
            expected: network.name().to_string(),
        });
    }
    let bad_hex = |_| KeystoreError::Malformed("bad hex".into());
    let salt = hex::decode(&file.salt).map_err(bad_hex)?;
    let nonce = hex::decode(&file.nonce).map_err(bad_hex)?;
    let ciphertext = hex::decode(&file.ciphertext).map_err(bad_hex)?;
    if nonce.len() != 24 || salt.len() < 8 {
        return Err(KeystoreError::Malformed("bad salt or nonce length".into()));
    }

    let key = derive_key(password, &salt, file.kdf_params)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let entropy = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: ciphertext.as_slice(),
                    aad: &associated_data(file.version, &file.network, file.kdf_params),
                },
            )
            .map_err(|_| KeystoreError::WrongPasswordOrCorrupt)?,
    );
    let phrase = RecoveryPhrase::from_entropy(&entropy)
        .map_err(|_| KeystoreError::WrongPasswordOrCorrupt)?;
    Ok(Unlocked {
        phrase,
        safety_marked: file.version >= SAFETY_MARKED,
        history_sealed: file.version >= HISTORY_SEALED,
    })
}

/// Marks the wallet file as having its history encrypted at rest (format
/// 3), once every plain store beside it has been encrypted. The same
/// password and Argon2 settings, a fresh salt and nonce, written beside it
/// and renamed over it as [`change_password`] does. Nothing to do for a
/// file already marked. Only a build that encrypts history may mark it.
pub fn mark_history_sealed(
    path: &Path,
    password: &str,
    network: Network,
) -> Result<(), KeystoreError> {
    if !crate::at_rest::ENABLED {
        return Err(KeystoreError::Malformed(
            "this build can't encrypt the wallet's history".into(),
        ));
    }
    let text = fs::read_to_string(path)?;
    let file: KeystoreFile =
        serde_json::from_str(&text).map_err(|e| KeystoreError::Malformed(e.to_string()))?;
    if file.version >= HISTORY_SEALED {
        return Ok(());
    }
    let unlocked = open(path, password, network)?;
    let json = sealed(
        &unlocked.phrase,
        password,
        network,
        file.kdf_params,
        HISTORY_SEALED,
    )?;
    write_beside_then_replace(path, &json)
}

/// Re-seals the wallet file as format `version` under the same password
/// (tests that rebuild a folder as an older build left it).
#[cfg(any(test, feature = "test-util"))]
pub fn rewrite_as_format(path: &Path, password: &str, network: Network, version: u32) {
    let file: KeystoreFile = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let unlocked = open(path, password, network).unwrap();
    let json = sealed(
        &unlocked.phrase,
        password,
        network,
        file.kdf_params,
        version,
    )
    .unwrap();
    fs::write(path, json).unwrap();
}

/// Writes a format-1 file, as builds before ADR 0052 did. The associated
/// data is spelled out here, not taken from [`associated_data`], so the
/// tests pin the bytes old files were sealed with.
#[cfg(test)]
pub(crate) fn write_format_1(
    path: &Path,
    phrase: &RecoveryPhrase,
    password: &str,
    network: Network,
) {
    let params = fast_params();
    let salt = [7u8; 16];
    let nonce = [9u8; 24];
    let aad = format!(
        "keystead-keystore-v1|{}|{}|{}|{}",
        network.name(),
        params.memory_kib,
        params.iterations,
        params.parallelism
    );
    let key = derive_key(password, &salt, params).unwrap();
    let ciphertext = XChaCha20Poly1305::new((&*key).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: phrase.entropy().as_slice(),
                aad: aad.as_bytes(),
            },
        )
        .unwrap();
    let file = KeystoreFile {
        version: 1,
        network: network.name().into(),
        kdf: "argon2id".into(),
        kdf_params: params,
        salt: hex::encode(salt),
        cipher: "xchacha20poly1305".into(),
        nonce: hex::encode(nonce),
        ciphertext: hex::encode(ciphertext),
    };
    fs::write(path, serde_json::to_string(&file).unwrap()).unwrap();
}

#[cfg(test)]
pub(crate) fn fast_params() -> KdfParams {
    // Weak on purpose: tests should not spend seconds stretching keys.
    KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, RecoveryPhrase) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallet.json");
        (dir, path, RecoveryPhrase::generate().unwrap())
    }

    /// The durable replace puts the new file in place of the old, and one
    /// that can't happen leaves the old file as it was. (Durability across
    /// a power cut can't be shown by a test.)
    #[test]
    fn the_durable_replace_replaces_or_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (
            dir.path().join("wallet.json.new"),
            dir.path().join("wallet.json"),
        );
        fs::write(&to, "old").unwrap();
        fs::write(&from, "new").unwrap();
        replace_durably(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(&to).unwrap(), "new");
        assert!(!from.exists());
        assert!(replace_durably(&from, &to).is_err());
        assert_eq!(fs::read_to_string(&to).unwrap(), "new");
    }

    /// A password change: the old password opens the file, the new one
    /// seals the same phrase; afterwards only the new one opens it; the
    /// format is kept; a wrong old password or a short new one changes
    /// nothing; no temporary file is left behind.
    #[test]
    fn the_password_changes_and_only_the_new_one_opens_it() {
        let (_dir, path, phrase) = setup();
        let old = "correct horse battery";
        let new = "a new password";
        create(&path, &phrase, old, Network::Regtest, fast_params()).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        assert!(matches!(
            change_password(
                &path,
                "wrong password",
                new,
                Network::Regtest,
                fast_params()
            ),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));
        assert!(matches!(
            change_password(&path, old, "short", Network::Regtest, fast_params()),
            Err(KeystoreError::PasswordTooShort)
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), before, "unchanged");
        change_password(&path, old, new, Network::Regtest, fast_params()).unwrap();
        let opened = open(&path, new, Network::Regtest).unwrap();
        assert_eq!(*opened.phrase.words(), *phrase.words());
        assert!(opened.safety_marked, "format kept");
        assert!(matches!(
            unlock(&path, old, Network::Regtest),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));
        let mut leftover = path.as_os_str().to_owned();
        leftover.push(".new");
        assert!(!std::path::PathBuf::from(leftover).exists());
        // A format-1 file stays format 1 (it promises no safety file).
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("old.json");
        write_format_1(&legacy, &phrase, old, Network::Regtest);
        change_password(&legacy, old, new, Network::Regtest, fast_params()).unwrap();
        assert!(!open(&legacy, new, Network::Regtest).unwrap().safety_marked);
    }

    #[test]
    fn unlocks_with_the_right_password_only() {
        let (_dir, path, phrase) = setup();
        create(
            &path,
            &phrase,
            "correct horse",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();

        let opened = unlock(&path, "correct horse", Network::Regtest).unwrap();
        assert_eq!(*opened.words(), *phrase.words());
        assert!(matches!(
            unlock(&path, "correct horsf", Network::Regtest),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));
        assert!(matches!(
            unlock(&path, "correct horse", Network::Mainnet),
            Err(KeystoreError::WrongNetwork { .. })
        ));
    }

    #[test]
    fn the_file_never_contains_the_phrase() {
        let (_dir, path, phrase) = setup();
        create(
            &path,
            &phrase,
            "correct horse",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        // Check every stored value, not the field names: several BIP-39
        // words ("network", "memory") are also field names, which made a
        // whole-text check fail at random.
        fn strings(value: &serde_json::Value, out: &mut Vec<String>) {
            match value {
                serde_json::Value::String(s) => out.push(s.clone()),
                serde_json::Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
                serde_json::Value::Object(map) => map.values().for_each(|v| strings(v, out)),
                _ => {}
            }
        }
        let mut values = Vec::new();
        strings(&serde_json::from_str(&text).unwrap(), &mut values);
        for value in &values {
            for word in phrase.words().iter() {
                // Five-letter-plus words would be a real leak; shorter ones
                // can appear inside hex by chance.
                if word.len() >= 5 {
                    assert!(!value.contains(word.as_str()), "phrase word in wallet file");
                }
            }
        }
        assert!(!text.contains(&hex::encode(phrase.entropy().as_slice())));
    }

    #[test]
    fn refuses_to_overwrite_and_rejects_weak_passwords() {
        let (_dir, path, phrase) = setup();
        assert!(matches!(
            create(&path, &phrase, "short", Network::Regtest, fast_params()),
            Err(KeystoreError::PasswordTooShort)
        ));
        create(
            &path,
            &phrase,
            "long enough",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        assert!(matches!(
            create(
                &path,
                &phrase,
                "long enough",
                Network::Regtest,
                fast_params()
            ),
            Err(KeystoreError::AlreadyExists)
        ));
        // Nothing is left beside it.
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [path.file_name().unwrap()]);
    }

    /// Pentest F-21: the first write went straight into `wallet.json`, so
    /// one that failed part-way left a cut-off file that never opens. A
    /// write that fails now leaves no wallet file at all, and a leftover
    /// from a crashed attempt doesn't stop the next one.
    #[test]
    fn a_failed_first_write_leaves_no_wallet_file() {
        let (_dir, path, phrase) = setup();
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".creating");
        // A folder where the temporary file goes: its write fails.
        fs::create_dir(&temporary).unwrap();
        assert!(create(
            &path,
            &phrase,
            "long enough",
            Network::Regtest,
            fast_params()
        )
        .is_err());
        assert!(!path.exists());
        fs::remove_dir(&temporary).unwrap();
        // A crashed attempt's leftover file is replaced.
        fs::write(&temporary, b"{\"cut off").unwrap();
        create(
            &path,
            &phrase,
            "long enough",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        assert!(unlock(&path, "long enough", Network::Regtest).is_ok());
        assert!(!Path::new(&temporary).exists());
    }

    #[test]
    fn tampering_is_detected() {
        let (_dir, path, phrase) = setup();
        create(
            &path,
            &phrase,
            "correct horse",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        let original = fs::read_to_string(&path).unwrap();
        let mut file: serde_json::Value = serde_json::from_str(&original).unwrap();

        // Flip one ciphertext character.
        let ct = file["ciphertext"].as_str().unwrap().to_string();
        let flipped = if ct.starts_with('0') { "1" } else { "0" };
        file["ciphertext"] = format!("{flipped}{}", &ct[1..]).into();
        fs::write(&path, file.to_string()).unwrap();
        assert!(matches!(
            unlock(&path, "correct horse", Network::Regtest),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));

        // Relabel the wallet as mainnet: the label is authenticated.
        let mut file: serde_json::Value = serde_json::from_str(&original).unwrap();
        file["network"] = "mainnet".into();
        fs::write(&path, file.to_string()).unwrap();
        assert!(matches!(
            unlock(&path, "correct horse", Network::Mainnet),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));

        // Absurd key-stretching settings are refused before any work.
        let mut file: serde_json::Value = serde_json::from_str(&original).unwrap();
        file["kdf_params"]["memory_kib"] = u32::MAX.into();
        fs::write(&path, file.to_string()).unwrap();
        assert!(matches!(
            unlock(&path, "correct horse", Network::Regtest),
            Err(KeystoreError::Malformed(_))
        ));
    }

    #[test]
    fn new_files_promise_a_safety_file_and_the_promise_cannot_be_removed() {
        let (_dir, path, phrase) = setup();
        create(
            &path,
            &phrase,
            "correct horse",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        let opened = open(&path, "correct horse", Network::Regtest).unwrap();
        assert!(opened.safety_marked);
        // `create` never promises encrypted history (the exchange's seed
        // uses it, whatever this build does); the wallet's own call does.
        assert!(!opened.history_sealed);
        let original = fs::read_to_string(&path).unwrap();
        let mut file: serde_json::Value = serde_json::from_str(&original).unwrap();
        assert_eq!(file["version"], 2);
        // Relabelled as any other format it no longer opens: neither
        // promise (the safety file, encrypted history) can be added or
        // dropped without the password.
        for version in (1..=FORMAT_VERSION).filter(|v| *v != 2) {
            file["version"] = version.into();
            fs::write(&path, file.to_string()).unwrap();
            assert!(matches!(
                open(&path, "correct horse", Network::Regtest),
                Err(KeystoreError::WrongPasswordOrCorrupt)
            ));
        }
        // A later format is refused, not guessed at.
        file["version"] = (FORMAT_VERSION + 1).into();
        fs::write(&path, file.to_string()).unwrap();
        assert!(matches!(
            open(&path, "correct horse", Network::Regtest),
            Err(KeystoreError::UnsupportedVersion(4))
        ));
    }

    #[cfg(feature = "at-rest")]
    #[test]
    fn the_wallets_own_files_promise_encrypted_history_and_keep_the_promise() {
        let (_dir, path, phrase) = setup();
        create_with_history_sealed(
            &path,
            &phrase,
            "correct horse",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        let opened = open(&path, "correct horse", Network::Regtest).unwrap();
        assert!(opened.safety_marked && opened.history_sealed);
        // A password change keeps the format.
        change_password(
            &path,
            "correct horse",
            "battery staple",
            Network::Regtest,
            fast_params(),
        )
        .unwrap();
        assert!(
            open(&path, "battery staple", Network::Regtest)
                .unwrap()
                .history_sealed
        );
        // Lowered to format 2 by hand: refused, not taken as unmarked.
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        file["version"] = 2.into();
        fs::write(&path, file.to_string()).unwrap();
        assert!(matches!(
            open(&path, "battery staple", Network::Regtest),
            Err(KeystoreError::WrongPasswordOrCorrupt)
        ));
    }

    #[test]
    fn format_1_files_still_open_without_the_promise() {
        let (_dir, path, phrase) = setup();
        write_format_1(&path, &phrase, "correct horse", Network::Regtest);
        let opened = open(&path, "correct horse", Network::Regtest).unwrap();
        assert_eq!(*opened.phrase.words(), *phrase.words());
        assert!(!opened.safety_marked);
    }

    #[test]
    fn default_settings_meet_the_recommended_strength() {
        let p = KdfParams::default();
        assert!(p.memory_kib >= 19 * 1024 && p.iterations >= 2);
    }
}
