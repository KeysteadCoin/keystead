//! The wallet's finality key (`docs/spec/finality.md` §1): one BLS key per
//! account, separate from every secp256k1 key, derived from the recovery
//! seed by EIP-2333 at EIP-2334's signing path `m/12381/<coin>/<account>/0/0`,
//! so the recovery words bring it back. The coin is the wallet's own
//! (`hd::coin_type`), never Ethereum's 3600, so the same words never give an
//! Ethereum validator's key. Derivation and signing are `blst`'s; nothing
//! here is our own cryptography. The key is wiped when dropped, and never
//! leaves the wallet.

use blst::min_pk::SecretKey;
use keystead_common::Hash256;
use keystead_consensus::bls::{sign, FfgKey, FfgSig};

/// EIP-2334's purpose for BLS12-381 keys.
const PURPOSE: u32 = 12381;

/// One account's finality key. `blst` zeroes it when dropped.
pub struct FinalityKey(SecretKey);

// Not derived: keys stay out of logs.
impl std::fmt::Debug for FinalityKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FinalityKey(..)")
    }
}

impl FinalityKey {
    /// The key at `m/12381/<coin>/<account>/0/0` from `seed` (BIP-39's
    /// 64-byte seed). `None` only for a seed shorter than EIP-2333's 32
    /// bytes, which a recovery phrase never gives.
    pub fn derive(seed: &[u8], coin: u32, account: u32) -> Option<Self> {
        let master = SecretKey::derive_master_eip2333(seed).ok()?;
        let key = [PURPOSE, coin, account, 0, 0]
            .iter()
            .fold(master, |key, &index| key.derive_child_eip2333(index));
        Some(FinalityKey(key))
    }

    pub fn public_key(&self) -> FfgKey {
        sign::public(&self.0)
    }

    /// The signature over a finality signing root (`bls::signing_root`).
    /// Signing protection (never a double or surround vote) is the
    /// caller's: this signs whatever it is given.
    pub fn sign(&self, root: &Hash256) -> FfgSig {
        sign::sign(&self.0, root)
    }

    /// The key's proof of possession (IETF `PopProve`).
    pub fn proof_of_possession(&self) -> FfgSig {
        sign::pop(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::bls::{pop_verify, signing_root, verify};

    fn hex32(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// EIP-2333's published test cases 0 and 1: `derive_master_SK` and one
    /// `derive_child_SK` step, as `blst` computes them.
    #[test]
    fn eip_2333_test_vectors() {
        let cases = [
            (
                "c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e53495531f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04",
                "0d7359d57963ab8fbbde1852dcf553fedbc31f464d80ee7d40ae683122b45070",
                0u32,
                "2d18bd6c14e6d15bf8b5085c9b74f3daae3b03cc2014770a599d8c1539e50f8e",
            ),
            (
                "3141592653589793238462643383279502884197169399375105820974944592",
                "41c9e07822b092a93fd6797396338c3ada4170cc81829fdfce6b5d34bd5e7ec7",
                3_141_592_653,
                "384843fad5f3d777ea39de3e47a8f999ae91f89e42bffa993d91d9782d152a0f",
            ),
        ];
        for (seed, master, index, child) in cases {
            let m = SecretKey::derive_master_eip2333(&hex32(seed)).unwrap();
            assert_eq!(m.to_bytes().to_vec(), hex32(master));
            assert_eq!(
                m.derive_child_eip2333(index).to_bytes().to_vec(),
                hex32(child)
            );
        }
    }

    /// EIP-2333 case 0's seed is BIP-39's for these words and passphrase,
    /// so the whole phrase-to-key stack is pinned.
    #[test]
    fn the_seed_of_case_0_is_bip39s() {
        let mnemonic = bip39::Mnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        assert_eq!(
            hex::encode(mnemonic.to_seed("TREZOR")),
            "c55257c360c07c72029aebc1b53c05ed0362ada38ead3e3e9efa3708e53495531f09a6987599d18264c1e1c92f2cf141630c7a3c4ab7c81b2f001698e7463b04"
        );
    }

    #[test]
    fn keys_differ_by_account_and_coin_and_sign_for_themselves() {
        let seed = [7u8; 64];
        let a = FinalityKey::derive(&seed, 1, 0).unwrap();
        let b = FinalityKey::derive(&seed, 1, 1).unwrap();
        let mainnet = FinalityKey::derive(&seed, 0x4B53_5444, 0).unwrap();
        let ethereum = FinalityKey::derive(&seed, 3600, 0).unwrap();
        let keys = [
            a.public_key(),
            b.public_key(),
            mainnet.public_key(),
            ethereum.public_key(),
        ];
        for (i, x) in keys.iter().enumerate() {
            for y in &keys[i + 1..] {
                assert_ne!(x, y);
            }
        }
        // The same seed and path give the same key.
        assert_eq!(
            FinalityKey::derive(&seed, 1, 0).unwrap().public_key(),
            keys[0]
        );
        let root = signing_root("vote", *b"KSTR", &Hash256([1; 32]), 1, b"data");
        assert!(verify(&keys[0], &root, &a.sign(&root)));
        assert!(!verify(&keys[1], &root, &a.sign(&root)));
        assert!(pop_verify(&keys[0], &a.proof_of_possession()));
        assert!(FinalityKey::derive(&[0u8; 16], 1, 0).is_none());
        assert_eq!(format!("{a:?}"), "FinalityKey(..)");
    }
}
