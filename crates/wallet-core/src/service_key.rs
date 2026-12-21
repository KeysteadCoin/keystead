//! A helper node's key (ADR 0105, `docs/plans/helper-node.md` step 1): the
//! secp256k1 key `kstd-node --service-node` holds in a file of its own,
//! never the recovery seed. It is the `node_key` of the node's
//! `NodeRecord`s and the voter key of every stake delegated to it.
//!
//! It can sign exactly two things: a block vote for a stake whose snapshot
//! leaf names it as voter, and a `NodeRecord` naming it. Both digests are
//! domain-tagged (`KSTD/vote/v2`, `KSTD/sn-record/v1`), so neither can ever
//! pass as a transaction signature: delegation moves voting rights, never
//! funds (engineering-rules.md, "a delegation key that could authorize spending is a
//! critical bug"). It never signs finality: each stake signs that with its
//! own key (owner, 2026-10-23).
//!
//! **The key file (ADR 0109 #75; the format is [`crate::key_file`]'s, with
//! this kind's own magic and label).** Two kinds:
//! - *Plain*: 64 hex digits, as `kstd-keytool new-key` writes. Test
//!   networks only, a documented exception: an always-on server can't type
//!   a password at each restart. Mainnet refuses it. (Mainnet starts no
//!   helper at all before its delegation height is set:
//!   [`helper_start_allowed`], ADR 0105 addendum.)
//! - *Encrypted* (`kstd-keytool new-node-key`, `encrypt-node-key`): the
//!   wallet's `sealed` format (XChaCha20-Poly1305 under an HKDF-SHA256 key,
//!   [`crate::sealed`]) whose key material is the password stretched by
//!   Argon2id with the keystore's settings ([`crate::keystore`]), behind a
//!   short header. The whole header (its version, network, Argon2 settings
//!   and salt) is in the associated data, so none of it can be changed
//!   without the password: a test network's file can't load as mainnet's,
//!   and its settings can't be weakened. The password comes from
//!   [`PASSWORD_ENV`] or a prompt at start
//!   ([`password_from_env_or_terminal`]).
//!
//! Layout of an encrypted file (integers little-endian):
//! `"KSTD-SK"` · version `1` · network name length (1 byte) · network name
//! · Argon2id memory KiB (u32) · passes (u32) · lanes (u32) · salt (16) ·
//! the sealed body (format byte, 24-byte nonce, the 32-byte key encrypted,
//! 16-byte tag).

use std::path::Path;

use keystead_common::Hash256;
use keystead_consensus::delegation::{NodeKey, NodeRecord};
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::Vote;
use keystead_consensus::{Network, OutPoint, Params, SpendCondition};
use zeroize::Zeroizing;

use crate::key_file::{self, KeyFileError, KeyFileKind, PasswordSourceError};
#[cfg(test)]
use crate::key_file::{MAX_FILE_BYTES, SALT_LEN};
use crate::keys::SecretKey;
use crate::keystore::KdfParams;

/// The environment variable `kstd-node --service-node` and `kstd-keytool`
/// read an encrypted node key file's password from. Read once at start and
/// then removed from the process's environment.
pub const PASSWORD_ENV: &str = "KSTD_SERVICE_KEY_PASSWORD";

/// The start of an encrypted node key file, and its HKDF label: a payout
/// key file ([`crate::payout_key`]) can never load as one, nor the reverse
/// ([`crate::key_file`]).
const KIND: KeyFileKind = KeyFileKind {
    magic: MAGIC,
    info: "KSTD/service-key/v1",
};
const MAGIC: &[u8; 7] = b"KSTD-SK";
pub use crate::key_file::MIN_PASSWORD_LEN;

#[derive(Debug, thiserror::Error)]
pub enum ServiceKeyError {
    #[error(
        "mainnet refuses a plain node key file: encrypt it with `kstd-keytool encrypt-node-key` \
         (ADR 0109 #75)"
    )]
    PlainOnMainnet,
    #[error(
        "helper nodes can't run on mainnet until delegation opens: its start height isn't set \
         yet (decision #78)"
    )]
    BeforeDelegation,
    #[error("can't read or write the node key file: {0}")]
    Read(#[from] std::io::Error),
    #[error(
        "the node key file doesn't hold a key (64 hex digits, as kstd-keytool new-key writes, \
         or an encrypted node key file)"
    )]
    NotAKey,
    #[error(
        "the node key file is encrypted: set {PASSWORD_ENV} or start from a terminal to be \
         asked for its password"
    )]
    PasswordNeeded,
    #[error("{PASSWORD_ENV} isn't valid text")]
    PasswordNotText,
    #[error("the password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooShort,
    #[error("the two passwords don't match")]
    PasswordMismatch,
    #[error("wrong password, or the node key file is damaged")]
    WrongPasswordOrDamaged,
    #[error("the node key file is for {found}, but this is {expected}")]
    WrongNetwork { found: String, expected: String },
    #[error("node key file version {0} isn't supported by this version")]
    UnsupportedVersion(u8),
    #[error("{0} already exists; refusing to overwrite a key")]
    AlreadyExists(String),
    #[error("the operating system's random number generator failed")]
    Rng,
    #[error("this record names another node's key")]
    NotOurRecord,
    #[error(
        "the record's reward address is the node key's own address: commission paid there could \
         be spent by whoever has the helper's key file; name an address of a wallet instead"
    )]
    RewardLockIsNodeKey,
}

impl From<KeyFileError> for ServiceKeyError {
    fn from(e: KeyFileError) -> Self {
        match e {
            KeyFileError::Io(e) => ServiceKeyError::Read(e),
            KeyFileError::NotAKey => ServiceKeyError::NotAKey,
            KeyFileError::PasswordTooShort => ServiceKeyError::PasswordTooShort,
            KeyFileError::WrongPasswordOrDamaged => ServiceKeyError::WrongPasswordOrDamaged,
            KeyFileError::WrongNetwork { found, expected } => {
                ServiceKeyError::WrongNetwork { found, expected }
            }
            KeyFileError::UnsupportedVersion(v) => ServiceKeyError::UnsupportedVersion(v),
            KeyFileError::AlreadyExists(path) => ServiceKeyError::AlreadyExists(path),
            KeyFileError::Rng => ServiceKeyError::Rng,
        }
    }
}

impl From<PasswordSourceError> for ServiceKeyError {
    fn from(e: PasswordSourceError) -> Self {
        match e {
            PasswordSourceError::NotText => ServiceKeyError::PasswordNotText,
            PasswordSourceError::Io(e) => ServiceKeyError::Read(e),
        }
    }
}

/// The node's key, loaded from its file.
pub struct ServiceKey {
    secret: SecretKey,
    public: NodeKey,
    params: &'static Params,
}

impl std::fmt::Debug for ServiceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the secret.
        f.debug_struct("ServiceKey")
            .field("public", &hex::encode(self.public))
            .finish()
    }
}

/// An encrypted node key file's password: [`PASSWORD_ENV`] if it is set
/// (and then removed from this process's environment, so nothing started
/// later inherits it), otherwise a prompt with the terminal's echo off if
/// standard input is a terminal; otherwise
/// [`ServiceKeyError::PasswordNeeded`].
///
/// Call it before starting threads: removing an environment variable while
/// another thread reads the environment is a data race on some platforms.
pub fn password_from_env_or_terminal(prompt: &str) -> Result<Zeroizing<String>, ServiceKeyError> {
    crate::key_file::password_from_env_or_terminal(PASSWORD_ENV, prompt)?
        .ok_or(ServiceKeyError::PasswordNeeded)
}

/// A password typed at the terminal with its echo off, or
/// [`ServiceKeyError::PasswordNeeded`] if there is no terminal.
pub fn password_from_terminal(prompt: &str) -> Result<Zeroizing<String>, ServiceKeyError> {
    crate::key_file::password_from_terminal(prompt)?.ok_or(ServiceKeyError::PasswordNeeded)
}

/// Whether a helper node (`kstd-node --service-node`) may start on the
/// network of `params`: not on mainnet while its `delegation_height` is
/// unset (`u64::MAX`), as no node record could be mined there yet
/// (ADR 0105 addendum, owner 2026-12-01). It is read from the network's
/// params, so the refusal lifts by itself once the height is set before
/// mainnet. Test networks are never refused here.
///
/// Only starting a helper is refused: making or encrypting a node key
/// file ahead of time, or signing a record with it, stays possible.
pub fn helper_start_allowed(params: &Params) -> Result<(), ServiceKeyError> {
    if params.network == Network::Mainnet && params.delegation_height == u64::MAX {
        return Err(ServiceKeyError::BeforeDelegation);
    }
    Ok(())
}

impl ServiceKey {
    /// Reads a plain key file (`kstd-keytool new-key`) at `path`, for a test
    /// network. An encrypted file needs [`ServiceKey::load_with_password`];
    /// here it is [`ServiceKeyError::PasswordNeeded`].
    pub fn load(path: &Path, network: Network) -> Result<ServiceKey, ServiceKeyError> {
        Self::load_with_password(path, network, || Err(ServiceKeyError::PasswordNeeded))
    }

    /// Reads the key file at `path`, for `network`. `password` is asked
    /// only if the file is encrypted. Mainnet refuses a plain file
    /// (ADR 0109 #75); test networks take either kind.
    pub fn load_with_password(
        path: &Path,
        network: Network,
        password: impl FnOnce() -> Result<Zeroizing<String>, ServiceKeyError>,
    ) -> Result<ServiceKey, ServiceKeyError> {
        let bytes = key_file::read_bounded(path)?;
        let secret = if key_file::is_encrypted(&KIND, &bytes) {
            let password = password()?;
            key_file::open_encrypted(&KIND, &bytes, network, &password)?
        } else if network == Network::Mainnet {
            return Err(ServiceKeyError::PlainOnMainnet);
        } else {
            key_file::parse_plain(&bytes)?
        };
        Ok(ServiceKey::from_secret(secret, network))
    }

    /// A new random key, written encrypted under `password` to a new file
    /// at `path`.
    pub fn create_encrypted(
        path: &Path,
        network: Network,
        password: &str,
    ) -> Result<ServiceKey, ServiceKeyError> {
        let secret = SecretKey::generate().map_err(|_| ServiceKeyError::Rng)?;
        let key = ServiceKey::from_secret(secret, network);
        key.write_encrypted(path, password, KdfParams::default())?;
        Ok(key)
    }

    /// Writes the plain key file at `plain` encrypted under `password` to a
    /// new file at `out`, for `network`, and returns its public key. The
    /// plain file is only read: removing it is the operator's job.
    pub fn encrypt_plain_file(
        plain: &Path,
        out: &Path,
        network: Network,
        password: &str,
    ) -> Result<NodeKey, ServiceKeyError> {
        let bytes = key_file::read_bounded(plain)?;
        if key_file::is_encrypted(&KIND, &bytes) {
            return Err(ServiceKeyError::NotAKey);
        }
        // Read whatever the network: encrypting is how a plain file becomes
        // fit for mainnet.
        let key = ServiceKey::from_secret(key_file::parse_plain(&bytes)?, network);
        key.write_encrypted(out, password, KdfParams::default())?;
        Ok(key.public)
    }

    fn write_encrypted(
        &self,
        path: &Path,
        password: &str,
        kdf: KdfParams,
    ) -> Result<(), ServiceKeyError> {
        let network = self.params.network;
        key_file::write_encrypted(&KIND, &self.secret, network, path, password, kdf)?;
        Ok(())
    }

    /// The encrypted file's bytes under a given salt and nonce, for the
    /// known-answer vector alone ([`key_file::encrypted_contents`]).
    #[cfg(test)]
    fn encrypted_contents(
        &self,
        password: &str,
        kdf: KdfParams,
        salt: &[u8; SALT_LEN],
        nonce: &[u8; crate::sealed::NONCE_LEN],
    ) -> Result<Vec<u8>, ServiceKeyError> {
        let network = self.params.network;
        Ok(key_file::encrypted_contents(
            &KIND,
            &self.secret,
            network,
            password,
            kdf,
            salt,
            nonce,
        )?)
    }

    /// A key held in memory: this wallet's own helper key, kept in its
    /// encrypted database (`wallet/helper.rs`). Crate-only: the secret
    /// never comes from outside wallet-core.
    pub(crate) fn from_secret(secret: SecretKey, network: Network) -> ServiceKey {
        let public = secret.public_key();
        ServiceKey {
            secret,
            public,
            params: network.params(),
        }
    }

    /// The node key: what its records name and delegated leaves carry.
    pub fn public_key(&self) -> NodeKey {
        self.public
    }

    /// Approves `block` for `stake` if the stake's snapshot leaf names this
    /// key as its voter; `None` for any other stake. (A helper node only
    /// votes on the tip its own node accepted.)
    pub fn sign_vote(&self, stake: &Stake, block: &Hash256) -> Option<Vote> {
        if stake.voter_key != self.public {
            return None;
        }
        // No deployment asks stakers to signal yet (ADR 0053).
        let signals = 0;
        let digest = Vote::digest(self.params.magic, &stake.outpoint, block, true, signals);
        Some(Vote {
            stake: stake.outpoint,
            block: *block,
            approve: true,
            signals,
            sig: self.secret.sign(&digest),
        })
    }

    /// Signs `record`, which must name this key, for the transaction whose
    /// first input is `anchor` (`delegation.md` §2).
    ///
    /// Refuses a record whose `reward_lock` is this key's own lock (a
    /// single-key condition on the node key: the address `kstd-keytool
    /// new-key` printed for it). Commission paid there could be spent by
    /// whoever has this always-online key file (ADR 0109 #75). Consensus
    /// would accept such a record; the refusal is the signer's. Only that
    /// one lock is recognised: a record sees a 32-byte hash, so another lock
    /// the node key could spend alone (a 1-of-n multisig with it) can't be
    /// told apart, and the operator's guide says not to name one.
    pub fn sign_record(
        &self,
        record: &mut NodeRecord,
        anchor: &OutPoint,
    ) -> Result<(), ServiceKeyError> {
        if record.node_key != self.public {
            return Err(ServiceKeyError::NotOurRecord);
        }
        if record.reward_lock == SpendCondition::single(self.public).lock_hash() {
            return Err(ServiceKeyError::RewardLockIsNodeKey);
        }
        record.sig = self.secret.sign(&record.digest(self.params.magic, anchor));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::delegation::NodeAction;
    use keystead_consensus::LockHash;
    use secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};

    const PASSWORD: &str = "correct horse battery";

    fn key_file(dir: &Path, hex: &str) -> std::path::PathBuf {
        let path = dir.join("node.secret");
        std::fs::write(&path, format!("{hex}\n")).unwrap();
        path
    }

    /// An encrypted file of the key `[0x11; 32]`, with test-weak Argon2
    /// settings.
    fn encrypted_file(dir: &Path, network: Network) -> std::path::PathBuf {
        let path = dir.join(format!("node-{}.key", network.name()));
        let key = ServiceKey::from_secret(SecretKey::from_bytes(&[0x11; 32]).unwrap(), network);
        key.write_encrypted(&path, PASSWORD, crate::keystore::fast_params())
            .unwrap();
        path
    }

    fn password(p: &str) -> impl FnOnce() -> Result<Zeroizing<String>, ServiceKeyError> + '_ {
        move || Ok(Zeroizing::new(p.to_string()))
    }

    fn stake(voter: NodeKey) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256([3; 32]),
                vout: 1,
            },
            amount: Amount::from_units(10),
            lock: LockHash([1; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([1; 32]),
            ffg_key: [0; 48],
            deposit_sig: [0; 96],
            height: 1,
            voter_key: voter,
            commission: 1_000,
            node_reward_lock: LockHash([4; 32]),
        }
    }

    fn verifies(public: &NodeKey, digest: &Hash256, sig: &[u8; 64]) -> bool {
        let key = PublicKey::from_slice(public).unwrap();
        let sig = Signature::from_compact(sig).unwrap();
        SECP256K1
            .verify_ecdsa(&Message::from_digest(digest.0), &sig, &key)
            .is_ok()
    }

    fn register(node_key: NodeKey, reward_lock: LockHash) -> NodeRecord {
        NodeRecord {
            action: NodeAction::Register,
            node_key,
            seq: 1,
            expires: 100,
            reward_lock,
            commission: 1_000,
            services: 0,
            address: b"127.0.0.1:39333".to_vec(),
            sig: [0; 64],
        }
    }

    #[test]
    fn a_node_key_signs_only_its_own_delegated_votes_and_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_file(dir.path(), &"11".repeat(32));
        let key = ServiceKey::load(&path, Network::Regtest).unwrap();
        assert!(
            !format!("{key:?}").contains(&"11".repeat(32)),
            "no secret in Debug"
        );
        let block = Hash256([5; 32]);
        // A stake delegated to it: an approving vote under its key.
        let ours = stake(key.public_key());
        let vote = key.sign_vote(&ours, &block).unwrap();
        assert!(vote.approve);
        let digest = Vote::digest(
            Network::Regtest.params().magic,
            &ours.outpoint,
            &block,
            true,
            0,
        );
        assert!(verifies(&key.public_key(), &digest, &vote.sig));
        // Anyone else's: nothing.
        assert!(key.sign_vote(&stake([9; 33]), &block).is_none());
        // Its own record, signed over the anchor; another node's, refused.
        let anchor = OutPoint {
            txid: Hash256([6; 32]),
            vout: 0,
        };
        let mut record = register(key.public_key(), LockHash([4; 32]));
        key.sign_record(&mut record, &anchor).unwrap();
        let digest = record.digest(Network::Regtest.params().magic, &anchor);
        assert!(verifies(&key.public_key(), &digest, &record.sig));
        record.node_key = [9; 33];
        assert!(matches!(
            key.sign_record(&mut record, &anchor),
            Err(ServiceKeyError::NotOurRecord)
        ));
    }

    /// ADR 0109 #75: commission paid to the node key's own address could be
    /// spent by the always-online key file, so no record naming it is
    /// signed.
    #[test]
    fn a_record_paying_the_node_keys_own_lock_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_file(dir.path(), &"11".repeat(32));
        let key = ServiceKey::load(&path, Network::Regtest).unwrap();
        let own = SpendCondition::single(key.public_key()).lock_hash();
        let anchor = OutPoint {
            txid: Hash256([6; 32]),
            vout: 0,
        };
        let mut record = register(key.public_key(), own);
        assert!(matches!(
            key.sign_record(&mut record, &anchor),
            Err(ServiceKeyError::RewardLockIsNodeKey)
        ));
        assert_eq!(record.sig, [0; 64], "nothing signed");
        // An update naming it too; a retire carries no reward lock.
        record.action = NodeAction::Update;
        assert!(matches!(
            key.sign_record(&mut record, &anchor),
            Err(ServiceKeyError::RewardLockIsNodeKey)
        ));
        let mut retire = register(key.public_key(), LockHash([0; 32]));
        retire.action = NodeAction::Retire;
        key.sign_record(&mut retire, &anchor).unwrap();
    }

    #[test]
    fn mainnet_refuses_a_plain_file_and_test_networks_take_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = key_file(dir.path(), &"11".repeat(32));
        assert!(matches!(
            ServiceKey::load(&path, Network::Mainnet),
            Err(ServiceKeyError::PlainOnMainnet)
        ));
        // Even with a password at hand: it isn't asked for.
        assert!(matches!(
            ServiceKey::load_with_password(&path, Network::Mainnet, || panic!("not asked")),
            Err(ServiceKeyError::PlainOnMainnet)
        ));
        for network in [Network::Testnet, Network::Regtest] {
            let key =
                ServiceKey::load_with_password(&path, network, || panic!("not asked")).unwrap();
            assert_eq!(
                key.public_key(),
                SecretKey::from_bytes(&[0x11; 32]).unwrap().public_key()
            );
        }
    }

    #[test]
    fn bad_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bad = key_file(dir.path(), "not a key");
        assert!(matches!(
            ServiceKey::load(&bad, Network::Regtest),
            Err(ServiceKeyError::NotAKey)
        ));
        std::fs::write(&bad, vec![b'a'; 1_000]).unwrap();
        assert!(matches!(
            ServiceKey::load(&bad, Network::Regtest),
            Err(ServiceKeyError::NotAKey)
        ));
        assert!(matches!(
            ServiceKey::load(&dir.path().join("missing"), Network::Regtest),
            Err(ServiceKeyError::Read(_))
        ));
    }

    #[test]
    fn an_encrypted_file_round_trips_on_every_network_including_mainnet() {
        let dir = tempfile::tempdir().unwrap();
        let expected = SecretKey::from_bytes(&[0x11; 32]).unwrap().public_key();
        for network in Network::ALL {
            let path = encrypted_file(dir.path(), network);
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.len() as u64 <= MAX_FILE_BYTES);
            // The key is nowhere in it, as bytes or as hex.
            assert!(!bytes.windows(32).any(|w| w == [0x11; 32]));
            assert!(!String::from_utf8_lossy(&bytes).contains(&"11".repeat(8)));
            let key = ServiceKey::load_with_password(&path, network, password(PASSWORD)).unwrap();
            assert_eq!(key.public_key(), expected);
            // Without a password source it says so.
            assert!(matches!(
                ServiceKey::load(&path, network),
                Err(ServiceKeyError::PasswordNeeded)
            ));
        }
    }

    #[test]
    fn a_wrong_password_a_tampered_byte_or_another_network_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = encrypted_file(dir.path(), Network::Testnet);
        let load = |network| ServiceKey::load_with_password(&path, network, password(PASSWORD));
        assert!(matches!(
            ServiceKey::load_with_password(&path, Network::Testnet, password("wrong password")),
            Err(ServiceKeyError::WrongPasswordOrDamaged)
        ));
        // A testnet file can't load as mainnet's (or regtest's).
        for other in [Network::Mainnet, Network::Regtest] {
            match load(other) {
                Err(ServiceKeyError::WrongNetwork { found, expected }) => {
                    assert_eq!(
                        (found.as_str(), expected.as_str()),
                        ("testnet", other.name())
                    );
                }
                got => panic!("{got:?}"),
            }
        }
        let original = std::fs::read(&path).unwrap();
        // Every single changed byte is caught, header or body, without a
        // panic: the header is in the associated data.
        for at in 0..original.len() {
            let mut bytes = original.clone();
            bytes[at] ^= 0x01;
            std::fs::write(&path, &bytes).unwrap();
            assert!(
                load(Network::Testnet).is_err(),
                "byte {at} changed and still loaded"
            );
        }
        // Relabelled as mainnet's ("testnet" and "mainnet" are both 7
        // bytes): refused, never decrypted.
        let name_at = MAGIC.len() + 2;
        let mut relabelled = original.clone();
        relabelled[name_at..name_at + 7].copy_from_slice(b"mainnet");
        std::fs::write(&path, &relabelled).unwrap();
        assert!(matches!(
            load(Network::Mainnet),
            Err(ServiceKeyError::WrongPasswordOrDamaged)
        ));
        // A changed Argon2 setting (the pass count): refused the same way,
        // as the header is in the associated data.
        let passes_at = name_at + 7 + 4;
        let mut weakened = original.clone();
        weakened[passes_at..passes_at + 4].copy_from_slice(&2u32.to_le_bytes());
        std::fs::write(&path, &weakened).unwrap();
        assert!(matches!(
            load(Network::Testnet),
            Err(ServiceKeyError::WrongPasswordOrDamaged)
        ));
        // Cut short, or a version from the future.
        std::fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(matches!(
            load(Network::Testnet),
            Err(ServiceKeyError::WrongPasswordOrDamaged)
        ));
        std::fs::write(&path, &original[..MAGIC.len() + 3]).unwrap();
        assert!(matches!(
            load(Network::Testnet),
            Err(ServiceKeyError::NotAKey)
        ));
        let mut future = original.clone();
        future[MAGIC.len()] = 2;
        std::fs::write(&path, &future).unwrap();
        assert!(matches!(
            load(Network::Testnet),
            Err(ServiceKeyError::UnsupportedVersion(2))
        ));
        // Oversized: refused before anything is parsed or a password asked.
        let mut big = original.clone();
        big.resize(MAX_FILE_BYTES as usize + 1, 0);
        std::fs::write(&path, &big).unwrap();
        assert!(matches!(
            ServiceKey::load_with_password(&path, Network::Testnet, || panic!("not asked")),
            Err(ServiceKeyError::NotAKey)
        ));
        // The original still loads.
        std::fs::write(&path, &original).unwrap();
        assert!(load(Network::Testnet).is_ok());
    }

    #[test]
    fn errors_never_carry_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let path = encrypted_file(dir.path(), Network::Testnet);
        let err = ServiceKey::load_with_password(
            &path,
            Network::Testnet,
            password("a-unique-wrong-password"),
        )
        .unwrap_err();
        assert!(!format!("{err} {err:?}").contains("a-unique-wrong-password"));
    }

    #[test]
    fn a_plain_file_encrypts_to_the_same_key_and_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let plain = key_file(dir.path(), &"11".repeat(32));
        let before = std::fs::read(&plain).unwrap();
        let plain_key = ServiceKey::load(&plain, Network::Testnet).unwrap();
        let out = dir.path().join("node.key");
        // Too short a password writes nothing.
        assert!(matches!(
            ServiceKey::encrypt_plain_file(&plain, &out, Network::Testnet, "short"),
            Err(ServiceKeyError::PasswordTooShort)
        ));
        assert!(!out.exists());
        let public =
            ServiceKey::encrypt_plain_file(&plain, &out, Network::Testnet, PASSWORD).unwrap();
        assert_eq!(public, plain_key.public_key());
        let loaded =
            ServiceKey::load_with_password(&out, Network::Testnet, password(PASSWORD)).unwrap();
        assert_eq!(loaded.public_key(), plain_key.public_key());
        // The plain file is untouched, and nothing is overwritten.
        assert_eq!(std::fs::read(&plain).unwrap(), before);
        assert!(matches!(
            ServiceKey::encrypt_plain_file(&plain, &out, Network::Testnet, PASSWORD),
            Err(ServiceKeyError::AlreadyExists(_))
        ));
        assert!(matches!(
            ServiceKey::encrypt_plain_file(&plain, &plain, Network::Testnet, PASSWORD),
            Err(ServiceKeyError::AlreadyExists(_))
        ));
        assert_eq!(std::fs::read(&plain).unwrap(), before);
        // An encrypted file isn't taken as a plain one.
        assert!(matches!(
            ServiceKey::encrypt_plain_file(
                &out,
                &dir.path().join("again.key"),
                Network::Testnet,
                PASSWORD
            ),
            Err(ServiceKeyError::NotAKey)
        ));
        // A plain key (refused on mainnet as it is) becomes loadable there.
        let main = dir.path().join("main.key");
        ServiceKey::encrypt_plain_file(&plain, &main, Network::Mainnet, PASSWORD).unwrap();
        let key =
            ServiceKey::load_with_password(&main, Network::Mainnet, password(PASSWORD)).unwrap();
        assert_eq!(key.public_key(), plain_key.public_key());
    }

    /// ADR 0105 addendum, owner 2026-12-01: no helper on mainnet until its
    /// delegation height is set; the refusal lifts by itself
    /// then, and test networks never see it.
    #[test]
    fn a_helper_starts_on_mainnet_only_once_delegation_opens() {
        let mainnet = Network::Mainnet.params();
        let unset = Params {
            delegation_height: u64::MAX,
            ..mainnet.clone()
        };
        assert!(matches!(
            helper_start_allowed(&unset),
            Err(ServiceKeyError::BeforeDelegation)
        ));
        // The message names the reason and the open decision.
        let message = ServiceKeyError::BeforeDelegation.to_string();
        assert!(message.contains("mainnet") && message.contains("#78"));
        // Once a height is set (20,160 planned), the same check passes.
        let opened = Params {
            delegation_height: 20_160,
            ..mainnet.clone()
        };
        assert!(helper_start_allowed(&opened).is_ok());
        // Mainnet's own params, as they stand: refused exactly while unset,
        // so this keeps holding after 1.5 without an edit.
        assert_eq!(
            helper_start_allowed(mainnet).is_err(),
            mainnet.delegation_height == u64::MAX
        );
        // Test networks: allowed as they are, and even with the height unset.
        for network in [Network::Testnet, Network::Regtest] {
            assert!(helper_start_allowed(network.params()).is_ok());
            let unset = Params {
                delegation_height: u64::MAX,
                ..network.params().clone()
            };
            assert!(helper_start_allowed(&unset).is_ok());
        }
    }

    const VECTORS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vectors/service_key_file.json"
    );

    /// The published vectors' fixed inputs: network, secret key, salt,
    /// nonce. The password is [`PASSWORD`], the Argon2 settings
    /// [`crate::keystore::fast_params`].
    #[allow(clippy::type_complexity)]
    fn vector_inputs() -> Vec<(Network, [u8; 32], [u8; SALT_LEN], [u8; 24])> {
        vec![
            (Network::Mainnet, [0x11; 32], [0x22; SALT_LEN], [0x33; 24]),
            (Network::Testnet, [0x44; 32], [0x55; SALT_LEN], [0x66; 24]),
        ]
    }

    /// Writes `tests/vectors/service_key_file.json`. Run by hand, only when
    /// the file format is meant to change:
    /// `cargo test -p keystead-wallet-core service_key::tests::write_vectors -- --ignored`.
    #[test]
    #[ignore]
    fn write_vectors() {
        let kdf = crate::keystore::fast_params();
        let vectors: Vec<serde_json::Value> = vector_inputs()
            .into_iter()
            .map(|(network, secret, salt, nonce)| {
                let key = ServiceKey::from_secret(SecretKey::from_bytes(&secret).unwrap(), network);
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
                    "public_key": hex::encode(key.public_key()),
                    "file": hex::encode(file),
                })
            })
            .collect();
        let file = serde_json::json!({
            "spec": "crates/wallet-core/src/service_key.rs (module docs: the encrypted file's layout); ADR 0109 #75, checklist 8.2",
            "note": "Test keys and passwords only, with weak Argon2id settings so the check is fast; real files use the keystore's defaults. A real write draws its salt and nonce fresh from the operating system. 'file' is the whole encrypted helper node key file; loading it for 'network' with 'password' gives 'public_key'.",
            "vectors": vectors,
        });
        std::fs::write(VECTORS, serde_json::to_string_pretty(&file).unwrap() + "\n").unwrap();
    }

    /// Known answer (8.2 before mainnet): fixed password, salt, nonce and
    /// key give exactly the published file, and loading that file gives
    /// the published node key. A change to the format fails here first.
    #[test]
    fn the_published_key_file_vectors_hold() {
        let file: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/service_key_file.json"))
                .unwrap();
        let vectors = file["vectors"].as_array().unwrap();
        assert_eq!(vectors.len(), vector_inputs().len());
        let dir = tempfile::tempdir().unwrap();
        for (v, (network, secret, salt, nonce)) in vectors.iter().zip(vector_inputs()) {
            let text = |k: &str| v[k].as_str().unwrap().to_string();
            let u32_of = |k: &str| u32::try_from(v["kdf"][k].as_u64().unwrap()).unwrap();
            assert_eq!(text("network"), network.name());
            assert_eq!(text("secret_key"), hex::encode(secret));
            assert_eq!(text("salt"), hex::encode(salt));
            assert_eq!(text("nonce"), hex::encode(nonce));
            let kdf = KdfParams {
                memory_kib: u32_of("memory_kib"),
                iterations: u32_of("iterations"),
                parallelism: u32_of("parallelism"),
            };
            let expected = hex::decode(text("file")).unwrap();
            // The layout, spelled out: magic, version, network name, the
            // Argon2 settings, the salt, then the sealed body (format byte,
            // nonce, the 32-byte key encrypted, tag).
            let mut head = b"KSTD-SK\x01".to_vec();
            head.push(u8::try_from(network.name().len()).unwrap());
            head.extend_from_slice(network.name().as_bytes());
            for word in [kdf.memory_kib, kdf.iterations, kdf.parallelism] {
                head.extend_from_slice(&word.to_le_bytes());
            }
            head.extend_from_slice(&salt);
            assert_eq!(&expected[..head.len()], head.as_slice());
            let body = &expected[head.len()..];
            assert_eq!(body.len(), crate::sealed::SEALED_OVERHEAD + 32);
            assert_eq!(body[0], 1);
            assert_eq!(&body[1..25], &nonce);
            // Writing gives exactly these bytes.
            let key = ServiceKey::from_secret(SecretKey::from_bytes(&secret).unwrap(), network);
            assert_eq!(
                key.encrypted_contents(&text("password"), kdf, &salt, &nonce)
                    .unwrap(),
                expected
            );
            assert_eq!(hex::encode(key.public_key()), text("public_key"));
            // Loading these bytes gives the published node key.
            let path = dir.path().join(format!("{}.key", network.name()));
            std::fs::write(&path, &expected).unwrap();
            let password_text = text("password");
            let loaded =
                ServiceKey::load_with_password(&path, network, password(&password_text)).unwrap();
            assert_eq!(hex::encode(loaded.public_key()), text("public_key"));
        }
    }

    /// Key files the keytool writes through this module (`new-node-key`,
    /// `encrypt-node-key`) are owner-only on Unix.
    #[cfg(unix)]
    #[test]
    fn key_files_are_written_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("new.key");
        ServiceKey::create_encrypted(&made, Network::Regtest, PASSWORD).unwrap();
        let plain = key_file(dir.path(), &"11".repeat(32));
        let encrypted = dir.path().join("encrypted.key");
        ServiceKey::encrypt_plain_file(&plain, &encrypted, Network::Regtest, PASSWORD).unwrap();
        for path in [&made, &encrypted] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{} is {mode:o}", path.display());
        }
    }

    #[test]
    fn a_new_encrypted_key_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.key");
        let made = ServiceKey::create_encrypted(&path, Network::Regtest, PASSWORD).unwrap();
        let loaded =
            ServiceKey::load_with_password(&path, Network::Regtest, password(PASSWORD)).unwrap();
        assert_eq!(made.public_key(), loaded.public_key());
        assert!(matches!(
            ServiceKey::create_encrypted(&path, Network::Regtest, PASSWORD),
            Err(ServiceKeyError::AlreadyExists(_))
        ));
    }
}
