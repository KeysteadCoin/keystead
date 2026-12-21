//! Solana keys from the wallet's recovery seed (ADR 0091 #2).
//!
//! One recovery phrase covers every asset (ADR 0011). wallet-core turns the
//! BIP-39 phrase into its 64-byte seed; this module derives Solana's
//! standard account `m/44'/501'/0'/0'` by SLIP-0010 for ed25519, so the
//! same 12 words restore SOL in Phantom and Solflare.
//!
//! SLIP-0010 for ed25519 has hardened steps only:
//! - master: `I = HMAC-SHA512(key = "ed25519 seed", data = seed)`;
//! - child `i` (hardened): `I = HMAC-SHA512(key = chain code,
//!   data = 0x00 || key || ser32(i))`;
//!
//! and in both, the key is `I[..32]`, the chain code `I[32..]`. The key is
//! an ed25519 secret key (RFC 8032), whose public key is the address.
//! Every intermediate key, chain code and HMAC output we hold is wiped. The
//! `hmac` crate's own internal state (its keyed SHA-512 states and input
//! buffer) is not: it has no zeroize, the same limit as most BIP-32 code.

use ed25519_dalek::SigningKey;
use hmac::{Hmac, Mac};
use sha2::Sha512;
use zeroize::{Zeroize, Zeroizing};

use crate::address::SolAddress;

/// Length of a BIP-39 seed: what wallet-core's recovery phrase produces.
pub const SEED_LEN: usize = 64;

/// A hardened step.
const H: u32 = 0x8000_0000;

/// `m/44'/501'/0'/0'`: Phantom's and Solflare's first account.
pub const STANDARD_PATH: [u32; 4] = [44 | H, 501 | H, H, H];

/// The most numbered accounts of each kind a restore checks: a bound on the
/// work (each is one derivation and, later, one balance query).
pub const MAX_RESTORE_ACCOUNTS: u32 = 20;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyError {
    /// SLIP-0010 for ed25519 has no normal (unhardened) steps.
    #[error("ed25519 keys can only be derived along hardened steps")]
    NotHardened,
}

type HmacSha512 = Hmac<Sha512>;

/// One SLIP-0010 node: `(key, chain code)`, both wiped on drop.
struct Node {
    key: Zeroizing<[u8; 32]>,
    chain: Zeroizing<[u8; 32]>,
}

impl Node {
    /// Splits an HMAC-SHA512 output into a node, wiping the output.
    fn from_hmac(mac: HmacSha512) -> Node {
        let mut out = mac.finalize().into_bytes();
        let mut key = Zeroizing::new([0u8; 32]);
        let mut chain = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&out[..32]);
        chain.copy_from_slice(&out[32..]);
        out.as_mut_slice().zeroize();
        Node { key, chain }
    }

    fn master(seed: &[u8]) -> Node {
        // HMAC takes a key of any length: `new_from_slice` can't fail.
        let mut mac = HmacSha512::new_from_slice(b"ed25519 seed")
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
        mac.update(seed);
        Node::from_hmac(mac)
    }

    fn child(&self, index: u32) -> Result<Node, KeyError> {
        if index & H == 0 {
            return Err(KeyError::NotHardened);
        }
        let mut mac = HmacSha512::new_from_slice(self.chain.as_slice())
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
        mac.update(&[0u8]);
        mac.update(self.key.as_slice());
        mac.update(&index.to_be_bytes());
        Ok(Node::from_hmac(mac))
    }
}

/// The key at `path` under `seed` (every step hardened).
fn derive(seed: &[u8; SEED_LEN], path: &[u32]) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let mut node = Node::master(seed);
    for &index in path {
        node = node.child(index)?;
    }
    Ok(node.key)
}

/// A Solana keypair: the secret is wiped on drop and never printed.
pub struct SolKeypair {
    signing: SigningKey,
}

impl std::fmt::Debug for SolKeypair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SolKeypair")
            .field("address", &self.address())
            .finish_non_exhaustive()
    }
}

impl SolKeypair {
    /// The standard account, `m/44'/501'/0'/0'`.
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Self {
        // The standard path is all hardened: derivation can't fail.
        Self::from_seed_path(seed, &STANDARD_PATH)
            .unwrap_or_else(|_| unreachable!("the standard path is hardened"))
    }

    /// The key at `path` (every step hardened).
    pub fn from_seed_path(seed: &[u8; SEED_LEN], path: &[u32]) -> Result<Self, KeyError> {
        let key = derive(seed, path)?;
        Ok(SolKeypair {
            signing: SigningKey::from_bytes(&key),
        })
    }

    /// The Solana CLI's key when made without a derivation path: the seed's
    /// first 32 bytes, used as the secret key directly (no SLIP-0010).
    fn from_seed_bytes(seed: &[u8; SEED_LEN]) -> Self {
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(&seed[..32]);
        SolKeypair {
            signing: SigningKey::from_bytes(&key),
        }
    }

    pub fn address(&self) -> SolAddress {
        SolAddress::from_bytes(self.signing.verifying_key().to_bytes())
    }

    /// The signing key, for this crate's signing code only.
    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing
    }
}

/// Where a restore looks for SOL besides the standard account (ADR 0091
/// #2): the paths other Solana wallets have used. Funds found at any of
/// them are shown with where they were found, and the wallet offers to move
/// them through the normal send review; never automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreCandidate {
    /// Plain words for the screen: "Ledger-style account 1".
    pub label: String,
    /// `m/44'/501'/1'`, or `seed[0..32]` for the CLI's underived key.
    pub path: String,
    pub address: SolAddress,
}

/// The standard account and the older candidates, each pinned by a test
/// vector: the Solana CLI's `--derivation-path` default `m/44'/501'`,
/// Ledger-style `m/44'/501'/n'`, further Phantom accounts
/// `m/44'/501'/n'/0'`, and the CLI's underived key. `accounts` is how many
/// of each numbered kind to check, from 1 to [`MAX_RESTORE_ACCOUNTS`].
pub fn restore_candidates(seed: &[u8; SEED_LEN], accounts: u32) -> Vec<RestoreCandidate> {
    let accounts = accounts.clamp(1, MAX_RESTORE_ACCOUNTS);
    let mut out = Vec::new();
    let mut add = |label: String, path: &[u32]| {
        if let Ok(pair) = SolKeypair::from_seed_path(seed, path) {
            out.push(RestoreCandidate {
                label,
                path: path_text(path),
                address: pair.address(),
            });
        }
    };
    add("Standard account".into(), &STANDARD_PATH);
    add("Solana command-line account".into(), &[44 | H, 501 | H]);
    for n in 0..accounts {
        add(
            format!("Ledger-style account {n}"),
            &[44 | H, 501 | H, n | H],
        );
    }
    for n in 1..accounts {
        add(format!("Account {}", n + 1), &[44 | H, 501 | H, n | H, H]);
    }
    out.push(RestoreCandidate {
        label: "Solana command-line key without a path".into(),
        path: "seed[0..32]".into(),
        address: SolKeypair::from_seed_bytes(seed).address(),
    });
    out
}

fn path_text(path: &[u32]) -> String {
    let mut text = String::from("m");
    for index in path {
        text.push_str(&format!("/{}'", index & !H));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tests/vectors/sol_slip10.json`, from a separate Python
    /// implementation that first reproduces SLIP-0010's ed25519 vector 1
    /// and RFC 8032's first test key.
    const VECTORS: &str = include_str!("../../../tests/vectors/sol_slip10.json");

    fn hex32(text: &str) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    /// SLIP-0010's official ed25519 test vector 1, every node: the private
    /// key and chain code, and the public key (SLIP-0010 prefixes it with a
    /// 00 byte).
    #[test]
    fn slip10_ed25519_vector_1() {
        let seed: Vec<u8> = (0u8..16).collect();
        let cases = [
            (
                "2b4be7f19ee27bbf30c667b642d5f4aa69fd169872f8fc3059c08ebae2eb19e7",
                "90046a93de5380a72b5e45010748567d5ea02bbf6522f979e05c0d8d8ca9fffb",
                "a4b2856bfec510abab89753fac1ac0e1112364e7d250545963f135f2a33188ed",
            ),
            (
                "68e0fe46dfb67e368c75379acec591dad19df3cde26e63b93a8e704f1dade7a3",
                "8b59aa11380b624e81507a27fedda59fea6d0b779a778918a2fd3590e16e9c69",
                "8c8a13df77a28f3445213a0f432fde644acaa215fc72dcdf300d5efaa85d350c",
            ),
            (
                "b1d0bad404bf35da785a64ca1ac54b2617211d2777696fbffaf208f746ae84f2",
                "a320425f77d1b5c2505a6b1b27382b37368ee640e3557c315416801243552f14",
                "1932a5270f335bed617d5b935c80aedb1a35bd9fc1e31acafd5372c30f5c1187",
            ),
            (
                "92a5b23c0b8a99e37d07df3fb9966917f5d06e02ddbd909c7e184371463e9fc9",
                "2e69929e00b5ab250f49c3fb1c12f252de4fed2c1db88387094a0f8c4c9ccd6c",
                "ae98736566d30ed0e9d2f4486a64bc95740d89c7db33f52121f8ea8f76ff0fc1",
            ),
            (
                "30d1dc7e5fc04c31219ab25a27ae00b50f6fd66622f6e9c913253d6511d1e662",
                "8f6d87f93d750e0efccda017d662a1b31a266e4a6f5993b15f5c1f07f74dd5cc",
                "8abae2d66361c879b900d204ad2cc4984fa2aa344dd7ddc46007329ac76c429c",
            ),
            (
                "8f94d394a8e8fd6b1bc2f3f49f5c47e385281d5c17e65324b0f62483e37e8793",
                "68789923a0cac2cd5a29172a475fe9e0fb14cd6adb5ad98a3fa70333e7afa230",
                "3c24da049451555d51a7014a37337aa4e12d41e485abccfa46b47dfb2af54b7a",
            ),
        ];
        let path = [H, 1 | H, 2 | H, 2 | H, 1_000_000_000 | H];
        let mut node = Node::master(&seed);
        for (depth, (key, chain, public)) in cases.iter().enumerate() {
            if depth > 0 {
                node = node.child(path[depth - 1]).unwrap();
            }
            assert_eq!(*node.key, hex32(key), "key at depth {depth}");
            assert_eq!(*node.chain, hex32(chain), "chain code at depth {depth}");
            let pk = SigningKey::from_bytes(&node.key).verifying_key().to_bytes();
            assert_eq!(pk, hex32(public), "public key at depth {depth}");
        }
    }

    #[test]
    fn unhardened_steps_are_refused() {
        let seed = [7u8; SEED_LEN];
        assert_eq!(
            SolKeypair::from_seed_path(&seed, &[44 | H, 501, H]).map(|k| k.address()),
            Err(KeyError::NotHardened)
        );
    }

    /// The test phrase's standard address and every restore candidate,
    /// against the separate implementation.
    #[test]
    fn the_test_phrase_matches_the_vectors() {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let seed = bip39::Mnemonic::parse(v["mnemonic"].as_str().unwrap())
            .unwrap()
            .to_seed("");
        let expected = v["candidates"].as_array().unwrap();
        assert_eq!(
            SolKeypair::from_seed(&seed).address().to_string(),
            expected[0]["address"].as_str().unwrap()
        );
        let got = restore_candidates(&seed, 3);
        assert_eq!(got.len(), expected.len());
        for (got, want) in got.iter().zip(expected) {
            assert_eq!(got.path, want["path"].as_str().unwrap(), "{}", got.label);
            assert_eq!(
                got.address.to_string(),
                want["address"].as_str().unwrap(),
                "{}",
                got.label
            );
            assert_eq!(
                hex::encode_lower(got.address.as_bytes()),
                want["public_key"].as_str().unwrap()
            );
        }
    }

    /// The number of accounts checked is bounded both ways.
    #[test]
    fn restore_accounts_are_bounded() {
        let seed = [5u8; SEED_LEN];
        // 0 counts as 1: the standard, the CLI path, Ledger 0, the
        // underived key; no further Phantom accounts.
        assert_eq!(restore_candidates(&seed, 0).len(), 4);
        // Past the bound: clamped (2 + 20 Ledger + 19 Phantom + 1).
        assert_eq!(
            restore_candidates(&seed, u32::MAX).len(),
            2 + 2 * MAX_RESTORE_ACCOUNTS as usize
        );
    }

    #[test]
    fn the_secret_is_never_printed() {
        let pair = SolKeypair::from_seed(&[9u8; SEED_LEN]);
        let shown = format!("{pair:?}");
        assert!(shown.starts_with("SolKeypair { address:"), "{shown}");
        let secret: String = pair
            .signing_key()
            .to_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(!shown.contains(&secret));
    }

    /// Lowercase hex, without a hex crate.
    mod hex {
        pub fn encode_lower(bytes: &[u8]) -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        }
    }
}
