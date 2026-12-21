//! Automatic port mapping on a home router (UPnP IGD, then PCP and
//! NAT-PMP; ADR 0113 and its addendum).
//!
//! A node behind a home router can dial out but nobody can dial in, so
//! the network's inbound room is the seeds' alone. When the node listens
//! beyond this machine and its address is a private (RFC 1918) one, this
//! asks the router, over UPnP, to forward a TCP port to it, and advertises
//! the port the router gave (ADR 0084: peers already learn the external IP
//! from the connection's source address). Nothing here is needed for a
//! node with a public address (seeds, servers), and it is never tried for
//! one, nor on regtest or a loopback listener.
//!
//! Minimal on purpose, with no new dependency: SSDP discovery over a std
//! UDP socket, the router's description and SOAP calls over the `ureq`
//! client the node already has. The router is untrusted LAN input: replies
//! are size-capped, only a private-address router that answered the
//! search is talked to, and every failure is quiet. The node then works as
//! before, dialling out only.
//!
//! A router with no UPnP is then asked in PCP or NAT-PMP ([`crate::natpmp`]),
//! at its default gateway's private address.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use keystead_consensus::Network;

use crate::natpmp;
use crate::node::Node;

/// How long a mapping is asked for; it is renewed at half this.
pub const LEASE_SECS: u32 = 60 * 60;
/// How long discovery waits for routers to answer.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(3);
/// Each HTTP call to the router.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
/// After a failed renewal, how long until the mapping is tried afresh.
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// Size caps on what the router sends.
const MAX_SSDP_REPLY: usize = 2048;
const MAX_DESCRIPTION: u64 = 64 * 1024;
const MAX_SOAP_REPLY: u64 = 16 * 1024;
/// SSDP replies read at most, per discovery.
const MAX_SSDP_REPLIES: usize = 32;
/// Other external ports tried when the router refuses the node's own.
const OTHER_PORTS: usize = 4;
const DESCRIPTION: &str = "Keystead node";

const SSDP_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const DEVICE_TYPES: [&str; 2] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
];
/// The WAN services that take port mappings, most capable first.
const SERVICES: [&str; 3] = [
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

/// Why no mapping was made. Logged once, never shown as an error: the node
/// works without one.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MapError {
    #[error("no UPnP, PCP or NAT-PMP router answered")]
    NoGateway,
    #[error("the router's description has no port-mapping service")]
    NoService,
    #[error("the router refused the mapping: {0}")]
    Refused(String),
    #[error("talking to the router failed: {0}")]
    Io(String),
}

/// A router's port-mapping service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gateway {
    /// Where SOAP calls go: `http://<router ip>:<port>/<path>`.
    pub control_url: String,
    pub service: &'static str,
}

/// How a mapping was made, so it is renewed and removed the same way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    Upnp(Gateway),
    /// PCP or NAT-PMP, at the router's address.
    Pmp {
        router: Ipv4Addr,
        protocol: natpmp::Protocol,
    },
}

impl Via {
    /// For the log: which protocol the router spoke.
    pub fn name(&self) -> &'static str {
        match self {
            Via::Upnp(_) => "UPnP",
            Via::Pmp {
                protocol: natpmp::Protocol::Pcp { .. },
                ..
            } => "PCP",
            Via::Pmp {
                protocol: natpmp::Protocol::NatPmp,
                ..
            } => "NAT-PMP",
        }
    }
}

/// A mapping made on the router.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub via: Via,
    pub external_port: u16,
    pub internal: SocketAddrV4,
    /// 0 when the router takes only permanent mappings.
    pub lease: u32,
}

/// Whether to try mapping at all, and for which local address: only a node
/// listening beyond this machine, advertising, with UPnP left on, off
/// regtest, whose address on the LAN is a private IPv4 one. `lan_ip` is the
/// machine's own address towards the internet (see [`lan_ip`]), used when
/// the listener is bound to every address.
pub fn mapping_target(
    listen: SocketAddr,
    network: Network,
    advertise: bool,
    upnp: bool,
    lan_ip: Option<IpAddr>,
) -> Option<SocketAddrV4> {
    if !upnp || !advertise || network == Network::Regtest || listen.ip().is_loopback() {
        return None;
    }
    let ip = if listen.ip().is_unspecified() {
        lan_ip?
    } else {
        listen.ip()
    };
    match ip {
        IpAddr::V4(v4) if v4.is_private() => Some(SocketAddrV4::new(v4, listen.port())),
        // A public address needs no mapping (seeds, servers); IPv6 has no
        // NAT to map through.
        _ => None,
    }
}

/// This machine's address on the route to the internet. A UDP "connect"
/// sends nothing; it only picks the route. TEST-NET-2, so nothing real is
/// named.
pub fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(198, 51, 100, 1), 9)).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// The running mapping, renewed on its own thread; [`PortMap::release`]
/// removes it from the router.
#[derive(Clone, Default)]
pub struct PortMap {
    current: Arc<Mutex<Option<Mapping>>>,
}

impl PortMap {
    /// The mapping now held, if any.
    pub fn mapping(&self) -> Option<Mapping> {
        self.current.lock().map(|m| m.clone()).unwrap_or(None)
    }

    /// Removes the mapping from the router, best effort (on a clean
    /// shutdown). Bounded by the HTTP timeout.
    pub fn release(&self) {
        let taken = self.current.lock().ok().and_then(|mut m| m.take());
        if let Some(mapping) = taken {
            let _ = delete_mapping(&mapping);
        }
    }
}

/// Starts mapping `internal` on a thread of its own: node startup never
/// waits for the router. On success the node advertises the external port
/// the router gave; on failure nothing changes. The mapping is renewed
/// before its lease ends, and tried again later if a renewal fails.
pub fn start(node: Arc<Node>, internal: SocketAddrV4) -> PortMap {
    let map = PortMap::default();
    let held = map.clone();
    let spawned = thread::Builder::new()
        .name("portmap".into())
        .spawn(move || run(&node, internal, &held));
    if spawned.is_err() {
        eprintln!("port mapping: couldn't start its thread");
    }
    map
}

fn run(node: &Node, internal: SocketAddrV4, held: &PortMap) {
    let mut said_failure = false;
    // One PCP nonce for the whole run: a mapping whose renewal was missed
    // is still ours when asked again (review M1).
    let nonce = natpmp::new_nonce();
    while !node.is_shutting_down() {
        let next = match map_once(internal, held.mapping().as_ref(), nonce) {
            Ok(mapping) => {
                // Shutdown began during the round, and `release` may have
                // run already: this mapping goes now, not in an hour.
                if node.is_shutting_down() {
                    let _ = delete_mapping(&mapping);
                    break;
                }
                // A PCP or NAT-PMP renewal may grant another lifetime: said
                // again only when the port or the protocol changes.
                let shown = |m: &Mapping| (m.external_port, m.via.name());
                if held.mapping().as_ref().map(shown) != Some(shown(&mapping)) {
                    println!(
                        "port mapping: the router forwards port {} to this node ({})",
                        mapping.external_port,
                        mapping.via.name()
                    );
                }
                node.set_advertise(Some(mapping.external_port));
                let renew = match mapping.lease {
                    0 => RETRY_AFTER * 3,
                    lease => Duration::from_secs(u64::from(lease / 2).max(60)),
                };
                if let Ok(mut m) = held.current.lock() {
                    *m = Some(mapping);
                }
                said_failure = false;
                renew
            }
            Err(e) => {
                // Said once: a router without UPnP fails the same way
                // every time.
                if !said_failure {
                    eprintln!("port mapping: none ({e}); this node dials out only");
                    said_failure = true;
                }
                // A mapping that stopped renewing no longer reaches us:
                // back to the listener's own port, as without UPnP.
                if let Ok(mut m) = held.current.lock() {
                    if m.take().is_some() {
                        node.set_advertise(Some(internal.port()));
                    }
                }
                RETRY_AFTER
            }
        };
        let until = Instant::now() + next;
        while Instant::now() < until && !node.is_shutting_down() {
            thread::sleep(Duration::from_millis(250));
        }
    }
    held.release();
}

/// One round: renews `current` on its router, or discovers and maps afresh:
/// over UPnP, or else PCP or NAT-PMP at the default gateway.
fn map_once(
    internal: SocketAddrV4,
    current: Option<&Mapping>,
    nonce: [u8; 12],
) -> Result<Mapping, MapError> {
    if let Some(m) = current {
        match &m.via {
            Via::Upnp(gateway) => {
                if add_mapping(gateway, m.external_port, internal, m.lease).is_ok() {
                    return Ok(m.clone());
                }
            }
            Via::Pmp { router, protocol } => {
                if let Ok(renewed) =
                    map_pmp(*router, internal, m.external_port, nonce, Some(*protocol))
                {
                    return Ok(renewed);
                }
            }
        }
    }
    let upnp = match discover(internal.ip()).and_then(|gateway| map_on(&gateway, internal)) {
        Ok(mapping) => return Ok(mapping),
        Err(e) => e,
    };
    let mut pmp = MapError::NoGateway;
    for router in natpmp::gateway_candidates(*internal.ip()) {
        match map_pmp(router, internal, internal.port(), nonce, None) {
            Ok(mapping) => return Ok(mapping),
            // A router answered and refused: the others are guesses.
            Err(e @ MapError::Refused(_)) => {
                pmp = e;
                break;
            }
            // Nobody there, or a socket error: the next guess (review M2).
            Err(_) => {}
        }
    }
    // The more telling: a router that answered rather than none.
    Err(match upnp {
        MapError::NoGateway => pmp,
        upnp => upnp,
    })
}

/// Asks `router` in PCP or NAT-PMP for `external` (the node's own port, or
/// the one it holds), renewing with `previous`'s protocol.
fn map_pmp(
    router: Ipv4Addr,
    internal: SocketAddrV4,
    external: u16,
    nonce: [u8; 12],
    previous: Option<natpmp::Protocol>,
) -> Result<Mapping, MapError> {
    let at = SocketAddr::from((router, natpmp::SERVER_PORT));
    let (protocol, granted) = natpmp::map(at, internal, external, LEASE_SECS, nonce, previous)?;
    Ok(Mapping {
        via: Via::Pmp { router, protocol },
        external_port: granted.external_port,
        internal,
        // Renewed at half of what was granted, never later than ours.
        lease: granted.lifetime.min(LEASE_SECS),
    })
}

/// Asks `gateway` for a mapping: the node's own port first, then a lease of
/// 0 if the router wants permanent ones, then (IGD 2) any port the router
/// picks, then a few other ports.
pub fn map_on(gateway: &Gateway, internal: SocketAddrV4) -> Result<Mapping, MapError> {
    let mut last = MapError::NoService;
    let mut lease = LEASE_SECS;
    let mut ports = vec![internal.port()];
    let mut seed = [0u8; 8];
    let _ = getrandom::getrandom(&mut seed);
    let mut r = u64::from_le_bytes(seed) | 1;
    for _ in 0..OTHER_PORTS {
        // xorshift: only to spread the tries, nothing secret.
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        ports.push(1024 + (r % (65535 - 1024)) as u16);
    }
    for (i, port) in ports.iter().enumerate() {
        match add_mapping(gateway, *port, internal, lease) {
            Ok(()) => return Ok(mapping(gateway, *port, internal, lease)),
            // OnlyPermanentLeasesSupported.
            Err(MapError::Refused(code)) if code == "725" && lease != 0 => {
                lease = 0;
                if add_mapping(gateway, *port, internal, 0).is_ok() {
                    return Ok(mapping(gateway, *port, internal, 0));
                }
            }
            Err(e) => last = e,
        }
        if i == 0 && gateway.service.ends_with(":2") {
            if let Ok(port) = add_any_mapping(gateway, internal, lease) {
                return Ok(mapping(gateway, port, internal, lease));
            }
        }
    }
    Err(last)
}

fn mapping(gateway: &Gateway, port: u16, internal: SocketAddrV4, lease: u32) -> Mapping {
    Mapping {
        via: Via::Upnp(gateway.clone()),
        external_port: port,
        internal,
        lease,
    }
}

/// Finds a router's port-mapping service on the LAN `local` is on.
pub fn discover(local: &Ipv4Addr) -> Result<Gateway, MapError> {
    let socket = UdpSocket::bind((*local, 0)).map_err(|e| MapError::Io(e.to_string()))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(300)))
        .map_err(|e| MapError::Io(e.to_string()))?;
    for device in DEVICE_TYPES {
        let search = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\n\
             MX: 2\r\nST: {device}\r\n\r\n"
        );
        let _ = socket.send_to(search.as_bytes(), SSDP_ADDR);
    }
    let until = Instant::now() + DISCOVER_TIMEOUT;
    let mut buf = [0u8; MAX_SSDP_REPLY];
    let mut tried = Vec::new();
    for _ in 0..MAX_SSDP_REPLIES {
        if Instant::now() >= until {
            break;
        }
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let Some(location) = ssdp_location(&buf[..n], from.ip()) else {
            continue;
        };
        if tried.contains(&location) {
            continue;
        }
        tried.push(location.clone());
        if let Ok(gateway) = describe(&location) {
            return Ok(gateway);
        }
    }
    Err(MapError::NoGateway)
}

/// The `LOCATION` of an SSDP reply, when it is plain HTTP on the private
/// address that sent the reply: the node never fetches from anywhere a
/// LAN packet points it to.
pub fn ssdp_location(reply: &[u8], from: IpAddr) -> Option<String> {
    let text = std::str::from_utf8(reply).ok()?;
    if !text.starts_with("HTTP/1.1 200") && !text.starts_with("HTTP/1.0 200") {
        return None;
    }
    let location = text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("location")
            .then(|| value.trim().to_string())
    })?;
    let (host, _) = split_http(&location)?;
    match (host, from) {
        (IpAddr::V4(h), IpAddr::V4(f)) if h == f && h.is_private() => Some(location),
        _ => None,
    }
}

/// `http://<ipv4>[:port]/path` → the address and the `http://host:port`
/// base. Anything else (a name, https, userinfo) is refused.
fn split_http(url: &str) -> Option<(IpAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (authority, 80),
    };
    let ip: Ipv4Addr = host.parse().ok()?;
    Some((IpAddr::V4(ip), format!("http://{ip}:{port}")))
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(HTTP_TIMEOUT)
        .redirects(0)
        .build()
}

fn read_capped(response: ureq::Response, cap: u64) -> Result<String, MapError> {
    let mut body = String::new();
    response
        .into_reader()
        .take(cap)
        .read_to_string(&mut body)
        .map_err(|e| MapError::Io(e.to_string()))?;
    Ok(body)
}

fn describe(location: &str) -> Result<Gateway, MapError> {
    let response = agent()
        .get(location)
        .call()
        .map_err(|e| MapError::Io(e.to_string()))?;
    let body = read_capped(response, MAX_DESCRIPTION)?;
    gateway_from_description(location, &body)
}

/// The port-mapping service in a router's device description, its control
/// URL made absolute on the same router. A control URL on another host is
/// refused.
pub fn gateway_from_description(location: &str, xml: &str) -> Result<Gateway, MapError> {
    let (router, base) = split_http(location).ok_or(MapError::NoService)?;
    for service in SERVICES {
        for block in xml.split("<service>").skip(1) {
            let block = block.split("</service>").next().unwrap_or("");
            if tag(block, "serviceType") != Some(service) {
                continue;
            }
            let Some(control) = tag(block, "controlURL") else {
                continue;
            };
            let url = if control.starts_with("http://") {
                match split_http(control) {
                    Some((ip, _)) if ip == router => control.to_string(),
                    _ => continue,
                }
            } else if control.starts_with('/') {
                format!("{base}{control}")
            } else {
                format!("{base}/{control}")
            };
            return Ok(Gateway {
                control_url: url,
                service,
            });
        }
    }
    Err(MapError::NoService)
}

/// The trimmed text of the first `<name>…</name>` in `xml` (any namespace
/// prefix on the tag is accepted, as routers' SOAP replies carry one).
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = xml;
    loop {
        let open = rest.find('<')?;
        rest = &rest[open + 1..];
        let end = rest.find('>')?;
        let head = &rest[..end];
        let local = head.rsplit(':').next().unwrap_or(head);
        if !head.starts_with('/') && local.trim_end_matches('/') == name {
            let body = &rest[end + 1..];
            let close = body.find("</")?;
            return Some(body[..close].trim());
        }
        rest = &rest[end + 1..];
    }
}

fn soap(gateway: &Gateway, action: &str, args: &[(&str, String)]) -> Result<String, MapError> {
    let mut body = String::new();
    for (name, value) in args {
        body.push_str(&format!("<{name}>{value}</{name}>"));
    }
    let envelope = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"{service}\">{body}</u:{action}></s:Body></s:Envelope>",
        service = gateway.service
    );
    let reply = agent()
        .post(&gateway.control_url)
        .set("Content-Type", "text/xml; charset=\"utf-8\"")
        .set("SOAPAction", &format!("\"{}#{action}\"", gateway.service))
        .send_string(&envelope);
    match reply {
        Ok(response) => read_capped(response, MAX_SOAP_REPLY),
        Err(ureq::Error::Status(_, response)) => {
            let body = read_capped(response, MAX_SOAP_REPLY)?;
            Err(MapError::Refused(
                tag(&body, "errorCode").unwrap_or("unknown").to_string(),
            ))
        }
        Err(e) => Err(MapError::Io(e.to_string())),
    }
}

fn add_mapping(
    gateway: &Gateway,
    external: u16,
    internal: SocketAddrV4,
    lease: u32,
) -> Result<(), MapError> {
    soap(
        gateway,
        "AddPortMapping",
        &[
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", external.to_string()),
            ("NewProtocol", "TCP".into()),
            ("NewInternalPort", internal.port().to_string()),
            ("NewInternalClient", internal.ip().to_string()),
            ("NewEnabled", "1".into()),
            ("NewPortMappingDescription", DESCRIPTION.into()),
            ("NewLeaseDuration", lease.to_string()),
        ],
    )
    .map(|_| ())
}

/// IGD 2: the router picks the external port and says which.
fn add_any_mapping(gateway: &Gateway, internal: SocketAddrV4, lease: u32) -> Result<u16, MapError> {
    let reply = soap(
        gateway,
        "AddAnyPortMapping",
        &[
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", internal.port().to_string()),
            ("NewProtocol", "TCP".into()),
            ("NewInternalPort", internal.port().to_string()),
            ("NewInternalClient", internal.ip().to_string()),
            ("NewEnabled", "1".into()),
            ("NewPortMappingDescription", DESCRIPTION.into()),
            ("NewLeaseDuration", lease.to_string()),
        ],
    )?;
    tag(&reply, "NewReservedPort")
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .ok_or_else(|| MapError::Refused("no port given".into()))
}

fn delete_mapping(mapping: &Mapping) -> Result<(), MapError> {
    let gateway = match &mapping.via {
        Via::Upnp(gateway) => gateway,
        Via::Pmp { router, protocol } => {
            let at = SocketAddr::from((*router, natpmp::SERVER_PORT));
            natpmp::delete(at, mapping.internal, *protocol);
            return Ok(());
        }
    };
    soap(
        gateway,
        "DeletePortMapping",
        &[
            ("NewRemoteHost", String::new()),
            ("NewExternalPort", mapping.external_port.to_string()),
            ("NewProtocol", "TCP".into()),
        ],
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ip: &str, port: u16) -> SocketAddr {
        SocketAddr::new(ip.parse().unwrap(), port)
    }

    #[test]
    fn only_a_private_lan_address_is_mapped() {
        let t = Network::Testnet;
        let lan: Option<IpAddr> = Some("192.168.1.20".parse().unwrap());
        // Every address, behind a home router: mapped for the LAN address.
        assert_eq!(
            mapping_target(at("0.0.0.0", 29333), t, true, true, lan),
            Some("192.168.1.20:29333".parse().unwrap())
        );
        for private in ["10.0.0.5", "172.16.3.4", "172.31.255.1", "192.168.0.2"] {
            assert!(mapping_target(at(private, 1), t, true, true, None).is_some());
        }
        // A public address (seeds, servers), and 172.32/100.64 which aren't
        // RFC 1918: skipped.
        for public in ["162.35.47.84", "8.8.8.8", "172.32.0.1", "100.64.0.1"] {
            assert_eq!(mapping_target(at(public, 1), t, true, true, None), None);
        }
        let public: Option<IpAddr> = Some("162.35.175.139".parse().unwrap());
        assert_eq!(
            mapping_target(at("0.0.0.0", 1), t, true, true, public),
            None
        );
        assert_eq!(mapping_target(at("0.0.0.0", 1), t, true, true, None), None);
        // Loopback, regtest, --no-advertise, --no-upnp: skipped.
        assert_eq!(mapping_target(at("127.0.0.1", 1), t, true, true, lan), None);
        assert_eq!(
            mapping_target(at("0.0.0.0", 1), Network::Regtest, true, true, lan),
            None
        );
        assert_eq!(mapping_target(at("0.0.0.0", 1), t, false, true, lan), None);
        assert_eq!(mapping_target(at("0.0.0.0", 1), t, true, false, lan), None);
        assert_eq!(mapping_target(at("::", 1), t, true, true, None), None);
    }

    #[test]
    fn only_the_router_that_answered_is_fetched() {
        let from: IpAddr = "192.168.1.1".parse().unwrap();
        let reply = |loc: &str| {
            format!("HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLocation: {loc}\r\n\r\n")
        };
        assert_eq!(
            ssdp_location(
                reply("http://192.168.1.1:5000/rootDesc.xml").as_bytes(),
                from
            ),
            Some("http://192.168.1.1:5000/rootDesc.xml".into())
        );
        // Another host, a public one, a name, https, userinfo: refused.
        for loc in [
            "http://192.168.1.2:5000/d.xml",
            "http://8.8.8.8/d.xml",
            "http://router.lan/d.xml",
            "https://192.168.1.1/d.xml",
            "http://x@192.168.1.1/d.xml",
        ] {
            assert_eq!(ssdp_location(reply(loc).as_bytes(), from), None, "{loc}");
        }
        assert_eq!(ssdp_location(b"NOTIFY * HTTP/1.1\r\n\r\n", from), None);
        assert_eq!(ssdp_location(&[0xff, 0xfe], from), None);
    }

    #[test]
    fn the_mapping_service_is_found_on_the_same_router() {
        let loc = "http://192.168.1.1:5000/rootDesc.xml";
        let desc = |service: &str, control: &str| {
            format!(
                "<root><device><serviceList>\
                 <service><serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType>\
                 <controlURL>/l3f</controlURL></service>\
                 <service><serviceType>{service}</serviceType>\
                 <controlURL>{control}</controlURL></service>\
                 </serviceList></device></root>"
            )
        };
        let g = gateway_from_description(
            loc,
            &desc(
                "urn:schemas-upnp-org:service:WANIPConnection:1",
                "/ctl/IPConn",
            ),
        )
        .unwrap();
        assert_eq!(g.control_url, "http://192.168.1.1:5000/ctl/IPConn");
        assert_eq!(g.service, SERVICES[1]);
        let ppp = gateway_from_description(
            loc,
            &desc(
                "urn:schemas-upnp-org:service:WANPPPConnection:1",
                "upnp/control",
            ),
        )
        .unwrap();
        assert_eq!(ppp.control_url, "http://192.168.1.1:5000/upnp/control");
        // A control URL on another host isn't followed.
        assert_eq!(
            gateway_from_description(loc, &desc(SERVICES[0], "http://10.0.0.9/ctl")),
            Err(MapError::NoService)
        );
        assert_eq!(
            gateway_from_description(loc, "<root></root>"),
            Err(MapError::NoService)
        );
    }

    #[test]
    fn tags_are_read_with_or_without_a_prefix() {
        let reply = "<s:Envelope><s:Body><u:AddAnyPortMappingResponse>\
                     <NewReservedPort>40123</NewReservedPort></u:AddAnyPortMappingResponse>\
                     <e:errorCode> 718 </e:errorCode></s:Body></s:Envelope>";
        assert_eq!(tag(reply, "NewReservedPort"), Some("40123"));
        assert_eq!(tag(reply, "errorCode"), Some("718"));
        assert_eq!(tag(reply, "missing"), None);
        assert_eq!(tag("<a><b", "b"), None);
    }

    /// A pretend router's SOAP endpoint on loopback: answers each call with
    /// the next reply from `replies` (status, body), and hands back every
    /// request body it saw.
    fn mock_router(replies: Vec<(u16, String)>) -> (Gateway, std::sync::mpsc::Receiver<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for (status, body) in replies {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut seen = Vec::new();
                let mut buf = [0u8; 4096];
                // Headers, then the body by its length.
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&seen);
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if seen.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&seen).into_owned());
                let reason = if status == 200 {
                    "OK"
                } else {
                    "Internal Server Error"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: text/xml\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let gateway = Gateway {
            control_url: format!("http://127.0.0.1:{port}/ctl/IPConn"),
            service: SERVICES[1],
        };
        (gateway, rx)
    }

    fn fault(code: &str) -> (u16, String) {
        (
            500,
            format!(
                "<s:Envelope><s:Body><s:Fault><detail><UPnPError>\
                 <errorCode>{code}</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>"
            ),
        )
    }

    fn ok() -> (u16, String) {
        (200, "<s:Envelope><s:Body/></s:Envelope>".into())
    }

    #[test]
    fn a_router_maps_the_nodes_own_port_and_releases_it() {
        let internal: SocketAddrV4 = "192.168.1.20:29333".parse().unwrap();
        let (gateway, seen) = mock_router(vec![ok(), ok()]);
        let mapping = map_on(&gateway, internal).unwrap();
        assert_eq!(mapping.external_port, 29333);
        assert_eq!(mapping.lease, LEASE_SECS);
        let call = seen.recv().unwrap();
        assert!(call.contains(
            "SOAPAction: \"urn:schemas-upnp-org:service:WANIPConnection:1#AddPortMapping\""
        ));
        assert!(call.contains("<NewInternalClient>192.168.1.20</NewInternalClient>"));
        assert!(call.contains("<NewProtocol>TCP</NewProtocol>"));
        // Released on shutdown.
        let map = PortMap::default();
        *map.current.lock().unwrap() = Some(mapping);
        map.release();
        assert!(seen.recv().unwrap().contains("#DeletePortMapping"));
        assert_eq!(map.mapping(), None);
    }

    #[test]
    fn a_taken_port_or_permanent_only_router_still_maps() {
        let internal: SocketAddrV4 = "10.0.0.7:29333".parse().unwrap();
        // ConflictInMappingEntry on the node's own port: another is tried.
        let (gateway, seen) = mock_router(vec![fault("718"), ok()]);
        let mapping = map_on(&gateway, internal).unwrap();
        assert_ne!(mapping.external_port, 29333);
        assert!(mapping.external_port >= 1024);
        let _ = seen.recv();
        assert!(seen.recv().unwrap().contains(&format!(
            "<NewExternalPort>{}</NewExternalPort>",
            mapping.external_port
        )));
        // OnlyPermanentLeasesSupported: asked again with a lease of 0.
        let (gateway, seen) = mock_router(vec![fault("725"), ok()]);
        let mapping = map_on(&gateway, internal).unwrap();
        assert_eq!((mapping.external_port, mapping.lease), (29333, 0));
        let _ = seen.recv();
        assert!(seen
            .recv()
            .unwrap()
            .contains("<NewLeaseDuration>0</NewLeaseDuration>"));
        // Refused every time: an error, nothing mapped.
        let (gateway, _seen) = mock_router(vec![fault("501"); 1 + OTHER_PORTS]);
        assert_eq!(
            map_on(&gateway, internal),
            Err(MapError::Refused("501".into()))
        );
    }

    /// No router on the network: discovery ends after its timeout with
    /// `NoGateway`, no panic. A loopback address stands for a LAN with no
    /// UPnP router on it (multicast from it reaches nothing).
    #[test]
    fn no_router_is_a_quiet_failure() {
        let started = Instant::now();
        assert_eq!(discover(&Ipv4Addr::LOCALHOST), Err(MapError::NoGateway));
        assert!(started.elapsed() < DISCOVER_TIMEOUT + Duration::from_secs(2));
    }
}
