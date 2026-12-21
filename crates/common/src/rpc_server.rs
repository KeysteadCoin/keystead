//! A small, strict HTTP JSON-RPC server on the standard library: the node's
//! hardened RPC server (ADR 0027; pentest F-1 to F-5), moved here so the
//! node and `kstd-payout` share one server instead of two (payout plan
//! §2.4, Q12). Only the HTTP side lives here: what a call does is the
//! [`RpcHandler`]'s business.
//!
//! Every request is hostile until its secret checks out:
//! - The request line and headers: at most 8 KiB, within 1 second.
//! - The secret is checked **before** any body is read, so a caller without
//!   it never makes the server read or store more than the head.
//! - A body needs `Content-Length`, at most the configured size, and must
//!   arrive within the configured deadline; chunked bodies are refused.
//! - Each connection gets its own thread. Connections still sending their
//!   head and connections being served have separate budgets, so callers
//!   without the secret cannot crowd out real ones, and a slow client cannot
//!   hold the others up.
//! - Past the pending budget, a few places are kept for connections that
//!   have already sent a whole head carrying the secret (pentest F-2).
//! - A server without a secret (the node's merge-mining listener) counts
//!   places per source address too, an IPv6 /64 counting as one (pentest
//!   F-3), and refuses anything a web page could send.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use zeroize::Zeroizing;

/// Largest request line plus headers.
pub const MAX_HEAD: usize = 8 * 1024;
/// A local caller sends its head in microseconds; this is generous.
pub const HEAD_DEADLINE: Duration = Duration::from_secs(1);
/// The whole response must be written within this.
pub const RESPONSE_DEADLINE: Duration = Duration::from_secs(30);
/// How long the accept loop waits for a head that hasn't arrived yet when
/// deciding on a reserved place. A local client writes its head straight
/// after connecting; this only covers being accepted in between. Kept tiny:
/// the accept loop serves everyone while it waits.
const RESERVE_PEEK_GRACE: Duration = Duration::from_millis(2);

const BUSY: &str = "too many RPC connections; try again shortly";
const BUSY_SOURCE: &str = "too many connections from this address; try again shortly";

/// What answers the calls a server takes.
pub trait RpcHandler: Send + Sync + 'static {
    /// Answers one request body (already within the size limit and from an
    /// authenticated caller, if the server has secrets): an HTTP status and
    /// the JSON reply. `source` is the caller's [`source_key`].
    fn handle(&self, source: IpAddr, body: &[u8]) -> (u16, Value);

    /// As [`RpcHandler::handle`], the reply already serialized: for a
    /// handler that writes parts of its JSON itself (`kstd-payout` writes
    /// amounts as exact decimals, never through a float). By default,
    /// `handle`'s value as JSON text.
    fn handle_text(&self, source: IpAddr, body: &[u8]) -> (u16, String) {
        let (status, value) = self.handle(source, body);
        (status, value.to_string())
    }

    /// Whether the server is stopping: it then accepts no more connections,
    /// and a call that arrives is answered 503 instead of run.
    fn stopping(&self) -> bool;
}

/// Who may call a server.
#[derive(Clone)]
pub enum Auth {
    /// Callers must show one of `secrets`, as `Authorization: Bearer
    /// <secret>` or as the password of HTTP Basic auth.
    Secrets(Vec<Secret>),
    /// No secret (the node's merge-mining listener): nothing offered may be
    /// secret or control anything. Places are then also counted per source,
    /// and requests a web page could send are refused.
    Open {
        pending_per_source: usize,
        served_per_source: usize,
    },
}

/// One secret a caller may show, wiped from memory when dropped.
#[derive(Clone)]
pub struct Secret {
    pub value: Zeroizing<String>,
    /// With a user, Basic auth with this secret must also name that user (a
    /// Bearer token has no user and is still accepted); without one, any
    /// user name is accepted.
    pub user: Option<String>,
}

impl Secret {
    /// A secret any user name may show.
    pub fn any_user(value: impl Into<String>) -> Self {
        Secret {
            value: Zeroizing::new(value.into()),
            user: None,
        }
    }
}

/// A server's limits and who may call it.
#[derive(Clone)]
pub struct ServerConfig {
    pub auth: Auth,
    /// Largest request body accepted.
    pub max_body: usize,
    /// The whole body must arrive within this.
    pub body_deadline: Duration,
    /// Authenticated requests served at once; more are told to try again.
    pub max_connections: usize,
    /// Connections still sending their head (before the secret is known).
    pub max_pending: usize,
    /// Pending places past `max_pending` kept for connections whose whole
    /// head already carries a right secret (pentest F-2). Unused when the
    /// server has no secret.
    pub reserved_pending: usize,
    /// `--rpc-bind`'s allow-list: who may connect besides loopback. `None`:
    /// anyone who can reach the address.
    pub allow: Option<Vec<AllowNet>>,
    /// How long a caller with a wrong or missing secret waits before the
    /// refusal (Bitcoin Core waits 250 ms). `None`: refused at once.
    pub auth_failure_delay: Option<Duration>,
    /// The error message while [`RpcHandler::stopping`].
    pub stopping_message: &'static str,
    /// The name of each connection's thread.
    pub thread_name: &'static str,
}

/// Starts the server on its own thread and returns the bound address.
///
/// Connections are counted in two budgets: up to `max_pending` still sending
/// their head (cheap, and cut off after 1 second), and up to
/// `max_connections` that have shown the secret and are being served. So
/// connections that never authenticate cannot take the places of real
/// callers, and none can hold one for long.
pub fn serve<H: RpcHandler>(
    handler: Arc<H>,
    addr: SocketAddr,
    config: ServerConfig,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr)?;
    let local = listener.local_addr()?;
    // Polled, so the server notices shutdown.
    listener.set_nonblocking(true)?;
    let server = Arc::new(Server {
        handler,
        config,
        pending: Arc::new(AtomicUsize::new(0)),
        reserved: Arc::new(AtomicUsize::new(0)),
        working: Arc::new(AtomicUsize::new(0)),
        pending_by_source: Arc::new(Sources::default()),
        working_by_source: Arc::new(Sources::default()),
    });
    thread::spawn(move || {
        while !server.handler.stopping() {
            match listener.accept() {
                Ok((mut stream, peer)) => {
                    // Not on the allow-list: closed before a byte is read.
                    if !allowed(server.config.allow.as_deref(), peer.ip()) {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    let source = source_key(peer.ip());
                    let Some(place) = pending_place(&server, &stream, source) else {
                        refuse_busy(&mut stream);
                        continue;
                    };
                    if stream.set_nonblocking(false).is_err() {
                        continue;
                    }
                    let server = Arc::clone(&server);
                    let spare = stream.try_clone();
                    let spawned = thread::Builder::new()
                        .name(server.config.thread_name.into())
                        .spawn(move || handle(&server, source, place, stream));
                    // No thread to be had: say so rather than stop serving.
                    if spawned.is_err() {
                        if let Ok(mut stream) = spare {
                            refuse_busy(&mut stream);
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                // Out of file handles and the like: wait, then go on.
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        }
    });
    Ok(local)
}

/// What a server's connections share.
struct Server<H> {
    handler: Arc<H>,
    config: ServerConfig,
    pending: Arc<AtomicUsize>,
    reserved: Arc<AtomicUsize>,
    working: Arc<AtomicUsize>,
    pending_by_source: Arc<Sources>,
    working_by_source: Arc<Sources>,
}

/// Locks, taking the data even if a thread panicked while holding it: the
/// counts kept here stay meaningful (each change is one step).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// An error reply to the call with `id`.
pub fn error_reply(id: &Value, code: i32, message: &str) -> Value {
    json!({"result": null, "error": {"code": code, "message": message}, "id": id})
}

/// An error before any call was read (a refusal, or a request that isn't
/// one): no call's `id` to echo.
pub fn error_body(code: i32, message: &str) -> Value {
    error_reply(&Value::Null, code, message)
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Writes the response within a total deadline, then closes politely:
/// stop sending, and read away (a bounded amount of) whatever the client
/// was still sending, so it sees the answer rather than a "connection
/// reset" from closing on unread data.
fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let mut out = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        status_text(status),
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body.as_bytes());
    // The deadline covers the whole response, not each write, so a client
    // reading one byte at a time cannot hold the connection open.
    let deadline = Instant::now() + RESPONSE_DEADLINE;
    for part in out.chunks(16 * 1024) {
        let left = deadline.saturating_duration_since(Instant::now());
        // A caller that went away or stalls is not our problem.
        if left.is_zero()
            || stream.set_write_timeout(Some(left)).is_err()
            || stream.write_all(part).is_err()
        {
            return;
        }
    }
    let _ = stream.shutdown(Shutdown::Write);
    let drain_until = Instant::now() + Duration::from_secs(1);
    let mut sink = [0u8; 4_096];
    let mut drained = 0;
    while drained < 64 * 1024 {
        let left = drain_until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
}

/// One refusal: an HTTP status and a JSON-RPC error.
#[derive(Debug)]
struct Refusal(u16, i32, &'static str);

/// What the request line and headers said, plus any body bytes that
/// arrived with them.
struct Head {
    method: String,
    authorization: Option<String>,
    content_length: Option<usize>,
    /// The client waits for "100 Continue" before sending its body (curl
    /// does this for larger bodies).
    expect_continue: bool,
    /// The request came from a web page (browsers send `Origin`).
    origin: bool,
    /// `Content-Type: application/json`, which a page can't send to
    /// another site without the browser asking first.
    json: bool,
    body_start: Vec<u8>,
}

/// Reads one more chunk, waiting no later than `deadline`.
fn read_some(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Result<usize, Refusal> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
        return Err(Refusal(408, -32600, "request too slow"));
    }
    match stream.read(buf) {
        Ok(0) => Err(Refusal(400, -32600, "incomplete request")),
        Ok(n) => Ok(n),
        Err(_) => Err(Refusal(408, -32600, "request too slow")),
    }
}

fn read_head(stream: &mut TcpStream, deadline: Instant) -> Result<Head, Refusal> {
    let mut data = Vec::with_capacity(1_024);
    let mut chunk = [0u8; 1_024];
    let mut scanned = 0;
    let end = loop {
        // Only the new bytes (and the 3 before them) can complete the
        // blank line, so earlier data is not scanned again.
        if let Some(i) = data[scanned..].windows(4).position(|w| w == b"\r\n\r\n") {
            break scanned + i;
        }
        scanned = data.len().saturating_sub(3);
        if data.len() >= MAX_HEAD {
            return Err(Refusal(431, -32600, "request headers too large"));
        }
        let n = read_some(stream, &mut chunk, deadline)?;
        data.extend_from_slice(&chunk[..n]);
    };
    let body_start = data.split_off(end + 4);
    parse_head(&data[..end], body_start)
}

/// Parses a head (without its closing blank line).
fn parse_head(head: &[u8], body_start: Vec<u8>) -> Result<Head, Refusal> {
    let text = std::str::from_utf8(head).map_err(|_| Refusal(400, -32600, "bad request"))?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = first.next().unwrap_or("").to_string();
    let (target, version) = (first.next(), first.next());
    if target.is_none()
        || !matches!(version, Some("HTTP/1.1" | "HTTP/1.0"))
        || first.next().is_some()
    {
        return Err(Refusal(400, -32600, "bad request"));
    }
    let mut head = Head {
        method,
        authorization: None,
        content_length: None,
        expect_continue: false,
        origin: false,
        json: false,
        body_start,
    };
    for line in lines {
        let (name, value) =
            line.split_once(':')
                .ok_or(Refusal(400, -32600, "bad request header"))?;
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            // Two of these would be ambiguous: refuse rather than guess.
            "authorization" => {
                if head.authorization.replace(value.to_string()).is_some() {
                    return Err(Refusal(400, -32600, "two Authorization headers"));
                }
            }
            "content-length" => {
                let length = value
                    .parse()
                    .map_err(|_| Refusal(400, -32600, "bad Content-Length"))?;
                if head.content_length.replace(length).is_some() {
                    return Err(Refusal(400, -32600, "two Content-Length headers"));
                }
            }
            "transfer-encoding" => {
                return Err(Refusal(
                    400,
                    -32600,
                    "send the body with Content-Length, not chunked",
                ));
            }
            "expect" => head.expect_continue = value.eq_ignore_ascii_case("100-continue"),
            "origin" => head.origin = true,
            "content-type" => {
                head.json = value
                    .split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
            }
            _ => {}
        }
    }
    Ok(head)
}

/// Reads exactly the announced body, within the deadline.
fn read_body(
    stream: &mut TcpStream,
    head: Head,
    length: usize,
    deadline: Instant,
) -> Result<Vec<u8>, Refusal> {
    let mut body = head.body_start;
    body.truncate(length);
    let mut chunk = vec![0u8; 64 * 1024];
    while body.len() < length {
        let want = (length - body.len()).min(chunk.len());
        let n = read_some(stream, &mut chunk[..want], deadline)?;
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(body)
}

/// A network in an RPC allow-list (`--rpc-allow`): an address with a
/// prefix length, as `10.1.2.0/24` or `fd00::/64`, or one address alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllowNet {
    addr: IpAddr,
    prefix: u8,
}

impl std::str::FromStr for AllowNet {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (addr, prefix) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| format!("{s}: not an IP address or network"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => max,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("{s}: the prefix length must be 0 to {max}"))?,
        };
        // An IPv4 network written as IPv6 (`::ffff:10.0.0.0/104`) is that
        // IPv4 network; one whose prefix ends before the IPv4 part would
        // reach IPv6 addresses outside it, so it is refused (review).
        if let IpAddr::V6(v6) = addr {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return if prefix >= 96 {
                    Ok(AllowNet {
                        addr: IpAddr::V4(v4),
                        prefix: prefix - 96,
                    })
                } else {
                    Err(format!(
                        "{s}: write an IPv4 network as IPv4, or with a prefix of at least 96"
                    ))
                };
            }
        }
        Ok(AllowNet { addr, prefix })
    }
}

impl std::fmt::Display for AllowNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl AllowNet {
    /// Whether `ip` is in this network (an IPv4 address seen as IPv6,
    /// `::ffff:a.b.c.d`, counts as the IPv4 one).
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                prefix_match(&net.octets(), &ip.octets(), self.prefix)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                prefix_match(&net.octets(), &ip.octets(), self.prefix)
            }
            _ => false,
        }
    }

    /// Whether every address in this network is in `other`.
    fn within(&self, other: &AllowNet) -> bool {
        self.prefix >= other.prefix && other.contains(self.addr)
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Whether the first `prefix` bits of `a` and `b` agree.
fn prefix_match(a: &[u8], b: &[u8], prefix: u8) -> bool {
    let full = usize::from(prefix / 8);
    let rest = prefix % 8;
    if a[..full] != b[..full] {
        return false;
    }
    if rest == 0 {
        return true;
    }
    let mask = 0xFFu8 << (8 - rest);
    (a[full] & mask) == (b[full] & mask)
}

/// The address ranges the RPC may be opened to: private IPv4
/// (RFC 1918), shared address space (RFC 6598, which VPNs such as
/// Tailscale use), IPv6 unique local addresses, and loopback. Never a
/// public address and never "any".
const PRIVATE_NETS: [(IpAddr, u8); 7] = [
    (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8),
    (IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12),
    (IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16),
    (IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)), 10),
    (IpAddr::V4(Ipv4Addr::new(127, 0, 0, 0)), 8),
    (IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0)), 7),
    (IpAddr::V6(Ipv6Addr::LOCALHOST), 128),
];

fn is_private_net(net: &AllowNet) -> bool {
    PRIVATE_NETS
        .iter()
        .any(|&(addr, prefix)| net.within(&AllowNet { addr, prefix }))
}

/// Warnings for allow-list entries that are private but still risky: the
/// shared address space (100.64.0.0/10), which on an ISP's carrier-grade
/// NAT holds other customers, and networks wider than a /16 (IPv4) or a
/// /48 (IPv6).
pub fn allow_warnings(allow: &[AllowNet]) -> Vec<String> {
    let shared = AllowNet {
        addr: IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)),
        prefix: 10,
    };
    let mut out = Vec::new();
    for net in allow {
        if net.within(&shared) {
            out.push(format!(
                "warning: --rpc-allow {net} is in 100.64.0.0/10, which an internet provider's \
                 shared NAT also uses for other customers; allow it only for your own VPN \
                 (such as Tailscale)"
            ));
        }
        let wide = if net.addr.is_ipv4() { 16 } else { 48 };
        if net.prefix < wide {
            out.push(format!(
                "warning: --rpc-allow {net} is a wide network; allow only the machines that \
                 run your pool software"
            ));
        }
    }
    out
}

/// Checks `--rpc-bind` and `--rpc-allow` before anything listens: the
/// address must be a private one (never 0.0.0.0, `::` or a public
/// address), at least one allowed network must be given, and each must lie
/// wholly inside the private ranges, so no setting opens the RPC to the
/// internet.
pub fn check_private_rpc(bind: IpAddr, allow: &[AllowNet]) -> Result<(), String> {
    let bind = canonical(bind);
    if bind.is_unspecified() {
        return Err(format!(
            "--rpc-bind {bind}: listening on every address isn't allowed; give one private address"
        ));
    }
    if bind.is_loopback() {
        return Err(format!(
            "--rpc-bind {bind}: the RPC is always on 127.0.0.1; --rpc-bind is for a private address"
        ));
    }
    let single = AllowNet {
        addr: bind,
        prefix: if bind.is_ipv4() { 32 } else { 128 },
    };
    if !is_private_net(&single) {
        return Err(format!(
            "--rpc-bind {bind}: not a private address (10.0.0.0/8, 172.16.0.0/12, \
             192.168.0.0/16, 100.64.0.0/10 or fc00::/7)"
        ));
    }
    if allow.is_empty() {
        return Err("--rpc-bind needs at least one --rpc-allow network".into());
    }
    for net in allow {
        if !is_private_net(net) {
            return Err(format!(
                "--rpc-allow {net}: reaches beyond the private address ranges"
            ));
        }
    }
    Ok(())
}

/// Whether a connection from `ip` may be served: always from loopback,
/// otherwise only from a network on the allow-list, if there is one.
pub fn allowed(allow: Option<&[AllowNet]>, ip: IpAddr) -> bool {
    allow.is_none_or(|nets| canonical(ip).is_loopback() || nets.iter().any(|n| n.contains(ip)))
}

/// The key a caller's limits are kept under (pentest F-4, F-5): its
/// address, but an IPv6 address by its /64, the block one host or one
/// customer is usually given; an IPv4 address mapped into IPv6 as itself.
/// IPv6 loopback stays itself, so it is still seen as local ([`is_local`]).
pub fn source_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) if v6.is_loopback() => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

/// Whether a caller is on this host: 127.0.0.1 or ::1 (or IPv4 loopback
/// mapped into IPv6). The rest of 127.0.0.0/8 counts like any caller, so a
/// local process can't take a fresh allowance per address (review).
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4 == Ipv4Addr::LOCALHOST,
        IpAddr::V6(v6) => {
            v6 == Ipv6Addr::LOCALHOST || v6.to_ipv4_mapped() == Some(Ipv4Addr::LOCALHOST)
        }
    }
}

/// A pending place for a new connection, or `None` if there is none.
///
/// - A server without a secret: one of `max_pending`, at most
///   `pending_per_source` per source.
/// - With secrets: one of `max_pending`; when they are all taken, one of
///   `reserved_pending` for a caller that has already sent its whole head
///   with a secret (pentest F-2: silent local connections could otherwise
///   keep every place and refuse real callers).
fn pending_place<H>(server: &Server<H>, stream: &TcpStream, source: IpAddr) -> Option<Place> {
    let config = &server.config;
    match &config.auth {
        Auth::Open {
            pending_per_source, ..
        } => {
            let by_source = server.pending_by_source.take(source, *pending_per_source)?;
            let slot = Slot::take(&server.pending, config.max_pending)?;
            Some(Place {
                _slot: slot,
                _source: Some(by_source),
            })
        }
        Auth::Secrets { .. } => {
            let slot = Slot::take(&server.pending, config.max_pending).or_else(|| {
                if sent_a_secret(stream, &config.auth) {
                    Slot::take(&server.reserved, config.reserved_pending)
                } else {
                    None
                }
            })?;
            Some(Place {
                _slot: slot,
                _source: None,
            })
        }
    }
}

/// Whether the caller has already sent a whole head carrying a secret.
/// Looks without reading (a peek), so the connection's thread reads the
/// same bytes again, and waits at most [`RESERVE_PEEK_GRACE`].
fn sent_a_secret(stream: &TcpStream, auth: &Auth) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut data = vec![0u8; MAX_HEAD];
    for attempt in 0..2 {
        if attempt > 0 {
            thread::sleep(RESERVE_PEEK_GRACE);
        }
        let Ok(n) = stream.peek(&mut data) else {
            continue;
        };
        if let Some(end) = data[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            return parse_head(&data[..end], Vec::new()).is_ok_and(|head| authorized(&head, auth));
        }
    }
    false
}

/// Whether the head's `Authorization` satisfies `auth`.
fn authorized(head: &Head, auth: &Auth) -> bool {
    match auth {
        Auth::Open { .. } => true,
        Auth::Secrets(secrets) => head
            .authorization
            .as_deref()
            .and_then(presented)
            .is_some_and(|given| shows_secret(&given, secrets)),
    }
}

/// What an `Authorization` value carries.
struct Presented {
    /// The user of Basic auth; `None` for a Bearer token.
    user: Option<Zeroizing<Vec<u8>>>,
    secret: Zeroizing<Vec<u8>>,
}

/// The secret an `Authorization` value carries: a Bearer token, or the
/// password of Basic auth (`base64(user:password)`). The head is already
/// bounded to [`MAX_HEAD`], so the decoded value is too.
fn presented(authorization: &str) -> Option<Presented> {
    use base64::Engine as _;
    if let Some(token) = authorization.strip_prefix("Bearer ") {
        return Some(Presented {
            user: None,
            secret: Zeroizing::new(token.as_bytes().to_vec()),
        });
    }
    let encoded = authorization.strip_prefix("Basic ")?;
    let mut decoded = Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .ok()?,
    );
    // A user name can't hold a colon (RFC 7617); the password can.
    let colon = decoded.iter().position(|&b| b == b':')?;
    let secret = decoded.split_off(colon + 1);
    decoded.truncate(colon);
    Some(Presented {
        user: Some(decoded),
        secret: Zeroizing::new(secret),
    })
}

/// Whether `given` shows one of `secrets` (and its pinned user, for Basic
/// auth). Every secret is compared, and every user, so the time taken
/// doesn't say which matched.
fn shows_secret(given: &Presented, secrets: &[Secret]) -> bool {
    secrets.iter().fold(false, |found, s| {
        let secret_ok = constant_time_eq(&given.secret, s.value.as_bytes());
        let user_ok = match (&s.user, &given.user) {
            (Some(want), Some(got)) => constant_time_eq(got, want.as_bytes()),
            _ => true,
        };
        (secret_ok & user_ok) | found
    })
}

/// Compares without stopping at the first difference, so response timing
/// does not reveal how much of a guessed secret was right (the `subtle`
/// crate's comparison).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// Says "busy" from the accept loop without waiting on the caller:
/// [`respond`] waits up to a second for the caller to finish sending, and
/// the accept loop serves every connection, so silent callers would slow
/// everyone's way in (pentest F-2).
fn refuse_busy(stream: &mut TcpStream) {
    let body = error_body(-32000, BUSY).to_string();
    let out = format!(
        "HTTP/1.1 503 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        status_text(503),
        body.len()
    );
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    // A fresh connection's send buffer takes this whole.
    let _ = stream.write(out.as_bytes());
    let _ = stream.shutdown(Shutdown::Write);
    // Read away what has already arrived (not waiting for more), so
    // closing doesn't reset the connection before the caller reads this.
    let mut sink = [0u8; 4_096];
    for _ in 0..16 {
        match stream.read(&mut sink) {
            Ok(n) if n > 0 => {}
            _ => break,
        }
    }
}

/// One place in a budget, given back when dropped (also if the
/// connection's thread panics).
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(count: &Arc<AtomicUsize>, limit: usize) -> Option<Slot> {
        if count.fetch_add(1, Ordering::SeqCst) >= limit {
            count.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(Arc::clone(count)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Places held per source (by [`source_key`]). Holds only sources with a
/// place, so it is no larger than the budgets.
#[derive(Default)]
struct Sources(Mutex<BTreeMap<IpAddr, usize>>);

/// One source's place, given back when dropped.
struct SourceSlot(Arc<Sources>, IpAddr);

impl Sources {
    fn take(self: &Arc<Self>, source: IpAddr, limit: usize) -> Option<SourceSlot> {
        let mut held = lock(&self.0);
        let count = held.entry(source).or_insert(0);
        if *count >= limit {
            return None;
        }
        *count += 1;
        Some(SourceSlot(Arc::clone(self), source))
    }
}

impl Drop for SourceSlot {
    fn drop(&mut self) {
        let mut held = lock(&(self.0).0);
        if let Some(count) = held.get_mut(&self.1) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(&self.1);
            }
        }
    }
}

/// A connection's place in a budget, and its source's, if counted.
struct Place {
    _slot: Slot,
    _source: Option<SourceSlot>,
}

fn handle<H: RpcHandler>(
    server: &Server<H>,
    source: IpAddr,
    pending: Place,
    mut stream: TcpStream,
) {
    match request_body(&mut stream, server, source, pending) {
        Err(Refusal(status, code, message)) => {
            respond(&mut stream, status, &error_body(code, message).to_string())
        }
        Ok((body, _place)) => {
            // A call arriving as the server stops is not started.
            let (status, reply) = if server.handler.stopping() {
                (
                    503,
                    error_body(-32000, server.config.stopping_message).to_string(),
                )
            } else {
                server.handler.handle_text(source, &body)
            };
            respond(&mut stream, status, &reply);
        }
    }
}

/// Everything that must hold before the request is acted on, in order:
/// a well-formed head, POST, the secret, a place in the served budget, then
/// a bounded body.
fn request_body<H>(
    stream: &mut TcpStream,
    server: &Server<H>,
    source: IpAddr,
    pending: Place,
) -> Result<(Vec<u8>, Place), Refusal> {
    let config = &server.config;
    let started = Instant::now();
    let head = read_head(stream, started + HEAD_DEADLINE)?;
    if head.method != "POST" {
        return Err(Refusal(405, -32600, "use POST"));
    }
    if !authorized(&head, &config.auth) {
        // Still holding only a pending place, so a caller guessing secrets
        // can't take served places while it waits.
        if let Some(delay) = config.auth_failure_delay {
            thread::sleep(delay);
        }
        return Err(Refusal(401, -32000, "missing or wrong RPC token"));
    }
    let open = match config.auth {
        Auth::Open {
            served_per_source, ..
        } => Some(served_per_source),
        Auth::Secrets { .. } => None,
    };
    // Without a secret, a web page in the operator's browser could post to
    // the listener (review M1 of P5-4e): refuse anything a page sends,
    // which is anything with an Origin or without a JSON content type (a
    // page can't send that cross-site without the browser asking first).
    if open.is_some() && (head.origin || !head.json) {
        return Err(Refusal(
            403,
            -32600,
            "web pages may not call this server; send Content-Type: application/json",
        ));
    }
    let length = head
        .content_length
        .ok_or(Refusal(411, -32600, "Content-Length is required"))?;
    if length > config.max_body {
        return Err(Refusal(413, -32600, "request body too large"));
    }
    // With no secret to tell callers apart, no one source may take more
    // than a few of the served places (pentest F-3).
    let by_source = match open {
        None => None,
        Some(limit) => Some(server.working_by_source.take(source, limit).ok_or(Refusal(
            503,
            -32000,
            BUSY_SOURCE,
        ))?),
    };
    let slot =
        Slot::take(&server.working, config.max_connections).ok_or(Refusal(503, -32000, BUSY))?;
    drop(pending);
    if head.expect_continue && head.body_start.is_empty() && length > 0 {
        let _ = stream.set_write_timeout(Some(RESPONSE_DEADLINE));
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|_| Refusal(408, -32600, "request too slow"))?;
    }
    let body = read_body(stream, head, length, Instant::now() + config.body_deadline)?;
    Ok((
        body,
        Place {
            _slot: slot,
            _source: by_source,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn nets(list: &[&str]) -> Vec<AllowNet> {
        list.iter().map(|s| s.parse().unwrap()).collect()
    }

    #[test]
    fn allow_networks_parse_and_match_by_prefix() {
        let net: AllowNet = "10.1.2.0/24".parse().unwrap();
        assert!(net.contains(ip("10.1.2.200")));
        assert!(!net.contains(ip("10.1.3.1")));
        // An IPv4 caller seen on an IPv6 socket counts as itself.
        assert!(net.contains(ip("::ffff:10.1.2.7")));
        assert!(!net.contains(ip("fd00::1")));
        // A prefix that isn't a whole byte.
        let net: AllowNet = "172.16.0.0/12".parse().unwrap();
        assert!(net.contains(ip("172.31.255.255")));
        assert!(!net.contains(ip("172.32.0.0")));
        // One address alone.
        let one: AllowNet = "192.168.1.5".parse().unwrap();
        assert_eq!(one.to_string(), "192.168.1.5/32");
        assert!(one.contains(ip("192.168.1.5")) && !one.contains(ip("192.168.1.6")));
        let v6: AllowNet = "fd12:3456::/32".parse().unwrap();
        assert!(v6.contains(ip("fd12:3456::9")) && !v6.contains(ip("fd12:3457::9")));
        for bad in [
            "10.0.0.0/33",
            "fd00::/129",
            "10.0.0.0/x",
            "nothing",
            "10.0.0.0/",
        ] {
            assert!(bad.parse::<AllowNet>().is_err(), "{bad}");
        }
        // An IPv4 network written as IPv6 is that IPv4 network (review):
        // ::ffff:10.0.0.0/104 is 10.0.0.0/8, and a shorter prefix, which
        // would cover non-mapped IPv6 addresses, is refused.
        let mapped: AllowNet = "::ffff:10.0.0.0/104".parse().unwrap();
        assert_eq!(mapped, "10.0.0.0/8".parse().unwrap());
        assert!(mapped.contains(ip("10.9.9.9")) && !mapped.contains(ip("64:ff9b::808:808")));
        for bad in ["::ffff:10.0.0.0/8", "::ffff:10.0.0.0/95"] {
            assert!(bad.parse::<AllowNet>().is_err(), "{bad}");
        }
        assert!(check_private_rpc(ip("fd00::2"), &nets(&["::ffff:10.0.0.0/104"])).is_ok());
    }

    #[test]
    fn risky_private_allow_entries_are_warned_about() {
        assert!(allow_warnings(&nets(&["10.0.0.0/24", "fd00:1::/64"])).is_empty());
        assert_eq!(allow_warnings(&nets(&["100.100.1.2"])).len(), 1);
        assert_eq!(allow_warnings(&nets(&["10.0.0.0/8"])).len(), 1);
        assert_eq!(allow_warnings(&nets(&["fd00::/8"])).len(), 1);
        // Shared space and wide: both said.
        assert_eq!(allow_warnings(&nets(&["100.64.0.0/10"])).len(), 2);
    }

    /// `--rpc-bind` is an explicit opt-in to one private address, with an
    /// allow-list inside the private ranges: never "any", never public.
    #[test]
    fn the_rpc_opens_only_to_a_private_address_and_private_networks() {
        let lan = nets(&["10.0.0.0/24"]);
        assert!(check_private_rpc(ip("10.0.0.5"), &lan).is_ok());
        assert!(
            check_private_rpc(ip("192.168.1.2"), &nets(&["192.168.1.0/24", "10.9.9.9"])).is_ok()
        );
        assert!(check_private_rpc(ip("100.101.2.3"), &nets(&["100.64.0.0/10"])).is_ok());
        assert!(check_private_rpc(ip("fd00::2"), &nets(&["fd00::/64"])).is_ok());
        // Every address, or a public one: refused.
        for bind in [
            "0.0.0.0",
            "::",
            "8.8.8.8",
            "2001:db8::1",
            "172.32.0.1",
            "::ffff:0.0.0.0",
        ] {
            assert!(check_private_rpc(ip(bind), &lan).is_err(), "{bind}");
        }
        // Loopback is always served already.
        assert!(check_private_rpc(ip("127.0.0.1"), &lan).is_err());
        // An allow-list is required, and may not reach outside.
        assert!(check_private_rpc(ip("10.0.0.5"), &[]).is_err());
        for allow in [
            "0.0.0.0/0",
            "8.8.8.0/24",
            "10.0.0.0/7",
            "172.16.0.0/11",
            "::/0",
            "fc00::/6",
        ] {
            assert!(
                check_private_rpc(ip("10.0.0.5"), &nets(&[allow])).is_err(),
                "{allow}"
            );
        }
    }

    #[test]
    fn only_loopback_and_the_allow_list_are_served() {
        let lan = nets(&["10.0.0.0/24"]);
        assert!(allowed(Some(&lan), ip("10.0.0.9")));
        assert!(allowed(Some(&lan), ip("127.0.0.1")));
        assert!(allowed(Some(&lan), ip("::1")));
        assert!(!allowed(Some(&lan), ip("10.0.1.9")));
        assert!(!allowed(Some(&lan), ip("192.168.0.1")));
        // No list: whoever can reach the address (127.0.0.1's server).
        assert!(allowed(None, ip("10.0.1.9")));
    }

    fn head_with(authorization: &str) -> Head {
        let raw = format!("POST / HTTP/1.1\r\nAuthorization: {authorization}");
        parse_head(raw.as_bytes(), Vec::new()).unwrap()
    }

    fn basic(user: &str, password: &str) -> String {
        use base64::Engine as _;
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        format!("Basic {encoded}")
    }

    /// The node's rule (any user name, Bearer or Basic, either secret) and
    /// the payout service's pinned user (payout plan §2.4).
    #[test]
    fn secrets_and_a_pinned_user_are_checked() {
        let any_user = Auth::Secrets(vec![
            Secret::any_user("cookie-token"),
            Secret::any_user("fixed password"),
        ]);
        assert!(authorized(&head_with("Bearer cookie-token"), &any_user));
        assert!(authorized(
            &head_with(&basic("pool", "fixed password")),
            &any_user
        ));
        assert!(authorized(
            &head_with(&basic("", "cookie-token")),
            &any_user
        ));
        // A password may hold a colon; the user name can't.
        let colon = Auth::Secrets(vec![Secret::any_user("a:b")]);
        assert!(authorized(&head_with(&basic("u", "a:b")), &colon));
        assert!(!authorized(&head_with("Bearer wrong"), &any_user));
        assert!(!authorized(&head_with(&basic("pool", "wrong")), &any_user));
        assert!(!authorized(&head_with("Basic !!!"), &any_user));
        assert!(!authorized(&head_with("Digest x"), &any_user));
        let no_header = parse_head(b"POST / HTTP/1.1", Vec::new()).unwrap();
        assert!(!authorized(&no_header, &any_user));

        // The cookie with any user (Core's `__cookie__`), the fixed
        // password only with its pinned user.
        let pinned = Auth::Secrets(vec![
            Secret::any_user("cookie-token"),
            Secret {
                value: Zeroizing::new("fixed password".into()),
                user: Some("pool".into()),
            },
        ]);
        assert!(authorized(
            &head_with(&basic("__cookie__", "cookie-token")),
            &pinned
        ));
        assert!(!authorized(
            &head_with(&basic("pool", "cookie-token-x")),
            &pinned
        ));
        assert!(authorized(
            &head_with(&basic("pool", "fixed password")),
            &pinned
        ));
        assert!(!authorized(
            &head_with(&basic("other", "fixed password")),
            &pinned
        ));
        assert!(!authorized(&head_with(&basic("pool", "wrong")), &pinned));
        // A Bearer token names no user: the secret alone decides.
        assert!(authorized(&head_with("Bearer fixed password"), &pinned));
    }

    #[test]
    fn constant_time_eq_compares_whole_values() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(constant_time_eq(b"", b""));
    }
}
