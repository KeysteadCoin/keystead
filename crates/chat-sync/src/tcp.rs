//! Relays over the P2P protocol: one connection per relay, through the
//! light client's connection (handshake, deadlines, bounded queues).

use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use keystead_light::peer::Peer;
use keystead_wire::relay::{envelope_hash, MailboxProof, PostResult, RelayItem, RelayTerms};
use keystead_wire::Message;

use crate::{random_u64, Connector, Named, RelayLink, SyncError};

/// Which addresses a relay a contact names may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressPolicy {
    /// Public addresses only: a contact can't make the wallet connect to
    /// this machine or its local network. For real networks.
    PublicOnly,
    /// Any address: for regtest and tests, where relays run locally.
    Any,
}

/// Addresses of one relay tried at most.
const MAX_ADDRESSES: usize = 4;
/// How long a name may take to look up.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

fn public_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    !(v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        // Shared address space (carrier-grade NAT), 100.64.0.0/10.
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // "This network", 0.0.0.0/8.
        || o[0] == 0
        // IETF protocol assignments, 192.0.0.0/24.
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        // Benchmarking, 198.18.0.0/15.
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        // Reserved, 240.0.0.0/4.
        || o[0] >= 240)
}

/// Whether `ip` is a public internet address (not loopback, private,
/// link-local, shared, reserved, documentation, multicast or unspecified,
/// nor an IPv6 address carrying one of those IPv4 addresses inside).
pub fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let embedded = |hi: u16, lo: u16| {
                Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8)
            };
            // IPv4-compatible (::a.b.c.d, deprecated): judged by the IPv4.
            if s[..6] == [0; 6] && !v6.is_loopback() && !v6.is_unspecified() {
                return public_v4(embedded(s[6], s[7]));
            }
            // NAT64 (64:ff9b::/96 and 64:ff9b:1::/48): by the IPv4 inside.
            if (s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0; 4])
                || (s[0] == 0x64 && s[1] == 0xff9b && s[2] == 1)
            {
                return public_v4(embedded(s[6], s[7]));
            }
            // 6to4 (2002::/16): by the IPv4 in its prefix.
            if s[0] == 0x2002 {
                return public_v4(embedded(s[1], s[2]));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local, fc00::/7.
                || (s[0] & 0xfe00) == 0xfc00
                // Link-local, fe80::/10, and site-local, fec0::/10.
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                // Discard-only, 100::/64.
                || (s[0] == 0x100 && s[1..4] == [0; 3])
                // Documentation, 2001:db8::/32.
                || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
    }
}

/// Looks `endpoint` up, giving up after [`LOOKUP_TIMEOUT`] (the system's
/// lookup can block far longer; the thread is left to finish on its own).
fn look_up(endpoint: &str) -> Result<Vec<SocketAddr>, SyncError> {
    let (send, receive) = mpsc::channel();
    let name = endpoint.to_string();
    thread::Builder::new()
        .name("relay-lookup".into())
        .spawn(move || {
            let _ = send.send(name.to_socket_addrs().map(|a| a.collect::<Vec<_>>()));
        })
        .map_err(|e| SyncError::Network(e.to_string()))?;
    match receive.recv_timeout(LOOKUP_TIMEOUT) {
        Ok(Ok(addresses)) => Ok(addresses),
        // In plain words: the caller names the relay before them.
        Ok(Err(_)) | Err(_) => Err(SyncError::Network(NOT_FOUND.into())),
    }
}

/// A relay's name that leads nowhere, in plain words (after its name).
pub const NOT_FOUND: &str =
    "couldn't be found: check it is typed correctly, and that this computer is online";
/// A relay that didn't take the connection, in plain words (after its name).
pub const NO_ANSWER: &str =
    "didn't answer: it may be offline for now, or the address or port may be wrong";

pub struct TcpConnector {
    magic: [u8; 4],
    policy: AddressPolicy,
}

impl TcpConnector {
    /// Connects to relays on the network whose magic bytes are `magic`.
    pub fn new(magic: [u8; 4], policy: AddressPolicy) -> Self {
        TcpConnector { magic, policy }
    }
}

impl Connector for TcpConnector {
    fn connect(&mut self, endpoint: &str, named: Named) -> Result<Box<dyn RelayLink>, SyncError> {
        let addresses: Vec<SocketAddr> = look_up(endpoint)?
            .into_iter()
            .filter(|a| {
                named == Named::Own || self.policy == AddressPolicy::Any || is_public(a.ip())
            })
            .take(MAX_ADDRESSES)
            .collect();
        if addresses.is_empty() {
            return Err(SyncError::Network(
                "is not a public address, so it can't be a contact's relay".into(),
            ));
        }
        for address in addresses {
            if let Ok(peer) = Peer::connect_for_chat(address, self.magic, random_u64()?) {
                return Ok(Box::new(TcpLink { peer }));
            }
        }
        // The system's own words ("os error 10061", the address twice) mean
        // nothing on the Chat screen; what the user can do about it does.
        Err(SyncError::Network(NO_ANSWER.into()))
    }
}

struct TcpLink {
    peer: Peer,
}

fn network(e: keystead_light::LightError) -> SyncError {
    SyncError::Network(e.to_string())
}

impl RelayLink for TcpLink {
    fn terms(&mut self) -> Result<Option<RelayTerms>, SyncError> {
        let terms = self
            .peer
            .request_relay(&Message::GetRelayTerms, |m| match m {
                Message::RelayTerms(terms) => Some(terms),
                _ => None,
            })
            .map_err(network)?;
        // What our proofs sign is this connection's handshake hash (ADR
        // 0040), unique to this connection: terms naming anything else were
        // made for another connection (someone in between passing on a
        // relay's terms), and nothing is signed for them.
        match terms {
            Some(terms) if terms.challenge != self.peer.handshake_hash() => {
                self.peer.disconnect();
                Err(SyncError::Network(format!(
                    "{}: the relay's answer isn't for this connection",
                    self.peer.addr
                )))
            }
            terms => Ok(terms),
        }
    }

    fn node_key(&self) -> Option<[u8; 32]> {
        Some(self.peer.node_key())
    }

    fn post(
        &mut self,
        relay_id: [u8; 32],
        envelope: &[u8],
        nonce: u64,
    ) -> Result<PostResult, SyncError> {
        let hash = envelope_hash(envelope);
        self.peer
            .request_relay(
                &Message::RelayPost {
                    relay_id,
                    envelope: envelope.to_vec(),
                    nonce,
                },
                |m| match m {
                    Message::RelayPosted {
                        relay_id: id,
                        envelope_hash,
                        result,
                    } if id == relay_id && envelope_hash == hash => Some(result),
                    _ => None,
                },
            )
            .map_err(network)
    }

    fn fetch(
        &mut self,
        proofs: Vec<MailboxProof>,
        after: u64,
    ) -> Result<(Vec<RelayItem>, bool), SyncError> {
        self.peer
            .request_relay(&Message::RelayFetch { proofs, after }, |m| match m {
                Message::RelayItems { items, more } => Some((items, more)),
                _ => None,
            })
            .map_err(network)
    }

    fn ack(&mut self, proof: MailboxProof, hashes: Vec<[u8; 32]>) -> Result<(), SyncError> {
        self.peer
            .send(&Message::RelayAck { proof, hashes })
            .map_err(network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_count_as_public() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "192.0.2.1",
            "::1",
            "::",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.0.1",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::a00:1",
            "2002:a00:1::1",
            "fec0::1",
            "100::1",
            "198.18.0.1",
            "240.0.0.1",
            "192.0.0.8",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "100.128.0.1",
            "2a00:1450::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
    }

    #[test]
    fn a_contact_cannot_point_the_wallet_at_this_machine() {
        let mut connector = TcpConnector::new(*b"KSTR", AddressPolicy::PublicOnly);
        let refused = connector.connect("127.0.0.1:9", Named::Contact);
        assert!(
            matches!(refused, Err(SyncError::Network(m)) if m.contains("not a public address"))
        );
        // Our own list may (here nothing listens, so it fails to connect,
        // but it tries).
        let tried = connector.connect("127.0.0.1:9", Named::Own);
        assert!(matches!(tried, Err(SyncError::Network(m)) if !m.contains("not a public address")));
    }

    /// A relay that is down, or a name that leads nowhere, is said in
    /// words a tester can act on: never the system's error text.
    #[test]
    fn a_relay_that_cannot_be_reached_is_said_in_plain_words() {
        let mut connector = TcpConnector::new(*b"KSTR", AddressPolicy::Any);
        // A port nothing listens on.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = closed.local_addr().unwrap().to_string();
        drop(closed);
        match connector.connect(&at, Named::Own) {
            Err(SyncError::Network(m)) => {
                assert_eq!(m, NO_ANSWER);
                assert!(!m.contains("os error") && !m.contains(&at), "{m}");
            }
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("connected to nothing"),
        }
        match connector.connect("no-such-relay.invalid:29333", Named::Own) {
            Err(SyncError::Network(m)) => assert_eq!(m, NOT_FOUND),
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("found a name that can't exist"),
        }
    }
}
