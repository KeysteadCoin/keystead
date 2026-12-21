//! The public API's HTTP side: a small, strict server on the standard
//! library, in the style of `kstd-pool`'s stats listener and `kstd-miner`'s
//! status API. Every request is hostile.
//!
//! - One request per connection, its head at most [`MAX_HEAD`] bytes within
//!   [`HEAD_DEADLINE`]; a request announcing a body is refused unread.
//! - At most `max_connections` at once: past that a connection is closed at
//!   once, unread.
//! - GET only (and a CORS preflight OPTIONS); anything else is 405 before
//!   any other work.
//! - A per-client rate limit, in a bounded table (the least recently seen
//!   client goes first). The client is the TCP peer (an IPv6 address by its
//!   /64), except that with `behind_cloudflare` a loopback peer (the local
//!   `cloudflared`) is taken at its `CF-Connecting-IP` header's word.
//! - Every path checked ([`crate::route`]) before the node is asked.
//! - Answers cached per route, in a bounded table: the listing-site
//!   figures (`/stats`, `/supply`, the aliases) for `stats_cache_secs`,
//!   everything else for `cache_secs`.
//! - A network that hasn't launched (`not_launched`: mainnet before
//!   genesis) answers every one of its well-formed routes "not launched
//!   yet", without asking any node.
//! - Errors say only what kind they are: never an RPC message or token.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::api::{Answer, Api, Body};
use crate::route::{parse, Parsed, Route};

/// Largest request head (request line and headers) read.
pub const MAX_HEAD: usize = 8 * 1024;
/// Longest a connection may take to send its head.
pub const HEAD_DEADLINE: Duration = Duration::from_secs(3);
const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// Clients whose rate limit is remembered; past that the least recently
/// seen is forgotten.
pub const MAX_CLIENTS: usize = 4_096;
/// Answers cached at once.
pub const MAX_CACHED: usize = 512;

/// How the server runs.
#[derive(Clone, Debug)]
pub struct Config {
    /// The path every route sits under, such as `/testnet/v1`.
    pub prefix: String,
    /// The network's address prefix, for checking `/address/...`.
    pub hrp: &'static str,
    /// The one origin browsers may read answers from.
    pub allow_origin: String,
    /// How long an answer is reused, and the `max-age` sent; 0 caches
    /// nothing.
    pub cache_secs: u64,
    /// The same for the listing-site figures ([`Route::is_stats`]).
    pub stats_cache_secs: u64,
    /// A network served here only to say it hasn't launched: its API
    /// prefix (such as `/mainnet/v1`) and address prefix.
    pub not_launched: Option<(String, &'static str)>,
    /// Requests one client may make a minute (and in one burst).
    pub rate_per_minute: u64,
    pub max_connections: usize,
    /// Read the client from `CF-Connecting-IP` when the peer is loopback.
    pub behind_cloudflare: bool,
}

/// One request's head, as parsed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub cf_connecting_ip: Option<String>,
    /// It announced a body (a non-zero `Content-Length`, or chunked).
    pub has_body: bool,
}

/// A response, ready to write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The key a client's limit is kept under: its address, an IPv6 address by
/// its /64 (one host or customer usually has a whole one), an IPv4 address
/// mapped into IPv6 as itself.
pub fn client_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None if v6.is_loopback() => ip,
            None => {
                let s = v6.segments();
                IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
    }
}

/// Requests per minute per client, as a token bucket refilled
/// continuously (in millionths of a minute's request).
struct Limiter {
    per_minute: u64,
    clients: BTreeMap<IpAddr, (u128, Instant)>,
}

/// One request's cost, in the bucket's units: refilling `per_minute` of
/// these a microsecond gives `per_minute` requests a minute.
const COST: u128 = 60_000_000;

impl Limiter {
    fn allow(&mut self, client: IpAddr, now: Instant) -> bool {
        let full = u128::from(self.per_minute) * COST;
        if !self.clients.contains_key(&client) && self.clients.len() >= MAX_CLIENTS {
            if let Some(oldest) = self
                .clients
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(ip, _)| *ip)
            {
                self.clients.remove(&oldest);
            }
        }
        let (credit, last) = self.clients.entry(client).or_insert((full, now));
        let elapsed = now.saturating_duration_since(*last).as_micros();
        *credit = credit
            .saturating_add(elapsed.saturating_mul(u128::from(self.per_minute)))
            .min(full);
        *last = (*last).max(now);
        if *credit >= COST {
            *credit -= COST;
            true
        } else {
            false
        }
    }
}

/// Answers by route, each kept until its own expiry.
struct Cache {
    entries: BTreeMap<String, (Instant, Answer)>,
}

impl Cache {
    fn get(&self, key: &str, now: Instant) -> Option<Answer> {
        self.entries
            .get(key)
            .filter(|(expires, _)| now < *expires)
            .map(|(_, a)| a.clone())
    }

    fn put(&mut self, key: String, answer: Answer, now: Instant, ttl: Duration) {
        if ttl.is_zero() {
            return;
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_CACHED {
            self.entries.retain(|_, (expires, _)| now < *expires);
            if self.entries.len() >= MAX_CACHED {
                if let Some(soonest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (expires, _))| *expires)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&soonest);
                }
            }
        }
        self.entries.insert(key, (now + ttl, answer));
    }
}

/// The server: the API, its limits and its cache.
pub struct Server {
    api: Api,
    cfg: Config,
    limiter: Mutex<Limiter>,
    cache: Mutex<Cache>,
    /// Held while the node is asked for an answer not in the cache, so
    /// many requests arriving as an entry expires ask the node once, not
    /// once each (one `/summary` reads up to 1,000 blocks).
    filling: Mutex<()>,
    active: Arc<AtomicUsize>,
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

impl Server {
    pub fn new(api: Api, cfg: Config) -> Arc<Server> {
        Arc::new(Server {
            api,
            limiter: Mutex::new(Limiter {
                per_minute: cfg.rate_per_minute,
                clients: BTreeMap::new(),
            }),
            cache: Mutex::new(Cache {
                entries: BTreeMap::new(),
            }),
            filling: Mutex::new(()),
            active: Arc::new(AtomicUsize::new(0)),
            cfg,
        })
    }

    /// How long `route`'s answer is kept, and its `max-age`.
    fn ttl_secs(&self, route: &Route) -> u64 {
        if route.is_stats() {
            self.cfg.stats_cache_secs
        } else {
            self.cfg.cache_secs
        }
    }

    /// A response with the headers every answer carries, `max-age` the
    /// API's ordinary cache time.
    fn respond(&self, status: u16, body: Option<&Body>) -> Response {
        self.respond_for(status, body, self.cfg.cache_secs)
    }

    /// The same, with `max_age` seconds' caching for a 200 or 404.
    fn respond_for(&self, status: u16, body: Option<&Body>, max_age: u64) -> Response {
        let (content_type, bytes) = match body {
            Some(Body::Json(v)) => (
                "application/json; charset=utf-8",
                v.to_string().into_bytes(),
            ),
            Some(Body::Text(t)) => ("text/plain; charset=utf-8", t.clone().into_bytes()),
            None => ("", Vec::new()),
        };
        let mut headers = Vec::new();
        if !content_type.is_empty() {
            headers.push(("Content-Type", content_type.to_string()));
        }
        headers.push(("Access-Control-Allow-Origin", self.cfg.allow_origin.clone()));
        headers.push(("X-Content-Type-Options", "nosniff".to_string()));
        headers.push((
            "Content-Security-Policy",
            "default-src 'none'; frame-ancestors 'none'".to_string(),
        ));
        let cache = if matches!(status, 200 | 404) {
            format!("public, max-age={max_age}")
        } else {
            "no-store".to_string()
        };
        headers.push(("Cache-Control", cache));
        match status {
            405 => headers.push(("Allow", "GET, OPTIONS".to_string())),
            429 => headers.push(("Retry-After", "60".to_string())),
            204 => {
                headers.push(("Access-Control-Allow-Methods", "GET".to_string()));
                headers.push(("Access-Control-Allow-Headers", "Accept".to_string()));
                headers.push(("Access-Control-Max-Age", "600".to_string()));
            }
            _ => {}
        }
        Response {
            status,
            headers,
            body: bytes,
        }
    }

    fn error(&self, status: u16, message: &str) -> Response {
        self.respond(status, Some(&Body::Json(json!({ "error": message }))))
    }

    /// Who the client is: the peer, or behind Cloudflare a loopback peer's
    /// `CF-Connecting-IP`. `None` if that header is there and not an
    /// address.
    fn client(&self, req: &Request, peer: IpAddr) -> Option<IpAddr> {
        if self.cfg.behind_cloudflare && peer.is_loopback() {
            if let Some(header) = &req.cf_connecting_ip {
                return header.trim().parse().ok();
            }
        }
        Some(peer)
    }

    /// Answers one request from `peer`, in order: who the client is, its
    /// rate, the method, no body, the path; only then the cache and the
    /// node.
    pub fn handle(&self, req: &Request, peer: IpAddr, now: Instant) -> Response {
        let Some(client) = self.client(req, peer) else {
            return self.error(400, "bad request");
        };
        if !lock(&self.limiter).allow(client_key(client), now) {
            return self.error(429, "too many requests");
        }
        match req.method.as_str() {
            "GET" => {}
            "OPTIONS" => return self.respond(204, None),
            _ => return self.error(405, "method not allowed"),
        }
        if req.has_body {
            return self.error(400, "bad request");
        }
        if let Some((prefix, hrp)) = &self.cfg.not_launched {
            match parse(&req.target, prefix, hrp) {
                Parsed::Route(route) => return self.not_launched(&route, prefix),
                Parsed::Bad => return self.error(400, "bad request"),
                Parsed::NotFound => {}
            }
        }
        let route = match parse(&req.target, &self.cfg.prefix, self.cfg.hrp) {
            Parsed::Route(route) => route,
            Parsed::Bad => return self.error(400, "bad request"),
            Parsed::NotFound => return self.error(404, "not found"),
        };
        let ttl = self.ttl_secs(&route);
        let key = route.cache_key();
        let cached = lock(&self.cache).get(&key, now);
        let answer = match cached {
            Some(answer) => answer,
            None => {
                let _filling = lock(&self.filling);
                // Another request may have filled it while this one waited.
                if let Some(answer) = lock(&self.cache).get(&key, now) {
                    return self.respond_for(answer.status, Some(&answer.body), ttl);
                }
                let answer = self.api.answer(&route);
                // A 503 is never kept: the next request asks again.
                if matches!(answer.status, 200 | 404) {
                    lock(&self.cache).put(key, answer.clone(), now, Duration::from_secs(ttl));
                }
                answer
            }
        };
        self.respond_for(answer.status, Some(&answer.body), ttl)
    }

    /// A route of a network that hasn't launched: 404, saying so, as
    /// text for the bare-number routes and JSON for the rest.
    fn not_launched(&self, route: &Route, prefix: &str) -> Response {
        let network = prefix
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("");
        let body = if route.is_text() {
            Body::Text(format!("{network} not launched yet"))
        } else {
            Body::Json(json!({
                "error": "not launched",
                "network": network,
                "message": format!(
                    "Keystead {network} has not launched yet: there is no genesis block, so no height, supply or price."
                ),
            }))
        };
        self.respond_for(404, Some(&body), self.cfg.stats_cache_secs)
    }

    /// Connections being served right now (each holds a place among
    /// `max_connections` until its thread is done with it).
    pub fn active_connections(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// Serves `listener` until the process ends, each connection on its
    /// own thread, at most `max_connections` at once.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                // Out of file handles and the like: wait, then go on.
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            let Some(slot) = Slot::take(&self.active, self.cfg.max_connections) else {
                // Over the cap: closed at once, unread.
                drop(stream);
                continue;
            };
            let Ok(peer) = stream.peer_addr().map(|a| a.ip()) else {
                continue;
            };
            let server = Arc::clone(self);
            // No thread to be had: the connection is dropped, not served.
            let _ = thread::Builder::new()
                .name("public-api".into())
                .spawn(move || {
                    let _slot = slot;
                    server.serve_one(stream, peer);
                });
        }
    }

    fn serve_one(&self, mut stream: TcpStream, peer: IpAddr) {
        let response = match read_request(&mut stream) {
            Ok(req) => self.handle(&req, peer, Instant::now()),
            Err(status) => self.error(status, "bad request"),
        };
        write_response(&mut stream, &response);
    }
}

/// One place among the connections served, given back when dropped.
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

/// Parses a request head (without its closing blank line). `Err` with the
/// status to refuse it with.
pub fn parse_head(head: &str) -> Result<Request, u16> {
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, target, version) = (first.next(), first.next(), first.next());
    let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) =
        (method, target, version, first.next())
    else {
        return Err(400);
    };
    if method.is_empty() || target.is_empty() {
        return Err(400);
    }
    let mut req = Request {
        method: method.to_string(),
        target: target.to_string(),
        ..Request::default()
    };
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            // Two would be ambiguous: refused rather than guessed.
            "cf-connecting-ip" => {
                if req.cf_connecting_ip.replace(value.to_string()).is_some() {
                    return Err(400);
                }
            }
            "content-length" => req.has_body |= value != "0",
            "transfer-encoding" => req.has_body = true,
            _ => {}
        }
    }
    Ok(req)
}

/// Reads one request head within the size cap and the deadline. Never
/// reads a body.
fn read_request(stream: &mut TcpStream) -> Result<Request, u16> {
    let deadline = Instant::now() + HEAD_DEADLINE;
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if head.len() >= MAX_HEAD {
            return Err(431);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(408);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(400),
            Ok(n) => head.extend_from_slice(&chunk[..n]),
            Err(_) => return Err(408),
        }
    };
    let text = std::str::from_utf8(&head[..end]).map_err(|_| 400u16)?;
    parse_head(text)
}

fn write_response(stream: &mut TcpStream, response: &Response) {
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason(response.status)
    );
    for (name, value) in &response.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    ));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(&response.body);
    // A client that went away or reads too slowly is not our problem.
    if stream.set_write_timeout(Some(WRITE_DEADLINE)).is_err() || stream.write_all(&bytes).is_err()
    {
        return;
    }
    // Close politely: stop sending, then read away a little of whatever
    // the client was still sending, so it sees the answer rather than a
    // "connection reset".
    let _ = stream.shutdown(Shutdown::Write);
    let until = Instant::now() + Duration::from_millis(500);
    let mut sink = [0u8; 4_096];
    for _ in 0..16 {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        if !matches!(stream.read(&mut sink), Ok(n) if n > 0) {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn heads_parse_strictly() {
        let req = parse_head("GET /testnet/v1/summary HTTP/1.1\r\nHost: x\r\nAccept: */*").unwrap();
        assert_eq!(req.method, "GET");
        assert_eq!(req.target, "/testnet/v1/summary");
        assert!(!req.has_body);
        assert!(parse_head("GET /x HTTP/1.1\r\nContent-Length: 0").is_ok_and(|r| !r.has_body));
        assert!(parse_head("GET /x HTTP/1.1\r\nContent-Length: 5").is_ok_and(|r| r.has_body));
        assert!(
            parse_head("GET /x HTTP/1.1\r\nTransfer-Encoding: chunked").is_ok_and(|r| r.has_body)
        );
        let cf = parse_head("GET /x HTTP/1.1\r\ncf-connecting-ip: 192.0.2.1").unwrap();
        assert_eq!(cf.cf_connecting_ip.as_deref(), Some("192.0.2.1"));
        for bad in [
            "",
            "GET",
            "GET /x",
            "GET /x HTTP/2",
            "GET /x HTTP/1.1 extra",
            "GET  /x HTTP/1.1",
            "GET /x HTTP/1.1\r\nno colon here",
            "GET /x HTTP/1.1\r\nCF-Connecting-IP: 1.1.1.1\r\nCF-Connecting-IP: 2.2.2.2",
        ] {
            assert_eq!(parse_head(bad), Err(400), "{bad:?}");
        }
    }

    #[test]
    fn the_limiter_allows_its_rate_then_refills() {
        let now = Instant::now();
        let mut limiter = Limiter {
            per_minute: 60,
            clients: BTreeMap::new(),
        };
        let a = ip("192.0.2.1");
        assert_eq!((0..100).filter(|_| limiter.allow(a, now)).count(), 60);
        // Another client has its own allowance.
        assert!(limiter.allow(ip("192.0.2.2"), now));
        // One a second comes back.
        assert!(!limiter.allow(a, now + Duration::from_millis(500)));
        assert!(limiter.allow(a, now + Duration::from_millis(1_001)));
        assert!(!limiter.allow(a, now + Duration::from_millis(1_002)));
    }

    #[test]
    fn the_limiter_table_is_bounded_and_forgets_the_oldest() {
        let now = Instant::now();
        let mut limiter = Limiter {
            per_minute: 1,
            clients: BTreeMap::new(),
        };
        let first = ip("10.0.0.0");
        assert!(limiter.allow(first, now));
        assert!(!limiter.allow(first, now));
        for i in 1..=MAX_CLIENTS as u32 {
            let caller = IpAddr::from((10u32 << 24 | i).to_be_bytes());
            limiter.allow(caller, now + Duration::from_micros(u64::from(i)));
        }
        assert_eq!(limiter.clients.len(), MAX_CLIENTS);
        // The first was the least recently seen, so it was forgotten.
        assert!(!limiter.clients.contains_key(&first));
    }

    #[test]
    fn ipv6_clients_are_keyed_by_their_slash_64() {
        assert_eq!(client_key(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
        assert_eq!(client_key(ip("::ffff:192.0.2.7")), ip("192.0.2.7"));
        assert_eq!(client_key(ip("192.0.2.7")), ip("192.0.2.7"));
        assert_eq!(client_key(ip("::1")), ip("::1"));
    }

    #[test]
    fn the_cache_is_bounded() {
        let now = Instant::now();
        let mut cache = Cache {
            entries: BTreeMap::new(),
        };
        let ttl = Duration::from_secs(5);
        for i in 0..MAX_CACHED + 10 {
            cache.put(
                format!("k{i}"),
                Answer::not_found(),
                now + Duration::from_micros(i as u64),
                ttl,
            );
        }
        assert_eq!(cache.entries.len(), MAX_CACHED);
        assert!(cache.get("k0", now).is_none());
        assert!(cache.get(&format!("k{}", MAX_CACHED + 9), now).is_some());
        // Expired: not served.
        assert!(cache.get("k20", now + Duration::from_secs(6)).is_none());
        // Each entry keeps its own time: a longer one outlives it.
        cache.put(
            "long".into(),
            Answer::not_found(),
            now,
            Duration::from_secs(30),
        );
        assert!(cache.get("long", now + Duration::from_secs(29)).is_some());
        assert!(cache.get("long", now + Duration::from_secs(30)).is_none());
    }
}
