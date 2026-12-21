//! Hierarchical-deterministic keys (BIP-32 / BIP-44): every address the
//! wallet will ever use is derived from the recovery phrase, so the phrase
//! alone restores everything.
//!
//! Spending keys: `m / 44' / coin' / 0' / chain / index`, where `chain` is 0
//! for addresses given out to receive money and 1 for the wallet's change.
//! Voting keys: `m / 44' / coin' / 1' / index'`, a separate hardened account.
//! Inheritance (ADR 0051): chain 3 holds the owner's plan keys (one per
//! plan), chain 4 the keys this wallet shares as an heir.

use bip32::{DerivationPath, XPrv};
use hkdf::Hkdf;
use keystead_consensus::Network;
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use crate::keys::{KeyError, SecretKey};
use crate::phrase::RecoveryPhrase;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyChain {
    Receive,
    Change,
    /// Keys that sign staking votes. They can never move coins.
    Vote,
    /// The owner's key of inheritance plan `index`.
    Plan,
    /// Keys this wallet gives out as an heir.
    Heir,
    /// Atomic-swap keys (ADR 0088): swap `index`'s claim or refund key on
    /// KSTD. Chain 6, because the addresses table uses 5 for inheritance
    /// claims (`CLAIM_ROWS`).
    Swap,
}

impl KeyChain {
    pub fn number(self) -> u32 {
        match self {
            KeyChain::Receive => 0,
            KeyChain::Change => 1,
            KeyChain::Vote => 2,
            KeyChain::Plan => 3,
            KeyChain::Heir => 4,
            KeyChain::Swap => 6,
        }
    }

    pub fn from_number(n: u32) -> Option<Self> {
        match n {
            0 => Some(KeyChain::Receive),
            1 => Some(KeyChain::Change),
            2 => Some(KeyChain::Vote),
            3 => Some(KeyChain::Plan),
            4 => Some(KeyChain::Heir),
            6 => Some(KeyChain::Swap),
            _ => None,
        }
    }
}

/// BIP-44 coin type. Test networks share type 1, as SLIP-44 specifies.
/// Mainnet uses the ASCII bytes of "KSTD" as a number: Keystead has no
/// registered SLIP-44 type yet, and this value is far from any assigned one.
/// It must be replaced by the registered number before launch, because
/// changing it later would change every user's addresses.
pub fn coin_type(network: Network) -> u32 {
    match network {
        Network::Mainnet => 0x4B53_5444,
        Network::Testnet | Network::Regtest => 1,
    }
}

/// The wallet's master secret while unlocked. Wiped on drop.
pub struct HdRoot {
    seed: Zeroizing<[u8; 64]>,
    coin_type: u32,
    network: Network,
}

/// The keys chat needs (ADR 0037, 0038), derived from the recovery seed so
/// the recovery words bring them back. The seed itself never leaves the
/// wallet. Wiped on drop; never shown or sent to the interface.
pub struct ChatKeys {
    /// Seals the chat store on this device.
    pub store: Zeroizing<[u8; 32]>,
    /// What the chat backup's keys come from (`BackupKeys::from_seed`).
    pub backup: Zeroizing<[u8; 64]>,
    /// The official channels' room key (an Ed25519 secret key): signs this
    /// wallet's public posts and votes. A label of its own, so it is not
    /// the chat identity, a mailbox key or any wallet key: a public post is
    /// not linked by keys to direct messages or coins. Only by keys: a relay
    /// sees the same network address for rooms and mailboxes, and this one
    /// key links all of the wallet's posts and votes to each other.
    pub room: Zeroizing<[u8; 32]>,
}

// Not derived: keys stay out of logs.
impl std::fmt::Debug for ChatKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatKeys(..)")
    }
}

impl HdRoot {
    pub fn new(phrase: &RecoveryPhrase, network: Network) -> Self {
        HdRoot {
            seed: phrase.seed(),
            coin_type: coin_type(network),
            network,
        }
    }

    /// The chat keys, by HKDF-SHA-256 over the seed with labels of their own
    /// (as the safety store's key is made), and the network named in them,
    /// so each network has its own chat identity.
    pub fn chat_keys(&self) -> ChatKeys {
        let hk = Hkdf::<Sha256>::new(None, self.seed.as_ref());
        let label = |what: &str| format!("keystead/chat-{what}/v1/{}", self.network.name());
        let mut store = Zeroizing::new([0u8; 32]);
        let mut backup = Zeroizing::new([0u8; 64]);
        let mut room = Zeroizing::new([0u8; 32]);
        // 32 and 64 bytes are far below HKDF-SHA-256's limit (255 × 32), so
        // these cannot fail.
        hk.expand(label("store").as_bytes(), store.as_mut())
            .expect("32 bytes is a valid HKDF-SHA-256 output length");
        hk.expand(label("backup").as_bytes(), backup.as_mut())
            .expect("64 bytes is a valid HKDF-SHA-256 output length");
        hk.expand(label("room").as_bytes(), room.as_mut())
            .expect("32 bytes is a valid HKDF-SHA-256 output length");
        ChatKeys {
            store,
            backup,
            room,
        }
    }

    /// The finality key of `account` (`docs/spec/finality.md` §1): EIP-2333
    /// at `m/12381/<coin>/<account>/0/0`, with this network's coin type.
    pub fn finality_key(&self, account: u32) -> crate::finality::FinalityKey {
        // The seed is BIP-39's 64 bytes, above EIP-2333's 32-byte minimum.
        crate::finality::FinalityKey::derive(self.seed.as_ref(), self.coin_type, account)
            .expect("a 64-byte seed is long enough for EIP-2333")
    }

    /// The key inheritance plan notes are sealed with (ADR 0051), by HKDF
    /// with a label of its own, per network.
    pub fn plan_note_key(&self) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(None, self.seed.as_ref());
        let label = format!("keystead/plan-note/v1/{}", self.network.name());
        let mut key = Zeroizing::new([0u8; 32]);
        hk.expand(label.as_bytes(), key.as_mut())
            .expect("32 bytes is a valid HKDF-SHA-256 output length");
        key
    }

    /// Swap `index`'s secret (ADR 0088): the maker's hash lock opens with
    /// it. By HKDF with a label of its own naming the network and the swap,
    /// so the recovery words bring back every secret, and no two swaps (or
    /// networks) share one. Wiped on drop; never sent to the interface.
    pub fn swap_secret(&self, index: u32) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(None, self.seed.as_ref());
        let label = format!("keystead/swap-secret/v1/{}/{index}", self.network.name());
        let mut secret = Zeroizing::new([0u8; 32]);
        hk.expand(label.as_bytes(), secret.as_mut())
            .expect("32 bytes is a valid HKDF-SHA-256 output length");
        secret
    }

    /// Swap `index`'s key (ADR 0090 #3): `m/44'/coin'/0'/6'/index'`, this
    /// wallet's one key for both its roles in that swap (the refund key on
    /// its own lock, the claim key on the other side's), on both chains.
    /// The two chains sign different messages, so a signature on one is no
    /// use on the other. `index` must be below 2^31.
    pub fn swap_key(&self, index: u32) -> Result<SecretKey, KeyError> {
        self.derive(KeyChain::Swap, index)
    }

    /// The key swap `index`'s recovery note is encrypted under (ADR 0090
    /// #4): HKDF-SHA-256 over the seed, label
    /// `keystead/swap-note/v1/{network}/{index}`, as the other seed keys.
    pub(crate) fn swap_note_key(&self, index: u32) -> Zeroizing<[u8; 32]> {
        crate::swap_note::note_key(self.seed.as_ref(), self.network, index)
    }

    /// The key that authenticates the wallet's recovery-note rows (review
    /// M1): HKDF-SHA-256 over the seed with a label of its own, per network.
    pub(crate) fn swap_row_key(&self) -> Zeroizing<[u8; 32]> {
        let hk = Hkdf::<Sha256>::new(None, self.seed.as_ref());
        let label = format!("keystead/swap-note-rows/v1/{}", self.network.name());
        let mut key = Zeroizing::new([0u8; 32]);
        hk.expand(label.as_bytes(), key.as_mut())
            .expect("32 bytes is a valid HKDF-SHA-256 output length");
        key
    }

    /// This root's network.
    pub fn network(&self) -> Network {
        self.network
    }

    /// Lends the 64-byte BIP-39 seed to `f`, for code in this process that
    /// derives another chain's keys from it (the Bitcoin wallet's BIP-84
    /// account, ADR 0090 #1) and signs there. Never send it across the
    /// interface boundary, never log it, and keep no copy: `f` gets a
    /// borrow only, and the seed stays wiped on drop with this root.
    pub fn with_seed<R>(&self, f: impl FnOnce(&[u8; 64]) -> R) -> R {
        f(&self.seed)
    }

    /// A root over a bare seed, for the published test vectors.
    #[cfg(test)]
    pub(crate) fn from_seed(seed: [u8; 64], network: Network) -> Self {
        HdRoot {
            seed: Zeroizing::new(seed),
            coin_type: coin_type(network),
            network,
        }
    }

    pub fn derive(&self, chain: KeyChain, index: u32) -> Result<SecretKey, KeyError> {
        let path = match chain {
            // Voting keys live on an always-online machine, or may be handed
            // to a voting service. They get their own hardened account and
            // hardened indices, so that even a leaked voting key together
            // with the wallet's public account key reveals nothing about any
            // key that can spend. (Non-hardened siblings would.)
            KeyChain::Vote => format!("m/44'/{}'/1'/{}'", self.coin_type, index),
            // Swap keys are hardened too (review L2): a swap key is handed
            // to the Bitcoin signer and its public half to a stranger, so
            // one leaked swap key with the account's public key must reveal
            // no sibling key.
            KeyChain::Swap => format!("m/44'/{}'/0'/6'/{}'", self.coin_type, index),
            _ => format!("m/44'/{}'/0'/{}/{}", self.coin_type, chain.number(), index),
        };
        derive_path(self.seed.as_ref(), &path)
    }
}

fn derive_path(seed: &[u8], path: &str) -> Result<SecretKey, KeyError> {
    let path: DerivationPath = path.parse().map_err(|_| KeyError::Derivation)?;
    let xprv = XPrv::derive_from_path(seed, &path).map_err(|_| KeyError::Derivation)?;
    let mut bytes: [u8; 32] = xprv.private_key().to_bytes().into();
    let key = SecretKey::from_bytes(&bytes);
    bytes.zeroize();
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_keys_come_from_the_phrase_and_differ_by_network() {
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 16]).unwrap();
        let regtest = HdRoot::new(&phrase, Network::Regtest).chat_keys();
        let again = HdRoot::new(&phrase, Network::Regtest).chat_keys();
        assert_eq!(*regtest.store, *again.store);
        assert_eq!(*regtest.backup, *again.backup);
        let testnet = HdRoot::new(&phrase, Network::Testnet).chat_keys();
        assert_ne!(*regtest.store, *testnet.store);
        assert_ne!(*regtest.backup, *testnet.backup);
        // Neither is the seed, nor a slice of it, nor each other.
        let seed = phrase.seed();
        assert!(!seed.windows(32).any(|w| w == regtest.store.as_slice()));
        assert_ne!(*regtest.backup, *seed);
        assert_ne!(&regtest.backup[..32], regtest.store.as_slice());
        // The room key is its own too, per network.
        assert_eq!(*regtest.room, *again.room);
        assert_ne!(*regtest.room, *testnet.room);
        assert_ne!(*regtest.room, *regtest.store);
        assert_ne!(regtest.room.as_slice(), &regtest.backup[..32]);
        assert_ne!(regtest.room.as_slice(), &regtest.backup[32..]);
        assert!(!seed.windows(32).any(|w| w == regtest.room.as_slice()));
        let other = RecoveryPhrase::from_entropy(&[8u8; 16]).unwrap();
        assert_ne!(
            *HdRoot::new(&other, Network::Regtest).chat_keys().store,
            *regtest.store
        );
        assert_eq!(format!("{regtest:?}"), "ChatKeys(..)");
    }

    #[test]
    fn swap_secrets_come_from_the_phrase_one_per_swap_and_network() {
        let phrase = RecoveryPhrase::from_entropy(&[7u8; 16]).unwrap();
        let root = HdRoot::new(&phrase, Network::Regtest);
        assert_eq!(
            *root.swap_secret(0),
            *HdRoot::new(&phrase, Network::Regtest).swap_secret(0)
        );
        assert_ne!(*root.swap_secret(0), *root.swap_secret(1));
        assert_ne!(
            *root.swap_secret(0),
            *HdRoot::new(&phrase, Network::Testnet).swap_secret(0)
        );
        // Not the chat or plan keys, and not a slice of the seed.
        assert_ne!(*root.swap_secret(0), *root.plan_note_key());
        assert_ne!(*root.swap_secret(0), *root.chat_keys().store);
        assert!(!phrase
            .seed()
            .windows(32)
            .any(|w| w == root.swap_secret(0).as_slice()));
        // Swap keys are their own chain.
        let key = |c, i| root.derive(c, i).unwrap().public_key();
        assert_ne!(key(KeyChain::Swap, 0), key(KeyChain::Receive, 0));
        assert_ne!(key(KeyChain::Swap, 0), key(KeyChain::Heir, 0));
        assert_eq!(KeyChain::from_number(6), Some(KeyChain::Swap));
        // Hardened at both levels (review L2): the path the key comes from.
        let hardened = derive_path(
            phrase.seed().as_ref(),
            &format!("m/44'/{}'/0'/6'/3'", coin_type(Network::Regtest)),
        )
        .unwrap();
        assert_eq!(
            root.swap_key(3).unwrap().public_key(),
            hardened.public_key()
        );
        assert!(root.swap_key(1 << 31).is_err());
        assert_eq!(KeyChain::from_number(5), None);
    }

    #[test]
    fn bip32_reference_vector() {
        // BIP-32 test vector 1, chain m/0'.
        let seed = hex::decode("000102030405060708090a0b0c0d0e0f").unwrap();
        let key = derive_path(&seed, "m/0'").unwrap();
        assert_eq!(
            *key.to_hex(),
            "edb2e14f9ee77d26dd93b4ecede8d16ed408ce149b6cd80b0715a2d911a0afea"
        );
    }

    #[test]
    fn same_phrase_same_keys_and_every_slot_differs() {
        let phrase = RecoveryPhrase::generate().unwrap();
        let root = HdRoot::new(&phrase, Network::Regtest);
        let again = HdRoot::new(&phrase, Network::Regtest);
        let key = |r: &HdRoot, c, i| r.derive(c, i).unwrap().public_key();

        assert_eq!(
            key(&root, KeyChain::Receive, 0),
            key(&again, KeyChain::Receive, 0)
        );
        assert_ne!(
            key(&root, KeyChain::Receive, 0),
            key(&root, KeyChain::Receive, 1)
        );
        assert_ne!(
            key(&root, KeyChain::Receive, 0),
            key(&root, KeyChain::Change, 0)
        );
        // Voting keys are distinct from every spending key.
        assert_ne!(
            key(&root, KeyChain::Vote, 0),
            key(&root, KeyChain::Receive, 0)
        );
        assert_ne!(
            key(&root, KeyChain::Vote, 0),
            key(&root, KeyChain::Change, 0)
        );
        assert_ne!(key(&root, KeyChain::Vote, 0), key(&root, KeyChain::Vote, 1));
        // A hardened index must be below 2^31.
        assert!(root.derive(KeyChain::Vote, 0x8000_0000).is_err());
        // Mainnet keys never coincide with test-network keys.
        let mainnet = HdRoot::new(&phrase, Network::Mainnet);
        assert_ne!(
            key(&root, KeyChain::Receive, 0),
            key(&mainnet, KeyChain::Receive, 0)
        );
        // Test networks deliberately share keys (their addresses still
        // differ by prefix).
        let testnet = HdRoot::new(&phrase, Network::Testnet);
        assert_eq!(
            key(&root, KeyChain::Receive, 0),
            key(&testnet, KeyChain::Receive, 0)
        );
    }
}
