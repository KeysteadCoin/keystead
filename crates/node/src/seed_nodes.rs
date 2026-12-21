//! Built-in seed nodes (ADR 0083): where a node with no peers
//! of its own starts. A full node dials them at startup, and the wallet
//! offers them as light mode's first nodes. They are the project's own
//! servers, listed publicly, and trusted for nothing: a node checks every
//! block it is sent, and a light wallet checks headers, votes and filters.

use std::net::{SocketAddr, ToSocketAddrs};

use keystead_consensus::Network;

/// The testnet's seed nodes, "host:port" each (ADR 0083 addendum): the
/// project's two servers, New Jersey then Los Angeles, by IP address. These
/// are what chat and light mode start with, so they stay working whatever
/// DNS does.
const TESTNET: &[&str] = &["162.35.175.139:29333", "162.35.171.77:29333"];

/// The same two servers by name under the project domain (ADR 0083, second
/// addendum), in the same order. A full node dials these as well as the IP
/// addresses, so a server that moves keeps being found without a new
/// release. Not shown anywhere: listing both would connect twice to one
/// server.
const TESTNET_NAMES: &[&str] = &[
    "seed1.keysteadcoin.com:29333",
    "seed2.keysteadcoin.com:29333",
];

/// The testnet seeds' node keys (ADR 0040, ADR 0083), New Jersey then Los
/// Angeles: what each proves on the encrypted connection when it is
/// dialled. A peer counts as a seed by its key, never by its address, so
/// only the seed itself can stand in for one (ADR 0120). A new seed key
/// ships only with a release.
const TESTNET_KEYS: &[[u8; 32]] = &[
    hex32("c9401bfdc4d086ad1729b52ac34a5c14bca620891133687cb0a4f3e4984af654"),
    hex32("52be2eaaaac8eaedcb7b82dc86963b26560b98572f89a21a7337293c771bda51"),
];

/// The mainnet's seed nodes (owner, 2026-12-21): the two InterServer
/// servers that also carry testnet, New Jersey then Los Angeles, and the
/// official pool's OVH server, by IPv4 address so they work whatever DNS
/// does. Their IPv6 addresses come from the names below.
const MAINNET: &[&str] = &[
    "162.35.175.139:19333",
    "162.35.171.77:19333",
    "15.204.88.157:19333",
];

/// The same three servers by name, in the same order.
const MAINNET_NAMES: &[&str] = &[
    "mainnet-seed1.keysteadcoin.com:19333",
    "mainnet-seed2.keysteadcoin.com:19333",
    "mainnet-seed3.keysteadcoin.com:19333",
];

/// The mainnet seeds' node keys, in the same order (read with `getnodekey`
/// on each server, 2026-12-21).
const MAINNET_KEYS: &[[u8; 32]] = &[
    hex32("588f05357c19e2d202ff3f9f647a1567dec59ba9eda5cec02eef682f32647c4e"),
    hex32("6cc2506011d32617463eaf6975380f0f57b685cd2ba68a1e38b38fc4658e375c"),
    hex32("98ea063126f254250e8e50f363bde1d70697d5edb787a183574b584497001950"),
];

/// 64 hex digits as 32 bytes, at compile time (a bad digit fails the
/// build).
const fn hex32(s: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not a lowercase hex digit"),
        }
    }
    let b = s.as_bytes();
    assert!(b.len() == 64, "a node key is 64 hex digits");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(b[2 * i]) << 4 | digit(b[2 * i + 1]);
        i += 1;
    }
    out
}

/// The node keys of `network`'s seeds, pinned in the release (ADR 0120):
/// what a finality watch may take as the seeds' confirmation of the tip.
/// Regtest has none.
pub fn seed_keys(network: Network) -> &'static [[u8; 32]] {
    match network {
        Network::Mainnet => MAINNET_KEYS,
        Network::Testnet => TESTNET_KEYS,
        Network::Regtest => &[],
    }
}

/// The seed nodes of `network`, by address. Regtest stays on one machine.
pub fn seed_nodes(network: Network) -> &'static [&'static str] {
    match network {
        Network::Mainnet => MAINNET,
        Network::Testnet => TESTNET,
        Network::Regtest => &[],
    }
}

/// The seed nodes of `network` by name, dialled alongside [`seed_nodes`].
pub fn seed_names(network: Network) -> &'static [&'static str] {
    match network {
        Network::Mainnet => MAINNET_NAMES,
        Network::Testnet => TESTNET_NAMES,
        Network::Regtest => &[],
    }
}

/// Looks up `network`'s seed nodes, the addresses then the names, at most
/// one IPv4 and one IPv6 address each and none twice: names that fail to
/// resolve are skipped, so the addresses are always there. A name with an
/// IPv6 address gives it too, so a node with IPv6 also reaches the seeds
/// over it and can ask whether it is reachable over IPv6 (ADR 0121); the
/// IPv4 one is usually the listed address again, and dropped as a
/// repeat. This can block, so call it off any thread that must stay
/// responsive.
pub fn resolve_seed_nodes(network: Network) -> Vec<SocketAddr> {
    let mut found = Vec::new();
    for seed in seed_nodes(network).iter().chain(seed_names(network)) {
        let Ok(addrs) = seed.to_socket_addrs() else {
            continue;
        };
        for addr in one_per_family(addrs) {
            if !found.contains(&addr) {
                found.push(addr);
            }
        }
    }
    found
}

/// The first IPv4 and the first IPv6 address of a name's lookup, in that
/// order (ADR 0121). An IPv4-mapped address counts as IPv4.
fn one_per_family(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    use crate::node::Family;
    let (mut v4, mut v6) = (None, None);
    for addr in addrs {
        let slot = match Family::of(&addr) {
            Family::V4 => &mut v4,
            Family::V6 => &mut v6,
        };
        slot.get_or_insert(addr);
    }
    [v4, v6].into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_seed_is_host_and_port_on_its_networks_port() {
        for network in Network::ALL {
            for seed in seed_nodes(network).iter().chain(seed_names(network)) {
                let (host, port) = seed.rsplit_once(':').unwrap();
                assert!(!host.is_empty(), "{seed}");
                assert_eq!(
                    port.parse::<u16>().unwrap(),
                    network.params().default_p2p_port,
                    "{seed}"
                );
            }
        }
        // Regtest never reaches out.
        assert!(seed_nodes(Network::Regtest).is_empty());
        assert!(seed_names(Network::Regtest).is_empty());
    }

    #[test]
    fn every_seed_has_a_name_and_the_names_are_the_project_domains() {
        for network in Network::ALL {
            assert_eq!(seed_names(network).len(), seed_nodes(network).len());
            for name in seed_names(network) {
                let (host, _) = name.rsplit_once(':').unwrap();
                assert!(host.ends_with(".keysteadcoin.com"), "{name}");
                assert!(host.parse::<std::net::IpAddr>().is_err(), "{name}");
            }
            for seed in seed_nodes(network) {
                let (host, _) = seed.rsplit_once(':').unwrap();
                assert!(host.parse::<std::net::IpAddr>().is_ok(), "{seed}");
            }
        }
    }

    #[test]
    fn the_pinned_seed_keys_are_the_published_ones() {
        // ADR 0083 publishes them; a typo here would make every seed
        // unrecognised and leave path 2 of the watch (ADR 0120) closed.
        let keys = seed_keys(Network::Testnet);
        assert_eq!(keys.len(), seed_nodes(Network::Testnet).len());
        assert_eq!(
            hex::encode(keys[0]),
            "c9401bfdc4d086ad1729b52ac34a5c14bca620891133687cb0a4f3e4984af654"
        );
        assert_eq!(
            hex::encode(keys[1]),
            "52be2eaaaac8eaedcb7b82dc86963b26560b98572f89a21a7337293c771bda51"
        );
        assert!(seed_keys(Network::Regtest).is_empty());
    }

    #[test]
    fn the_mainnet_seeds_are_the_three_servers_with_their_keys() {
        // The release's whole first contact with mainnet: a typo in an
        // address leaves a seed unreachable, one in a key leaves it
        // unrecognised (ADR 0120). Values as read from each server.
        assert_eq!(
            seed_nodes(Network::Mainnet),
            [
                "162.35.175.139:19333",
                "162.35.171.77:19333",
                "15.204.88.157:19333"
            ]
        );
        assert_eq!(
            seed_names(Network::Mainnet),
            [
                "mainnet-seed1.keysteadcoin.com:19333",
                "mainnet-seed2.keysteadcoin.com:19333",
                "mainnet-seed3.keysteadcoin.com:19333"
            ]
        );
        let keys: Vec<String> = seed_keys(Network::Mainnet)
            .iter()
            .map(hex::encode)
            .collect();
        assert_eq!(
            keys,
            [
                "588f05357c19e2d202ff3f9f647a1567dec59ba9eda5cec02eef682f32647c4e",
                "6cc2506011d32617463eaf6975380f0f57b685cd2ba68a1e38b38fc4658e375c",
                "98ea063126f254250e8e50f363bde1d70697d5edb787a183574b584497001950"
            ]
        );
        // Enough pinned seeds for the seeds' path of the watch to open.
        assert!(keys.len() >= crate::node::CONFIRMING_SEEDS);
    }

    /// ADR 0121: a name gives at most one address of each family, IPv4
    /// first, whatever order the lookup returned them in.
    #[test]
    fn a_name_gives_one_address_of_each_family() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(
            one_per_family([
                a("[2a00::1]:29333"),
                a("1.2.3.4:29333"),
                a("[2a00::2]:29333"),
                a("5.6.7.8:29333"),
            ]),
            vec![a("1.2.3.4:29333"), a("[2a00::1]:29333")]
        );
        assert_eq!(
            one_per_family([a("1.2.3.4:29333")]),
            vec![a("1.2.3.4:29333")]
        );
        assert_eq!(
            one_per_family([a("[2a00::1]:29333")]),
            vec![a("[2a00::1]:29333")]
        );
        assert!(one_per_family([]).is_empty());
    }

    #[test]
    fn the_addresses_are_dialled_even_when_no_name_resolves_and_none_twice() {
        // The names may not resolve here (no network, or no DNS records
        // yet); the addresses must come through all the same.
        let found = resolve_seed_nodes(Network::Testnet);
        for seed in seed_nodes(Network::Testnet) {
            let addr: SocketAddr = seed.parse().unwrap();
            assert!(found.contains(&addr), "{seed}");
        }
        let mut unique = found.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), found.len());
    }
}
