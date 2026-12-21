//! Which Solana cluster each Keystead network uses (ADR 0091 #7).
//!
//! SOL is devnet only until its separate review: the wallet refuses SOL on
//! Keystead mainnet whatever is asked, so no build can touch real SOL yet.

use keystead_consensus::Network;

/// A Solana cluster.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cluster {
    /// Solana's public development cluster: free coins from its faucet.
    Devnet,
    /// A local `solana-test-validator`, for development on regtest.
    Localnet,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NetworkError {
    #[error("SOL works on test networks only until its security review")]
    NotOnMainnetYet,
}

/// The cluster for a Keystead network. Mainnet is refused (ADR 0091 #7);
/// when SOL is cleared for it, it maps to Solana's mainnet-beta.
pub fn cluster_for(network: Network) -> Result<Cluster, NetworkError> {
    match network {
        Network::Mainnet => Err(NetworkError::NotOnMainnetYet),
        Network::Testnet => Ok(Cluster::Devnet),
        Network::Regtest => Ok(Cluster::Localnet),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainnet_is_refused_until_the_review() {
        assert_eq!(
            cluster_for(Network::Mainnet),
            Err(NetworkError::NotOnMainnetYet)
        );
        assert_eq!(cluster_for(Network::Testnet), Ok(Cluster::Devnet));
        assert_eq!(cluster_for(Network::Regtest), Ok(Cluster::Localnet));
    }
}
