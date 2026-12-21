//! Which Monero network each Keystead network uses (ADR 0059 #3).
//!
//! Keystead mainnet uses Monero's mainnet, reached only through pinned
//! HTTPS or the user's own node (still an open decision). It stays refused until
//! [`XMR_MAINNET_ENABLED`] is turned on in the code, so no build touches
//! real XMR before then. Keystead's testnet and regtest both use Monero's
//! stagenet (ADR 0059 #3).

use keystead_consensus::Network;

/// A Monero network. The keys are the same on every one; only the address
/// prefix differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MoneroNetwork {
    Mainnet,
    Stagenet,
    Testnet,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NetworkError {
    #[error("XMR works on Monero's test network only until its security review")]
    NotOnMainnetYet,
}

// DECISION #87: XMR on Keystead mainnet. Off until the owner decides
// how XMR reaches Monero nodes on mainnet and the transport and pinning
// code is reviewed separately, before mainnet. Turning this one constant
// on is all it takes: every path in `wallet-core` and the app asks
// `network_for`, and mainnet's nodes are the pinned list in `node.rs` (or
// the user's own node).
pub const XMR_MAINNET_ENABLED: bool = false;

/// The Monero network for a Keystead network. Mainnet is refused while
/// [`XMR_MAINNET_ENABLED`] is off.
pub fn network_for(network: Network) -> Result<MoneroNetwork, NetworkError> {
    network_with(network, XMR_MAINNET_ENABLED)
}

fn network_with(network: Network, mainnet_on: bool) -> Result<MoneroNetwork, NetworkError> {
    match network {
        Network::Mainnet if mainnet_on => Ok(MoneroNetwork::Mainnet),
        Network::Mainnet => Err(NetworkError::NotOnMainnetYet),
        Network::Testnet | Network::Regtest => Ok(MoneroNetwork::Stagenet),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainnet_is_refused_until_the_gate_is_on() {
        let expected = if XMR_MAINNET_ENABLED {
            Ok(MoneroNetwork::Mainnet)
        } else {
            Err(NetworkError::NotOnMainnetYet)
        };
        assert_eq!(network_for(Network::Mainnet), expected);
        assert_eq!(
            network_with(Network::Mainnet, false),
            Err(NetworkError::NotOnMainnetYet)
        );
        assert_eq!(network_for(Network::Testnet), Ok(MoneroNetwork::Stagenet));
        assert_eq!(network_for(Network::Regtest), Ok(MoneroNetwork::Stagenet));
        // With the gate on, mainnet is Monero's mainnet; the test networks
        // stay on stagenet.
        assert_eq!(
            network_with(Network::Mainnet, true),
            Ok(MoneroNetwork::Mainnet)
        );
        assert_eq!(
            network_with(Network::Testnet, true),
            Ok(MoneroNetwork::Stagenet)
        );
    }
}
