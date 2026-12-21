//! The optional status API for rig watchdogs (`--api 127.0.0.1:4068`).
//!
//! - Read-only by default: `GET /summary`, `/devices`, `/pool`.
//! - `POST /pause` and `/resume` work only when `--api-token` is set, and
//!   need `Authorization: Bearer <token>`.
//! - Bound to this computer unless `--api-allow-remote`. On a local bind,
//!   requests must name a local `Host`, so a web page cannot reach the API
//!   by pointing a domain at 127.0.0.1 (DNS rebinding).
//! - No browser access across sites: no CORS headers are sent.
//!
//! The request handling is a pure function, [`handle`], tested on its own;
//! the server loop around it only moves bytes.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use keystead_miner::{Miner, MinerStatus, PauseReason};
use serde_json::{json, Value};

/// Shortest control token accepted.
pub const MIN_TOKEN_CHARS: usize = 16;
/// Fewest different characters a control token must use (pentest F-36:
/// sixteen of one letter passed). Any random token clears it easily.
pub const MIN_TOKEN_DISTINCT_CHARS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiSettings {
    pub addr: SocketAddr,
    pub token: Option<String>,
    pub allow_remote: bool,
}

/// What the API can see and do. The miner's lanes in production; a fake in
/// tests.
pub trait Control: Send + Sync {
    /// Each lane's status: the CPU lane first, then the GPU lane if on.
    fn statuses(&self) -> Vec<MinerStatus>;
    /// Pauses or resumes every lane.
    fn set_paused(&self, paused: bool);
}

/// The running lanes (ADR 0067): RandomX on the CPU, KawPow on a GPU.
pub struct Lanes {
    pub cpu: Arc<Miner>,
    pub gpu: Option<Arc<Miner>>,
}

impl Control for Lanes {
    fn statuses(&self) -> Vec<MinerStatus> {
        std::iter::once(&self.cpu)
            .chain(self.gpu.as_ref())
            .map(|lane| lane.status())
            .collect()
    }

    /// Both lanes (pentest F-36: a watchdog pausing for heat left the GPU
    /// hashing).
    fn set_paused(&self, paused: bool) {
        self.cpu.set_paused(paused);
        if let Some(gpu) = &self.gpu {
            gpu.set_paused(paused);
        }
    }
}

/// Fixed facts about this run, for `/summary`.
#[derive(Clone, Debug)]
pub struct RunInfo {
    pub version: &'static str,
    pub network: &'static str,
    pub started: Instant,
}

pub struct Request<'a> {
    pub method: &'a str,
    /// Path and query, as sent.
    pub url: &'a str,
    pub host: Option<&'a str>,
    pub authorization: Option<&'a str>,
}

#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply { status, body }
}

fn paused_text(reason: Option<PauseReason>) -> Option<&'static str> {
    reason.map(|r| match r {
        PauseReason::OnBattery => "on battery",
        PauseReason::TooHot => "too hot",
        PauseReason::ByUser => "by request",
    })
}

/// Constant-time comparison of `given` with the `secret`: the time taken
/// depends on the given text's length only, so the check leaks neither how
/// many leading characters were right nor (pentest F-36) the secret's
/// length.
fn same_secret(given: &str, secret: &str) -> bool {
    let (given, secret) = (given.as_bytes(), secret.as_bytes());
    if secret.is_empty() {
        return false;
    }
    let mut diff = u8::from(given.len() != secret.len());
    for (i, x) in given.iter().enumerate() {
        diff |= x ^ secret[i % secret.len()];
    }
    diff == 0
}

/// One lane, as `/devices` and `/summary` list it.
fn lane_json(s: &MinerStatus) -> Value {
    json!({
        "device": if s.device.is_some() { "gpu" } else { "cpu" },
        "name": s.device,
        "algorithm": keystead_consensus::multi::algo_name(s.algo),
        "threads": s.threads,
        "hashes_per_second": s.hashes_per_second,
        "blocks_found": s.blocks_found,
        "temperature_c": s.temperature,
        "paused": paused_text(s.paused),
    })
}

/// Whether the `Host` header names this computer: the usual local names,
/// or exactly the address bound to, with its port.
fn local_host(host: Option<&str>, bound: SocketAddr) -> bool {
    let Some(host) = host else {
        return false;
    };
    let port = bound.port();
    host.eq_ignore_ascii_case(&bound.to_string())
        || ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .any(|name| host.eq_ignore_ascii_case(&format!("{name}:{port}")))
}

/// A problem, as a fixed category: the underlying error text can name the
/// node's address, which the API does not repeat.
fn problem(lanes: &[MinerStatus]) -> Option<&'static str> {
    lanes
        .iter()
        .any(|s| s.last_error.is_some())
        .then_some("cannot reach the node or submit work; see the miner's log")
}

/// Answers one request.
pub fn handle(
    request: &Request<'_>,
    settings: &ApiSettings,
    control: &dyn Control,
    info: &RunInfo,
) -> Reply {
    // On a local bind, only requests naming this computer are answered
    // (DNS rebinding). A remote bind has no single right name.
    if settings.addr.ip().is_loopback() && !local_host(request.host, settings.addr) {
        return reply(
            403,
            json!({"error": "requests must come from this computer"}),
        );
    }
    let path = request.url.split('?').next().unwrap_or("");
    let lanes = control.statuses();
    // The CPU lane's figures at the top level, as before; every lane under
    // `lanes` (their speeds are different algorithms, never summed).
    let Some(first) = lanes.first() else {
        return reply(503, json!({"error": "no mining lane is running"}));
    };
    match (request.method, path) {
        ("GET", "/summary") => reply(
            200,
            json!({
                "version": info.version,
                "network": info.network,
                "algorithm": keystead_consensus::multi::algo_name(first.algo),
                "fee_percent": 0,
                "uptime_seconds": info.started.elapsed().as_secs(),
                "threads": first.threads,
                "hashes_per_second": first.hashes_per_second,
                "total_hashes": first.total_hashes,
                "blocks_found": lanes.iter().map(|s| s.blocks_found).sum::<u64>(),
                "paused": paused_text(first.paused),
                "temperature_c": first.temperature,
                "error": problem(&lanes),
                "lanes": lanes.iter().map(lane_json).collect::<Vec<_>>(),
            }),
        ),
        ("GET", "/devices") => reply(200, Value::Array(lanes.iter().map(lane_json).collect())),
        ("GET", "/pool") => {
            // Solo mining: the "pool" is the user's own node. Its address
            // and token are not repeated here.
            let problem = problem(&lanes);
            reply(
                200,
                json!({"mode": "solo", "connected": problem.is_none(), "error": problem}),
            )
        }
        ("POST", "/pause" | "/resume") => {
            let Some(token) = &settings.token else {
                return reply(
                    403,
                    json!({"error": "control is off; start kstd-miner with --api-token to allow pause and resume"}),
                );
            };
            let given = request
                .authorization
                .and_then(|a| a.strip_prefix("Bearer "))
                .unwrap_or("");
            if !same_secret(given, token) {
                return reply(401, json!({"error": "missing or wrong token"}));
            }
            control.set_paused(path == "/pause");
            // The real state: resuming can still leave a battery or heat
            // pause in force, per lane.
            let lanes = control.statuses();
            reply(
                200,
                json!({
                    "paused": paused_text(lanes.first().and_then(|s| s.paused)),
                    "lanes": lanes.iter().map(lane_json).collect::<Vec<_>>(),
                }),
            )
        }
        (_, "/summary" | "/devices" | "/pool" | "/pause" | "/resume") => {
            reply(405, json!({"error": "method not allowed"}))
        }
        _ => reply(404, json!({"error": "not found"})),
    }
}

/// Largest request head (request line and headers) read.
const MAX_HEAD_BYTES: usize = 8 * 1024;
/// Longest one connection may take to send its request.
const REQUEST_DEADLINE: Duration = Duration::from_secs(3);

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

fn respond(stream: &mut TcpStream, answer: &Reply) {
    let body = answer.body.to_string();
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        answer.status,
        reason(answer.status),
        body.len()
    );
    // A client that went away is not our problem.
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()));
    // Close politely: stop sending, then read away a little of whatever the
    // client was still sending, so it sees the answer rather than a
    // "connection reset" from closing on unread data.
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

/// Reads one request head, within the size cap and the deadline. Never
/// reads a body: requests that announce one are refused.
fn read_head(stream: &mut TcpStream) -> Result<String, Reply> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if head.len() >= MAX_HEAD_BYTES {
            return Err(reply(431, json!({"error": "request too large"})));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return Err(reply(408, json!({"error": "request too slow"})));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(reply(400, json!({"error": "incomplete request"}))),
            Ok(n) => head.extend_from_slice(&chunk[..n.min(MAX_HEAD_BYTES)]),
            Err(_) => return Err(reply(408, json!({"error": "request too slow"}))),
        }
    }
    String::from_utf8(head).map_err(|_| reply(400, json!({"error": "bad request"})))
}

/// Serves one connection: parse, check, answer, close.
fn serve_one(mut stream: TcpStream, settings: &ApiSettings, control: &dyn Control, info: &RunInfo) {
    let _ = stream.set_write_timeout(Some(REQUEST_DEADLINE));
    let answer = match read_head(&mut stream) {
        Err(answer) => answer,
        Ok(head) => {
            let head = head.split("\r\n\r\n").next().unwrap_or("");
            let mut lines = head.split("\r\n");
            let mut first = lines.next().unwrap_or("").split(' ');
            let (method, url, version) = (first.next(), first.next(), first.next());
            let mut host = None;
            let mut authorization = None;
            let mut bad =
                !matches!(version, Some("HTTP/1.1" | "HTTP/1.0")) || first.next().is_some();
            let mut body = false;
            for line in lines {
                let Some((name, value)) = line.split_once(':') else {
                    bad = true;
                    continue;
                };
                let value = value.trim();
                match name.trim().to_ascii_lowercase().as_str() {
                    // Two Host headers are ambiguous: refuse rather than guess.
                    "host" => bad |= host.replace(value).is_some(),
                    "authorization" => bad |= authorization.replace(value).is_some(),
                    "content-length" => body |= value != "0",
                    "transfer-encoding" => body = true,
                    _ => {}
                }
            }
            match (method, url) {
                _ if body => reply(413, json!({"error": "request bodies are not accepted"})),
                (Some(method), Some(url)) if !bad => handle(
                    &Request {
                        method,
                        url,
                        host,
                        authorization,
                    },
                    settings,
                    control,
                    info,
                ),
                _ => reply(400, json!({"error": "bad request"})),
            }
        }
    };
    respond(&mut stream, &answer);
}

/// The listening socket, bound before mining starts so a taken port is
/// reported up front.
pub struct Bound {
    listener: TcpListener,
    pub addr: SocketAddr,
}

impl Bound {
    pub fn bind(addr: SocketAddr) -> Result<Bound, String> {
        let listener = TcpListener::bind(addr)
            .map_err(|e| format!("cannot open the status API on {addr}: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("the status API has no address: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot set up the status API: {e}"))?;
        Ok(Bound { listener, addr })
    }

    /// Starts serving, one connection at a time. Each connection gets at
    /// most a few seconds, so neither a slow client nor shutdown can hang.
    pub fn serve(self, settings: ApiSettings, control: Arc<dyn Control>, info: RunInfo) -> Api {
        let addr = self.addr;
        // The real port (when 0 was asked for), for the Host check.
        let settings = ApiSettings { addr, ..settings };
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let listener = self.listener;
        let handle = thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stream.set_nonblocking(false).is_ok() {
                            serve_one(stream, &settings, control.as_ref(), &info);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    // Out of file handles and the like: wait, then go on.
                    Err(e) => {
                        eprintln!("status API: {e}");
                        thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        });
        Api {
            stop,
            handle: Some(handle),
            addr,
        }
    }
}

/// A running API server.
pub struct Api {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    pub addr: SocketAddr,
}

impl Api {
    /// Stops serving and waits for the server thread (a few seconds at
    /// most, however a client behaves).
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::Mutex;

    use keystead_consensus::multi::{KAWPOW, RANDOMX};

    /// A CPU lane, and a GPU lane when `gpu`; each pausable on its own.
    struct Fake {
        paused: Mutex<bool>,
        gpu: Option<Mutex<bool>>,
    }

    fn lane(algo: u8, device: Option<&str>, paused: bool) -> MinerStatus {
        MinerStatus {
            algo,
            device: device.map(String::from),
            randomx_mode: None,
            preparing: false,
            threads: 4,
            hashes_per_second: 1234,
            total_hashes: 99,
            blocks_found: 2,
            shares_sent: 0,
            paused: paused.then_some(PauseReason::ByUser),
            temperature: Some(61.0),
            last_error: None,
            low_memory: None,
            capped: false,
        }
    }

    impl Control for Fake {
        fn statuses(&self) -> Vec<MinerStatus> {
            let mut lanes = vec![lane(RANDOMX, None, *self.paused.lock().unwrap())];
            if let Some(gpu) = &self.gpu {
                lanes.push(lane(KAWPOW, Some("a GPU"), *gpu.lock().unwrap()));
            }
            lanes
        }
        fn set_paused(&self, paused: bool) {
            *self.paused.lock().unwrap() = paused;
            if let Some(gpu) = &self.gpu {
                *gpu.lock().unwrap() = paused;
            }
        }
    }

    fn fake() -> Fake {
        Fake {
            paused: Mutex::new(false),
            gpu: None,
        }
    }

    /// Pentest F-36: with the GPU lane on, `/pause` pauses it too, and
    /// `/devices` and `/summary` show it, with each lane's own algorithm.
    #[test]
    fn both_lanes_are_shown_and_paused() {
        let f = Fake {
            paused: Mutex::new(false),
            gpu: Some(Mutex::new(false)),
        };
        let (s, i) = (settings(Some("0123456789abcdef")), info());
        let devices = handle(&get("/devices"), &s, &f, &i).body;
        assert_eq!(devices[0]["device"], "cpu");
        assert_eq!(devices[0]["algorithm"], "randomx");
        assert_eq!(devices[1]["device"], "gpu");
        assert_eq!(devices[1]["algorithm"], "kawpow");
        assert_eq!(devices[1]["name"], "a GPU");
        let summary = handle(&get("/summary"), &s, &f, &i).body;
        assert_eq!(summary["algorithm"], "randomx");
        assert_eq!(summary["blocks_found"], 4);
        assert_eq!(summary["lanes"].as_array().map(Vec::len), Some(2));
        let pause = Request {
            method: "POST",
            url: "/pause",
            host: Some("127.0.0.1:4068"),
            authorization: Some("Bearer 0123456789abcdef"),
        };
        let answer = handle(&pause, &s, &f, &i);
        assert_eq!(answer.status, 200);
        assert!(
            *f.gpu.as_ref().unwrap().lock().unwrap(),
            "the GPU kept hashing"
        );
        assert_eq!(answer.body["lanes"][1]["paused"], "by request");
    }

    /// Pentest F-36: the comparison doesn't depend on the secret's length,
    /// and still accepts only the exact token.
    #[test]
    fn the_token_check_is_exact() {
        let secret = "0123456789abcdef";
        assert!(same_secret(secret, secret));
        for wrong in [
            "",
            "0",
            "0123456789abcde",
            "0123456789abcdefg",
            "0123456789abcdeX",
        ] {
            assert!(!same_secret(wrong, secret), "{wrong}");
        }
        // A guess that repeats the secret is not the secret.
        assert!(!same_secret(&secret.repeat(2), secret));
        assert!(!same_secret("", ""));
    }

    fn info() -> RunInfo {
        RunInfo {
            version: "test",
            network: "regtest",
            started: Instant::now(),
        }
    }

    fn settings(token: Option<&str>) -> ApiSettings {
        ApiSettings {
            addr: "127.0.0.1:4068".parse().unwrap(),
            token: token.map(String::from),
            allow_remote: false,
        }
    }

    fn get(path: &str) -> Request<'_> {
        Request {
            method: "GET",
            url: path,
            host: Some("127.0.0.1:4068"),
            authorization: None,
        }
    }

    #[test]
    fn read_only_endpoints() {
        let (f, s, i) = (fake(), settings(None), info());
        let summary = handle(&get("/summary?x=1"), &s, &f, &i);
        assert_eq!(summary.status, 200);
        assert_eq!(summary.body["blocks_found"], 2);
        assert_eq!(summary.body["fee_percent"], 0);
        assert_eq!(
            handle(&get("/devices"), &s, &f, &i).body[0]["device"],
            "cpu"
        );
        assert_eq!(handle(&get("/pool"), &s, &f, &i).body["mode"], "solo");
        assert_eq!(handle(&get("/nope"), &s, &f, &i).status, 404);
        let mut post = get("/summary");
        post.method = "POST";
        assert_eq!(handle(&post, &s, &f, &i).status, 405);
    }

    #[test]
    fn control_needs_a_configured_token_and_the_right_one() {
        let (f, i) = (fake(), info());
        let pause = |auth: Option<&'static str>| Request {
            method: "POST",
            url: "/pause",
            host: Some("localhost:4068"),
            authorization: auth,
        };
        // No token configured: control is off entirely.
        assert_eq!(
            handle(&pause(Some("Bearer anything")), &settings(None), &f, &i).status,
            403
        );
        let s = settings(Some("0123456789abcdef"));
        assert_eq!(handle(&pause(None), &s, &f, &i).status, 401);
        assert_eq!(
            handle(&pause(Some("Bearer 0123456789abcdeX")), &s, &f, &i).status,
            401
        );
        assert_eq!(
            handle(&pause(Some("0123456789abcdef")), &s, &f, &i).status,
            401
        );
        assert!(!*f.paused.lock().unwrap());
        assert_eq!(
            handle(&pause(Some("Bearer 0123456789abcdef")), &s, &f, &i).status,
            200
        );
        assert!(*f.paused.lock().unwrap());
        assert_eq!(
            handle(&get("/summary"), &s, &f, &i).body["paused"],
            "by request"
        );
    }

    #[test]
    fn foreign_hosts_are_refused_on_a_local_bind() {
        let (f, s, i) = (fake(), settings(None), info());
        let mut evil = get("/summary");
        evil.host = Some("attacker.example:4068");
        assert_eq!(handle(&evil, &s, &f, &i).status, 403);
        evil.host = None;
        assert_eq!(handle(&evil, &s, &f, &i).status, 403);
        evil.host = Some("127.0.0.1:9999");
        assert_eq!(handle(&evil, &s, &f, &i).status, 403);
        // On a bind other computers can reach, any host may read (control
        // still needs the token). A loopback bind always checks.
        let remote = ApiSettings {
            addr: "0.0.0.0:4068".parse().unwrap(),
            allow_remote: true,
            ..settings(None)
        };
        evil.host = Some("rig-7:4068");
        assert_eq!(handle(&evil, &remote, &f, &i).status, 200);
    }

    fn serve(token: Option<&str>) -> Api {
        Bound::bind("127.0.0.1:0".parse().unwrap()).unwrap().serve(
            ApiSettings {
                addr: "127.0.0.1:0".parse().unwrap(),
                token: token.map(String::from),
                allow_remote: false,
            },
            Arc::new(fake()),
            info(),
        )
    }

    /// Sends raw bytes, returns the whole answer.
    fn exchange(api: &Api, raw: &str) -> String {
        let mut stream = TcpStream::connect(api.addr).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn serves_over_http() {
        let api = serve(None);
        let port = api.addr.port();
        let answer = exchange(
            &api,
            &format!("GET /summary HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        );
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains("application/json"));
        assert!(!answer
            .to_lowercase()
            .contains("access-control-allow-origin"));
        assert!(answer.contains("\"blocks_found\":2"));
        // Host names are not case-sensitive.
        let upper = exchange(
            &api,
            &format!("GET /pool HTTP/1.1\r\nHost: LOCALHOST:{port}\r\n\r\n"),
        );
        assert!(upper.starts_with("HTTP/1.1 200"), "{upper}");
        api.stop();
    }

    #[test]
    fn hostile_clients_cannot_hang_or_flood_it() {
        let api = serve(Some("0123456789abcdef"));
        let port = api.addr.port();
        let host = format!("Host: 127.0.0.1:{port}\r\n");
        // A body is announced but never sent: refused at once, not waited for.
        let started = Instant::now();
        let body = exchange(
            &api,
            &format!("POST /pause HTTP/1.1\r\n{host}Authorization: Bearer 0123456789abcdef\r\nContent-Length: 5000\r\n\r\n"),
        );
        assert!(body.starts_with("HTTP/1.1 413"), "{body}");
        assert!(started.elapsed() < Duration::from_secs(2));
        let chunked = exchange(
            &api,
            &format!("POST /pause HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n"),
        );
        assert!(chunked.starts_with("HTTP/1.1 413"), "{chunked}");
        // An endless header is cut off at the cap.
        let huge = exchange(
            &api,
            &format!("GET /summary HTTP/1.1\r\nX: {}\r\n", "a".repeat(20_000)),
        );
        assert!(huge.starts_with("HTTP/1.1 431"), "{huge}");
        // Two Host headers are ambiguous: refused.
        let twice = exchange(
            &api,
            &format!("GET /summary HTTP/1.1\r\n{host}Host: evil.example:{port}\r\n\r\n"),
        );
        assert!(twice.starts_with("HTTP/1.1 400"), "{twice}");
        // A client that never finishes its request is dropped after the
        // deadline, and the next one is served.
        let mut slow = TcpStream::connect(api.addr).unwrap();
        slow.write_all(b"GET /summary HTTP/1.1\r\n").unwrap();
        let next = exchange(&api, &format!("GET /summary HTTP/1.1\r\n{host}\r\n"));
        assert!(next.starts_with("HTTP/1.1 200"), "{next}");
        // And stopping never waits on a stuck client for long.
        let mut stuck = TcpStream::connect(api.addr).unwrap();
        stuck.write_all(b"GET /").unwrap();
        thread::sleep(Duration::from_millis(100));
        let stopping = Instant::now();
        api.stop();
        assert!(stopping.elapsed() < REQUEST_DEADLINE + Duration::from_secs(2));
        drop((slow, stuck));
    }

    #[test]
    fn a_taken_port_is_reported_before_mining_starts() {
        let first = Bound::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let err = Bound::bind(first.addr).err().unwrap();
        assert!(err.contains("cannot open the status API"));
    }
}
