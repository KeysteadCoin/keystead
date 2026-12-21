//! Port mapping over PCP (RFC 6887) and NAT-PMP (RFC 6886): what routers
//! without UPnP IGD speak (Apple's, many ISP boxes, OpenWrt and pfSense
//! with miniupnpd's PCP side). Tried after UPnP finds nothing (ADR 0113
//! addendum).
//!
//! Both are one UDP datagram each way to the default gateway's port 5351.
//! PCP is asked first; a NAT-PMP-only router answers it with "unsupported
//! version" (RFC 6887 §9), and is then asked in NAT-PMP.
//!
//! The router is untrusted LAN input, as for UPnP: the socket is connected
//! to the router, so the OS drops datagrams from anyone else; replies are
//! read into a fixed buffer and parsed at their exact size; a PCP reply
//! must echo this request's random nonce, protocol and port; and every
//! failure is quiet.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use crate::portmap::MapError;

/// The port PCP and NAT-PMP servers listen on.
pub const SERVER_PORT: u16 = 5351;
/// The first wait for a reply, doubled on each resend (RFC 6886 §3.1
/// starts at 250 ms; the RFCs go on for minutes, a background thread with
/// a 10-minute retry needs far less).
const FIRST_WAIT: Duration = Duration::from_millis(250);
const SENDS: u32 = 3;
/// PCP's largest message (RFC 6887 §7); every reply is parsed at its
/// exact size, so anything longer is ignored.
const MAX_REPLY: usize = 1100;
/// The shortest lease used: one renewed at half its life, but never
/// sooner than a minute, must last longer than that minute.
const MIN_LIFETIME: u32 = 120;

const PCP_VERSION: u8 = 2;
const PCP_MAP: u8 = 1;
const PCP_REPLY_BIT: u8 = 0x80;
const PCP_MAP_SIZE: usize = 60;
const PCP_UNSUPP_VERSION: u8 = 1;
const TCP: u8 = 6;

const PMP_VERSION: u8 = 0;
const PMP_MAP_TCP: u8 = 2;
const PMP_REPLY_BIT: u8 = 128;
const PMP_REQUEST_SIZE: usize = 12;
const PMP_REPLY_SIZE: usize = 16;
const PMP_UNSUPP_VERSION: u16 = 1;

/// Which protocol a mapping was made with, so it is renewed and deleted
/// the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// PCP, with the nonce that owns the mapping (RFC 6887 §11.1: the same
    /// nonce renews or deletes it).
    Pcp {
        nonce: [u8; 12],
    },
    NatPmp,
}

/// What the router granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Granted {
    pub external_port: u16,
    pub lifetime: u32,
}

/// The PCP MAP request (RFC 6887 §7.1, §11.1) for TCP `internal`, hoping
/// for `external` (0: any), for `lifetime` seconds (0 deletes).
pub fn pcp_request(
    internal: SocketAddrV4,
    external: u16,
    lifetime: u32,
    nonce: [u8; 12],
) -> [u8; PCP_MAP_SIZE] {
    let mut m = [0u8; PCP_MAP_SIZE];
    m[0] = PCP_VERSION;
    m[1] = PCP_MAP;
    m[4..8].copy_from_slice(&lifetime.to_be_bytes());
    m[8..24].copy_from_slice(&internal.ip().to_ipv6_mapped().octets());
    m[24..36].copy_from_slice(&nonce);
    m[36] = TCP;
    m[40..42].copy_from_slice(&internal.port().to_be_bytes());
    m[42..44].copy_from_slice(&external.to_be_bytes());
    // Suggested external address: the IPv4-mapped "any", ::ffff:0.0.0.0.
    m[44..60].copy_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    m
}

/// What a reply to a PCP request says.
#[derive(Debug, PartialEq, Eq)]
pub enum PcpReply {
    Granted(Granted),
    /// The router speaks only NAT-PMP (or an older PCP).
    UnsupportedVersion,
    Refused(u8),
    /// Not a reply to this request: ignored, and the wait goes on.
    NotOurs,
}

/// Reads a reply to [`pcp_request`] made with `nonce` for `internal_port`.
pub fn parse_pcp(reply: &[u8], nonce: &[u8; 12], internal_port: u16) -> PcpReply {
    // A NAT-PMP router's "unsupported version": version 0, opcode 128+2,
    // result 1 (RFC 6887 §9). It can't echo PCP's fields, so it is taken
    // whole at its own fixed size.
    if reply.len() >= 4
        && reply[0] == PMP_VERSION
        && reply[1] & PMP_REPLY_BIT != 0
        && u16::from_be_bytes([reply[2], reply[3]]) == PMP_UNSUPP_VERSION
    {
        return PcpReply::UnsupportedVersion;
    }
    if reply.len() < 24 || reply[1] != PCP_REPLY_BIT | PCP_MAP {
        return PcpReply::NotOurs;
    }
    let result = reply[3];
    // An error reply may be shorter, and with an unsupported version it
    // carries no opcode fields at all (RFC 6887 §7.2).
    if result == PCP_UNSUPP_VERSION {
        return PcpReply::UnsupportedVersion;
    }
    if reply.len() != PCP_MAP_SIZE || reply[0] != PCP_VERSION {
        return PcpReply::NotOurs;
    }
    if reply[24..36] != nonce[..]
        || reply[36] != TCP
        || u16::from_be_bytes([reply[40], reply[41]]) != internal_port
    {
        return PcpReply::NotOurs;
    }
    if result != 0 {
        return PcpReply::Refused(result);
    }
    let lifetime = u32::from_be_bytes([reply[4], reply[5], reply[6], reply[7]]);
    let external_port = u16::from_be_bytes([reply[42], reply[43]]);
    PcpReply::Granted(Granted {
        external_port,
        lifetime,
    })
}

/// The NAT-PMP mapping request (RFC 6886 §3.3) for TCP `internal_port`.
pub fn pmp_request(internal_port: u16, external: u16, lifetime: u32) -> [u8; PMP_REQUEST_SIZE] {
    let mut m = [0u8; PMP_REQUEST_SIZE];
    m[0] = PMP_VERSION;
    m[1] = PMP_MAP_TCP;
    m[4..6].copy_from_slice(&internal_port.to_be_bytes());
    m[6..8].copy_from_slice(&external.to_be_bytes());
    m[8..12].copy_from_slice(&lifetime.to_be_bytes());
    m
}

/// What a reply to a NAT-PMP request says.
#[derive(Debug, PartialEq, Eq)]
pub enum PmpReply {
    Granted(Granted),
    Refused(u16),
    NotOurs,
}

/// Reads a reply to [`pmp_request`] for `internal_port`.
pub fn parse_pmp(reply: &[u8], internal_port: u16) -> PmpReply {
    // Errors may come back short (RFC 6886 §3.5): 8 bytes is enough to
    // read the result.
    if reply.len() < 8 || reply[0] != PMP_VERSION || reply[1] != PMP_REPLY_BIT | PMP_MAP_TCP {
        return PmpReply::NotOurs;
    }
    let result = u16::from_be_bytes([reply[2], reply[3]]);
    if result != 0 {
        return PmpReply::Refused(result);
    }
    if reply.len() != PMP_REPLY_SIZE || u16::from_be_bytes([reply[8], reply[9]]) != internal_port {
        return PmpReply::NotOurs;
    }
    PmpReply::Granted(Granted {
        external_port: u16::from_be_bytes([reply[10], reply[11]]),
        lifetime: u32::from_be_bytes([reply[12], reply[13], reply[14], reply[15]]),
    })
}

/// Sends `request` to `router` and hands each datagram that comes back to
/// `read`, until it decides (`Some`) or the resends run out (`None`).
fn exchange<T>(
    local: Ipv4Addr,
    router: SocketAddr,
    request: &[u8],
    mut read: impl FnMut(&[u8]) -> Option<T>,
) -> Result<Option<T>, MapError> {
    let io = |e: std::io::Error| MapError::Io(e.to_string());
    let socket = UdpSocket::bind((local, 0)).map_err(io)?;
    // Connected: the OS passes on only the router's own datagrams.
    socket.connect(router).map_err(io)?;
    let mut buf = [0u8; MAX_REPLY];
    let mut wait = FIRST_WAIT;
    for _ in 0..SENDS {
        // A guessed gateway that isn't there fails here on some systems
        // (no ARP answer): that is no answer, not a refusal (review M2).
        if socket.send(request).is_err() {
            return Ok(None);
        }
        let until = std::time::Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(left)).map_err(io)?;
            match socket.recv(&mut buf) {
                Ok(n) => {
                    if let Some(answer) = read(&buf[..n]) {
                        return Ok(Some(answer));
                    }
                }
                // A closed port's ICMP shows up as a reset on Windows:
                // nothing listens there, so there is no point resending.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return Ok(None),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break
                }
                // Unreachable host or network: nobody there.
                Err(_) => return Ok(None),
            }
        }
        wait *= 2;
    }
    Ok(None)
}

/// A granted mapping is usable only with a real port and a lease long
/// enough to be renewed in time.
fn usable(granted: Granted) -> Result<Granted, MapError> {
    if granted.external_port == 0 || granted.lifetime < MIN_LIFETIME {
        return Err(MapError::Refused("the router gave no port".into()));
    }
    Ok(granted)
}

/// A random PCP nonce. One is kept for the node's whole run, so a mapping
/// whose renewal was missed is still ours when asked again (RFC 6887
/// §11.3: a router gives a mapping only to the nonce that made it).
pub fn new_nonce() -> [u8; 12] {
    let mut nonce = [0u8; 12];
    // Without the OS's randomness, a fixed nonce still works: it only
    // guards against other hosts' requests, which the router checks by
    // address too.
    let _ = getrandom::getrandom(&mut nonce);
    nonce
}

/// Asks `router` to forward TCP `external` (0: any) to `internal` for
/// `lifetime` seconds: in PCP with `nonce`, or in NAT-PMP if the router
/// speaks only that, or if PCP got no answer at all. `previous` renews a
/// mapping in the protocol that made it: a PCP mapping only in PCP.
/// `Err(NoGateway)`: nothing answered.
pub fn map(
    router: SocketAddr,
    internal: SocketAddrV4,
    external: u16,
    lifetime: u32,
    nonce: [u8; 12],
    previous: Option<Protocol>,
) -> Result<(Protocol, Granted), MapError> {
    let local = *internal.ip();
    if previous != Some(Protocol::NatPmp) {
        let request = pcp_request(internal, external, lifetime, nonce);
        let reply = exchange(local, router, &request, |r| {
            match parse_pcp(r, &nonce, internal.port()) {
                PcpReply::NotOurs => None,
                other => Some(other),
            }
        })?;
        match reply {
            Some(PcpReply::Granted(g)) => return Ok((Protocol::Pcp { nonce }, usable(g)?)),
            Some(PcpReply::Refused(code)) => {
                return Err(MapError::Refused(format!("PCP result {code}")))
            }
            // Renewing a PCP mapping: no switch to NAT-PMP on a missed
            // answer (review M1).
            _ if previous.is_some() => return Err(MapError::NoGateway),
            // A NAT-PMP router, or none: NAT-PMP next.
            Some(PcpReply::UnsupportedVersion) | Some(PcpReply::NotOurs) | None => {}
        }
    }
    let request = pmp_request(internal.port(), external, lifetime);
    let reply = exchange(local, router, &request, |r| {
        match parse_pmp(r, internal.port()) {
            PmpReply::NotOurs => None,
            other => Some(other),
        }
    })?;
    match reply {
        Some(PmpReply::Granted(g)) => Ok((Protocol::NatPmp, usable(g)?)),
        Some(PmpReply::Refused(code)) => Err(MapError::Refused(format!("NAT-PMP result {code}"))),
        Some(PmpReply::NotOurs) | None => Err(MapError::NoGateway),
    }
}

/// Removes a mapping, best effort: the same request with a lifetime of 0
/// (RFC 6887 §15, RFC 6886 §3.4).
pub fn delete(router: SocketAddr, internal: SocketAddrV4, protocol: Protocol) {
    let local = *internal.ip();
    let _ = match protocol {
        Protocol::Pcp { nonce } => {
            let request = pcp_request(internal, 0, 0, nonce);
            exchange(local, router, &request, |r| {
                (parse_pcp(r, &nonce, internal.port()) != PcpReply::NotOurs).then_some(())
            })
        }
        Protocol::NatPmp => {
            let request = pmp_request(internal.port(), 0, 0);
            exchange(local, router, &request, |r| {
                (parse_pmp(r, internal.port()) != PmpReply::NotOurs).then_some(())
            })
        }
    };
}

/// Where to look for a PCP or NAT-PMP server from `local`: the default
/// gateway where the OS says (Windows, Linux), then the addresses home
/// routers sit at on `local`'s /24 (.1 and .254). Only private addresses
/// other than `local` itself, each once.
pub fn gateway_candidates(local: Ipv4Addr) -> Vec<Ipv4Addr> {
    let [a, b, c, _] = local.octets();
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for ip in default_gateways()
        .into_iter()
        .chain([Ipv4Addr::new(a, b, c, 1), Ipv4Addr::new(a, b, c, 254)])
    {
        if ip.is_private() && ip != local && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// The IPv4 default gateways the OS knows of.
#[cfg(target_os = "linux")]
fn default_gateways() -> Vec<Ipv4Addr> {
    std::fs::read_to_string("/proc/net/route")
        .map(|t| gateways_from_proc_route(&t))
        .unwrap_or_default()
}

/// Gateways of the default routes in `/proc/net/route`'s text: destination
/// 0, the gateway flag set, the address in network byte order printed as
/// a native integer.
pub fn gateways_from_proc_route(text: &str) -> Vec<Ipv4Addr> {
    const RTF_GATEWAY: u32 = 0x2;
    text.lines()
        .skip(1)
        .take(256)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let destination = u32::from_str_radix(fields.get(1)?, 16).ok()?;
            let gateway = u32::from_str_radix(fields.get(2)?, 16).ok()?;
            let flags = u32::from_str_radix(fields.get(3)?, 16).ok()?;
            (destination == 0 && flags & RTF_GATEWAY != 0 && gateway != 0)
                .then(|| Ipv4Addr::from(gateway.to_ne_bytes()))
        })
        .collect()
}

#[cfg(windows)]
fn default_gateways() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
    // SAFETY: GetBestRoute only writes the row it is given, a plain C
    // struct for which all-zero bytes are valid; the addresses are values.
    let (status, row) = unsafe {
        let mut row: MIB_IPFORWARDROW = std::mem::zeroed();
        // The route to TEST-NET-2, as `portmap::lan_ip`: nothing is sent.
        let to = u32::from_ne_bytes([198, 51, 100, 1]);
        (GetBestRoute(to, 0, &mut row), row)
    };
    if status != 0 {
        return Vec::new();
    }
    let hop = Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes());
    if hop.is_unspecified() {
        Vec::new()
    } else {
        vec![hop]
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn default_gateways() -> Vec<Ipv4Addr> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    const NONCE: [u8; 12] = [7; 12];

    fn internal() -> SocketAddrV4 {
        "192.168.1.20:29333".parse().unwrap()
    }

    /// The reply a PCP router sends to `request`, granting `port` for
    /// `lifetime`, with `result`.
    fn pcp_answer(request: &[u8], result: u8, port: u16, lifetime: u32) -> Vec<u8> {
        let mut r = request.to_vec();
        r[1] |= PCP_REPLY_BIT;
        r[2] = 0;
        r[3] = result;
        r[4..8].copy_from_slice(&lifetime.to_be_bytes());
        r[8..24].fill(0);
        r[42..44].copy_from_slice(&port.to_be_bytes());
        r
    }

    fn pmp_answer(request: &[u8], result: u16, port: u16, lifetime: u32) -> Vec<u8> {
        let mut r = vec![0u8; PMP_REPLY_SIZE];
        r[1] = request[1] | PMP_REPLY_BIT;
        r[2..4].copy_from_slice(&result.to_be_bytes());
        r[8..10].copy_from_slice(&request[4..6]);
        r[10..12].copy_from_slice(&port.to_be_bytes());
        r[12..16].copy_from_slice(&lifetime.to_be_bytes());
        r
    }

    #[test]
    fn requests_are_laid_out_as_the_rfcs_say() {
        let pcp = pcp_request(internal(), 40000, 3600, NONCE);
        assert_eq!(&pcp[..4], &[2, 1, 0, 0]);
        assert_eq!(&pcp[4..8], &3600u32.to_be_bytes());
        // ::ffff:192.168.1.20
        assert_eq!(
            &pcp[8..24],
            &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 168, 1, 20]
        );
        assert_eq!(&pcp[24..36], &NONCE);
        assert_eq!(&pcp[36..40], &[6, 0, 0, 0]);
        assert_eq!(&pcp[40..44], &[0x72, 0x95, 0x9c, 0x40]);
        assert_eq!(
            &pcp[44..60],
            &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0, 0, 0, 0]
        );

        let pmp = pmp_request(29333, 0, 7200);
        assert_eq!(pmp, [0, 2, 0, 0, 0x72, 0x95, 0, 0, 0, 0, 0x1c, 0x20]);
    }

    #[test]
    fn a_pcp_reply_must_be_an_answer_to_this_request() {
        let request = pcp_request(internal(), 0, 3600, NONCE);
        let good = pcp_answer(&request, 0, 41000, 1800);
        assert_eq!(
            parse_pcp(&good, &NONCE, 29333),
            PcpReply::Granted(Granted {
                external_port: 41000,
                lifetime: 1800
            })
        );
        // Another nonce, port or protocol, a request echoed back, a short
        // or long datagram: not ours.
        assert_eq!(parse_pcp(&good, &[8; 12], 29333), PcpReply::NotOurs);
        assert_eq!(parse_pcp(&good, &NONCE, 29334), PcpReply::NotOurs);
        let mut udp = good.clone();
        udp[36] = 17;
        assert_eq!(parse_pcp(&udp, &NONCE, 29333), PcpReply::NotOurs);
        assert_eq!(parse_pcp(&request, &NONCE, 29333), PcpReply::NotOurs);
        assert_eq!(parse_pcp(&good[..59], &NONCE, 29333), PcpReply::NotOurs);
        let mut long = good.clone();
        long.push(0);
        assert_eq!(parse_pcp(&long, &NONCE, 29333), PcpReply::NotOurs);
        assert_eq!(parse_pcp(&[], &NONCE, 29333), PcpReply::NotOurs);
        // A refusal (NOT_AUTHORIZED) is a refusal.
        let refused = pcp_answer(&request, 2, 0, 0);
        assert_eq!(parse_pcp(&refused, &NONCE, 29333), PcpReply::Refused(2));
        // A NAT-PMP router's answer to a PCP request, and PCP's own
        // UNSUPP_VERSION (header only).
        assert_eq!(
            parse_pcp(&[0, 129, 0, 1, 0, 0, 0, 9], &NONCE, 29333),
            PcpReply::UnsupportedVersion
        );
        let mut unsupported = good[..24].to_vec();
        unsupported[0] = 1;
        unsupported[3] = PCP_UNSUPP_VERSION;
        assert_eq!(
            parse_pcp(&unsupported, &NONCE, 29333),
            PcpReply::UnsupportedVersion
        );
    }

    #[test]
    fn a_nat_pmp_reply_must_be_for_this_port() {
        let request = pmp_request(29333, 0, 3600);
        let good = pmp_answer(&request, 0, 29333, 3600);
        assert_eq!(
            parse_pmp(&good, 29333),
            PmpReply::Granted(Granted {
                external_port: 29333,
                lifetime: 3600
            })
        );
        assert_eq!(parse_pmp(&good, 1), PmpReply::NotOurs);
        assert_eq!(parse_pmp(&good[..15], 29333), PmpReply::NotOurs);
        assert_eq!(parse_pmp(&request, 29333), PmpReply::NotOurs);
        // A UDP mapping's answer (opcode 129) is not ours.
        let mut udp = good.clone();
        udp[1] = 129;
        assert_eq!(parse_pmp(&udp, 29333), PmpReply::NotOurs);
        // Short errors are read (result 2: not authorized).
        assert_eq!(
            parse_pmp(&[0, 130, 0, 2, 0, 0, 0, 1], 29333),
            PmpReply::Refused(2)
        );
    }

    #[test]
    fn a_granted_mapping_needs_a_port_and_a_lease() {
        assert!(usable(Granted {
            external_port: 0,
            lifetime: 60
        })
        .is_err());
        assert!(usable(Granted {
            external_port: 1,
            lifetime: 0
        })
        .is_err());
    }

    /// A router on loopback: answers each datagram with `answer`'s reply
    /// (none: silence), and passes on what it received.
    fn mock_router(
        answer: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> (SocketAddr, mpsc::Receiver<Vec<u8>>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = socket.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = socket.recv_from(&mut buf) {
                let got = buf[..n].to_vec();
                if let Some(reply) = answer(&got) {
                    let _ = socket.send_to(&reply, from);
                }
                if tx.send(got).is_err() {
                    return;
                }
            }
        });
        (at, rx)
    }

    fn local() -> SocketAddrV4 {
        "127.0.0.1:29333".parse().unwrap()
    }

    #[test]
    fn a_pcp_router_maps_renews_with_the_same_nonce_and_deletes() {
        let (router, seen) = mock_router(|r| {
            (r[0] == PCP_VERSION).then(|| {
                let lifetime = u32::from_be_bytes([r[4], r[5], r[6], r[7]]);
                pcp_answer(r, 0, 41000, lifetime.min(1800))
            })
        });
        let (protocol, granted) = map(router, local(), 0, 3600, NONCE, None).unwrap();
        assert_eq!(protocol, Protocol::Pcp { nonce: NONCE });
        let Protocol::Pcp { nonce } = protocol else {
            panic!("not PCP: {protocol:?}");
        };
        assert_eq!(granted.external_port, 41000);
        assert_eq!(granted.lifetime, 1800);
        let first = seen.recv().unwrap();
        // Renewed with the same nonce, hoping for the same port.
        let (again, _) = map(router, local(), 41000, 3600, NONCE, Some(protocol)).unwrap();
        assert_eq!(again, protocol);
        let renewal = seen.recv().unwrap();
        assert_eq!(renewal[24..36], first[24..36]);
        assert_eq!(&renewal[42..44], &41000u16.to_be_bytes());
        delete(router, local(), protocol);
        let deleted = seen.recv().unwrap();
        assert_eq!(&deleted[4..8], &[0, 0, 0, 0]);
        assert_eq!(deleted[24..36], nonce);
    }

    #[test]
    fn a_nat_pmp_only_router_is_asked_again_in_nat_pmp() {
        let (router, seen) = mock_router(|r| match r[0] {
            // RFC 6886: an unknown version is answered "unsupported".
            PCP_VERSION => Some(vec![0, 128, 0, 1, 0, 0, 0, 5]),
            _ => Some(pmp_answer(r, 0, 29333, 3600)),
        });
        let (protocol, granted) = map(router, local(), 0, 3600, NONCE, None).unwrap();
        assert_eq!(protocol, Protocol::NatPmp);
        assert_eq!(granted.external_port, 29333);
        assert_eq!(seen.recv().unwrap()[0], PCP_VERSION);
        assert_eq!(seen.recv().unwrap()[0], PMP_VERSION);
        // Renewed and deleted in NAT-PMP alone.
        map(router, local(), 29333, 3600, NONCE, Some(protocol)).unwrap();
        assert_eq!(seen.recv().unwrap()[0], PMP_VERSION);
        delete(router, local(), protocol);
        let deleted = seen.recv().unwrap();
        assert_eq!(deleted[0], PMP_VERSION);
        assert_eq!(&deleted[6..12], &[0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn refusals_and_silence_are_errors_without_waiting_long() {
        let (router, _seen) =
            mock_router(|r| (r[0] == PCP_VERSION).then(|| pcp_answer(r, 2, 0, 0)));
        assert_eq!(
            map(router, local(), 0, 3600, NONCE, None),
            Err(MapError::Refused("PCP result 2".into()))
        );
        // A router that grants port 0 hasn't mapped anything.
        let (router, _seen) =
            mock_router(|r| (r[0] == PCP_VERSION).then(|| pcp_answer(r, 0, 0, 3600)));
        assert!(matches!(
            map(router, local(), 0, 3600, NONCE, None),
            Err(MapError::Refused(_))
        ));
        // Silence, and replies that aren't to this request: nothing
        // answered, after the resends (PCP, then NAT-PMP).
        let (router, _seen) = mock_router(|r| {
            let mut wrong = r.to_vec();
            wrong[1] |= PCP_REPLY_BIT;
            if wrong.len() == PCP_MAP_SIZE {
                wrong[24] ^= 1; // another request's nonce
            }
            Some(wrong)
        });
        let started = std::time::Instant::now();
        assert_eq!(
            map(router, local(), 0, 3600, NONCE, None),
            Err(MapError::NoGateway)
        );
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn a_missed_pcp_renewal_stays_pcp_and_short_leases_are_refused() {
        // PCP answered once, then silence: the renewal doesn't fall back to
        // NAT-PMP (which has no nonce) but reports nothing answered.
        let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let once = std::sync::Arc::clone(&answered);
        let (router, seen) = mock_router(move |r| {
            (r[0] == PCP_VERSION && !once.swap(true, std::sync::atomic::Ordering::SeqCst))
                .then(|| pcp_answer(r, 0, 41000, 3600))
        });
        let (protocol, _) = map(router, local(), 0, 3600, NONCE, None).unwrap();
        assert_eq!(
            map(router, local(), 41000, 3600, NONCE, Some(protocol)),
            Err(MapError::NoGateway)
        );
        let sent: Vec<Vec<u8>> = seen.try_iter().collect();
        assert!(sent.iter().all(|d| d[0] == PCP_VERSION), "no NAT-PMP asked");
        // A lease too short to renew in time is no mapping.
        let (router, _seen) =
            mock_router(|r| (r[0] == PCP_VERSION).then(|| pcp_answer(r, 0, 41000, 90)));
        assert!(matches!(
            map(router, local(), 0, 3600, NONCE, None),
            Err(MapError::Refused(_))
        ));
        // PCP's own UNSUPP_VERSION (header only), then NAT-PMP.
        let (router, _seen) = mock_router(|r| match r[0] {
            PCP_VERSION => {
                let mut h = pcp_answer(r, PCP_UNSUPP_VERSION, 0, 0);
                h.truncate(24);
                Some(h)
            }
            _ => Some(pmp_answer(r, 0, 29333, 3600)),
        });
        let (protocol, _) = map(router, local(), 0, 3600, NONCE, None).unwrap();
        assert_eq!(protocol, Protocol::NatPmp);
    }

    proptest::proptest! {
        /// Any datagram at all: the parsers never panic, and nothing but
        /// an exact-size reply is ever a grant.
        #[test]
        fn hostile_replies_never_panic(reply in proptest::collection::vec(proptest::num::u8::ANY, 0..1100)) {
            if let PcpReply::Granted(_) = parse_pcp(&reply, &NONCE, 29333) {
                proptest::prop_assert_eq!(reply.len(), PCP_MAP_SIZE);
            }
            if let PmpReply::Granted(_) = parse_pmp(&reply, 29333) {
                proptest::prop_assert_eq!(reply.len(), PMP_REPLY_SIZE);
            }
        }
    }

    #[test]
    fn only_private_gateways_are_tried() {
        let lan: Ipv4Addr = "192.168.1.20".parse().unwrap();
        let candidates = gateway_candidates(lan);
        assert!(candidates.contains(&"192.168.1.1".parse().unwrap()));
        assert!(candidates.contains(&"192.168.1.254".parse().unwrap()));
        assert!(candidates.iter().all(|ip| ip.is_private() && *ip != lan));
        // The router itself at .1 doesn't ask itself.
        assert!(
            !gateway_candidates("10.0.0.1".parse().unwrap()).contains(&"10.0.0.1".parse().unwrap())
        );
    }

    #[test]
    fn default_routes_are_read_from_proc_net_route() {
        let text = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
                    eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n\
                    eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n\
                    junk line\n";
        assert_eq!(
            gateways_from_proc_route(text),
            vec![Ipv4Addr::new(192, 168, 1, 1)]
        );
    }
}
