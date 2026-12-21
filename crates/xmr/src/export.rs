//! The XMR export file (ADR 0059, "Export and restore"): what the export
//! screen shows, sealed under a password the user chooses, for a file the
//! user asked for. Argon2id stretches the password (64 MiB, 3 passes, as
//! the wallet file) and XChaCha20-Poly1305 encrypts and authenticates, with
//! the format, version and Argon2 settings bound in as associated data. A
//! plaintext file is never written. `kstd-xmr-recover --open` reads it
//! without Keystead.
//!
//! The file is hostile input when opened: its size and Argon2 settings are
//! bounded before any work is done.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

const FORMAT: &str = "keystead-xmr-export";
const VERSION: u32 = 1;
/// The wallet file's strength (OWASP's recommended Argon2id settings).
const MEMORY_KIB: u32 = 64 * 1024;
const ITERATIONS: u32 = 3;
const PARALLELISM: u32 = 1;
/// The most an opened file may ask Argon2 for: far above what is written,
/// far below what would stall a computer.
const MAX_MEMORY_KIB: u32 = 1024 * 1024;
const MAX_ITERATIONS: u32 = 16;
/// A file this size or larger isn't one: what is written is under 2 KiB.
pub const MAX_FILE_BYTES: usize = 64 * 1024;
pub const MIN_PASSWORD_CHARS: usize = 8;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ExportError {
    #[error("the file's password must be at least {MIN_PASSWORD_CHARS} characters")]
    PasswordTooShort,
    #[error("wrong password, or the file is damaged")]
    WrongPasswordOrDamaged,
    #[error("that isn't a Keystead XMR export file")]
    NotAnExport,
    #[error("the export file couldn't be made")]
    Seal,
}

/// What the export holds (ADR 0059): the address, network and restore
/// height; the private view key; and, in the full export, the 25-word seed
/// and the private spend key. Wiped when dropped.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct ExportContents {
    /// "mainnet", "stagenet" or "testnet".
    pub network: String,
    pub address: String,
    /// The Monero block to restore from: every Monero wallet asks for it.
    pub restore_height: u64,
    pub view_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_key: Option<String>,
}

impl Drop for ExportContents {
    fn drop(&mut self) {
        self.view_key.zeroize();
        self.words.zeroize();
        self.spend_key.zeroize();
    }
}

impl std::fmt::Debug for ExportContents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportContents")
            .field("network", &self.network)
            .field("address", &self.address)
            .field("restore_height", &self.restore_height)
            .field("full", &self.spend_key.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct SealedFile {
    format: String,
    version: u32,
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

fn associated_data(memory_kib: u32, iterations: u32, parallelism: u32) -> Vec<u8> {
    format!("{FORMAT}-v{VERSION}|{memory_kib}|{iterations}|{parallelism}").into_bytes()
}

fn key(
    password: &str,
    salt: &[u8],
    memory_kib: u32,
    iterations: u32,
    parallelism: u32,
) -> Result<Zeroizing<[u8; 32]>, ExportError> {
    let params = Params::new(memory_kib, iterations, parallelism, Some(32))
        .map_err(|_| ExportError::NotAnExport)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| ExportError::NotAnExport)?;
    Ok(key)
}

/// The file's bytes: `contents` sealed under `password`.
pub fn seal(contents: &ExportContents, password: &str) -> Result<Vec<u8>, ExportError> {
    seal_with(contents, password, MEMORY_KIB, ITERATIONS)
}

fn seal_with(
    contents: &ExportContents,
    password: &str,
    memory_kib: u32,
    iterations: u32,
) -> Result<Vec<u8>, ExportError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(ExportError::PasswordTooShort);
    }
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    OsRng.fill_bytes(&mut salt);
    OsRng.fill_bytes(&mut nonce);
    let key = key(password, &salt, memory_kib, iterations, PARALLELISM)?;
    let plain = Zeroizing::new(serde_json::to_vec(contents).map_err(|_| ExportError::Seal)?);
    let ciphertext = XChaCha20Poly1305::new((&*key).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &plain,
                aad: &associated_data(memory_kib, iterations, PARALLELISM),
            },
        )
        .map_err(|_| ExportError::Seal)?;
    let file = SealedFile {
        format: FORMAT.into(),
        version: VERSION,
        memory_kib,
        iterations,
        parallelism: PARALLELISM,
        salt: hex::encode(salt),
        nonce: hex::encode(nonce),
        ciphertext: hex::encode(ciphertext),
    };
    serde_json::to_vec_pretty(&file).map_err(|_| ExportError::Seal)
}

/// Opens an export file with its password. Hostile input: bounded in size
/// and in what it asks of Argon2 before any of it is used.
pub fn open(bytes: &[u8], password: &str) -> Result<ExportContents, ExportError> {
    if bytes.len() >= MAX_FILE_BYTES {
        return Err(ExportError::NotAnExport);
    }
    let file: SealedFile = serde_json::from_slice(bytes).map_err(|_| ExportError::NotAnExport)?;
    if file.format != FORMAT
        || file.version != VERSION
        || file.memory_kib > MAX_MEMORY_KIB
        || file.iterations > MAX_ITERATIONS
        || file.iterations == 0
        || file.parallelism != PARALLELISM
    {
        return Err(ExportError::NotAnExport);
    }
    let salt = hex::decode(&file.salt).map_err(|_| ExportError::NotAnExport)?;
    let nonce = hex::decode(&file.nonce).map_err(|_| ExportError::NotAnExport)?;
    let ciphertext = hex::decode(&file.ciphertext).map_err(|_| ExportError::NotAnExport)?;
    if salt.len() != 16 || nonce.len() != 24 {
        return Err(ExportError::NotAnExport);
    }
    let key = key(
        password,
        &salt,
        file.memory_kib,
        file.iterations,
        file.parallelism,
    )?;
    let plain = Zeroizing::new(
        XChaCha20Poly1305::new((&*key).into())
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &associated_data(file.memory_kib, file.iterations, file.parallelism),
                },
            )
            .map_err(|_| ExportError::WrongPasswordOrDamaged)?,
    );
    serde_json::from_slice(&plain).map_err(|_| ExportError::WrongPasswordOrDamaged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contents(full: bool) -> ExportContents {
        ExportContents {
            network: "stagenet".into(),
            address: "5abc".into(),
            restore_height: 2_240_000,
            view_key: "11".repeat(32),
            words: full.then(|| "word ".repeat(25).trim().to_string()),
            spend_key: full.then(|| "22".repeat(32)),
        }
    }

    /// Light settings so the tests run quickly; the format is the same.
    fn sealed(c: &ExportContents, password: &str) -> Vec<u8> {
        seal_with(c, password, 64, 1).unwrap()
    }

    #[test]
    fn a_file_opens_with_its_password_only() {
        for full in [false, true] {
            let c = contents(full);
            let file = sealed(&c, "a long password");
            assert_eq!(open(&file, "a long password").unwrap(), c);
            assert_eq!(
                open(&file, "another password").unwrap_err(),
                ExportError::WrongPasswordOrDamaged
            );
            // Nothing secret is in the file as written.
            let text = String::from_utf8(file).unwrap();
            assert!(!text.contains(&c.view_key) && !text.contains("word word"));
        }
        assert_eq!(
            seal(&contents(true), "short").unwrap_err(),
            ExportError::PasswordTooShort
        );
    }

    #[test]
    fn a_changed_file_is_refused() {
        let file = sealed(&contents(true), "a long password");
        let mut v: serde_json::Value = serde_json::from_slice(&file).unwrap();
        // Weaker settings written in: the associated data no longer fits.
        v["iterations"] = 2.into();
        let changed = serde_json::to_vec(&v).unwrap();
        assert_eq!(
            open(&changed, "a long password").unwrap_err(),
            ExportError::WrongPasswordOrDamaged
        );
        // Settings past the bounds aren't even tried.
        for (field, value) in [
            ("memory_kib", 1u64 << 31),
            ("iterations", 1_000),
            ("iterations", 0),
        ] {
            let mut v: serde_json::Value = serde_json::from_slice(&file).unwrap();
            v[field] = value.into();
            assert_eq!(
                open(&serde_json::to_vec(&v).unwrap(), "a long password").unwrap_err(),
                ExportError::NotAnExport,
                "{field}"
            );
        }
        assert_eq!(
            open(b"not json", "x").unwrap_err(),
            ExportError::NotAnExport
        );
        assert_eq!(
            open(&vec![b' '; MAX_FILE_BYTES], "x").unwrap_err(),
            ExportError::NotAnExport
        );
    }

    #[test]
    fn debug_shows_nothing_secret() {
        let c = contents(true);
        let shown = format!("{c:?}");
        assert!(!shown.contains(&c.view_key) && !shown.contains("word"));
    }
}
