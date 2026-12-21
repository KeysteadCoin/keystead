//! The JSON-RPC server (M4, `docs/exchange/kstd-exchange.md`): bitcoind's
//! wire shape on 127.0.0.1, and the loop that scans the node, sends
//! withdrawals again and runs the notify commands.
//!
//! A small, strict server on the standard library, as the repo's others
//! (`crates/explorer/src/http.rs`, the node's RPC). Every request is
//! hostile until it shows the secret:
//! - one request per connection, its head at most [`MAX_HEAD`] bytes, its
//!   body at most [`MAX_BODY`] with a `Content-Length` (no chunked bodies),
//!   all within [`REQUEST_DEADLINE`];
//! - at most [`MAX_CONNECTIONS`] at once: past that a connection is closed
//!   unread;
//! - POST only; the secret (the cookie token, or the fixed password) as
//!   `Bearer <secret>` or as Basic auth's password, compared in constant
//!   time; a wrong one waits [`WRONG_SECRET_DELAY`] before the answer (as
//!   bitcoind does);
//! - a batch holds at most [`MAX_BATCH`] calls.
//!
//! **One call at a time.** The index lives behind one lock, taken for each
//! call and for each scan pass: two withdrawals can never choose the same
//! coins, and no call sees a scan half done.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use keystead_consensus::Network;
use keystead_wallet_core::HdRoot;
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::methods::{code, dispatch, Ctx, RpcError};
use crate::node::NodeApi;
use crate::scanner::{scan, Gaps, Lookahead};
use crate::state::State;
use crate::status::{coins, ChainView, CoinState, Policy};
use crate::withdraw::{rebroadcast, Limits};

/// Largest request head read.
pub const MAX_HEAD: usize = 8 * 1024;
/// Largest body: a 200-payee `sendmany` is about 20 KB.
pub const MAX_BODY: usize = 1024 * 1024;
/// Calls in one batch at most.
pub const MAX_BATCH: usize = 100;
/// Connections served at once. (Any process on this machine can open
/// connections; this and the head deadline keep a slow one from holding
/// every place for long. It can't keep out a determined local one: protect
/// the machine.)
pub const MAX_CONNECTIONS: usize = 64;
/// Longest a caller may take to send the request's head.
pub const HEAD_DEADLINE: Duration = Duration::from_secs(3);
/// Longest a caller may take to send its whole request.
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
const WRITE_DEADLINE: Duration = Duration::from_secs(10);
/// The wait before refusing a wrong secret.
pub const WRONG_SECRET_DELAY: Duration = Duration::from_millis(250);
/// A withdrawal not seen in a block is sent again this often.
pub const REBROADCAST_SECS: u64 = 600;
/// Notifications waiting to run at most; past that one is dropped and the
/// log says so (they are hints: `listsinceblock` is the record).
pub const MAX_QUEUED_NOTIFICATIONS: usize = 10_000;

/// The cookie file's name in the data folder.
pub fn cookie_path(dir: &Path, network: Network) -> PathBuf {
    dir.join(format!("{}-exchange.cookie", network.name()))
}

/// Writes a fresh random token to the cookie file (only this account may
/// read it) and returns it.
pub fn write_cookie(dir: &Path, network: Network) -> Result<Zeroizing<String>> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(bytes.as_mut()).context("making the RPC token")?;
    let token = Zeroizing::new(hex::encode(&bytes[..]));
    let path = cookie_path(dir, network);
    // The last start's token: ours, replaced each start.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("replacing {}", path.display())),
    }
    let mut file = keystead_wallet_core::private_file::create_new_private(&path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(token.as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(token)
}

/// The commands run on events, bitcoind's `-walletnotify` and
/// `-blocknotify`: `%s` becomes the txid or block hash (hex, nothing else).
#[derive(Clone, Debug, Default)]
pub struct Notify {
    pub walletnotify: Option<String>,
    pub blocknotify: Option<String>,
}

/// Runs notify commands one after another on their own thread, so a slow
/// one never holds up a call or a scan.
struct Notifier {
    queue: SyncSender<String>,
}

impl Notifier {
    fn start() -> Self {
        let (queue, waiting) = sync_channel::<String>(MAX_QUEUED_NOTIFICATIONS);
        thread::spawn(move || {
            for command in waiting {
                if let Err(e) = run_command(&command) {
                    eprintln!("notify command failed: {e}");
                }
            }
        });
        Notifier { queue }
    }

    fn send(&self, template: &Option<String>, hex: &str) {
        let Some(template) = template else { return };
        // Only a hex id goes into the command (it reaches a shell).
        debug_assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return;
        }
        match self.queue.try_send(template.replace("%s", hex)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                eprintln!("notify queue full: dropped the notice for {hex}")
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

/// A notify command taking longer than this is stopped, so one that hangs
/// can't hold up every later notice.
pub const NOTIFY_TIMEOUT: Duration = Duration::from_secs(60);

fn run_command(command: &str) -> std::io::Result<()> {
    // The command line as the operator wrote it (quotes and all): Rust's
    // own quoting of an argument would reach cmd escaped and mangled.
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt as _;
        std::process::Command::new("cmd")
            .arg("/C")
            .raw_arg(command)
            .spawn()?
    };
    #[cfg(not(windows))]
    let mut child = std::process::Command::new("sh")
        .args(["-c", command])
        .spawn()?;
    let deadline = Instant::now() + NOTIFY_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                eprintln!("notify command exited with {status}");
            }
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!(
                "notify command still running after {}s: stopped",
                NOTIFY_TIMEOUT.as_secs()
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Everything the server and its loop share.
pub struct Service<N: NodeApi + Send + Sync> {
    state: Mutex<State>,
    root: HdRoot,
    node: N,
    network: Network,
    policy: Policy,
    limits: Limits,
    secrets: Vec<Zeroizing<String>>,
    notify: Notify,
    notifier: Notifier,
    /// Addresses derived ahead while scanning.
    gaps: Gaps,
    /// Whether finality was stalled at the last pass (logged on a change).
    stalled: std::sync::atomic::AtomicBool,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    // A panic in one call leaves the database as SQLite left it (every
    // write is one statement or a transaction): carry on.
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl<N: NodeApi + Send + Sync + 'static> Service<N> {
    /// `secrets`: the cookie token and, if set, the fixed password; at least
    /// one, none empty.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        state: State,
        root: HdRoot,
        node: N,
        policy: Policy,
        limits: Limits,
        secrets: Vec<Zeroizing<String>>,
        notify: Notify,
        gaps: Gaps,
    ) -> Result<Arc<Self>> {
        if secrets.is_empty() || secrets.iter().any(|s| s.len() < 16) {
            anyhow::bail!("the RPC needs a secret of at least 16 characters");
        }
        let network = state.network()?;
        // A `settxfee` from before this start is forgotten: the start-up
        // --fee-rate is the one in force.
        crate::withdraw::reset_fee_rate(&state)?;
        // Every other process on this data folder (a `call` beside this)
        // gets these caps at least.
        crate::withdraw::record_run_limits(&state, &limits)?;
        Ok(Arc::new(Service {
            state: Mutex::new(state),
            root,
            node,
            network,
            policy,
            limits,
            secrets,
            notify,
            notifier: Notifier::start(),
            gaps,
            stalled: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    /// Runs one call, as the RPC would (tests, and each item of a request).
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, RpcError> {
        let state = lock(&self.state);
        let ctx = Ctx {
            state: &state,
            root: Some(&self.root),
            network: self.network,
            policy: self.policy,
            limits: self.limits,
            node: Some(&self.node),
            now: now(),
        };
        let result = dispatch(&ctx, method, params);
        drop(state);
        if let (Ok(Value::String(txid)), "sendtoaddress" | "sendmany") = (&result, method) {
            self.notifier.send(&self.notify.walletnotify, txid);
        }
        result
    }

    /// One pass of the loop: scan, send again what needs it, notify.
    /// Whether the scan has caught up with the node.
    pub fn tick(&self) -> Result<bool> {
        let (report, tip_changed, credited) = {
            let state = lock(&self.state);
            let before = state.meta("tip_hash")?;
            let look = Lookahead {
                root: &self.root,
                deposit: self.gaps.deposit,
                change: self.gaps.change,
            };
            let scanned = scan(&state, &self.node, self.network.name(), now(), Some(&look));
            // Withdrawals are sent again even while the scan can't go on
            // (the node still loading, say).
            if let Err(e) = rebroadcast(&state, &self.node, now(), REBROADCAST_SECS) {
                eprintln!("sending withdrawals again: {e:#}");
            }
            let report = scanned?;
            let after = state.meta("tip_hash")?;
            for txid in crate::withdraw::fail_conflicted(&state)? {
                eprintln!(
                    "withdrawal {txid} can never be mined (a coin of it was spent by another \
                     transaction): marked failed, its other coins freed"
                );
            }
            let stalled = ChainView::read(&state)?.stalled(&self.policy);
            if stalled != self.stalled.swap(stalled, Ordering::SeqCst) {
                if stalled {
                    eprintln!(
                        "finality has stalled (over {} blocks behind the tip): deposits are held \
                         until it moves",
                        self.policy.stall_blocks
                    );
                } else {
                    eprintln!("finality is moving again");
                }
            }
            let credited = newly_credited(&state, &self.policy)?;
            (
                report,
                (before != after).then_some(after).flatten(),
                credited,
            )
        };
        for txid in report
            .new_txids
            .iter()
            .map(|t| t.to_string())
            .chain(credited)
        {
            self.notifier.send(&self.notify.walletnotify, &txid);
        }
        if let Some(hash) = tip_changed {
            self.notifier.send(&self.notify.blocknotify, &hash);
        }
        Ok(report.caught_up)
    }

    /// Scans forever: every `every` once caught up, at once while behind;
    /// errors are logged and tried again (a node restarting, say).
    pub fn run_loop(self: Arc<Self>, every: Duration) {
        thread::spawn(move || loop {
            match self.tick() {
                Ok(true) => thread::sleep(every),
                // Catching up: a moment between passes, so calls waiting
                // for the lock get it (a mutex isn't fair).
                Ok(false) => thread::sleep(Duration::from_millis(20)),
                Err(e) => {
                    eprintln!("scan: {e:#}");
                    thread::sleep(every.max(Duration::from_secs(5)));
                }
            }
        });
    }

    /// Listens on `addr` (127.0.0.1 only) and serves, each connection on its
    /// own thread. Returns the address bound.
    pub fn serve(self: &Arc<Self>, addr: SocketAddr) -> Result<SocketAddr> {
        if !addr.ip().is_loopback() {
            anyhow::bail!("the RPC listens on this machine only (127.0.0.1 or ::1)");
        }
        let listener = TcpListener::bind(addr).with_context(|| format!("listening on {addr}"))?;
        let bound = listener.local_addr()?;
        let service = Arc::clone(self);
        let open = Arc::new(AtomicUsize::new(0));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    open.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let service = Arc::clone(&service);
                let open = Arc::clone(&open);
                thread::spawn(move || {
                    service.connection(stream);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Ok(bound)
    }

    fn connection(&self, mut stream: TcpStream) {
        let _ = stream.set_write_timeout(Some(WRITE_DEADLINE));
        let (status, body) = match read_request(&mut stream) {
            Err(status) => (status, Vec::new()),
            Ok(req) => {
                if !authorized(req.authorization.as_deref(), &self.secrets) {
                    thread::sleep(WRONG_SECRET_DELAY);
                    (401, Vec::new())
                } else {
                    self.answer(&req.body)
                }
            }
        };
        write_response(&mut stream, status, &body);
    }

    /// The HTTP status and body for a request body (already authorised).
    pub fn answer(&self, body: &[u8]) -> (u16, Vec<u8>) {
        match parse_calls(body) {
            Err(reply) => (200, reply.to_string().into_bytes()),
            Ok(Calls::One(call)) => {
                let (reply, failed) = self.run(call);
                // bitcoind's old (1.0) rule: an error is HTTP 500, an
                // unknown method 404; JSON-RPC 2.0 is always 200.
                let status = match failed {
                    Some(c) if !reply_is_v2(&reply) => {
                        if c == code::METHOD_NOT_FOUND {
                            404
                        } else {
                            500
                        }
                    }
                    _ => 200,
                };
                (status, reply.to_string().into_bytes())
            }
            Ok(Calls::Batch(calls)) => {
                let replies: Vec<Value> = calls.into_iter().map(|c| self.run(c).0).collect();
                (200, Value::Array(replies).to_string().into_bytes())
            }
        }
    }

    fn run(&self, call: Result<Call, Value>) -> (Value, Option<i64>) {
        let call = match call {
            Ok(c) => c,
            Err(reply) => return (reply, Some(code::INVALID_REQUEST)),
        };
        match self.call(&call.method, &call.params) {
            Ok(result) => (call.reply(Ok(result)), None),
            Err(e) => {
                let c = e.code;
                (call.reply(Err(e)), Some(c))
            }
        }
    }
}

fn reply_is_v2(reply: &Value) -> bool {
    reply.get("jsonrpc").is_some()
}

/// Credited coins not yet told about: marked told, their txids (each once).
fn newly_credited(state: &State, policy: &Policy) -> Result<Vec<String>> {
    let view = ChainView::read(state)?;
    let mut out: Vec<String> = Vec::new();
    for c in coins(state, &view, policy)? {
        if c.status != CoinState::Credited || c.change {
            continue;
        }
        // Kept apart from the coins, which a rescan forgets and reads again.
        let changed = state.db().execute(
            "INSERT OR IGNORE INTO credited_told (txid, vout) VALUES (?1, ?2)",
            rusqlite::params![c.txid.0.to_vec(), c.vout as i64],
        )?;
        let txid = c.txid.to_string();
        if changed > 0 && !out.contains(&txid) {
            out.push(txid);
        }
    }
    Ok(out)
}

/// One request, as read.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub authorization: Option<String>,
    pub body: Vec<u8>,
}

/// What a request's head says.
#[derive(Debug, PartialEq, Eq)]
pub struct Head {
    pub content_length: usize,
    pub authorization: Option<String>,
}

/// Parses a request head (the bytes before the blank line): POST, a
/// single `Content-Length` of at most [`MAX_BODY`], no other transfer
/// coding. The HTTP status to refuse with otherwise.
pub fn parse_head(head: &[u8]) -> Result<Head, u16> {
    let text = std::str::from_utf8(head).map_err(|_| 400u16)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(400u16)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(_path), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") {
        return Err(505);
    }
    if method != "POST" {
        return Err(405);
    }
    let mut content_length = None;
    let mut authorization = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(400);
            }
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(400);
            }
            let n: usize = value.parse().map_err(|_| 413u16)?;
            if n > MAX_BODY {
                return Err(413);
            }
            content_length = Some(n);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(501);
        } else if name.eq_ignore_ascii_case("authorization") {
            if authorization.is_some() {
                return Err(400);
            }
            authorization = Some(value.to_string());
        }
    }
    Ok(Head {
        content_length: content_length.ok_or(411u16)?,
        authorization,
    })
}

fn read_request(stream: &mut TcpStream) -> Result<Request, u16> {
    let started = Instant::now();
    let head_deadline = started + HEAD_DEADLINE;
    let deadline = started + REQUEST_DEADLINE;
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return Err(431);
        }
        let n = read_some(stream, &mut chunk, head_deadline)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    if head_end > MAX_HEAD {
        return Err(431);
    }
    let head = parse_head(&buf[..head_end])?;
    let mut body = buf.split_off(head_end + 4);
    if body.len() > head.content_length {
        return Err(400);
    }
    while body.len() < head.content_length {
        let n = read_some(stream, &mut chunk, deadline)?;
        if body.len() + n > head.content_length {
            return Err(400);
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(Request {
        authorization: head.authorization,
        body,
    })
}

fn read_some(stream: &mut TcpStream, chunk: &mut [u8], deadline: Instant) -> Result<usize, u16> {
    let left = deadline
        .checked_duration_since(Instant::now())
        .ok_or(408u16)?;
    stream
        .set_read_timeout(Some(left.max(Duration::from_millis(1))))
        .map_err(|_| 500u16)?;
    match stream.read(chunk) {
        Ok(0) => Err(400),
        Ok(n) => Ok(n),
        Err(_) => Err(408),
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        reason(status),
        body.len()
    );
    if status == 401 {
        head.push_str("WWW-Authenticate: Basic realm=\"jsonrpc\"\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

/// Whether `authorization` shows one of `secrets`: `Bearer <secret>`, or
/// Basic auth with the secret as the password (any user name, as
/// bitcoind's `__cookie__`). Every secret is compared, in constant time.
pub fn authorized(authorization: Option<&str>, secrets: &[Zeroizing<String>]) -> bool {
    let Some(given) = authorization.and_then(presented_secret) else {
        return false;
    };
    secrets.iter().fold(false, |found, s| {
        constant_time_eq(&given, s.as_bytes()) | found
    })
}

fn presented_secret(authorization: &str) -> Option<Zeroizing<Vec<u8>>> {
    use base64::Engine as _;
    if let Some(token) = authorization.strip_prefix("Bearer ") {
        return Some(Zeroizing::new(token.trim().as_bytes().to_vec()));
    }
    let encoded = authorization.strip_prefix("Basic ")?;
    let decoded = Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .ok()?,
    );
    // A user name can't hold a colon (RFC 7617); the password can.
    let colon = decoded.iter().position(|&b| b == b':')?;
    Some(Zeroizing::new(decoded[colon + 1..].to_vec()))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// One call of a request.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub method: String,
    pub params: Value,
    pub id: Value,
    pub v2: bool,
}

impl Call {
    fn reply(&self, result: Result<Value, RpcError>) -> Value {
        let (result, error) = match result {
            Ok(r) => (r, Value::Null),
            Err(e) => (Value::Null, json!({"code": e.code, "message": e.message})),
        };
        if self.v2 {
            if error.is_null() {
                json!({"jsonrpc": "2.0", "result": result, "id": self.id})
            } else {
                json!({"jsonrpc": "2.0", "error": error, "id": self.id})
            }
        } else {
            json!({"result": result, "error": error, "id": self.id})
        }
    }
}

/// A request body: one call or a batch; a call that doesn't parse is its
/// error reply.
#[derive(Debug, PartialEq)]
pub enum Calls {
    One(Result<Call, Value>),
    Batch(Vec<Result<Call, Value>>),
}

fn error_reply(code: i64, message: &str) -> Value {
    json!({"result": null, "error": {"code": code, "message": message}, "id": null})
}

/// Parses a request body; the whole request's error reply if it isn't
/// JSON, or is an empty or too large batch.
pub fn parse_calls(body: &[u8]) -> Result<Calls, Value> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| error_reply(code::PARSE_ERROR, "Parse error"))?;
    match value {
        Value::Array(items) => {
            if items.is_empty() || items.len() > MAX_BATCH {
                return Err(error_reply(
                    code::INVALID_REQUEST,
                    &format!("a batch holds 1 to {MAX_BATCH} calls"),
                ));
            }
            Ok(Calls::Batch(items.into_iter().map(parse_call).collect()))
        }
        other => Ok(Calls::One(parse_call(other))),
    }
}

fn parse_call(value: Value) -> Result<Call, Value> {
    let Value::Object(mut o) = value else {
        return Err(error_reply(code::INVALID_REQUEST, "a call is an object"));
    };
    let id = o.remove("id").unwrap_or(Value::Null);
    let v2 = o.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let invalid = |message: &str| {
        let mut r = error_reply(code::INVALID_REQUEST, message);
        r["id"] = id.clone();
        r
    };
    let Some(Value::String(method)) = o.remove("method") else {
        return Err(invalid("method must be a string"));
    };
    let params = match o.remove("params") {
        None | Some(Value::Null) => Value::Array(vec![]),
        Some(p @ (Value::Array(_) | Value::Object(_))) => p,
        Some(_) => return Err(invalid("params must be a list or an object")),
    };
    Ok(Call {
        method,
        params,
        id,
        v2,
    })
}
