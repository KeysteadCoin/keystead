//! Which Ethereum network each Keystead network uses (ADR 0098 #3).
//!
//! ETH and USDC are Sepolia only until their separate review: the wallet
//! refuses them on Keystead mainnet whatever is asked, so no build can
//! touch real ETH yet. Regtest uses Sepolia too: a local Ethereum node
//! would be one more thing to run for little gain.

use keystead_consensus::Network;

use crate::address::EthAddress;

/// An Ethereum network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EthChain {
    /// Ethereum's long-lived test network: free coins from its faucets.
    Sepolia,
}

impl EthChain {
    /// The EIP-155 chain id every transaction signs over, so one signed for
    /// Sepolia can't be replayed on another chain.
    pub fn chain_id(self) -> u64 {
        match self {
            EthChain::Sepolia => 11_155_111,
        }
    }

    /// Circle's USDC contract on this network, pinned here and never taken
    /// from a server (ADR 0098 #7). Sepolia's answered `symbol()` "USDC"
    /// from all three default providers (2026-10-30).
    pub fn usdc_contract(self) -> EthAddress {
        match self {
            EthChain::Sepolia => EthAddress::from_bytes([
                0x1c, 0x7d, 0x4b, 0x19, 0x6c, 0xb0, 0xc7, 0xb0, 0x1d, 0x74, 0x3f, 0xbc, 0x61, 0x16,
                0xa9, 0x02, 0x37, 0x9c, 0x72, 0x38,
            ]),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NetworkError {
    #[error("ETH and USDC work on test networks only until their security review")]
    NotOnMainnetYet,
}

/// The Ethereum network for a Keystead network. Mainnet is refused (ADR
/// 0098 #3); when ETH is cleared for it, it maps to Ethereum mainnet
/// (chain id 1).
pub fn chain_for(network: Network) -> Result<EthChain, NetworkError> {
    match network {
        Network::Mainnet => Err(NetworkError::NotOnMainnetYet),
        Network::Testnet | Network::Regtest => Ok(EthChain::Sepolia),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainnet_is_refused_until_the_review() {
        assert_eq!(
            chain_for(Network::Mainnet),
            Err(NetworkError::NotOnMainnetYet)
        );
        assert_eq!(chain_for(Network::Testnet), Ok(EthChain::Sepolia));
        assert_eq!(chain_for(Network::Regtest), Ok(EthChain::Sepolia));
        assert_eq!(EthChain::Sepolia.chain_id(), 11_155_111);
        assert_eq!(
            EthChain::Sepolia.usdc_contract().to_string(),
            "0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238"
        );
    }
}
