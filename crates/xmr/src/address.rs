//! Monero addresses: the wallet's own (primary and subaddresses), made by
//! monero-oxide from the account's keys, and checking one before any money
//! moves to it (ADR 0059 #4, ADR 0098).
//!
//! Every piece of Monero cryptography here is monero-oxide's: the
//! subaddress keys (`ViewPair::subaddress`), Monero's base58 and its
//! checksum. The account's public spend key is curve25519-dalek's `b·G`,
//! decompressed through monero-oxide's public `CompressedPoint` (its review
//! of 0.2.0: the supported path, since its scalar-to-point helpers aren't
//! part of its API).
//!
//! monero-oxide's `Scalar` and `ViewPair` must never be formatted: its
//! `Scalar` derives `Debug` and would print a key. `XmrAccount` holds the
//! view pair and prints nothing of it.

use std::fmt;

use curve25519_dalek::edwards::EdwardsPoint;
use monero_ed25519::{CompressedPoint, Scalar as MoneroScalar};
use monero_wallet::address::{AddressType, MoneroAddress, Network, SubaddressIndex};
use monero_wallet::ViewPair;
use zeroize::Zeroizing;

use crate::keys::{KeyError, XmrKeys, SEED_LEN};
use crate::network::MoneroNetwork;

/// The longest text read as an address: a standard or subaddress is 95
/// characters, an integrated one 106. Longer input is refused before
/// base58 decoding (review of monero-oxide 0.2.0, Low).
const MAX_ADDRESS_CHARS: usize = 128;

fn library_network(network: MoneroNetwork) -> Network {
    match network {
        MoneroNetwork::Mainnet => Network::Mainnet,
        MoneroNetwork::Stagenet => Network::Stagenet,
        MoneroNetwork::Testnet => Network::Testnet,
    }
}

/// The account's addresses: its view pair (the public spend key and the
/// private view key), wiped when dropped, never printed.
pub struct XmrAccount {
    pair: ViewPair,
}

impl fmt::Debug for XmrAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("XmrAccount(..)")
    }
}

impl XmrAccount {
    /// The account `m/44'/128'/0'/0/0` of `seed` (ADR 0059 #1).
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Result<XmrAccount, KeyError> {
        XmrAccount::from_keys(&XmrKeys::from_seed(seed)?)
    }

    pub(crate) fn from_keys(keys: &XmrKeys) -> Result<XmrAccount, KeyError> {
        let spend = CompressedPoint::from(public_key_bytes(keys.spend()))
            .decompress()
            .ok_or(KeyError::Derivation)?;
        let view_bytes = Zeroizing::new(keys.view().to_bytes());
        // Wrapped as it is read (review of XMR stage 1, L1).
        let view = Zeroizing::new(
            MoneroScalar::read(&mut &view_bytes[..]).map_err(|_| KeyError::Derivation)?,
        );
        let pair = ViewPair::new(spend, view).map_err(|_| KeyError::Derivation)?;
        Ok(XmrAccount { pair })
    }

    /// The view pair, for the scanner.
    pub(crate) fn pair(&self) -> &ViewPair {
        &self.pair
    }

    /// The primary address (subaddress `(0, 0)`).
    pub fn primary_address(&self, network: MoneroNetwork) -> String {
        self.pair
            .legacy_address(library_network(network))
            .to_string()
    }

    /// Subaddress `(major, minor)`; `(0, 0)` is the primary address.
    pub fn subaddress(&self, network: MoneroNetwork, major: u32, minor: u32) -> String {
        match SubaddressIndex::new(major, minor) {
            Some(index) => self
                .pair
                .subaddress(library_network(network), index)
                .to_string(),
            None => self.primary_address(network),
        }
    }
}

/// The public key of a private one: `x·G`, compressed (curve25519-dalek).
fn public_key_bytes(secret: &curve25519_dalek::Scalar) -> [u8; 32] {
    EdwardsPoint::mul_base(secret).compress().to_bytes()
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("this is a Keystead (KSTD) address, not a Monero address")]
    KeysteadAddress,
    #[error("this Monero address is for another network")]
    WrongNetwork,
    #[error(
        "this kind of Monero address isn't one other Monero wallets use; ask for their usual \
         address"
    )]
    Unsupported,
    #[error("this is a Bitcoin, Litecoin or Dogecoin address, not a Monero address")]
    BitcoinFamilyAddress,
    #[error("this is an Ethereum (or USDC) address, not a Monero address")]
    EthereumAddress,
    #[error("this is a Solana address, not a Monero address")]
    SolanaAddress,
    #[error("not a valid Monero address (wrong characters, length or checksum)")]
    Invalid,
}

/// A Monero address checked for a network: standard, subaddress, or
/// integrated (with a payment id, as exchanges use).
#[derive(Clone, PartialEq, Eq)]
pub struct XmrAddress(MoneroAddress);

impl XmrAddress {
    pub(crate) fn inner(&self) -> &MoneroAddress {
        &self.0
    }

    pub fn is_subaddress(&self) -> bool {
        self.0.is_subaddress()
    }

    pub fn payment_id(&self) -> Option<[u8; 8]> {
        self.0.payment_id()
    }
}

impl fmt::Display for XmrAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Debug for XmrAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "XmrAddress({})", self.0)
    }
}

/// Parses `text` as a Monero address on `network`. Whitespace around it is
/// ignored. Monero's own address kinds only: monero-oxide's "featured"
/// addresses, which other wallets don't read, are refused.
pub fn parse_address(text: &str, network: MoneroNetwork) -> Result<XmrAddress, AddressError> {
    let text = text.trim();
    // First, so no decoding runs on long pasted text (review, L3); a KSTD
    // address is shorter than this.
    if text.is_empty() || text.len() > MAX_ADDRESS_CHARS {
        return Err(AddressError::Invalid);
    }
    if keystead_consensus::Network::ALL
        .iter()
        .any(|n| keystead_common_decode(n.params().hrp, text))
    {
        return Err(AddressError::KeysteadAddress);
    }
    let address = MoneroAddress::from_str_with_unchecked_network(text)
        .map_err(|_| other_chain(text).unwrap_or(AddressError::Invalid))?;
    if address.network() != library_network(network) {
        return Err(AddressError::WrongNetwork);
    }
    match address.kind() {
        AddressType::Legacy | AddressType::LegacyIntegrated(_) | AddressType::Subaddress => {
            Ok(XmrAddress(address))
        }
        AddressType::Featured { .. } => Err(AddressError::Unsupported),
    }
}

/// The version bytes of Bitcoin's, Litecoin's and Dogecoin's legacy
/// addresses (main and test networks): pay-to-key-hash and pay-to-script.
/// Another coin's base58 check (Tron's `T…`, say) isn't named as these.
const BITCOIN_FAMILY_VERSIONS: [u8; 9] = [
    0x00, 0x05, // Bitcoin
    0x6f, 0xc4, // Bitcoin, Litecoin and Dogecoin test networks
    0x30, 0x32, // Litecoin
    0x3a, // Litecoin's test network
    0x1e, 0x16, // Dogecoin
];

/// Whether `bytes` (25, from base58) are a legacy Bitcoin, Litecoin or
/// Dogecoin address: a version byte of theirs, and the last four bytes
/// the first four of the double SHA-256 of the rest (XMR review #9).
fn bitcoin_family_check(bytes: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    let Some((body, check)) = bytes.split_last_chunk::<4>() else {
        return false;
    };
    let hash = Sha256::digest(Sha256::digest(body));
    body.first()
        .is_some_and(|v| BITCOIN_FAMILY_VERSIONS.contains(v))
        && hash[..4] == check[..]
}

/// The chain a text that isn't a Monero address belongs to, if it is
/// plainly another coin's address: bech32 (Bitcoin, Litecoin), a 25-byte
/// base58 check with a Bitcoin-family version byte (Bitcoin, Litecoin,
/// Dogecoin legacy), `0x` and 40 hex digits (Ethereum, USDC), or a 32-byte
/// base58 key (Solana).
fn other_chain(text: &str) -> Option<AddressError> {
    if bech32::segwit::decode(text).is_ok() {
        return Some(AddressError::BitcoinFamilyAddress);
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        if hex.len() == 40 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(AddressError::EthereumAddress);
        }
    }
    if text.len() > 44 {
        return None;
    }
    let mut bytes = [0u8; 32];
    match bs58::decode(text).onto(&mut bytes) {
        Ok(25) if text.len() >= 26 && bitcoin_family_check(&bytes[..25]) => {
            Some(AddressError::BitcoinFamilyAddress)
        }
        Ok(32) if text.len() >= 32 => Some(AddressError::SolanaAddress),
        _ => None,
    }
}

/// Whether `text` is a KSTD address on the network with prefix `hrp`.
fn keystead_common_decode(hrp: &str, text: &str) -> bool {
    keystead_common::address::decode(hrp, text).is_ok()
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
        bip39::Mnemonic::parse(v["mnemonic"].as_str().unwrap())
            .unwrap()
            .to_seed("")
    }

    /// Every address in ADR 0059's vectors, for both phrases: the public
    /// keys, the primary address on all three networks, and subaddresses
    /// (0,1), (0,2) and (1,0) on mainnet and stagenet.
    #[test]
    fn matches_the_published_vectors() {
        for v in vectors() {
            let name = v["name"].as_str().unwrap();
            let keys = XmrKeys::from_seed(&seed_of(&v)).unwrap();
            assert_eq!(
                hex::encode(public_key_bytes(keys.spend())),
                v["public_spend_key"].as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                hex::encode(public_key_bytes(keys.view())),
                v["public_view_key"].as_str().unwrap(),
                "{name}"
            );
            let account = XmrAccount::from_keys(&keys).unwrap();
            for (field, net) in [
                ("address_mainnet", MoneroNetwork::Mainnet),
                ("address_stagenet", MoneroNetwork::Stagenet),
                ("address_testnet", MoneroNetwork::Testnet),
            ] {
                assert_eq!(
                    account.primary_address(net),
                    v[field].as_str().unwrap(),
                    "{name} {field}"
                );
                assert_eq!(account.subaddress(net, 0, 0), account.primary_address(net));
            }
            for (field, net) in [
                ("subaddresses_mainnet", MoneroNetwork::Mainnet),
                ("subaddresses_stagenet", MoneroNetwork::Stagenet),
            ] {
                for (index, want) in v[field].as_object().unwrap() {
                    let (major, minor) = index.split_once(',').unwrap();
                    let got =
                        account.subaddress(net, major.parse().unwrap(), minor.parse().unwrap());
                    assert_eq!(got, want.as_str().unwrap(), "{name} {field} {index}");
                }
            }
        }
    }

    #[test]
    fn addresses_read_back_and_other_networks_are_refused() {
        let v = &vectors()[0];
        let stage = v["address_stagenet"].as_str().unwrap();
        let parsed = parse_address(&format!(" {stage}\n"), MoneroNetwork::Stagenet).unwrap();
        assert_eq!(parsed.to_string(), stage);
        assert!(!parsed.is_subaddress());
        let sub = v["subaddresses_stagenet"]["0,1"].as_str().unwrap();
        assert!(parse_address(sub, MoneroNetwork::Stagenet)
            .unwrap()
            .is_subaddress());
        assert_eq!(
            parse_address(
                v["address_mainnet"].as_str().unwrap(),
                MoneroNetwork::Stagenet
            ),
            Err(AddressError::WrongNetwork)
        );
        assert_eq!(
            parse_address(stage, MoneroNetwork::Mainnet),
            Err(AddressError::WrongNetwork)
        );
    }

    #[test]
    fn typos_other_chains_and_long_text_are_refused() {
        let v = &vectors()[0];
        let stage = v["address_stagenet"].as_str().unwrap();
        // One character changed: the checksum fails.
        let mut typo: Vec<char> = stage.chars().collect();
        typo[50] = if typo[50] == 'a' { 'b' } else { 'a' };
        let typo: String = typo.into_iter().collect();
        // Other coins' addresses are named (XMR review survey, item 8).
        for (other, said) in [
            (
                "1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA",
                AddressError::BitcoinFamilyAddress,
            ),
            (
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
                AddressError::BitcoinFamilyAddress,
            ),
            (
                "ltc1qjmxnz78nmc8nq77wuxh25n2es7rzm5c2rkk4wh",
                AddressError::BitcoinFamilyAddress,
            ),
            (
                "DH5yaieqoZN36fDVciNyRueRGvGLR3mr7L",
                AddressError::BitcoinFamilyAddress,
            ),
            (
                "0x9858EfFD232B4033E47d90003D41EC34EcaEda94",
                AddressError::EthereumAddress,
            ),
            (
                "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk",
                AddressError::SolanaAddress,
            ),
        ] {
            assert_eq!(
                parse_address(other, MoneroNetwork::Stagenet),
                Err(said),
                "{other}"
            );
        }
        // A valid base58 check of another coin (Tron's version byte, 0x41:
        // a `T…` address) isn't called Bitcoin's, and nor is a Bitcoin
        // address with its checksum broken.
        let tron = {
            use sha2::{Digest, Sha256};
            let mut b = vec![0x41u8];
            b.extend_from_slice(&[0x5a; 20]);
            let check = Sha256::digest(Sha256::digest(&b));
            b.extend_from_slice(&check[..4]);
            bs58::encode(b).into_string()
        };
        assert!(tron.starts_with('T'), "{tron}");
        let broken = {
            let mut b = bs58::decode("1LqBGSKuX5yYUonjxT5qGfpUsXKYYWeabA")
                .into_vec()
                .unwrap();
            b[24] ^= 1;
            bs58::encode(b).into_string()
        };
        for bad in [
            tron.as_str(),
            broken.as_str(),
            typo.as_str(),
            "",
            &stage[..90],
            "0x9858",
            &"4".repeat(10_000),
        ] {
            assert_eq!(
                parse_address(bad, MoneroNetwork::Stagenet),
                Err(AddressError::Invalid),
                "{}",
                &bad[..bad.len().min(40)]
            );
        }
        for network in keystead_consensus::Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(
                parse_address(&kstd, MoneroNetwork::Stagenet),
                Err(AddressError::KeysteadAddress)
            );
        }
    }

    #[test]
    fn debug_never_shows_a_key() {
        let v = &vectors()[0];
        let account = XmrAccount::from_seed(&seed_of(v)).unwrap();
        assert_eq!(format!("{account:?}"), "XmrAccount(..)");
    }
}
