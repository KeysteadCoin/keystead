//! Dogecoin's keys, network and addresses (ADR 0098 #9-#12; phase 8,
//! DOGE stage 1).
//!
//! Dogecoin is Bitcoin's transaction format without SegWit, so rust-bitcoin
//! builds its scripts; only how an address is written differs (Dogecoin's
//! base58 version bytes), and the keys follow BIP-44 rather than BIP84:
//! `m/44'/3'/0'/{0,1}/i`, pay-to-pubkey-hash with compressed keys, as
//! Dogecoin Core, Trust Wallet and the other BIP-44 Dogecoin wallets derive
//! them, so the same 12 words restore DOGE there.
//!
//! **The same keys on every network** (ADR 0098, "Keys on every network"):
//! SLIP-44's test coin type 1 would give the very keys KSTD uses on its
//! test networks (`m/44'/1'/0'/0/i`), so DOGE keeps coin type 3, as ETH and
//! SOL keep theirs. A test address is then the same key as the mainnet one,
//! written with the test network's version byte.
//!
//! How Dogecoin syncs is not settled (ADR 0098, DOGE): no keyless public
//! source serves its test network.

use bitcoin::bip32::{ChainCode, ChildNumber, DerivationPath, Fingerprint, Xpriv, Xpub};
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::Secp256k1;
use bitcoin::{base58, CompressedPublicKey, NetworkKind, PubkeyHash, ScriptBuf, ScriptHash};
use keystead_consensus::Network;

use crate::keys::{KeyError, SEED_LEN};

/// BIP-44 purpose, Dogecoin's SLIP-44 coin type, and the one account used.
const PURPOSE: u32 = 44;
const COIN_TYPE: u32 = 3;
const ACCOUNT: u32 = 0;

/// A Dogecoin network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DogecoinNetwork {
    Mainnet,
    Testnet,
    Regtest,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DogeNetworkError {
    #[error("DOGE works on test networks only until its security review")]
    NotOnMainnetYet,
}

impl DogecoinNetwork {
    /// The Dogecoin network a Keystead network uses. Mainnet is refused
    /// until DOGE's review (ADR 0098, stage 6). Regtest uses Dogecoin's
    /// testnet too: a local Dogecoin node would be one more thing to run
    /// (as ETH uses Sepolia on regtest).
    pub fn for_keystead(network: Network) -> Result<Self, DogeNetworkError> {
        match network {
            Network::Mainnet => Err(DogeNetworkError::NotOnMainnetYet),
            Network::Testnet | Network::Regtest => Ok(DogecoinNetwork::Testnet),
        }
    }

    /// Base58 version bytes: pay-to-pubkey-hash and pay-to-script-hash
    /// (Dogecoin Core's chainparams: `D` and `9`/`A` on mainnet; `n` and
    /// `2` on testnet; `m`/`n` and `2` on regtest). The test networks'
    /// script-hash byte (196, `2`) is Bitcoin testnet's too, and regtest's
    /// pubkey-hash byte (111) as well, so those can't be told apart from
    /// Bitcoin's test addresses: test coins only.
    fn base58_versions(self) -> (u8, u8) {
        match self {
            DogecoinNetwork::Mainnet => (0x1e, 0x16),
            DogecoinNetwork::Testnet => (0x71, 0xc4),
            DogecoinNetwork::Regtest => (0x6f, 0xc4),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DogeAddressError {
    #[error("this is a Keystead (KSTD) address, not a Dogecoin address")]
    KeysteadAddress,
    #[error("this is a Bitcoin address, not a Dogecoin address")]
    BitcoinAddress,
    #[error("this is a Litecoin address, not a Dogecoin address")]
    LitecoinAddress,
    #[error("this is an Ethereum address, not a Dogecoin address")]
    EthereumAddress,
    #[error("this Dogecoin address is for another network")]
    WrongNetwork,
    #[error(
        "this test-network address starting with 2 could be Bitcoin's or Litecoin's as well as \
         Dogecoin's, so it isn't taken here; use the person's Dogecoin address starting with n"
    )]
    AmbiguousTestAddress,
    #[error("not a valid Dogecoin address (wrong format or checksum)")]
    Invalid,
}

/// The address of `script` on `network`. `None` for a script with no
/// Dogecoin address (Dogecoin has no SegWit).
pub fn doge_address(script: &ScriptBuf, network: DogecoinNetwork) -> Option<String> {
    let (p2pkh, p2sh) = network.base58_versions();
    let mut data = Vec::with_capacity(21);
    if script.is_p2pkh() {
        data.push(p2pkh);
        data.extend_from_slice(&script.as_bytes()[3..23]);
    } else if script.is_p2sh() {
        data.push(p2sh);
        data.extend_from_slice(&script.as_bytes()[2..22]);
    } else {
        return None;
    }
    Some(base58::encode_check(&data))
}

/// Parses `text` as a Dogecoin address on `network` and returns the output
/// script it pays. Whitespace around it is ignored; another chain's
/// address, another Dogecoin network's, or a typo is refused, each with
/// its own reason (multi-asset-wallet.md: refuse cross-chain sends).
pub fn parse_doge_address(
    text: &str,
    network: DogecoinNetwork,
) -> Result<ScriptBuf, DogeAddressError> {
    let text = text.trim();
    if Network::ALL
        .iter()
        .any(|n| keystead_common::address::decode(n.params().hrp, text).is_ok())
    {
        return Err(DogeAddressError::KeysteadAddress);
    }
    if text.to_ascii_lowercase().starts_with("0x") {
        return Err(DogeAddressError::EthereumAddress);
    }
    if let Ok((hrp, _, _)) = bitcoin::bech32::segwit::decode(text) {
        let hrp = hrp.to_lowercase();
        return Err(if ["ltc", "tltc", "rltc"].contains(&hrp.as_str()) {
            DogeAddressError::LitecoinAddress
        } else if ["bc", "tb", "bcrt"].contains(&hrp.as_str()) {
            DogeAddressError::BitcoinAddress
        } else {
            DogeAddressError::Invalid
        });
    }
    // A base58check address of 21 bytes is at most 35 characters; base58
    // decoding is quadratic, so long input is refused before it (review of
    // DOGE stage 1, L3; rust-bitcoin's own parser caps it too).
    if text.len() > 64 {
        return Err(DogeAddressError::Invalid);
    }
    let data = base58::decode_check(text).map_err(|_| DogeAddressError::Invalid)?;
    let (version, hash) = match data.as_slice() {
        [version, hash @ ..] if hash.len() == 20 => (*version, hash),
        _ => return Err(DogeAddressError::Invalid),
    };
    let (p2pkh, p2sh) = network.base58_versions();
    if version == p2pkh {
        let hash = PubkeyHash::from_slice(hash).map_err(|_| DogeAddressError::Invalid)?;
        return Ok(ScriptBuf::new_p2pkh(&hash));
    }
    if version == p2sh {
        // On the test networks this byte (196) is Bitcoin's and Litecoin's
        // test script-hash byte too: refused rather than risk paying the
        // wrong chain (review of DOGE stage 1, M1). Mainnet's is Dogecoin's
        // own.
        if network != DogecoinNetwork::Mainnet {
            return Err(DogeAddressError::AmbiguousTestAddress);
        }
        let hash = ScriptHash::from_slice(hash).map_err(|_| DogeAddressError::Invalid)?;
        return Ok(ScriptBuf::new_p2sh(&hash));
    }
    // Dogecoin's regtest bytes are Bitcoin testnet's, so they count as
    // Dogecoin's only when regtest itself is asked for (review, L2).
    let networks: &[DogecoinNetwork] = if network == DogecoinNetwork::Regtest {
        &[
            DogecoinNetwork::Mainnet,
            DogecoinNetwork::Testnet,
            DogecoinNetwork::Regtest,
        ]
    } else {
        &[DogecoinNetwork::Mainnet, DogecoinNetwork::Testnet]
    };
    let any_doge = networks.iter().any(|n| {
        let (pkh, sh) = n.base58_versions();
        version == pkh || version == sh
    });
    if any_doge {
        return Err(DogeAddressError::WrongNetwork);
    }
    Err(match version {
        // Bitcoin's `1...` and `3...`, and its test `m...`/`n...`.
        0x00 | 0x05 | 0x6f => DogeAddressError::BitcoinAddress,
        // Litecoin's `L...` and `M...`, and its test `Q...`.
        0x30 | 0x32 | 0x3a => DogeAddressError::LitecoinAddress,
        _ => DogeAddressError::Invalid,
    })
}

/// An extended private key that wipes its secret and chain code on drop
/// (as `keys.rs`'s; `Xpriv` is `Copy`, so copies inside the library can't
/// be reached).
struct SecretXpriv(Xpriv);

impl Drop for SecretXpriv {
    fn drop(&mut self) {
        self.0.private_key.non_secure_erase();
        self.0.chain_code = ChainCode::from([0u8; 32]);
    }
}

/// The Dogecoin account `m/44'/3'/0'`: its public key only, so nothing
/// built from it can spend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DogeAccount {
    master_fingerprint: Fingerprint,
    xpub: Xpub,
}

/// Which of the account's two chains: addresses given out, or change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DogeChain {
    Receive,
    Change,
}

impl DogeAccount {
    pub fn account_path() -> DerivationPath {
        DerivationPath::from(vec![
            ChildNumber::Hardened { index: PURPOSE },
            ChildNumber::Hardened { index: COIN_TYPE },
            ChildNumber::Hardened { index: ACCOUNT },
        ])
    }

    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Result<Self, KeyError> {
        let secp = Secp256k1::signing_only();
        // The network kind only names the xpub's version bytes, which are
        // never shown; the keys are the same either way.
        let master = SecretXpriv(
            Xpriv::new_master(NetworkKind::Main, seed).map_err(|_| KeyError::Derivation)?,
        );
        let master_fingerprint = master.0.fingerprint(&secp);
        let account = SecretXpriv(
            master
                .0
                .derive_priv(&secp, &Self::account_path())
                .map_err(|_| KeyError::Derivation)?,
        );
        Ok(DogeAccount {
            master_fingerprint,
            xpub: Xpub::from_priv(&secp, &account.0),
        })
    }

    pub fn master_fingerprint(&self) -> Fingerprint {
        self.master_fingerprint
    }

    /// The public key at `chain`/`index` (a normal step: `index` below
    /// 2^31).
    pub fn public_key(
        &self,
        chain: DogeChain,
        index: u32,
    ) -> Result<CompressedPublicKey, KeyError> {
        let secp = Secp256k1::verification_only();
        let chain = match chain {
            DogeChain::Receive => 0,
            DogeChain::Change => 1,
        };
        let path = [
            ChildNumber::from_normal_idx(chain).map_err(|_| KeyError::Derivation)?,
            ChildNumber::from_normal_idx(index).map_err(|_| KeyError::Derivation)?,
        ];
        let key = self
            .xpub
            .derive_pub(&secp, &path)
            .map_err(|_| KeyError::Derivation)?;
        Ok(CompressedPublicKey(key.public_key))
    }

    /// The pay-to-pubkey-hash script at `chain`/`index`.
    pub fn script(&self, chain: DogeChain, index: u32) -> Result<ScriptBuf, KeyError> {
        let key = self.public_key(chain, index)?;
        Ok(ScriptBuf::new_p2pkh(&key.pubkey_hash()))
    }

    /// The address at `chain`/`index` on `network`.
    pub fn address(
        &self,
        chain: DogeChain,
        index: u32,
        network: DogecoinNetwork,
    ) -> Result<String, KeyError> {
        let script = self.script(chain, index)?;
        // A P2PKH script always has an address.
        doge_address(&script, network).ok_or(KeyError::Derivation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../../tests/vectors/doge_bip44.json")).unwrap()
    }

    fn seed() -> [u8; SEED_LEN] {
        let phrase = vectors()["mnemonic"].as_str().unwrap().to_string();
        bip39::Mnemonic::parse(phrase).unwrap().to_seed("")
    }

    #[test]
    fn matches_the_separate_implementation_and_dogecoin_wallets() {
        let account = DogeAccount::from_seed(&seed()).unwrap();
        for v in vectors()["accounts"].as_array().unwrap() {
            let path = v["path"].as_str().unwrap();
            let parts: Vec<&str> = path.split('/').collect();
            let chain = match parts[4] {
                "0" => DogeChain::Receive,
                _ => DogeChain::Change,
            };
            let index: u32 = parts[5].parse().unwrap();
            let key = account.public_key(chain, index).unwrap();
            assert_eq!(key.to_string(), v["public_key"].as_str().unwrap(), "{path}");
            for (name, net) in [
                ("mainnet", DogecoinNetwork::Mainnet),
                ("testnet", DogecoinNetwork::Testnet),
                ("regtest", DogecoinNetwork::Regtest),
            ] {
                assert_eq!(
                    account.address(chain, index, net).unwrap(),
                    v["addresses"][name].as_str().unwrap(),
                    "{path} {name}"
                );
            }
        }
        // Trust Wallet's (and other BIP-44 Dogecoin wallets') first address
        // for the BIP-39 test phrase.
        assert_eq!(
            account
                .address(DogeChain::Receive, 0, DogecoinNetwork::Mainnet)
                .unwrap(),
            "DBus3bamQjgJULBJtYXpEzDWQRwF5iwxgC"
        );
    }

    #[test]
    fn addresses_read_back_to_their_scripts() {
        let account = DogeAccount::from_seed(&seed()).unwrap();
        for net in [
            DogecoinNetwork::Mainnet,
            DogecoinNetwork::Testnet,
            DogecoinNetwork::Regtest,
        ] {
            let text = account.address(DogeChain::Receive, 1, net).unwrap();
            assert_eq!(
                parse_doge_address(&format!(" {text}\n"), net).unwrap(),
                account.script(DogeChain::Receive, 1).unwrap()
            );
        }
        // A pay-to-script-hash address too (mainnet `A...`/`9...`).
        let p2sh = ScriptBuf::new_p2sh(&ScriptHash::from_byte_array([7; 20]));
        let text = doge_address(&p2sh, DogecoinNetwork::Mainnet).unwrap();
        assert_eq!(
            parse_doge_address(&text, DogecoinNetwork::Mainnet),
            Ok(p2sh)
        );
    }

    #[test]
    fn other_chains_networks_and_typos_are_refused() {
        let account = DogeAccount::from_seed(&seed()).unwrap();
        let main = account
            .address(DogeChain::Receive, 0, DogecoinNetwork::Mainnet)
            .unwrap();
        assert_eq!(
            parse_doge_address(&main, DogecoinNetwork::Testnet),
            Err(DogeAddressError::WrongNetwork)
        );
        let test = account
            .address(DogeChain::Receive, 0, DogecoinNetwork::Testnet)
            .unwrap();
        assert_eq!(
            parse_doge_address(&test, DogecoinNetwork::Mainnet),
            Err(DogeAddressError::WrongNetwork)
        );
        for network in Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(
                parse_doge_address(&kstd, DogecoinNetwork::Mainnet),
                Err(DogeAddressError::KeysteadAddress)
            );
        }
        for (text, want) in [
            (
                "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA",
                DogeAddressError::BitcoinAddress,
            ),
            (
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
                DogeAddressError::BitcoinAddress,
            ),
            (
                "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh",
                DogeAddressError::LitecoinAddress,
            ),
            (
                "0x9858EfFD232B4033E47d90003D41EC34EcaEda94",
                DogeAddressError::EthereumAddress,
            ),
            ("", DogeAddressError::Invalid),
            // One character changed: the checksum fails.
            (
                "DBus3bamQjgJULBJtYXpEzDWQRwF5iwxgD",
                DogeAddressError::Invalid,
            ),
            (
                "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk",
                DogeAddressError::Invalid,
            ),
        ] {
            assert_eq!(
                parse_doge_address(text, DogecoinNetwork::Mainnet),
                Err(want),
                "{text}"
            );
        }
        // A Litecoin `L...` address (version 0x30).
        let ltc = base58::encode_check(&[&[0x30u8][..], &[1u8; 20][..]].concat());
        assert_eq!(
            parse_doge_address(&ltc, DogecoinNetwork::Mainnet),
            Err(DogeAddressError::LitecoinAddress)
        );
    }

    #[test]
    fn test_networks_refuse_what_other_chains_share() {
        // A `2...` script address: Bitcoin's and Litecoin's test networks
        // use the same byte.
        let p2sh = ScriptBuf::new_p2sh(&ScriptHash::from_byte_array([7; 20]));
        let two = doge_address(&p2sh, DogecoinNetwork::Testnet).unwrap();
        assert!(two.starts_with('2'));
        assert_eq!(
            parse_doge_address(&two, DogecoinNetwork::Testnet),
            Err(DogeAddressError::AmbiguousTestAddress)
        );
        // Bitcoin testnet's `m...` (version 111) is Bitcoin's, not
        // "another Dogecoin network", on Dogecoin's testnet.
        let m = base58::encode_check(&[&[0x6fu8][..], &[1u8; 20][..]].concat());
        assert_eq!(
            parse_doge_address(&m, DogecoinNetwork::Testnet),
            Err(DogeAddressError::BitcoinAddress)
        );
        // Long pasted text is refused before decoding.
        assert_eq!(
            parse_doge_address(&"1".repeat(10_000), DogecoinNetwork::Mainnet),
            Err(DogeAddressError::Invalid)
        );
    }

    #[test]
    fn mainnet_is_refused_until_the_review() {
        assert_eq!(
            DogecoinNetwork::for_keystead(Network::Mainnet),
            Err(DogeNetworkError::NotOnMainnetYet)
        );
        assert_eq!(
            DogecoinNetwork::for_keystead(Network::Testnet),
            Ok(DogecoinNetwork::Testnet)
        );
        assert_eq!(
            DogecoinNetwork::for_keystead(Network::Regtest),
            Ok(DogecoinNetwork::Testnet)
        );
    }
}
