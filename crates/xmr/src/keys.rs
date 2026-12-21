//! Monero keys from the wallet's recovery seed (ADR 0059 #1, #2, #7).
//!
//! Cake Wallet's BIP-39 scheme, so the same 12 words restore XMR in Cake
//! (and the scheme Ledger and Trezor use for Monero):
//! - `k`: the BIP-32 secp256k1 private key at `m/44'/128'/0'/0/0`, its 32
//!   bytes as serialised;
//! - the private spend key `b = sc_reduce32(k)`: those bytes read as a
//!   little-endian integer, reduced mod `l`;
//! - the private view key `a = sc_reduce32(Keccak-256(b))`.
//!
//! This composition is ADR 0059 #7's one approved exception to "no Monero
//! cryptography of our own": `sc_reduce32` is curve25519-dalek's
//! `Scalar::from_bytes_mod_order`, Keccak-256 is RustCrypto's. Everything
//! else (public keys, addresses, subaddresses, scanning, signing) comes
//! from monero-oxide.
//!
//! `k` and every public key on the path at or above `m/44'/128'/0'` are
//! never exported (ADR 0059 #8): `k` is wiped as soon as `b` is made. The
//! private view key never leaves the device and never crosses Tauri IPC
//! (ADR 0059 #6): nothing here prints, serialises or returns it as bytes
//! outside this crate.

use bip32::{DerivationPath, XPrv};
use curve25519_dalek::scalar::Scalar;
use sha3::{Digest, Keccak256};
use zeroize::{Zeroize, Zeroizing};

/// Length of a BIP-39 seed: what wallet-core's recovery phrase produces.
pub const SEED_LEN: usize = 64;

/// `m/44'/128'/0'/0/0`: BIP-44 account 0 only (ADR 0059 #2), the same on
/// every Monero network (#3).
const PATH: &str = "m/44'/128'/0'/0/0";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyError {
    /// BIP-32 gives up on a step whose key would be out of range (odds about
    /// 1 in 2^127).
    #[error("the Monero keys couldn't be derived from the recovery phrase")]
    Derivation,
}

/// The account's private spend and view keys, wiped when dropped.
pub struct XmrKeys {
    spend: Scalar,
    view: Scalar,
}

impl Drop for XmrKeys {
    fn drop(&mut self) {
        self.spend.zeroize();
        self.view.zeroize();
    }
}

impl std::fmt::Debug for XmrKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("XmrKeys(..)")
    }
}

impl XmrKeys {
    /// The account `m/44'/128'/0'/0/0` of `seed`.
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Result<XmrKeys, KeyError> {
        let path: DerivationPath = PATH.parse().map_err(|_| KeyError::Derivation)?;
        let xprv = XPrv::derive_from_path(seed, &path).map_err(|_| KeyError::Derivation)?;
        // `k` as serialised (big-endian), then read little-endian by
        // `from_bytes_mod_order`: exactly Cake's `sc_reduce32(k)`.
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&xprv.private_key().to_bytes());
        // Built in place, so the keys' final home is the only one this code
        // makes (review of XMR stage 1, L1; Rust's moves of `Copy` scalars
        // can still leave stack copies it can't reach).
        let mut keys = XmrKeys {
            spend: Scalar::ZERO,
            view: Scalar::ZERO,
        };
        keys.spend = Scalar::from_bytes_mod_order(*k);
        let mut hash = Zeroizing::new([0u8; 32]);
        let mut hasher = Keccak256::new();
        hasher.update(keys.spend.as_bytes());
        hasher.finalize_into((&mut *hash).into());
        keys.view = Scalar::from_bytes_mod_order(*hash);
        Ok(keys)
    }

    /// The private spend key. Crate-private: only this crate's signing and
    /// address code reaches it. Never format it: curve25519-dalek's
    /// `Scalar` derives `Debug` and would print the key.
    #[allow(dead_code)] // used by addresses and signing (next stages)
    pub(crate) fn spend(&self) -> &Scalar {
        &self.spend
    }

    /// The 25-word Monero seed of the spend key (English, with its
    /// checksum word): what every Monero wallet restores from (ADR 0059,
    /// "Export and restore"), encoded by monero-oxide's `monero-seed`
    /// (third_party/). As secret as the spend key: shown only by the
    /// export's flow.
    pub fn monero_words(&self) -> Result<Zeroizing<String>, KeyError> {
        let bytes = Zeroizing::new(self.spend.to_bytes());
        monero_seed::Seed::from_entropy(monero_seed::Language::English, bytes)
            .map(|seed| seed.to_string())
            // A spend key is always a reduced scalar; never reached.
            .ok_or(KeyError::Derivation)
    }

    /// The private keys as Monero wallets' "restore from keys" takes them:
    /// 64 hex characters each, spend then view. As secret as the seed.
    pub fn key_hex(&self) -> (Zeroizing<String>, Zeroizing<String>) {
        let hex = |s: &Scalar| {
            let bytes = Zeroizing::new(s.to_bytes());
            let mut out = Zeroizing::new(String::with_capacity(64));
            for b in bytes.iter() {
                out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
                out.push(char::from_digit(u32::from(b & 0x0f), 16).unwrap_or('0'));
            }
            out
        };
        (hex(&self.spend), hex(&self.view))
    }

    /// The private view key. Crate-private, never across IPC (ADR 0059
    /// #6). Never format it (as `spend`).
    #[allow(dead_code)] // used by addresses and scanning (next stages)
    pub(crate) fn view(&self) -> &Scalar {
        &self.view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> Vec<serde_json::Value> {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/vectors/xmr_derivation.json"))
                .unwrap();
        v["vectors"].as_array().unwrap().clone()
    }

    fn seed_of(v: &serde_json::Value) -> [u8; SEED_LEN] {
        let seed = bip39::Mnemonic::parse(v["mnemonic"].as_str().unwrap())
            .unwrap()
            .to_seed("");
        assert_eq!(hex::encode(seed), v["bip39_seed"].as_str().unwrap());
        seed
    }

    /// Both published phrases (ADR 0059's vectors, checked against Ledger's,
    /// Trezor's, Cake's and Monero's own tests by the generator).
    #[test]
    fn matches_the_published_vectors() {
        for v in vectors() {
            let name = v["name"].as_str().unwrap();
            assert_eq!(v["path"].as_str().unwrap(), PATH, "{name}");
            let seed = seed_of(&v);
            let path: DerivationPath = PATH.parse().unwrap();
            let k = XPrv::derive_from_path(seed, &path).unwrap();
            assert_eq!(
                hex::encode(k.private_key().to_bytes()),
                v["node_private_key"].as_str().unwrap(),
                "{name}"
            );
            let keys = XmrKeys::from_seed(&seed).unwrap();
            assert_eq!(
                hex::encode(keys.spend().as_bytes()),
                v["private_spend_key"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                hex::encode(keys.view().as_bytes()),
                v["private_view_key"].as_str().unwrap(),
                "{name}"
            );
        }
    }

    /// The 25 words of both published phrases (Cake's and Monero's own
    /// tests pin them, through the generator), and the keys as hex; the
    /// words read back to the same spend key; monero-seed's own English
    /// vector.
    #[test]
    fn the_25_words_match_the_vectors() {
        for v in vectors() {
            let name = v["name"].as_str().unwrap();
            let keys = XmrKeys::from_seed(&seed_of(&v)).unwrap();
            let words = keys.monero_words().unwrap();
            assert_eq!(
                words.as_str(),
                v["monero_mnemonic_25"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(words.split(' ').count(), 25);
            let (spend, view) = keys.key_hex();
            assert_eq!(spend.as_str(), v["private_spend_key"].as_str().unwrap());
            assert_eq!(view.as_str(), v["private_view_key"].as_str().unwrap());
            let back = monero_seed::Seed::from_string(monero_seed::Language::English, words)
                .unwrap()
                .entropy();
            assert_eq!(hex::encode(*back), v["private_spend_key"].as_str().unwrap());
        }
        let theirs = "washing thirsty occur lectures tuesday fainted toxic adapt abnormal memoir \
                      nylon mostly building shrugged online ember northern ruby woes dauntless \
                      boil family illness inroads northern";
        let entropy = monero_seed::Seed::from_string(
            monero_seed::Language::English,
            Zeroizing::new(theirs.to_string()),
        )
        .unwrap()
        .entropy();
        assert_eq!(
            hex::encode(*entropy),
            "c0af65c0dd837e666b9d0dfed62745f4df35aed7ea619b2798a709f0fe545403"
        );
        // A changed checksum word is refused.
        let wrong = theirs.replace("inroads northern", "inroads washing");
        assert!(monero_seed::Seed::from_string(
            monero_seed::Language::English,
            Zeroizing::new(wrong)
        )
        .is_err());
    }

    /// Words that decode past `u32::MAX` are refused, not a panic (the
    /// patch to monero-seed, third_party/README.md; review, M1).
    #[test]
    fn hostile_words_are_refused_not_a_panic() {
        let mut words = vec!["abbey"; 24];
        words[1] = "abducts";
        let parsed = monero_seed::Seed::from_string(
            monero_seed::Language::English,
            Zeroizing::new(words.join(" ")),
        );
        assert!(parsed.is_err());
    }

    #[test]
    fn debug_never_shows_a_key() {
        let v = &vectors()[0];
        let keys = XmrKeys::from_seed(&seed_of(v)).unwrap();
        let shown = format!("{keys:?}");
        assert_eq!(shown, "XmrKeys(..)");
        for field in ["private_spend_key", "private_view_key"] {
            let secret = v[field].as_str().unwrap();
            assert!(!shown.contains(&secret[..16]));
        }
    }
}
