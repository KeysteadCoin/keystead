//! Checking a Bitcoin address before any money moves to it.
//!
//! Every address is parsed with its checksum and must belong to this
//! wallet's Bitcoin network. A Keystead address pasted into the BTC send
//! screen gets its own error, so the app can say plainly what went wrong
//! (multi-asset-wallet.md: validate every address per chain, refuse
//! cross-chain sends).

use std::str::FromStr;

use bitcoin::address::NetworkUnchecked;
use bitcoin::{Address, Network as BitcoinNetwork};
use keystead_consensus::Network;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AddressError {
    #[error("this is a Keystead (KSTD) address, not a Bitcoin address")]
    KeysteadAddress,
    #[error("not a valid Bitcoin address (wrong format or checksum)")]
    Invalid,
    #[error("this Bitcoin address is for another network (this wallet uses {expected})")]
    WrongNetwork { expected: BitcoinNetwork },
}

/// Parses `text` as a Bitcoin address on `network`.
///
/// Surrounding whitespace is ignored (pasting often adds it); anything else
/// that is not exactly one address is refused.
pub fn parse_address(text: &str, network: BitcoinNetwork) -> Result<Address, AddressError> {
    let text = text.trim();
    if is_keystead_address(text) {
        return Err(AddressError::KeysteadAddress);
    }
    let unchecked =
        Address::<NetworkUnchecked>::from_str(text).map_err(|_| AddressError::Invalid)?;
    unchecked
        .require_network(network)
        .map_err(|_| AddressError::WrongNetwork { expected: network })
}

fn is_keystead_address(text: &str) -> bool {
    Network::ALL
        .iter()
        .any(|n| keystead_common::address::decode(n.params().hrp, text).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAINNET: &str = "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu";

    #[test]
    fn accepts_its_own_network_only() {
        let addr = parse_address(MAINNET, BitcoinNetwork::Bitcoin).unwrap();
        assert_eq!(addr.to_string(), MAINNET);
        assert_eq!(
            parse_address(&format!("  {MAINNET}\n"), BitcoinNetwork::Bitcoin)
                .unwrap()
                .to_string(),
            MAINNET
        );
        assert_eq!(
            parse_address(MAINNET, BitcoinNetwork::Signet),
            Err(AddressError::WrongNetwork {
                expected: BitcoinNetwork::Signet
            })
        );
        // The same key's address on the test networks, refused on mainnet;
        // a regtest address refused on signet and the reverse.
        let script = addr.script_pubkey();
        let tb = Address::from_script(&script, BitcoinNetwork::Signet)
            .unwrap()
            .to_string();
        let bcrt = Address::from_script(&script, BitcoinNetwork::Regtest)
            .unwrap()
            .to_string();
        assert!(tb.starts_with("tb1q") && bcrt.starts_with("bcrt1q"));
        assert_eq!(
            parse_address(&tb, BitcoinNetwork::Bitcoin),
            Err(AddressError::WrongNetwork {
                expected: BitcoinNetwork::Bitcoin
            })
        );
        assert!(parse_address(&tb, BitcoinNetwork::Signet).is_ok());
        assert!(matches!(
            parse_address(&bcrt, BitcoinNetwork::Signet),
            Err(AddressError::WrongNetwork { .. })
        ));
        assert!(matches!(
            parse_address(&tb, BitcoinNetwork::Regtest),
            Err(AddressError::WrongNetwork { .. })
        ));
        // A legacy mainnet address is still a valid Bitcoin address.
        assert!(parse_address(
            "1BvBMSEYstWetqTFn5Au4m4GFg7xJaNVN2",
            BitcoinNetwork::Bitcoin
        )
        .is_ok());
    }

    #[test]
    fn refuses_other_chains_and_typos() {
        // A Keystead address of each network.
        for network in Network::ALL {
            let kstd = keystead_common::address::encode(network.params().hrp, &[7u8; 32]).unwrap();
            assert_eq!(
                parse_address(&kstd, BitcoinNetwork::Bitcoin),
                Err(AddressError::KeysteadAddress)
            );
        }
        // Ethereum, Litecoin, a one-character typo, empty, two addresses.
        for bad in [
            "0x52908400098527886E0F7030069857D2E4169EE7",
            "ltc1qg82tdm4mz8hv9xkcrh0wy9r9ykkrg0l8adnwhs",
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyv",
            "",
            "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
        ] {
            assert_eq!(
                parse_address(bad, BitcoinNetwork::Bitcoin),
                Err(AddressError::Invalid),
                "{bad}"
            );
        }
    }
}
