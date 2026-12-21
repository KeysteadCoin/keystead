//! Which Bitcoin network each Keystead network uses.
//!
//! A wallet on Keystead mainnet holds real bitcoin; every test network holds
//! test coins only, so no development build can ever touch mainnet BTC.

use bitcoin::{Network as BitcoinNetwork, NetworkKind};
use keystead_consensus::Network;

/// The Bitcoin network a Keystead **testnet** wallet uses.
///
/// Signet, not testnet3/testnet4: signet's blocks are signed by a known set
/// of keys, so its chain is stable and coins from faucets keep working,
/// while testnet3 suffers block storms and reorgs and testnet4 is young and
/// thinly served by compact-filter peers. Testers get predictable sends.
// Owner, 2026-10-26 (ADR 0089): signet. Changing it changes nothing on
// disk except which network a new BTC wallet file is created for.
pub const TESTNET_BITCOIN_NETWORK: BitcoinNetwork = BitcoinNetwork::Signet;

/// The Bitcoin network that goes with a Keystead network.
pub fn bitcoin_network(network: Network) -> BitcoinNetwork {
    match network {
        Network::Mainnet => BitcoinNetwork::Bitcoin,
        Network::Testnet => TESTNET_BITCOIN_NETWORK,
        Network::Regtest => BitcoinNetwork::Regtest,
    }
}

/// Which coin a BIP84 account is for. Bitcoin and Litecoin share the curve,
/// BIP-32, BIP84 and SegWit's scripts; they differ in the coin type, the
/// address prefixes and the chain (phase 8 plan, `multi-asset-wallet.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coin {
    Bitcoin,
    Litecoin,
}

/// BIP-44 coin type for Bitcoin's BIP84 paths: 0 on mainnet, 1 on every
/// test network (SLIP-44), so test wallets never derive mainnet keys.
pub fn coin_type(network: Network) -> u32 {
    coin_type_of(Coin::Bitcoin, network)
}

/// SLIP-44 coin type for `coin` on `network`: Bitcoin 0, Litecoin 2 on
/// mainnet; 1 on every test network, as Litecoin Core and Electrum-LTC use.
///
/// So on test networks (only) Bitcoin and Litecoin accounts are the same
/// keys, and test `m`/`n` addresses look alike on both chains: the standard
/// for test coins, which carry no value. Their wallet files are still kept
/// apart by each chain's genesis hash. On mainnet the keys always differ.
pub fn coin_type_of(coin: Coin, network: Network) -> u32 {
    if NetworkKind::from(bitcoin_network(network)) == NetworkKind::Test {
        return 1;
    }
    match coin {
        Coin::Bitcoin => 0,
        Coin::Litecoin => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_never_puts_a_test_network_on_bitcoin_mainnet() {
        assert_eq!(bitcoin_network(Network::Mainnet), BitcoinNetwork::Bitcoin);
        assert_eq!(bitcoin_network(Network::Testnet), BitcoinNetwork::Signet);
        assert_eq!(bitcoin_network(Network::Regtest), BitcoinNetwork::Regtest);
        assert_eq!(coin_type(Network::Mainnet), 0);
        assert_eq!(coin_type(Network::Testnet), 1);
        assert_eq!(coin_type(Network::Regtest), 1);
        assert_eq!(coin_type_of(Coin::Litecoin, Network::Mainnet), 2);
        assert_eq!(coin_type_of(Coin::Litecoin, Network::Testnet), 1);
        assert_eq!(coin_type_of(Coin::Litecoin, Network::Regtest), 1);
    }
}
