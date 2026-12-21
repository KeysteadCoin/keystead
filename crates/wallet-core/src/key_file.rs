//! One encrypted key file format for every always-on key that isn't a
//! wallet: the helper node's key ([`crate::service_key`], ADR 0109 #75) and
//! a pool's payout key ([`crate::payout_key`], payout plan §2.6). Each kind
//! has its own magic and HKDF label ([`KeyFileKind`]), so a file of one kind
//! never loads as the other: a node key can sign only votes and node
//! records, and a payout key must never pass as one, nor a node key spend.
//!
//! A file is either:
//! - *plain*: 64 hex digits, as `kstd-keytool new-key` writes (test
//!   networks only; each kind's loader refuses it on mainnet); or
//! - *encrypted*: the wallet's `sealed` format (XChaCha20-Poly1305 under an
//!   HKDF-SHA256 key, [`crate::sealed`]) whose key material is the password
//!   stretched by Argon2id with the keystore's settings
//!   ([`crate::keystore`]), behind a short header. The whole header (magic,
//!   version, network, Argon2 settings and salt) is in the associated data,
//!   so none of it can be changed without the password: a test network's
//!   file can't load as mainnet's, and its settings can't be weakened.
//!
//! Layout of an encrypted file (integers little-endian): magic (7 bytes) ·
//! version `1` · network name length (1 byte) · network name · Argon2id
//! memory KiB (u32) · passes (u32) · lanes (u32) · salt (16) · the sealed
//! body (format byte, 24-byte nonce, the 32-byte key encrypted, 16-byte
//! tag).

use std::io::{Read, Write};
use std::path::Path;

use keystead_consensus::Network;
use zeroize::Zeroizing;

use crate::keys::SecretKey;
use crate::keystore::KdfParams;

/// A key file larger than this isn't one (a plain file is 65 bytes: 64 hex
/// digits and a newline; an encrypted one about 110).
pub(crate) const MAX_FILE_BYTES: u64 = 256;
const FILE_VERSION: u8 = 1;
pub(crate) const SALT_LEN: usize = 16;
/// The most Argon2id memory a key file may ask for: 1 GiB.
const MAX_KDF_MEMORY_KIB: u32 = 1024 * 1024;
const MAX_NETWORK_NAME: usize = 16;
/// As the wallet's own password.
pub const MIN_PASSWORD_LEN: usize = 8;

/// What tells one kind of key file from another.
pub(crate) struct KeyFileKind {
    /// The start of an encrypted file. No plain file starts so: it is hex.
    pub magic: &'static [u8; 7],
    /// The HKDF label of the file's key, and the start of its associated
    /// data: no other sealed file's key or contents can pass as it.
    pub info: &'static str,
}

/// Why a key file couldn't be read or written. Each kind of key maps these
/// to its own error, whose messages name that kind of file.
#[derive(Debug)]
pub(crate) enum KeyFileError {
    Io(std::io::Error),
    NotAKey,
    PasswordTooShort,
    WrongPasswordOrDamaged,
    WrongNetwork { found: String, expected: String },
    UnsupportedVersion(u8),
    AlreadyExists(String),
    Rng,
}

impl From<std::io::Error> for KeyFileError {
    fn from(e: std::io::Error) -> Self {
        KeyFileError::Io(e)
    }
}

/// A password from the environment variable `env` if it is set (then
/// removed from this process's environment, so nothing started later
/// inherits it), otherwise typed at the terminal with its echo off.
/// `Ok(None)`: neither (no variable, and standard input isn't a terminal).
///
/// Call it before starting threads: removing an environment variable while
/// another thread reads the environment is a data race on some platforms.
pub(crate) fn password_from_env_or_terminal(
    env: &str,
    prompt: &str,
) -> Result<Option<Zeroizing<String>>, PasswordSourceError> {
    if let Some(value) = std::env::var_os(env) {
        std::env::remove_var(env);
        return value
            .into_string()
            .map(|v| Some(Zeroizing::new(v)))
            .map_err(|_| PasswordSourceError::NotText);
    }
    password_from_terminal(prompt)
}

/// A password typed at the terminal with its echo off; `Ok(None)` if there
/// is no terminal.
pub(crate) fn password_from_terminal(
    prompt: &str,
) -> Result<Option<Zeroizing<String>>, PasswordSourceError> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    rpassword::prompt_password(prompt)
        .map(|p| Some(Zeroizing::new(p)))
        .map_err(PasswordSourceError::Io)
}

/// Why a password couldn't be had.
#[derive(Debug)]
pub(crate) enum PasswordSourceError {
    NotText,
    Io(std::io::Error),
}

/// Whether `bytes` (a key file's contents) is an encrypted file of `kind`.
pub(crate) fn is_encrypted(kind: &KeyFileKind, bytes: &[u8]) -> bool {
    bytes.starts_with(kind.magic)
}

/// The header of an encrypted file: everything before the sealed body.
fn header(kind: &KeyFileKind, network: Network, kdf: KdfParams, salt: &[u8; SALT_LEN]) -> Vec<u8> {
    let name = network.name().as_bytes();
    let mut out = Vec::with_capacity(kind.magic.len() + 2 + name.len() + 12 + SALT_LEN);
    out.extend_from_slice(kind.magic);
    out.push(FILE_VERSION);
    // Network names are a few ASCII bytes (at most `MAX_NETWORK_NAME`).
    out.push(u8::try_from(name.len()).unwrap_or(u8::MAX));
    out.extend_from_slice(name);
    out.extend_from_slice(&kdf.memory_kib.to_le_bytes());
    out.extend_from_slice(&kdf.iterations.to_le_bytes());
    out.extend_from_slice(&kdf.parallelism.to_le_bytes());
    out.extend_from_slice(salt);
    out
}

fn associated_data(kind: &KeyFileKind, header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(kind.info.len() + 1 + header.len());
    aad.extend_from_slice(kind.info.as_bytes());
    aad.push(b'|');
    aad.extend_from_slice(header);
    aad
}

/// The sealed format's key for this file: the password stretched by
/// Argon2id (the keystore's), then HKDF under the kind's label (the sealed
/// format's). Argon2 settings out of the keystore's range are refused
/// before any memory is allocated.
fn file_key(
    kind: &KeyFileKind,
    password: &str,
    salt: &[u8],
    kdf: KdfParams,
) -> Result<Zeroizing<[u8; 32]>, KeyFileError> {
    let stretched =
        crate::keystore::derive_key(password, salt, kdf).map_err(|_| KeyFileError::NotAKey)?;
    crate::sealed::derive_key(stretched.as_ref(), kind.info).map_err(|_| KeyFileError::NotAKey)
}

/// The next `n` bytes of `rest`.
fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], KeyFileError> {
    if rest.len() < n {
        return Err(KeyFileError::NotAKey);
    }
    let (head, tail) = rest.split_at(n);
    *rest = tail;
    Ok(head)
}

fn take_u32(rest: &mut &[u8]) -> Result<u32, KeyFileError> {
    let mut word = [0u8; 4];
    word.copy_from_slice(take(rest, 4)?);
    Ok(u32::from_le_bytes(word))
}

/// The key in an encrypted file's `bytes` of `kind`, for `network`.
pub(crate) fn open_encrypted(
    kind: &KeyFileKind,
    bytes: &[u8],
    network: Network,
    password: &str,
) -> Result<SecretKey, KeyFileError> {
    let mut rest = bytes;
    if take(&mut rest, kind.magic.len())? != kind.magic {
        return Err(KeyFileError::NotAKey);
    }
    let version = take(&mut rest, 1)?[0];
    if version != FILE_VERSION {
        return Err(KeyFileError::UnsupportedVersion(version));
    }
    let name_len = usize::from(take(&mut rest, 1)?[0]);
    if name_len > MAX_NETWORK_NAME {
        return Err(KeyFileError::NotAKey);
    }
    let name = take(&mut rest, name_len)?;
    if name != network.name().as_bytes() {
        // Only a known network's name is repeated back, never the file's
        // bytes as they are.
        let found = std::str::from_utf8(name)
            .ok()
            .and_then(Network::from_name)
            .map_or("another network", |n| n.name());
        return Err(KeyFileError::WrongNetwork {
            found: found.to_string(),
            expected: network.name().to_string(),
        });
    }
    let kdf = KdfParams {
        memory_kib: take_u32(&mut rest)?,
        iterations: take_u32(&mut rest)?,
        parallelism: take_u32(&mut rest)?,
    };
    // The settings are read before the tag can be checked: whoever can
    // write the file must not make start-up take gigabytes (review L7).
    // Every real file uses the keystore's 64 MiB.
    if kdf.memory_kib > MAX_KDF_MEMORY_KIB {
        return Err(KeyFileError::NotAKey);
    }
    let salt = take(&mut rest, SALT_LEN)?;
    let aad = associated_data(kind, &bytes[..bytes.len() - rest.len()]);
    let key = file_key(kind, password, salt, kdf)?;
    let plain = crate::sealed::open_bytes(&key, &aad, rest, 32)
        .ok_or(KeyFileError::WrongPasswordOrDamaged)?;
    let secret: &[u8; 32] = plain
        .as_slice()
        .try_into()
        .map_err(|_| KeyFileError::WrongPasswordOrDamaged)?;
    SecretKey::from_bytes(secret).map_err(|_| KeyFileError::WrongPasswordOrDamaged)
}

/// Reads at most one byte past the limit into a buffer that wipes itself,
/// whatever the file claims its length is (review L1).
pub(crate) fn read_bounded(path: &Path) -> Result<Zeroizing<Vec<u8>>, KeyFileError> {
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(KeyFileError::NotAKey);
    }
    Ok(bytes)
}

/// A plain file's key: 64 hex digits (surrounding white space allowed).
pub(crate) fn parse_plain(bytes: &[u8]) -> Result<SecretKey, KeyFileError> {
    let text = std::str::from_utf8(bytes).map_err(|_| KeyFileError::NotAKey)?;
    SecretKey::from_hex(text.trim()).map_err(|_| KeyFileError::NotAKey)
}

/// Writes `contents` to a new, owner-only file at `path`, never over an
/// existing one.
pub(crate) fn write_new(path: &Path, contents: &[u8]) -> Result<(), KeyFileError> {
    // Owner-only on every system: 0600 on Unix, a protected access list
    // naming only the current user on Windows, set as the file is created
    // (review M1 of kstd-payout; before, Windows inherited the folder's).
    let mut file = match crate::private_file::create_new_private(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(KeyFileError::AlreadyExists(path.display().to_string()))
        }
        Err(e) => return Err(e.into()),
    };
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

/// The encrypted file's bytes for `secret` under a given salt and nonce.
/// Every real write draws both fresh from the operating system
/// ([`write_encrypted`]); fixed ones are for known-answer vectors alone.
pub(crate) fn encrypted_contents(
    kind: &KeyFileKind,
    secret: &SecretKey,
    network: Network,
    password: &str,
    kdf: KdfParams,
    salt: &[u8; SALT_LEN],
    nonce: &[u8; crate::sealed::NONCE_LEN],
) -> Result<Vec<u8>, KeyFileError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(KeyFileError::PasswordTooShort);
    }
    let mut contents = header(kind, network, kdf, salt);
    let aad = associated_data(kind, &contents);
    let key = file_key(kind, password, salt, kdf)?;
    let body = secret.with_secret_bytes(|secret| {
        crate::sealed::seal_bytes_with_nonce(&key, &aad, secret, nonce)
            .map_err(|_| KeyFileError::Rng)
    })?;
    contents.extend_from_slice(&body);
    Ok(contents)
}

/// Writes `secret` encrypted under `password` to a new file at `path`, with
/// a fresh salt and nonce.
pub(crate) fn write_encrypted(
    kind: &KeyFileKind,
    secret: &SecretKey,
    network: Network,
    path: &Path,
    password: &str,
    kdf: KdfParams,
) -> Result<(), KeyFileError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::getrandom(&mut salt).map_err(|_| KeyFileError::Rng)?;
    let mut nonce = [0u8; crate::sealed::NONCE_LEN];
    getrandom::getrandom(&mut nonce).map_err(|_| KeyFileError::Rng)?;
    let contents = encrypted_contents(kind, secret, network, password, kdf, &salt, &nonce)?;
    write_new(path, &contents)
}
