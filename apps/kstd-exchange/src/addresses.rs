//! Deposit and change addresses (`docs/exchange/kstd-exchange.md`,
//! "Addresses"): `m/44'/coin'/0'/0/i` for deposits, `m/44'/coin'/0'/1/i`
//! for change, one key each, encoded as the desktop wallet encodes them.

use keystead_common::address::{self, AddressError};
use keystead_consensus::{LockHash, Network, SpendCondition};
use keystead_wallet_core::hd::{HdRoot, KeyChain};
use keystead_wallet_core::{address_for, KeyError};

/// Which of the adapter's two chains an address is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    /// Given out to depositors.
    Deposit,
    /// The adapter's own change from withdrawals.
    Change,
}

impl Chain {
    pub fn key_chain(self) -> KeyChain {
        match self {
            Chain::Deposit => KeyChain::Receive,
            Chain::Change => KeyChain::Change,
        }
    }

    pub fn number(self) -> u32 {
        self.key_chain().number()
    }

    pub fn from_number(n: u32) -> Option<Self> {
        match n {
            0 => Some(Chain::Deposit),
            1 => Some(Chain::Change),
            _ => None,
        }
    }
}

/// One derived address: what the index stores. No secret in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derived {
    pub chain: Chain,
    pub index: u32,
    pub pubkey: [u8; 33],
    pub lock: LockHash,
    pub address: String,
}

/// The address at `chain`/`index` of `root`. The private key is derived and
/// dropped at once (wallet-core wipes it); only the public half is kept.
pub fn derive(root: &HdRoot, chain: Chain, index: u32) -> Result<Derived, KeyError> {
    let pubkey = root.derive(chain.key_chain(), index)?.public_key();
    let lock = SpendCondition::single(pubkey).lock_hash();
    let address = address_for(&lock, root.network().params()).map_err(|_| KeyError::Derivation)?;
    Ok(Derived {
        chain,
        index,
        pubkey,
        lock,
        address,
    })
}

/// A checked address: its network (from its prefix) and lock hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub network: Network,
    pub lock: LockHash,
}

/// Parses `text` as an address of any network, by its prefix and checksum.
pub fn parse_any(text: &str) -> Result<Parsed, AddressError> {
    let text = text.trim();
    for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
        let hrp = network.params().hrp;
        // Bech32 prefixes are case-insensitive; the separator is the last '1'.
        let prefix = text.rsplit_once('1').map(|(p, _)| p.to_ascii_lowercase());
        if prefix.as_deref() == Some(hrp) {
            let lock = address::decode(hrp, text)?;
            return Ok(Parsed {
                network,
                lock: LockHash(lock),
            });
        }
    }
    Err(AddressError::Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_wallet_core::RecoveryPhrase;

    const ABOUT: &str = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn the_first_vector_and_its_parse() {
        let root = HdRoot::new(&RecoveryPhrase::parse(ABOUT).unwrap(), Network::Mainnet);
        let d = derive(&root, Chain::Deposit, 0).unwrap();
        assert_eq!(
            d.address,
            "kstd1qqpmx8phunuy2aew7sydute5f3d329tmu5utl4fs4wq6h822qhn2jmsjjj2"
        );
        let p = parse_any(&d.address).unwrap();
        assert_eq!((p.network, p.lock), (Network::Mainnet, d.lock));
        // Upper case is the same address.
        assert_eq!(parse_any(&d.address.to_ascii_uppercase()).unwrap(), p);
    }

    #[test]
    fn bad_addresses_are_refused() {
        let root = HdRoot::new(&RecoveryPhrase::parse(ABOUT).unwrap(), Network::Testnet);
        let good = derive(&root, Chain::Deposit, 0).unwrap().address;
        // One character changed: the checksum fails.
        let mut bad = good.clone().into_bytes();
        let last = bad.len() - 1;
        bad[last] = if bad[last] == b'q' { b'p' } else { b'q' };
        assert!(parse_any(&String::from_utf8(bad).unwrap()).is_err());
        assert!(parse_any("bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq").is_err());
        assert!(parse_any("").is_err());
        assert!(parse_any("kstd1").is_err());
    }
}
