//! The official pool's encrypted stratum endpoint, fixed in the release
//! (ADR 0118): one place for the wallet's miner and `kstd-miner`, so the
//! two can never pin different certificates.
//!
//! The pin is the SHA-256 of the pool's certificate. A miner trusts that
//! key and no other, so nobody on the network path can send it elsewhere
//! or rewrite its payout address on the way.

use keystead_consensus::Network;

/// Where the official pool takes miners over TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfficialPool {
    /// The stratum server, by address (as the seeds are).
    pub host: &'static str,
    /// The plain stratum port, which the official pool's miners never use.
    pub plain_port: u16,
    /// Stratum over TLS for the CPU (RandomX) and GPU (KawPow) lanes.
    pub tls_port: u16,
    /// SHA-256 of the pool's certificate, in hex.
    pub tls_pin: &'static str,
}

impl OfficialPool {
    /// `host:port` of the TLS endpoint.
    pub fn tls_addr(&self) -> String {
        format!("{}:{}", self.host, self.tls_port)
    }

    /// The certificate pin, parsed. `None` only if the constant above were
    /// mistyped, which [`tests`] rules out.
    pub fn pin(&self) -> Option<crate::tls::Fingerprint> {
        crate::tls::parse_fingerprint(self.tls_pin)
    }
}

/// The official testnet pool (tools/seed-node/README.md).
pub const TESTNET: OfficialPool = OfficialPool {
    host: "162.35.47.84",
    plain_port: 3333,
    tls_port: 3443,
    // /etc/keystead/pool-tls.crt on the pool server, made 2026-12-09 UTC.
    tls_pin: "0dcea4fb115261a3f174dc0e89041d2e53cddde05eb1e8cb4276de3a2322c9d6",
};

/// The official mainnet pool (ADR 0105's addendum of 2026-12-16; its own
/// server, `tools/seed-node/mainnet-pool.sh`). By name: the A and AAAA
/// records point at the server, and the pin, not the name, is what the
/// miner trusts.
pub const MAINNET: OfficialPool = OfficialPool {
    host: "mainnet-pool.keysteadcoin.com",
    plain_port: 3333,
    tls_port: 3443,
    // /etc/keystead/pool-tls.crt on the mainnet pool server, made
    // 2026-12-20 UTC by its `keys` phase (checked against the file there).
    tls_pin: "53629bc97b659cfbea7d8465a7b4865e40f34436f482052d333857c61a65b0b5",
};

/// The official pool on `network` (DECISION #89, settled by ADR 0105's
/// addendum: mainnet's runs from genesis); regtest has none.
pub fn official_pool(network: Network) -> Option<OfficialPool> {
    match network {
        Network::Testnet => Some(TESTNET),
        Network::Mainnet => Some(MAINNET),
        Network::Regtest => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pins_parse_and_each_public_network_has_its_pool() {
        assert!(TESTNET.pin().is_some());
        assert!(MAINNET.pin().is_some());
        assert_eq!(TESTNET.tls_addr(), "162.35.47.84:3443");
        assert_eq!(MAINNET.tls_addr(), "mainnet-pool.keysteadcoin.com:3443");
        assert_eq!(official_pool(Network::Testnet), Some(TESTNET));
        assert_eq!(official_pool(Network::Mainnet), Some(MAINNET));
        assert_eq!(official_pool(Network::Regtest), None);
        assert_ne!(MAINNET.tls_pin, TESTNET.tls_pin);
    }
}
