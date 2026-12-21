//! A pool's hot payout key (payout plan §2.6): the one key behind a pool's
//! coinbase address, used by `kstd-pool pay` and `kstd-payout` to sign
//! payouts. One key, one address; no seed and no HD wallet on the server.
//!
//! **The key file** is [`crate::key_file`]'s format under this kind's own
//! magic and label (`"KSTD-PK"`, `KSTD/payout-key/v1`), so a payout key file
//! never loads as a helper node's key, nor the reverse: a node key can sign
//! only votes and node records (ADR 0105), and must never be able to spend.
//! - *Plain* (64 hex digits, `kstd-keytool new-key`): test networks only.
//! - *Encrypted* (`kstd-payout init` / `import`): required on mainnet. The
//!   password comes from [`PASSWORD_ENV`] (read once, then removed) or a
//!   prompt at start ([`password_from_env_or_terminal`]).
//!
//! The secret never leaves this module: callers get the lock and the
//! address, and ask the key to sign a transaction input.

use std::path::Path;

use keystead_common::address;
use keystead_consensus::{LockHash, Network, Params, SpendCondition, Tx, TxOut};
use zeroize::Zeroizing;

use crate::key_file::{self, KeyFileError, KeyFileKind, PasswordSourceError};
use crate::keys::SecretKey;
use crate::keystore::KdfParams;

/// The environment variable a payout key file's password is read from at
/// start. Read once and then removed from the process's environment.
pub const PASSWORD_ENV: &str = "KSTD_PAYOUT_KEY_PASSWORD";

const KIND: KeyFileKind = KeyFileKind {
    magic: b"KSTD-PK",
    info: "KSTD/payout-key/v1",
};

pub use crate::key_file::MIN_PASSWORD_LEN;

#[derive(Debug, thiserror::Error)]
pub enum PayoutKeyError {
    #[error(
        "mainnet refuses a plain payout key file: encrypt it with `kstd-payout import` (payout \
         plan §2.6)"
    )]
    PlainOnMainnet,
    #[error("can't read or write the payout key file: {0}")]
    Read(#[from] std::io::Error),
    #[error(
        "the payout key file doesn't hold a payout key (64 hex digits, as kstd-keytool new-key \
         writes, or an encrypted payout key file; a helper node's key file is not one)"
    )]
    NotAKey,
    #[error(
        "the payout key file is encrypted: set {PASSWORD_ENV} or start from a terminal to be \
         asked for its password"
    )]
    PasswordNeeded,
    #[error("{PASSWORD_ENV} isn't valid text")]
    PasswordNotText,
    #[error("the password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooShort,
    #[error("the two passwords don't match")]
    PasswordMismatch,
    #[error("wrong password, or the payout key file is damaged")]
    WrongPasswordOrDamaged,
    #[error("the payout key file is for {found}, but this is {expected}")]
    WrongNetwork { found: String, expected: String },
    #[error("payout key file version {0} isn't supported by this version")]
    UnsupportedVersion(u8),
    #[error("{0} already exists; refusing to overwrite a key")]
    AlreadyExists(String),
    #[error("the operating system's random number generator failed")]
    Rng,
    #[error("signing failed: {0}")]
    Sign(String),
}

impl From<KeyFileError> for PayoutKeyError {
    fn from(e: KeyFileError) -> Self {
        match e {
            KeyFileError::Io(e) => PayoutKeyError::Read(e),
            KeyFileError::NotAKey => PayoutKeyError::NotAKey,
            KeyFileError::PasswordTooShort => PayoutKeyError::PasswordTooShort,
            KeyFileError::WrongPasswordOrDamaged => PayoutKeyError::WrongPasswordOrDamaged,
            KeyFileError::WrongNetwork { found, expected } => {
                PayoutKeyError::WrongNetwork { found, expected }
            }
            KeyFileError::UnsupportedVersion(v) => PayoutKeyError::UnsupportedVersion(v),
            KeyFileError::AlreadyExists(path) => PayoutKeyError::AlreadyExists(path),
            KeyFileError::Rng => PayoutKeyError::Rng,
        }
    }
}

impl From<PasswordSourceError> for PayoutKeyError {
    fn from(e: PasswordSourceError) -> Self {
        match e {
            PasswordSourceError::NotText => PayoutKeyError::PasswordNotText,
            PasswordSourceError::Io(e) => PayoutKeyError::Read(e),
        }
    }
}

/// An encrypted payout key file's password: [`PASSWORD_ENV`] if it is set
/// (then removed from this process's environment), otherwise a prompt with
/// the terminal's echo off; otherwise [`PayoutKeyError::PasswordNeeded`].
/// Call it before starting threads.
pub fn password_from_env_or_terminal(prompt: &str) -> Result<Zeroizing<String>, PayoutKeyError> {
    key_file::password_from_env_or_terminal(PASSWORD_ENV, prompt)?
        .ok_or(PayoutKeyError::PasswordNeeded)
}

/// Removes [`PASSWORD_ENV`] from this process's environment, whether or not
/// it was used (a plain key file needs no password). Call before starting
/// threads. On Linux the value the process was started with stays readable
/// in `/proc/<pid>/environ` by the same user and root: prefer the prompt,
/// or keep the server's other accounts away from the process.
pub fn forget_password_env() {
    std::env::remove_var(PASSWORD_ENV);
}

/// A new password typed twice at the terminal (echo off), for `init` and
/// `import`; or [`PASSWORD_ENV`] if set, for scripted setups.
pub fn new_password_from_env_or_terminal() -> Result<Zeroizing<String>, PayoutKeyError> {
    if std::env::var_os(PASSWORD_ENV).is_some() {
        return password_from_env_or_terminal("");
    }
    let first = key_file::password_from_terminal("New password for the payout key file: ")?
        .ok_or(PayoutKeyError::PasswordNeeded)?;
    let second = key_file::password_from_terminal("The same password again: ")?
        .ok_or(PayoutKeyError::PasswordNeeded)?;
    if *first != *second {
        return Err(PayoutKeyError::PasswordMismatch);
    }
    Ok(first)
}

/// The pool's hot payout key.
pub struct PayoutKey {
    secret: SecretKey,
    condition: SpendCondition,
    network: Network,
}

impl std::fmt::Debug for PayoutKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The address only, never the secret.
        f.debug_struct("PayoutKey")
            .field("address", &self.address())
            .finish()
    }
}

impl PayoutKey {
    /// Reads a plain key file (`kstd-keytool new-key`) at `path`, for a test
    /// network. An encrypted file needs [`PayoutKey::load_with_password`];
    /// here it is [`PayoutKeyError::PasswordNeeded`].
    pub fn load(path: &Path, network: Network) -> Result<PayoutKey, PayoutKeyError> {
        Self::load_with_password(path, network, || Err(PayoutKeyError::PasswordNeeded))
    }

    /// Reads the payout key file at `path`, for `network`. `password` is
    /// asked only if the file is encrypted. Mainnet refuses a plain file;
    /// test networks take either kind.
    pub fn load_with_password(
        path: &Path,
        network: Network,
        password: impl FnOnce() -> Result<Zeroizing<String>, PayoutKeyError>,
    ) -> Result<PayoutKey, PayoutKeyError> {
        let bytes = key_file::read_bounded(path)?;
        let secret = if key_file::is_encrypted(&KIND, &bytes) {
            let password = password()?;
            key_file::open_encrypted(&KIND, &bytes, network, &password)?
        } else if network == Network::Mainnet {
            return Err(PayoutKeyError::PlainOnMainnet);
        } else {
            key_file::parse_plain(&bytes)?
        };
        Ok(PayoutKey::with_secret(secret, network))
    }

    /// A new random key, written encrypted under `password` to a new file
    /// at `path` (`kstd-payout init`).
    pub fn create_encrypted(
        path: &Path,
        network: Network,
        password: &str,
    ) -> Result<PayoutKey, PayoutKeyError> {
        let secret = SecretKey::generate().map_err(|_| PayoutKeyError::Rng)?;
        let key = PayoutKey::with_secret(secret, network);
        key.write_encrypted(path, password, KdfParams::default())?;
        Ok(key)
    }

    /// Writes the plain key file at `plain` encrypted under `password` to a
    /// new file at `out`, for `network` (`kstd-payout import`), so a pool
    /// keeps its address. The plain file is only read: removing it is the
    /// operator's job.
    pub fn encrypt_plain_file(
        plain: &Path,
        out: &Path,
        network: Network,
        password: &str,
    ) -> Result<PayoutKey, PayoutKeyError> {
        let bytes = key_file::read_bounded(plain)?;
        if key_file::is_encrypted(&KIND, &bytes) {
            return Err(PayoutKeyError::NotAKey);
        }
        // Read whatever the network: encrypting is how a plain file becomes
        // fit for mainnet.
        let key = PayoutKey::with_secret(key_file::parse_plain(&bytes)?, network);
        key.write_encrypted(out, password, KdfParams::default())?;
        Ok(key)
    }

    fn write_encrypted(
        &self,
        path: &Path,
        password: &str,
        kdf: KdfParams,
    ) -> Result<(), PayoutKeyError> {
        key_file::write_encrypted(&KIND, &self.secret, self.network, path, password, kdf)?;
        Ok(())
    }

    /// A key held in memory, for tests in this crate and, behind the
    /// `test-keys` feature (dev-dependencies only), others that build
    /// payouts. Never from user input: real keys come from a file.
    #[cfg(any(test, feature = "test-keys"))]
    pub fn from_secret(secret: SecretKey, network: Network) -> PayoutKey {
        PayoutKey::with_secret(secret, network)
    }

    fn with_secret(secret: SecretKey, network: Network) -> PayoutKey {
        let condition = SpendCondition::single(secret.public_key());
        PayoutKey {
            secret,
            condition,
            network,
        }
    }

    /// The network this key was loaded for.
    pub fn network(&self) -> Network {
        self.network
    }

    /// The pool address's lock: what templates pay and payouts spend.
    pub fn lock(&self) -> LockHash {
        self.condition.lock_hash()
    }

    /// The pool address's spend condition (a single key), for the witness.
    pub fn condition(&self) -> &SpendCondition {
        &self.condition
    }

    /// The pool address, for this key's network.
    pub fn address(&self) -> String {
        address::encode(self.network.params().hrp, &self.lock().0).unwrap_or_default()
    }

    /// Signs input `index` of `tx`, which spends `spent` (an output of this
    /// key's address). Refused if `spent` isn't locked to this key.
    pub fn sign_input(
        &self,
        tx: &mut Tx,
        index: usize,
        spent: &TxOut,
        params: &Params,
    ) -> Result<(), PayoutKeyError> {
        // The network decides whether a plain file was allowed (never on
        // mainnet): sign only for the network the key was loaded for
        // (review L5).
        if params.network != self.network {
            return Err(PayoutKeyError::Sign(
                "the key was loaded for another network".into(),
            ));
        }
        crate::keys::sign_input(tx, index, spent, &self.condition, &[&self.secret], params)
            .map_err(|e| PayoutKeyError::Sign(e.to_string()))
    }

    /// The encrypted file's bytes under a given salt and nonce, for the
    /// known-answer vector alone.
    #[cfg(test)]
    fn encrypted_contents(
        &self,
        password: &str,
        kdf: KdfParams,
        salt: &[u8; key_file::SALT_LEN],
        nonce: &[u8; crate::sealed::NONCE_LEN],
    ) -> Result<Vec<u8>, PayoutKeyError> {
        Ok(key_file::encrypted_contents(
            &KIND,
            &self.secret,
            self.network,
            password,
            kdf,
            salt,
            nonce,
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_key::{ServiceKey, ServiceKeyError};

    const PASSWORD: &str = "correct horse battery";

    fn password(p: &str) -> impl FnOnce() -> Result<Zeroizing<String>, PayoutKeyError> + '_ {
        move || Ok(Zeroizing::new(p.to_string()))
    }

    fn plain_file(dir: &Path, hex: &str) -> std::path::PathBuf {
        let path = dir.join("payout.secret");
        std::fs::write(&path, format!("{hex}\n")).unwrap();
        path
    }

    #[test]
    fn mainnet_refuses_a_plain_file_and_test_networks_take_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = plain_file(dir.path(), &"05".repeat(32));
        let key = PayoutKey::load(&path, Network::Testnet).unwrap();
        let expected =
            PayoutKey::from_secret(SecretKey::from_bytes(&[5; 32]).unwrap(), Network::Testnet);
        assert_eq!(key.lock(), expected.lock());
        assert!(key.address().starts_with("tkstd1"));
        assert!(matches!(
            PayoutKey::load(&path, Network::Mainnet),
            Err(PayoutKeyError::PlainOnMainnet)
        ));
        // Too long, or not hex: not a key.
        std::fs::write(&path, vec![b'0'; 1_000]).unwrap();
        assert!(matches!(
            PayoutKey::load(&path, Network::Regtest),
            Err(PayoutKeyError::NotAKey)
        ));
        std::fs::write(&path, "not a key").unwrap();
        assert!(matches!(
            PayoutKey::load(&path, Network::Regtest),
            Err(PayoutKeyError::NotAKey)
        ));
    }

    #[test]
    fn an_encrypted_file_round_trips_on_every_network_including_mainnet() {
        let dir = tempfile::tempdir().unwrap();
        for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let path = dir.path().join(format!("{}.key", network.name()));
            let made = PayoutKey::create_encrypted(&path, network, PASSWORD).unwrap();
            let loaded = PayoutKey::load_with_password(&path, network, password(PASSWORD)).unwrap();
            assert_eq!(loaded.lock(), made.lock());
            assert_eq!(loaded.network(), network);
            // Never over an existing key.
            assert!(matches!(
                PayoutKey::create_encrypted(&path, network, PASSWORD),
                Err(PayoutKeyError::AlreadyExists(_))
            ));
            // Without a password: asked for, not guessed.
            assert!(matches!(
                PayoutKey::load(&path, network),
                Err(PayoutKeyError::PasswordNeeded)
            ));
        }
    }

    #[test]
    fn a_wrong_password_a_short_one_or_another_network_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.key");
        PayoutKey::create_encrypted(&path, Network::Testnet, PASSWORD).unwrap();
        assert!(matches!(
            PayoutKey::load_with_password(&path, Network::Testnet, password("wrong password")),
            Err(PayoutKeyError::WrongPasswordOrDamaged)
        ));
        assert!(matches!(
            PayoutKey::load_with_password(&path, Network::Mainnet, password(PASSWORD)),
            Err(PayoutKeyError::WrongNetwork { .. })
        ));
        // A changed byte anywhere (here the last, in the tag) is refused.
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            PayoutKey::load_with_password(&path, Network::Testnet, password(PASSWORD)),
            Err(PayoutKeyError::WrongPasswordOrDamaged)
        ));
        assert!(matches!(
            PayoutKey::create_encrypted(&dir.path().join("short.key"), Network::Testnet, "short"),
            Err(PayoutKeyError::PasswordTooShort)
        ));
    }

    /// The two kinds never load as each other (payout plan §2.6): a node
    /// key must never be able to spend, and a payout key must never pass as
    /// a node key.
    #[test]
    fn payout_and_node_key_files_never_load_as_each_other() {
        let dir = tempfile::tempdir().unwrap();
        for network in [Network::Mainnet, Network::Testnet] {
            let payout = dir.path().join(format!("payout-{}.key", network.name()));
            PayoutKey::create_encrypted(&payout, network, PASSWORD).unwrap();
            assert!(matches!(
                ServiceKey::load_with_password(&payout, network, || Ok(Zeroizing::new(
                    PASSWORD.to_string()
                ))),
                Err(ServiceKeyError::NotAKey | ServiceKeyError::PlainOnMainnet)
            ));
            let node = dir.path().join(format!("node-{}.key", network.name()));
            ServiceKey::create_encrypted(&node, network, PASSWORD).unwrap();
            assert!(matches!(
                PayoutKey::load_with_password(&node, network, password(PASSWORD)),
                Err(PayoutKeyError::NotAKey | PayoutKeyError::PlainOnMainnet)
            ));
            // Nor can either be "imported" as the other's plain file.
            assert!(PayoutKey::encrypt_plain_file(
                &node,
                &dir.path().join(format!("x-{}.key", network.name())),
                network,
                PASSWORD
            )
            .is_err());
        }
    }

    #[test]
    fn a_plain_file_encrypts_to_the_same_key_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let plain = plain_file(dir.path(), &"07".repeat(32));
        let before = std::fs::read(&plain).unwrap();
        let out = dir.path().join("payout.key");
        let key = PayoutKey::encrypt_plain_file(&plain, &out, Network::Mainnet, PASSWORD).unwrap();
        assert_eq!(std::fs::read(&plain).unwrap(), before);
        let loaded =
            PayoutKey::load_with_password(&out, Network::Mainnet, password(PASSWORD)).unwrap();
        assert_eq!(loaded.lock(), key.lock());
        assert_eq!(
            key.lock(),
            PayoutKey::from_secret(SecretKey::from_bytes(&[7; 32]).unwrap(), Network::Mainnet)
                .lock()
        );
        // An encrypted file isn't a plain one to import.
        assert!(matches!(
            PayoutKey::encrypt_plain_file(
                &out,
                &dir.path().join("again.key"),
                Network::Mainnet,
                PASSWORD
            ),
            Err(PayoutKeyError::NotAKey)
        ));
    }

    /// Neither the secret nor the password shows in `Debug` or in any error.
    #[test]
    fn the_secret_and_password_never_show() {
        let dir = tempfile::tempdir().unwrap();
        let secret_hex = "09".repeat(32);
        let plain = plain_file(dir.path(), &secret_hex);
        let key = PayoutKey::load(&plain, Network::Testnet).unwrap();
        let shown = format!("{key:?}");
        assert!(!shown.contains(&secret_hex), "{shown}");
        assert!(shown.contains(&key.address()));
        let out = dir.path().join("e.key");
        PayoutKey::encrypt_plain_file(&plain, &out, Network::Testnet, PASSWORD).unwrap();
        let errors = [
            PayoutKey::load_with_password(&out, Network::Testnet, password("not the password"))
                .unwrap_err(),
            PayoutKey::load_with_password(&out, Network::Mainnet, password(PASSWORD)).unwrap_err(),
            PayoutKey::load(&out, Network::Testnet).unwrap_err(),
        ];
        for e in errors {
            let text = format!("{e} {e:?}");
            assert!(
                !text.contains(PASSWORD) && !text.contains("not the password"),
                "{text}"
            );
            assert!(!text.contains(&secret_hex), "{text}");
        }
    }

    const VECTORS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/payout_key_file.json"
    );

    /// The published vectors' fixed inputs: network, secret key, salt,
    /// nonce. The password is [`PASSWORD`], the Argon2 settings
    /// [`crate::keystore::fast_params`].
    #[allow(clippy::type_complexity)]
    fn vector_inputs() -> Vec<(Network, [u8; 32], [u8; key_file::SALT_LEN], [u8; 24])> {
        vec![
            (Network::Mainnet, [0x71; 32], [0x72; 16], [0x73; 24]),
            (Network::Testnet, [0x74; 32], [0x75; 16], [0x76; 24]),
        ]
    }

    /// Writes `tests/vectors/payout_key_file.json`. Run by hand, only when
    /// the file format is meant to change:
    /// `cargo test -p keystead-wallet-core payout_key::tests::write_vectors -- --ignored`.
    #[test]
    #[ignore]
    fn write_vectors() {
        let kdf = crate::keystore::fast_params();
        let vectors: Vec<serde_json::Value> = vector_inputs()
            .into_iter()
            .map(|(network, secret, salt, nonce)| {
                let key = PayoutKey::from_secret(SecretKey::from_bytes(&secret).unwrap(), network);
                let file = key
                    .encrypted_contents(PASSWORD, kdf, &salt, &nonce)
                    .unwrap();
                serde_json::json!({
                    "network": network.name(),
                    "password": PASSWORD,
                    "kdf": {
                        "memory_kib": kdf.memory_kib,
                        "iterations": kdf.iterations,
                        "parallelism": kdf.parallelism,
                    },
                    "salt": hex::encode(salt),
                    "nonce": hex::encode(nonce),
                    "secret_key": hex::encode(secret),
                    "address": key.address(),
                    "file": hex::encode(file),
                })
            })
            .collect();
        let file = serde_json::json!({
            "spec": "crates/wallet-core/src/key_file.rs (the encrypted file's layout) with payout_key.rs's magic KSTD-PK and label KSTD/payout-key/v1; docs/plans/kstd-payout-service.md §2.6",
            "note": "Test keys and passwords only, with weak Argon2id settings so the check is fast; real files use the keystore's defaults. A real write draws its salt and nonce fresh from the operating system. 'file' is the whole encrypted payout key file; loading it for 'network' with 'password' gives 'address'.",
            "vectors": vectors,
        });
        std::fs::write(VECTORS, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
    }

    /// Known answer: fixed password, salt, nonce and key give exactly the
    /// published file, and loading that file gives the published address.
    #[test]
    fn the_published_payout_key_file_vectors_hold() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/payout_key_file.json"))
                .unwrap();
        let vectors = file["vectors"].as_array().unwrap();
        assert_eq!(vectors.len(), vector_inputs().len());
        let dir = tempfile::tempdir().unwrap();
        for (v, (network, secret, salt, nonce)) in vectors.iter().zip(vector_inputs()) {
            let text = |k: &str| v[k].as_str().unwrap().to_string();
            let u32_of = |k: &str| u32::try_from(v["kdf"][k].as_u64().unwrap()).unwrap();
            let kdf = KdfParams {
                memory_kib: u32_of("memory_kib"),
                iterations: u32_of("iterations"),
                parallelism: u32_of("parallelism"),
            };
            let expected = hex::decode(text("file")).unwrap();
            let mut head = b"KSTD-PK\x01".to_vec();
            head.push(u8::try_from(network.name().len()).unwrap());
            head.extend_from_slice(network.name().as_bytes());
            for word in [kdf.memory_kib, kdf.iterations, kdf.parallelism] {
                head.extend_from_slice(&word.to_le_bytes());
            }
            head.extend_from_slice(&salt);
            assert_eq!(&expected[..head.len()], head.as_slice());
            let key = PayoutKey::from_secret(SecretKey::from_bytes(&secret).unwrap(), network);
            assert_eq!(
                key.encrypted_contents(&text("password"), kdf, &salt, &nonce)
                    .unwrap(),
                expected
            );
            assert_eq!(key.address(), text("address"));
            let path = dir.path().join(format!("{}.key", network.name()));
            std::fs::write(&path, &expected).unwrap();
            let password_text = text("password");
            let loaded =
                PayoutKey::load_with_password(&path, network, password(&password_text)).unwrap();
            assert_eq!(loaded.address(), text("address"));
        }
    }
}
