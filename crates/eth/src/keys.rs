//! Ethereum keys from the wallet's recovery seed (ADR 0098 #1).
//!
//! One recovery phrase covers every asset (ADR 0011). wallet-core turns the
//! BIP-39 phrase into its 64-byte seed; this module derives BIP-44's
//! Ethereum accounts `m/44'/60'/0'/0/i` by BIP-32 over secp256k1, so the
//! same 12 words restore ETH and USDC in MetaMask (account `i + 1` there).
//!
//! BIP-32 is the `bip32` crate over `k256` (RustCrypto), the same code that
//! derives KSTD's keys in wallet-core's `hd.rs`. The final private key is a
//! k256 `SigningKey`, wiped when dropped. The intermediate chain codes live
//! inside `bip32` and are not wiped: the same limit as `hd.rs`.

use bip32::{DerivationPath, XPrv};
use k256::ecdsa::SigningKey;
use sha3::{Digest, Keccak256};

use crate::address::EthAddress;

/// Length of a BIP-39 seed: what wallet-core's recovery phrase produces.
pub const SEED_LEN: usize = 64;

/// The highest account index derived: BIP-32's normal (unhardened) steps
/// end at `2^31 - 1`.
pub const MAX_ACCOUNT: u32 = 0x7FFF_FFFF;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum KeyError {
    #[error("there is no Ethereum account with that number")]
    NoSuchAccount,
    /// BIP-32 gives up on a step whose key would be out of range (odds about
    /// 1 in 2^127); the next account number works.
    #[error("that Ethereum account can't be derived; use the next one")]
    Derivation,
}

/// One Ethereum account's private key. Never printed, never serialized:
/// it signs inside this crate's callers in Rust and is wiped when dropped.
pub struct EthKey {
    signing: SigningKey,
}

impl std::fmt::Debug for EthKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EthKey({})", self.address())
    }
}

impl EthKey {
    /// MetaMask's first account, `m/44'/60'/0'/0/0`: the wallet's ETH and
    /// USDC address.
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Result<EthKey, KeyError> {
        EthKey::account(seed, 0)
    }

    /// Account `index`, `m/44'/60'/0'/0/index`.
    pub fn account(seed: &[u8; SEED_LEN], index: u32) -> Result<EthKey, KeyError> {
        if index > MAX_ACCOUNT {
            return Err(KeyError::NoSuchAccount);
        }
        let path: DerivationPath = format!("m/44'/60'/0'/0/{index}")
            .parse()
            .map_err(|_| KeyError::Derivation)?;
        let xprv = XPrv::derive_from_path(seed, &path).map_err(|_| KeyError::Derivation)?;
        Ok(EthKey {
            signing: xprv.private_key().clone(),
        })
    }

    /// The account's address: the last 20 bytes of the Keccak-256 hash of
    /// its uncompressed public key, without the leading `0x04`.
    pub fn address(&self) -> EthAddress {
        let point = self.signing.verifying_key().to_encoded_point(false);
        let hash = Keccak256::digest(&point.as_bytes()[1..]);
        let mut bytes = [0u8; 20];
        bytes.copy_from_slice(&hash[12..]);
        EthAddress::from_bytes(bytes)
    }

    /// The key that signs this account's transactions. Crate-private: only
    /// the signing code here reaches it.
    #[allow(dead_code)] // used by signing (stage 3)
    pub(crate) fn signing_key(&self) -> &SigningKey {
        &self.signing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        let text = include_str!("../../../tests/vectors/eth_bip44.json");
        serde_json::from_str(text).unwrap()
    }

    fn seed_of(phrase: &str) -> [u8; SEED_LEN] {
        bip39::Mnemonic::parse(phrase).unwrap().to_seed("")
    }

    #[test]
    fn matches_the_separate_implementation_and_metamask() {
        let v = vectors();
        let seed = seed_of(v["mnemonic"].as_str().unwrap());
        assert_eq!(hex::encode(seed), v["seed"].as_str().unwrap());
        for (i, account) in v["accounts"].as_array().unwrap().iter().enumerate() {
            let key = EthKey::account(&seed, i as u32).unwrap();
            assert_eq!(
                hex::encode(key.signing.to_bytes()),
                account["private_key"].as_str().unwrap(),
                "account {i}"
            );
            assert_eq!(
                hex::encode(key.signing.verifying_key().to_encoded_point(false)),
                account["public_key"].as_str().unwrap(),
                "account {i}"
            );
            assert_eq!(
                key.address().to_string(),
                account["address"].as_str().unwrap(),
                "account {i}"
            );
        }
        // MetaMask's first account for the BIP-39 test phrase.
        assert_eq!(
            EthKey::from_seed(&seed).unwrap().address().to_string(),
            "0x9858EfFD232B4033E47d90003D41EC34EcaEda94"
        );
    }

    #[test]
    fn hardened_account_numbers_are_refused() {
        let seed = [7u8; SEED_LEN];
        assert!(EthKey::account(&seed, MAX_ACCOUNT).is_ok());
        assert_eq!(
            EthKey::account(&seed, MAX_ACCOUNT + 1).unwrap_err(),
            KeyError::NoSuchAccount
        );
    }

    #[test]
    fn debug_never_shows_the_key() {
        let v = vectors();
        let seed = seed_of(v["mnemonic"].as_str().unwrap());
        let shown = format!("{:?}", EthKey::from_seed(&seed).unwrap());
        assert_eq!(shown, "EthKey(0x9858EfFD232B4033E47d90003D41EC34EcaEda94)");
        let secret = v["accounts"][0]["private_key"].as_str().unwrap();
        assert!(!shown.to_lowercase().contains(&secret[..16]));
    }
}
