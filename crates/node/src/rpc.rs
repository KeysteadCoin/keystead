//! Local JSON-RPC interface.
//!
//! Requests are `POST /` with a body of `{"method": "...", "params": [...],
//! "id": ...}`, or an array of such calls (a batch, answered by an array in
//! order), and an `Authorization: Bearer <token>` header. Each reply
//! carries its call's `id`, as Bitcoin's and Namecoin's servers do. The
//! token is random per start and stored in the data directory's `.cookie`
//! file, so only processes that can read that file can control the node.
//!
//! The HTTP side is the shared strict server in
//! `keystead_common::rpc_server` (ADR 0027; moved there for `kstd-payout`,
//! payout plan Q12), with the node's limits:
//! - the request line and headers: at most 8 KiB, within 1 second;
//! - the token checked **before** any body is read;
//! - a body with `Content-Length`, at most [`MAX_BODY`], within 30 seconds;
//! - at most [`MAX_PENDING`] connections sending their head and
//!   [`MAX_CONNECTIONS`] served at once, plus [`RESERVED_PENDING`] places
//!   for callers whose whole head already carries the token (pentest F-2);
//! - the merge-mining listener, which has no token, counts places per
//!   source address too (an IPv6 /64 counting as one), and takes only
//!   bodies the size of P2Pool's calls, within 2 seconds (pentest F-3).

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use keystead_common::address;
pub use keystead_common::rpc_server::{
    allow_warnings, check_private_rpc, is_local, source_key, AllowNet,
};
use keystead_common::rpc_server::{
    error_body, error_reply, Auth, RpcHandler, Secret, ServerConfig,
};
use keystead_common::{Amount, Decode, Encode, Hash256, MAX_SUPPLY};
use keystead_consensus::block::MAX_BLOCK_SIZE;
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::monero::{MAX_AUX_BRANCH, MAX_MONERO_COINBASE, MAX_MONERO_HEADER};
use keystead_consensus::pow::mine;
use keystead_consensus::stake::{eligible_total, epoch_of};
use keystead_consensus::{Block, LockHash, Network, OutPoint, OutputKind, Tx, UtxoEntry};
use serde_json::{json, Value};

use crate::chain::Chain;
use crate::node::{lock, Node};
use crate::work;

/// Largest request body accepted: a maximum-size block in hex (for
/// `submitblock`), plus the JSON around it.
pub const MAX_BODY: usize = 2 * MAX_BLOCK_SIZE + 4_096;
const MAX_GENERATE: u64 = 1_000;
/// Blocks `getblocksummaries` lists per call: a page of a block list or a
/// lane's difficulty window, bounded so one call can't make the node read
/// the whole chain.
pub const MAX_SUMMARIES: u64 = 200;
/// Keys `getfinalityinfo true` lists, heaviest first (about 300 bytes
/// each): the rest are only counted, so one reply stays bounded however
/// many keys there are.
pub const MAX_FINALITY_KEYS: usize = 1_000;
const BODY_DEADLINE: Duration = Duration::from_secs(30);
/// Authenticated requests served at once; more are told to try again.
pub const MAX_CONNECTIONS: usize = 16;
/// Connections still sending their head (before the token is known).
pub const MAX_PENDING: usize = 64;
/// Pending places past [`MAX_PENDING`] kept for connections whose head,
/// already sent in full, carries the right token (pentest F-2). A handful:
/// the command-line tool and the miner make one call at a time.
pub const RESERVED_PENDING: usize = 8;

/// Monero transaction hashes a merge-mining solution's block may list, for
/// sizing [`MM_MAX_BODY`]. Real Monero blocks carry a few hundred at most.
const MM_TX_HASHES: usize = 4_096;
/// Largest body the merge-mining listener takes (pentest F-3): P2Pool's
/// biggest call is a solution, a Monero block blob in hex (the header, the
/// miner transaction, which pays every P2Pool miner and may be up to
/// [`MAX_MONERO_COINBASE`], and the transaction hashes) and the aux branch,
/// plus the JSON around them. About 460 KiB, against 2 MB for the full RPC.
pub const MM_MAX_BODY: usize = 2 * (MAX_MONERO_HEADER + MAX_MONERO_COINBASE + 32 * MM_TX_HASHES)
    + 67 * MAX_AUX_BRANCH
    + 8 * 1024;
/// The merge-mining listener's body deadline (pentest F-3): P2Pool sends
/// its whole call at once, and a slow body holds a served place.
pub const MM_BODY_DEADLINE: Duration = Duration::from_secs(2);
/// Served places one source may hold on the merge-mining listener (pentest
/// F-3); P2Pool has one or two calls in flight.
pub const MM_SERVED_PER_SOURCE: usize = 2;
/// Pending places one source may hold on the merge-mining listener, so one
/// address can't take every place of [`MAX_PENDING`].
pub const MM_PENDING_PER_SOURCE: usize = 8;

/// The merge-mining listener's rate limits (pre-testnet gate): calls a
/// second, and the burst allowed, per kind of call. Far above an honest
/// P2Pool at real difficulty (a few solutions a minute, a job request a
/// second or so); a submitted solution can cost a RandomX check.
pub const MM_SOLUTIONS: (u64, u64) = (20, 40);
pub const MM_JOBS: (u64, u64) = (20, 40);
/// The chain id (unknown methods are refused without being charged).
pub const MM_OTHER: (u64, u64) = (5, 10);
/// Ceilings for all remote callers together, per kind of call (pentest
/// F-5): many addresses (an IPv6 host has 2^64) mean many allowances
/// otherwise. A few times one caller's rate, so several honest P2Pools fit.
/// Loopback callers are outside them ([`is_local`]): P2Pool normally runs
/// on the node's own host, and remote callers mustn't be able to starve it.
pub const MM_GLOBAL_SOLUTIONS: (u64, u64) = (50, 100);
pub const MM_GLOBAL_JOBS: (u64, u64) = (50, 100);
pub const MM_GLOBAL_OTHER: (u64, u64) = (20, 40);

/// Callers whose buckets are kept; past that the least recently seen go.
const MM_CALLERS: usize = 256;

/// A token bucket: `burst` calls, refilled at `per_second`.
pub(crate) struct Bucket {
    /// In billionths of a call.
    nano: u128,
    last: Instant,
    per_second: u64,
    burst: u64,
}

impl Bucket {
    pub(crate) fn new((per_second, burst): (u64, u64), now: Instant) -> Self {
        Bucket {
            nano: u128::from(burst) * 1_000_000_000,
            last: now,
            per_second,
            burst,
        }
    }

    pub(crate) fn take(&mut self, now: Instant) -> bool {
        // Nanoseconds, so calls closer than a millisecond still refill.
        let elapsed = now.saturating_duration_since(self.last).as_nanos();
        self.last = self.last.max(now);
        let full = u128::from(self.burst) * 1_000_000_000;
        self.nano = self
            .nano
            .saturating_add(elapsed.saturating_mul(u128::from(self.per_second)))
            .min(full);
        if self.nano >= 1_000_000_000 {
            self.nano -= 1_000_000_000;
            true
        } else {
            false
        }
    }
}

/// One caller's buckets (or everyone's), one per kind of call.
struct CallerLimits {
    solutions: Bucket,
    jobs: Bucket,
    other: Bucket,
    seen: Instant,
}

/// Rates for solutions, jobs and other calls, as `(per second, burst)`.
type MmRates = ((u64, u64), (u64, u64), (u64, u64));

impl CallerLimits {
    fn new((solutions, jobs, other): MmRates, now: Instant) -> Self {
        CallerLimits {
            solutions: Bucket::new(solutions, now),
            jobs: Bucket::new(jobs, now),
            other: Bucket::new(other, now),
            seen: now,
        }
    }

    fn bucket(&mut self, call: MmCall) -> &mut Bucket {
        match call {
            MmCall::Solution => &mut self.solutions,
            MmCall::Job => &mut self.jobs,
            MmCall::Other => &mut self.other,
        }
    }
}

/// The merge-mining listener's rate limits, per caller (by
/// [`source_key`]), so one caller can't use up another's allowance (an
/// honest P2Pool on its own address keeps its own), and for every remote
/// caller together, so many addresses can't multiply the work (a local
/// P2Pool is outside that ceiling, so remote callers can't starve it).
struct MmLimits {
    callers: BTreeMap<IpAddr, CallerLimits>,
    global: CallerLimits,
    /// Whether loopback callers are outside `global` ([`is_local`]).
    local_exempt: bool,
}

/// The kinds of call the listener charges for; anything else is refused
/// without being charged.
#[derive(Clone, Copy)]
enum MmCall {
    Solution,
    Job,
    Other,
}

impl MmLimits {
    fn new(now: Instant, local_exempt: bool) -> Self {
        MmLimits {
            callers: BTreeMap::new(),
            global: CallerLimits::new((MM_GLOBAL_SOLUTIONS, MM_GLOBAL_JOBS, MM_GLOBAL_OTHER), now),
            local_exempt,
        }
    }

    /// Charges one call to `caller` and, unless it's local and loopback is
    /// exempt, to every
    /// remote caller's ceiling; refused if either is out. The caller's own
    /// bucket is asked first, so a caller over its own rate doesn't use up
    /// everyone's.
    fn allow(&mut self, caller: IpAddr, call: MmCall, now: Instant) -> bool {
        let local = self.local_exempt && is_local(caller);
        let caller = source_key(caller);
        if !self.callers.contains_key(&caller) && self.callers.len() >= MM_CALLERS {
            if let Some(oldest) = self
                .callers
                .iter()
                .min_by_key(|(_, c)| c.seen)
                .map(|(ip, _)| *ip)
            {
                self.callers.remove(&oldest);
            }
        }
        let limits = self
            .callers
            .entry(caller)
            .or_insert_with(|| CallerLimits::new((MM_SOLUTIONS, MM_JOBS, MM_OTHER), now));
        limits.seen = now;
        limits.bucket(call).take(now) && (local || self.global.bucket(call).take(now))
    }
}

pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl RpcError {
    fn invalid_params(message: impl Into<String>) -> Self {
        RpcError {
            code: -32602,
            message: message.into(),
        }
    }

    fn failed(message: impl ToString) -> Self {
        RpcError {
            code: -1,
            message: message.to_string(),
        }
    }
}

type RpcResult = Result<Value, RpcError>;

/// Starts the RPC server on its own thread and returns the bound address.
///
/// Connections are counted in two budgets: up to [`MAX_PENDING`] still
/// sending their head (cheap, and cut off after 1 second), and up to
/// [`MAX_CONNECTIONS`] that have shown the token and are being served. So
/// connections that never authenticate cannot take the slots of real
/// callers, and none can hold one for long. When the first budget is full,
/// a connection that has already sent its whole head with the token gets
/// one of [`RESERVED_PENDING`] places kept for it (pentest F-2).
pub fn serve(node: Arc<Node>, addr: SocketAddr, token: String) -> io::Result<SocketAddr> {
    serve_with_password(node, addr, token, None)
}

/// As [`serve`], also taking a fixed `password` (`--rpc-password-file`),
/// so pool software configured once keeps working when the node restarts
/// and its cookie token changes. Either secret works, as a Bearer token or
/// as the password of HTTP Basic auth (what merged-mining pool software
/// sends; any user name).
pub fn serve_with_password(
    node: Arc<Node>,
    addr: SocketAddr,
    token: String,
    password: Option<String>,
) -> io::Result<SocketAddr> {
    serve_full(node, addr, token, password, None)
}

/// As [`serve_with_password`] on a private address (`--rpc-bind`), taking
/// connections only from `allow` (`--rpc-allow`) and loopback; anything
/// else is closed before a byte is read. [`check_private_rpc`] must have
/// passed for `addr` and `allow`. The same token or password is needed as
/// on 127.0.0.1, and it crosses the network in plain HTTP, so this is for
/// a private network only (a pool server in the same rack, or a VPN).
pub fn serve_private(
    node: Arc<Node>,
    addr: SocketAddr,
    token: String,
    password: Option<String>,
    allow: Vec<AllowNet>,
) -> io::Result<SocketAddr> {
    serve_full(node, addr, token, password, Some(allow))
}

fn serve_full(
    node: Arc<Node>,
    addr: SocketAddr,
    token: String,
    password: Option<String>,
    allow: Option<Vec<AllowNet>>,
) -> io::Result<SocketAddr> {
    let secrets = std::iter::once(token)
        .chain(password)
        .map(Secret::any_user)
        .collect();
    let config = ServerConfig {
        auth: Auth::Secrets(secrets),
        max_body: MAX_BODY,
        body_deadline: BODY_DEADLINE,
        max_connections: MAX_CONNECTIONS,
        max_pending: MAX_PENDING,
        reserved_pending: RESERVED_PENDING,
        allow,
        auth_failure_delay: None,
        stopping_message: STOPPING,
        thread_name: "rpc",
    };
    // The full RPC has no shared limits for loopback to be exempt from.
    let handler = NodeRpc::new(node, Api::Full, false);
    keystead_common::rpc_server::serve(Arc::new(handler), addr, config)
}

/// Starts the merge-mining server for P2Pool (multi-algo §8.3, ADR 0071):
/// only P2Pool's three calls (`merge_mining_get_chain_id`,
/// `merge_mining_get_aux_block`, `merge_mining_submit_solution`), JSON-RPC
/// 2.0 with named parameters, and **no token**, since P2Pool can't send
/// one. Nothing it offers is secret or controls the node: it hands out
/// block templates and takes blocks, which anyone can relay over P2P.
/// The same HTTP limits apply, and tighter ones (pentest F-3): bodies of at
/// most [`MM_MAX_BODY`] within [`MM_BODY_DEADLINE`], and per source address
/// at most [`MM_PENDING_PER_SOURCE`] pending and [`MM_SERVED_PER_SOURCE`]
/// served places. Off unless the operator starts it; bind it to localhost
/// unless P2Pool runs elsewhere. Loopback callers are exempt from the
/// limits for all callers together ([`is_local`]).
pub fn serve_merge_mining(node: Arc<Node>, addr: SocketAddr) -> io::Result<SocketAddr> {
    serve_merge_mining_with(node, addr, true)
}

/// [`serve_merge_mining`], with `local_exempt` saying whether loopback
/// callers stand outside the limits for all callers together (the node's
/// `--mm-local-exempt`, ADR 0086 item 15). Off when a reverse proxy on the
/// same host forwards remote callers, who would otherwise all arrive from
/// 127.0.0.1 and share the local P2Pool's exemption.
pub fn serve_merge_mining_with(
    node: Arc<Node>,
    addr: SocketAddr,
    local_exempt: bool,
) -> io::Result<SocketAddr> {
    let config = ServerConfig {
        auth: Auth::Open {
            pending_per_source: MM_PENDING_PER_SOURCE,
            served_per_source: MM_SERVED_PER_SOURCE,
        },
        max_body: MM_MAX_BODY,
        body_deadline: MM_BODY_DEADLINE,
        max_connections: MAX_CONNECTIONS,
        max_pending: MAX_PENDING,
        reserved_pending: 0,
        allow: None,
        auth_failure_delay: None,
        stopping_message: STOPPING,
        thread_name: "rpc",
    };
    let handler = NodeRpc::new(node, Api::MergeMining, local_exempt);
    keystead_common::rpc_server::serve(Arc::new(handler), addr, config)
}

/// The answer to a call that arrives as the node stops.
const STOPPING: &str = "the node is stopping";

/// Which calls a server answers.
#[derive(Clone, Copy)]
enum Api {
    Full,
    MergeMining,
}

/// What the node's servers answer with: the node, which calls, and the
/// merge-mining listener's rate limits.
struct NodeRpc {
    node: Arc<Node>,
    api: Api,
    limits: Mutex<MmLimits>,
}

impl NodeRpc {
    fn new(node: Arc<Node>, api: Api, local_exempt: bool) -> Self {
        NodeRpc {
            node,
            api,
            limits: Mutex::new(MmLimits::new(Instant::now(), local_exempt)),
        }
    }
}

impl RpcHandler for NodeRpc {
    fn handle(&self, source: IpAddr, body: &[u8]) -> (u16, Value) {
        match self.api {
            Api::Full => call(&self.node, body),
            Api::MergeMining => call_merge_mining(&self.node, &self.limits, source, body),
        }
    }

    fn stopping(&self) -> bool {
        self.node.is_shutting_down()
    }
}

/// Runs one method in-process, as the HTTP server would, with no network
/// port and no token: for a front end embedding the node (the wallet's RPC
/// console, ADR 0032). The caller decides which methods it may run; this
/// does not filter.
pub fn call_in_process(
    node: &Arc<Node>,
    method: &str,
    params: &[Value],
) -> Result<Value, RpcError> {
    dispatch(node, method, params)
}

/// Runs one JSON-RPC request: a single call, or a batch (an array of
/// calls, answered by an array in the same order, as Bitcoin's and
/// Namecoin's servers do). Each answer carries its call's `id`, so pool
/// software can match them.
fn call(node: &Arc<Node>, body: &[u8]) -> (u16, Value) {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return (
            400,
            error_reply(&Value::Null, -32700, "request is not valid JSON"),
        );
    };
    match request {
        Value::Array(calls) => {
            if calls.is_empty() {
                return (400, error_reply(&Value::Null, -32600, "empty batch"));
            }
            // Each call may answer with a whole block: a batch is bounded
            // in calls here and in answer bytes below.
            if calls.len() > MAX_BATCH {
                return (
                    400,
                    error_reply(
                        &Value::Null,
                        -32600,
                        &format!("a batch holds at most {MAX_BATCH} calls"),
                    ),
                );
            }
            // Within a batch every call is answered with HTTP 200, its own
            // error in its own reply (as Bitcoin Core does). The answers
            // are held together until sent, so they share a budget: once
            // it is spent, the calls left aren't run and say so.
            let mut spent = 0usize;
            let replies = calls
                .iter()
                .map(|c| {
                    if spent > MAX_BATCH_REPLY {
                        let id = c.get("id").cloned().unwrap_or(Value::Null);
                        return error_reply(
                            &id,
                            -32000,
                            "not run: the batch's earlier answers are already large; \
                             send this call again on its own",
                        );
                    }
                    let reply = call_one(node, c).1;
                    spent = spent.saturating_add(reply.to_string().len());
                    reply
                })
                .collect();
            (200, Value::Array(replies))
        }
        single => call_one(node, &single),
    }
}

/// The most calls one batch may hold.
pub const MAX_BATCH: usize = 16;

/// Bytes of answers a batch may gather before its remaining calls are
/// refused unrun: about four whole blocks, so a batch holds no more than a
/// few single calls would (review of the pool-compat change).
pub const MAX_BATCH_REPLY: usize = 8 * 1024 * 1024;

/// How far back `getblock` looks for a block by the hash a merged-mining
/// pool committed to: about a week of blocks, well past the 100 a pool
/// waits before crediting one. Each look hashes the headers this deep.
pub const AUX_LOOKUP_DEPTH: u64 = 10_080;

/// One call of a request: its reply, with its `id` (null when it had none).
fn call_one(node: &Arc<Node>, call: &Value) -> (u16, Value) {
    let id = call.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = call.get("method").and_then(Value::as_str) else {
        return (400, error_reply(&id, -32600, "missing method"));
    };
    let no_params = Vec::new();
    let params = call
        .get("params")
        .and_then(Value::as_array)
        .unwrap_or(&no_params);
    match dispatch(node, method, params) {
        Ok(result) => (200, json!({"result": result, "error": null, "id": id})),
        Err(e) => (400, error_reply(&id, e.code, &e.message)),
    }
}

/// Runs one call of P2Pool's merge-mining interface (JSON-RPC 2.0, named
/// parameters); answers in the same form, errors included.
fn call_merge_mining(
    node: &Arc<Node>,
    limits: &Mutex<MmLimits>,
    caller: IpAddr,
    body: &[u8],
) -> (u16, Value) {
    let local_exempt = crate::node::lock(limits).local_exempt;
    let Ok(call) = serde_json::from_slice::<Value>(body) else {
        return (400, error_body(-32700, "request is not valid JSON"));
    };
    let id = call["id"].clone();
    let params = &call["params"];
    let error = |message: &str| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -1, "message": message}});
    // Each kind of call within its rate, per caller (pre-testnet gate).
    // Cheap refusals come first and cost nothing: an unknown method, and a
    // solution naming no job this node holds, so junk can't use up the
    // allowance of an honest P2Pool's real solutions.
    let kind = match call["method"].as_str() {
        Some("merge_mining_submit_solution") => {
            if !crate::merge_mining::names_a_job(node, params) {
                return (200, error("unknown or expired aux block"));
            }
            MmCall::Solution
        }
        Some("merge_mining_get_aux_block") => MmCall::Job,
        Some("merge_mining_get_chain_id") => MmCall::Other,
        _ => return (200, error("unknown method")),
    };
    if !crate::node::lock(limits).allow(caller, kind, Instant::now()) {
        return (
            429,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32005, "message": "too many calls: slow down"}}),
        );
    }
    let result = match call["method"].as_str() {
        Some("merge_mining_get_chain_id") => Ok(crate::merge_mining::chain_id(node)),
        Some("merge_mining_get_aux_block") => crate::merge_mining::get_aux_block(node, params),
        Some("merge_mining_submit_solution") => {
            crate::merge_mining::submit_solution(node, params, source_key(caller), local_exempt)
        }
        _ => Err(crate::merge_mining::MmError("unknown method".into())),
    };
    match result {
        Ok(result) => (200, json!({"jsonrpc": "2.0", "id": id, "result": result})),
        Err(e) => (
            200,
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -1, "message": e.0}}),
        ),
    }
}

fn str_param<'a>(params: &'a [Value], i: usize, name: &str) -> Result<&'a str, RpcError> {
    params
        .get(i)
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params(format!("parameter {i} ({name}) must be a string")))
}

fn u64_param(params: &[Value], i: usize, name: &str) -> Result<u64, RpcError> {
    params
        .get(i)
        .and_then(Value::as_u64)
        .ok_or_else(|| RpcError::invalid_params(format!("parameter {i} ({name}) must be a number")))
}

fn hash_param(params: &[Value], i: usize, name: &str) -> Result<Hash256, RpcError> {
    str_param(params, i, name)?.parse().map_err(|_| {
        RpcError::invalid_params(format!("parameter {i} ({name}) must be 64 hex characters"))
    })
}

fn address_param(node: &Node, params: &[Value], i: usize) -> Result<LockHash, RpcError> {
    address::decode(node.params.hrp, str_param(params, i, "address")?)
        .map(LockHash)
        .map_err(RpcError::invalid_params_from)
}

/// The merged-mining algorithm at `i`: "sha256d" or "scrypt", or, when not
/// given, the node's default (`--auxpow-algo`).
fn aux_algo_param(node: &Node, params: &[Value], i: usize) -> Result<u8, RpcError> {
    match params.get(i) {
        None | Some(Value::Null) => Ok(node.aux_defaults().algo),
        Some(v) => match v.as_str() {
            Some("sha256d") => Ok(keystead_consensus::multi::SHA256D),
            Some("scrypt") => Ok(keystead_consensus::multi::SCRYPT),
            _ => Err(RpcError::invalid_params(format!(
                "parameter {i} (algorithm) must be \"sha256d\" or \"scrypt\""
            ))),
        },
    }
}

/// Builds and keeps a merged-mining block, answered in the form Namecoin's
/// and Dogecoin's pool interfaces take: the block hash byte-reversed (so
/// pool software that reverses it gets the leaf), the chain ID, and the
/// target little-endian.
fn create_aux_block(node: &Arc<Node>, finder: LockHash, algo: u8) -> RpcResult {
    let (block, height) = work::create_aux_block(node, finder, algo).map_err(RpcError::failed)?;
    let target = keystead_consensus::pow::compact_to_target(block.header.bits)
        .ok_or_else(|| RpcError::failed("the template's bits are malformed"))?;
    let mut target_le = [0u8; 32];
    target.to_little_endian(&mut target_le);
    // Both hashes in Namecoin's display order (byte-reversed), unlike the
    // rest of this RPC, as pool software expects.
    // The commitment: what the pool commits to (ADR 0114: merged-mining
    // interfaces keep it; the id covers a proof that doesn't exist yet).
    let mut hash = block.header.commitment().0;
    hash.reverse();
    let mut previous = block.header.prev_hash.0;
    previous.reverse();
    // What the pool is paid: the finder's outputs, not the funds'.
    let coinbase_value = block.txs.first().map_or(0, |tx| {
        tx.outputs
            .iter()
            .filter(|o| o.lock == finder)
            .map(|o| o.amount.units())
            .sum::<u64>()
    });
    Ok(json!({
        "hash": hex::encode(hash),
        "chainid": keystead_consensus::auxpow::AUXPOW_CHAIN_ID,
        "algo": if algo == keystead_consensus::multi::SHA256D { "sha256d" } else { "scrypt" },
        "previousblockhash": hex::encode(previous),
        "coinbasevalue": coinbase_value,
        "bits": format!("{:08x}", block.header.bits),
        "height": height,
        "target": hex::encode(target_le),
        "_target": hex::encode(target_le),
    }))
}

/// Attaches a proof in Namecoin's serialization to a kept block and
/// submits it, answering as Namecoin's and Dogecoin's `submitauxblock`
/// do: `true` when the block is accepted, `false` when the proof or the
/// block is refused (the reason goes to the node's log), and an error only
/// for malformed parameters or a hash this node never handed out or has
/// dropped since (Namecoin's "block hash unknown").
fn submit_aux_block(node: &Arc<Node>, params: &[Value]) -> RpcResult {
    let mut hash: [u8; 32] = str_param(params, 0, "hash")?
        .parse::<Hash256>()
        .map_err(|_| RpcError::invalid_params("parameter 0 (hash) must be 64 hex characters"))?
        .0;
    hash.reverse();
    let bytes = hex::decode(str_param(params, 1, "auxpow hex")?)
        .map_err(|_| RpcError::invalid_params("auxpow is not valid hex"))?;
    let mut r = keystead_common::Reader::new(&bytes);
    let proof = keystead_consensus::auxpow::AuxPow::from_namecoin(&mut r)
        .map_err(RpcError::invalid_params_from)?;
    if r.remaining() != 0 {
        return Err(RpcError::invalid_params("bytes after the auxpow"));
    }
    match work::submit_aux_block(node, &Hash256(hash), proof).map_err(RpcError::failed)? {
        work::AuxSubmitted::Accepted => Ok(json!(true)),
        work::AuxSubmitted::Refused(why) => {
            eprintln!("submitauxblock: refused a merged-mining block: {why}");
            Ok(json!(false))
        }
        work::AuxSubmitted::Unknown => Err(RpcError {
            // Bitcoin's RPC_INVALID_PARAMETER, as Namecoin answers.
            code: -8,
            message: "block hash unknown or expired (the tip has moved on)".into(),
        }),
    }
}

impl RpcError {
    fn invalid_params_from(e: impl ToString) -> Self {
        RpcError::invalid_params(e.to_string())
    }
}

fn address_of(node: &Node, lock: &LockHash) -> Value {
    address::encode(node.params.hrp, &lock.0).map_or(Value::Null, Value::String)
}

/// Spec §4.9: signals for rules this node doesn't know.
fn upgrade_warnings(chain: &Chain) -> Vec<String> {
    chain
        .unknown_signals()
        .iter()
        .map(|bit| {
            format!(
                "upgrade required: most recent blocks signal upgrade bit {bit}, which this node does not know"
            )
        })
        .collect()
}

fn dispatch(node: &Arc<Node>, method: &str, params: &[Value]) -> RpcResult {
    match method {
        "getblockchaininfo" => {
            // Before the chain's lock: it takes the lock itself.
            let offline_too_long = node.offline_too_long();
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let tip = chain.tip_hash();
            let totals = chain.totals();
            // Chain work is 512 bits (multi-algo §6.1).
            let mut work = [0u8; 64];
            if let Some(entry) = chain.entry(&tip) {
                entry.chain_work.to_big_endian(&mut work);
            }
            // Block times held behind real time (ADR 0070's addendum):
            // what a founder's lane operator alerts on.
            let clock_lag = node.clock_lag();
            let mut warnings = upgrade_warnings(&chain);
            warnings.extend(clock_lag.map(crate::clock::warning));
            if offline_too_long {
                warnings.push(crate::node::OFFLINE_TOO_LONG_WARNING.to_string());
            }
            warnings.extend(
                chain
                    .final_conflict()
                    .map(crate::node::final_conflict_warning),
            );
            Ok(json!({
                "network": node.params.network.name(),
                "height": chain.height(),
                "best_block_hash": tip.to_string(),
                "chain_work": hex::encode(work),
                // Whether this chain has the work the release expects
                // (ADR 0072); below it, the node is still catching up.
                "minimum_chain_work_reached": chain
                    .entry(&tip)
                    .is_some_and(|e| e.chain_work >= node.params.min_chain_work),
                "minted_units": totals.minted.units(),
                "staking_reserve_units": totals.reserved.units(),
                "max_supply_units": MAX_SUPPLY.units(),
                // The node's own finalized checkpoint's height (finality.md
                // §9 rule 1): history at or below it is never rewritten.
                // Null if it can't be worked out.
                "final_height": chain.own_final_height().ok(),
                "mempool_transactions": mempool.len(),
                "clock_lag_secs": clock_lag,
                "warnings": warnings,
            }))
        }
        // Helper-node mode's figures (ADR 0105): what the Earn screen's
        // helper-node card shows.
        "getserviceinfo" => {
            let info = node
                .service_info()
                .ok_or_else(|| RpcError::failed("this node isn't running as a helper node"))?;
            Ok(json!({
                "node_key": hex::encode(info.node_key),
                "started_at": info.started_at,
                "uptime_secs": crate::node::unix_now().saturating_sub(info.started_at),
                "connected_bp": info.connected_bp(),
                "votes_signed": info.votes_signed,
                "votes_carried": info.votes_carried,
                "carried_bp": info.carried_bp(),
            }))
        }
        "getblockcount" => Ok(json!(lock(&node.chain).height())),
        "getbestblockhash" => Ok(json!(lock(&node.chain).tip_hash().to_string())),
        "getblockhash" => {
            let height = u64_param(params, 0, "height")?;
            lock(&node.chain)
                .hash_at(height)
                .map(|h| json!(h.to_string()))
                .ok_or_else(|| RpcError::failed("height is beyond the chain tip"))
        }
        "getstakeroot" => {
            // The stake root fixed at the first block of `height`'s voter
            // period (spec §4.10): the next period's stakes. Headers commit
            // to it from header v4; until then it is informational.
            let height = u64_param(params, 0, "height")?;
            let root = lock(&node.chain)
                .stake_root_at(height)
                .map_err(RpcError::failed)?
                .ok_or_else(|| RpcError::failed("height is beyond the chain tip"))?;
            Ok(json!({
                "height": height,
                "root": root.hash().to_string(),
                "top": root.top.to_string(),
                "total_units": root.total,
                "count": root.count,
                "active": root.active,
                "rest": root.rest.to_string(),
                "rest_count": root.rest_count,
            }))
        }
        // What a release's `assumed_checkpoint` and `min_chain_work` need
        // (ADR 0066 #5), at a voter period's first block
        // that is final or deep; by default the latest final one, else the
        // latest at least 100 blocks below the tip. Read-only: the owner
        // pastes `rust_snippet` into params.rs.
        "getreleasecheckpoint" => {
            let requested = match params.first() {
                None | Some(Value::Null) => None,
                Some(_) => Some(u64_param(params, 0, "height")?),
            };
            let cp = crate::release_checkpoint::release_checkpoint(&lock(&node.chain), requested)
                .map_err(RpcError::failed)?;
            let root = &cp.root;
            Ok(json!({
                "network": cp.network,
                "height": cp.height,
                "hash": cp.hash.to_string(),
                "final": cp.is_final,
                "depth": cp.tip - cp.height,
                "tip_height": cp.tip,
                "final_height": cp.final_height,
                "stake_root": {
                    "root_height": cp.height - node.params.voter_period,
                    "root": root.hash().to_string(),
                    "top": root.top.to_string(),
                    "total_units": root.total,
                    "count": root.count,
                    "active": root.active,
                    "rest": root.rest.to_string(),
                    "rest_count": root.rest_count,
                    "minted_units": root.minted,
                    "registry": root.registry.to_string(),
                    "registry_count": root.registry_count,
                    "ffg": root.ffg.to_string(),
                },
                "issued_units": cp.issued.units(),
                "chain_work": cp.chain_work_hex(),
                "rust_snippet": cp.rust_snippet(),
            }))
        }
        // A block by its id, or by the hash a merged-mining pool committed
        // to (`createauxblock`'s `hash`, byte-reversed as it was shown):
        // pool software looks its blocks up by that, as on Namecoin, where
        // the two are the same. Since ADR 0114 a block's id also covers its
        // proof, so the second is found among recent blocks' headers.
        "getblock" => {
            let given = hash_param(params, 0, "block hash")?;
            let chain = lock(&node.chain);
            let hash = if chain.contains(&given) {
                given
            } else {
                let mut commitment = given.0;
                commitment.reverse();
                let since = chain.height().saturating_sub(AUX_LOOKUP_DEPTH);
                chain
                    .find_by_commitment(&Hash256(commitment), since)
                    .unwrap_or(given)
            };
            let block = chain
                .block(&hash)
                .map_err(RpcError::failed)?
                .ok_or_else(|| RpcError::failed("block not found"))?;
            let entry = chain.entry(&hash);
            let active = chain.is_active(&hash);
            // As Bitcoin's: 1 for the tip, -1 off the active chain.
            let confirmations = match entry {
                Some(e) if active => {
                    i64::try_from(chain.height().saturating_sub(e.height).saturating_add(1))
                        .unwrap_or(i64::MAX)
                }
                _ => -1,
            };
            let mut aux_hash = block.header.commitment().0;
            aux_hash.reverse();
            Ok(json!({
                "hash": hash.to_string(),
                "height": entry.map(|e| e.height),
                "in_active_chain": active,
                "confirmations": confirmations,
                // What a merged-mining pool committed to, as
                // `createauxblock` showed it.
                "aux_hash": hex::encode(aux_hash),
                "version": block.header.version,
                "previous_block_hash": block.header.prev_hash.to_string(),
                "merkle_root": block.header.merkle_root.to_string(),
                "filter_root": block.header.filter_root.to_string(),
                "stake_root": block.header.stake_root.to_string(),
                "time": block.header.time,
                "bits": format!("{:08x}", block.header.bits),
                "algo": block.header.algo,
                "nonce": block.header.nonce,
                "extra": block.header.extra.to_string(),
                "txids": block.txs.iter().map(|t| t.txid().to_string()).collect::<Vec<_>>(),
                "votes": block.votes.len(),
                "votes_rejecting_parent": block.votes.iter().filter(|v| !v.approve).count(),
                // True if the next block's votes cancelled this block's
                // transactions: they did not happen.
                "transactions_cancelled": chain.body_voided(&hash).map_err(RpcError::failed)?,
                "hex": hex::encode(block.to_bytes()),
            }))
        }
        // Finality at the tip, for the seeds' monitor (tools/seed-node/
        // monitor.sh): whether it is on, the justified and finalized
        // epochs, and the share of finality weight whose votes are included
        // so far for the previous and the current epoch, in basis points.
        // A share under two-thirds for the previous epoch at its end means
        // no justification. `getfinalityinfo true` adds `keys`: each
        // finality key's weight, share, whether its vote is included
        // (`voted`) and counted (`counted`: a dormant key's vote is
        // included but counts for nothing until it returns), heaviest
        // first, at most MAX_FINALITY_KEYS; the rest are counted in
        // `keys_omitted`, their weight in `omitted_weight`. Finality keys
        // are public, on-chain.
        "getfinalityinfo" => {
            let verbose = match params.first() {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(RpcError::invalid_params("verbose must be true or false")),
            };
            // One lock: the keys add up to the totals beside them.
            let (info, height, keys) = {
                let chain = lock(&node.chain);
                let (info, keys) = chain
                    .finality_signing_with(verbose)
                    .map_err(RpcError::failed)?;
                (info, chain.height(), keys)
            };
            let l = node.params.ffg.checkpoint_interval;
            let share = |(epoch, attesting, total): (u64, u128, u128)| {
                // u128: weights are sums of u64 amounts; times 10,000 can't
                // overflow. No weight yet (total 0): null.
                let bp = (attesting * 10_000)
                    .checked_div(total)
                    .map_or(Value::Null, |bp| json!(u64::try_from(bp).unwrap_or(10_000)));
                json!({
                    "epoch": epoch,
                    "attesting_weight": attesting.to_string(),
                    "total_weight": total.to_string(),
                    "share_bp": bp,
                })
            };
            let [previous, current] = info.weights;
            let mut out = json!({
                "on": info.on,
                "height": height,
                "checkpoint_interval": l,
                "epoch": height / l,
                "justified_epoch": info.justified_epoch,
                "finalized_epoch": info.finalized_epoch,
                "previous": share(previous),
                "current": share(current),
            });
            if let Some(mut keys) = keys {
                let totals = [previous.2, current.2];
                // A key's weight is part of the total, so the share is at
                // most 10,000 and the fallback never applies.
                let key_bp = |weight: u64, total: u128| {
                    (u128::from(weight) * 10_000)
                        .checked_div(total)
                        .map_or(Value::Null, |bp| json!(u64::try_from(bp).unwrap_or(10_000)))
                };
                // Heaviest in the previous epoch first, then the current;
                // the key breaks ties, so the order is the same everywhere.
                keys.sort_by(|a, b| {
                    b.weight[0]
                        .cmp(&a.weight[0])
                        .then(b.weight[1].cmp(&a.weight[1]))
                        .then(a.key.cmp(&b.key))
                });
                let omitted = keys.len().saturating_sub(MAX_FINALITY_KEYS);
                // What the cut keys weigh, so a reader knows how much of
                // the total the list doesn't show.
                let omitted_weight = |slot: usize| {
                    keys.iter()
                        .skip(MAX_FINALITY_KEYS)
                        .map(|k| u128::from(k.weight[slot]))
                        .sum::<u128>()
                        .to_string()
                };
                let list: Vec<Value> = keys
                    .iter()
                    .take(MAX_FINALITY_KEYS)
                    .map(|k| {
                        let epoch = |slot: usize| {
                            json!({
                                "weight": k.weight[slot].to_string(),
                                "share_bp": key_bp(k.weight[slot], totals[slot]),
                                "voted": k.voted[slot],
                                "counted": k.counted[slot],
                            })
                        };
                        json!({
                            "key": hex::encode(k.key),
                            // As the signer's log names it.
                            "id": hex::encode(&k.key[..8]),
                            "previous": epoch(0),
                            "current": epoch(1),
                            "dormant": k.dormant,
                            "banned": k.banned,
                        })
                    })
                    .collect();
                out["keys"] = json!(list);
                out["keys_omitted"] = json!(omitted);
                out["omitted_weight"] = json!({
                    "previous": omitted_weight(0),
                    "current": omitted_weight(1),
                });
            }
            Ok(out)
        }
        // Active-chain blocks for explorers (the public API): a few header
        // fields and two counts, so a list never needs each block's full
        // hex. `count` blocks (1 to MAX_SUMMARIES) from `from`, stopping at
        // the tip; empty when `from` is above it.
        "getblocksummaries" => {
            let from = u64_param(params, 0, "from height")?;
            let count = u64_param(params, 1, "count")?;
            if !(1..=MAX_SUMMARIES).contains(&count) {
                return Err(RpcError::invalid_params(format!(
                    "parameter 1 (count) must be 1 to {MAX_SUMMARIES}"
                )));
            }
            // Under the lock: which blocks, and their headers.
            let picked: Vec<(u64, Hash256, keystead_consensus::BlockHeader)> = {
                let chain = lock(&node.chain);
                let last = from.saturating_add(count - 1).min(chain.height());
                (from..=last)
                    .filter_map(|height| {
                        let hash = chain.hash_at(height)?;
                        chain.entry(&hash).map(|e| (height, hash, e.header))
                    })
                    .collect()
            };
            let mut out = Vec::with_capacity(picked.len());
            for (height, hash, header) in picked {
                // Each block's bytes under the lock for that read alone,
                // decoded after it (as blocks are served to peers, pentest
                // F-15). A block never changes under its hash.
                let bytes = lock(&node.chain)
                    .block_bytes(&hash)
                    .map_err(RpcError::failed)?
                    .ok_or_else(|| RpcError::failed("block not found"))?;
                let block = Block::from_bytes(&bytes).map_err(RpcError::failed)?;
                out.push(json!({
                    "height": height,
                    "hash": hash.to_string(),
                    "time": header.time,
                    "bits": format!("{:08x}", header.bits),
                    "algo": header.algo,
                    "tx_count": block.txs.len(),
                    "votes": block.votes.len(),
                }));
            }
            Ok(Value::Array(out))
        }
        // What a light wallet needs to check a block without trusting us:
        // the filter, plus the two values that reproduce `filter_root`.
        "getblockfilter" => {
            let hash = hash_param(params, 0, "block hash")?;
            let chain = lock(&node.chain);
            let block = chain
                .block(&hash)
                .map_err(RpcError::failed)?
                .ok_or_else(|| RpcError::failed("block not found"))?;
            let entry = chain.entry(&hash);
            if entry.is_some_and(|e| e.invalid) {
                return Err(RpcError::failed("block is invalid"));
            }
            let parent_filter_root = chain
                .entry(&block.header.prev_hash)
                .map_or(Hash256::ZERO, |parent| parent.header.filter_root);
            let filter = BlockFilter::for_block(&block);
            Ok(json!({
                "block_hash": hash.to_string(),
                "height": entry.map(|e| e.height),
                "in_active_chain": chain.is_active(&hash),
                "filter": hex::encode(filter.to_bytes()),
                "filter_hash": filter.hash().to_string(),
                "parent_filter_root": parent_filter_root.to_string(),
                "filter_root": block.header.filter_root.to_string(),
                "items": filter.len(),
            }))
        }
        "gettxout" => {
            let outpoint = OutPoint {
                txid: hash_param(params, 0, "txid")?,
                vout: u32::try_from(u64_param(params, 1, "output index")?)
                    .map_err(|_| RpcError::invalid_params("output index out of range"))?,
            };
            let entry = lock(&node.chain)
                .utxo(&outpoint)
                .map_err(RpcError::failed)?;
            Ok(entry.map_or(Value::Null, |e| {
                json!({
                    "amount_units": e.output.amount.units(),
                    "address": address_of(node, &e.output.lock),
                    "height": e.height,
                    "coinbase": e.coinbase,
                    "kind": kind_name(&e.output.kind),
                })
            }))
        }
        "listunspent" => {
            let lock_hash = address_param(node, params, 0)?;
            let chain = lock(&node.chain);
            let next_height = chain.height() + 1;
            let coins = chain.utxos_for(&lock_hash).map_err(RpcError::failed)?;
            // Only coins the address holds (ADR 0047).
            Ok(coins
                .iter()
                .filter(|(_, e)| e.output.is_held())
                .map(|(o, e)| {
                    json!({
                        "txid": o.txid.to_string(),
                        "vout": o.vout,
                        "amount_units": e.output.amount.units(),
                        "height": e.height,
                        "coinbase": e.coinbase,
                        "kind": kind_name(&e.output.kind),
                        "spendable": e.spendable_at(next_height, node.params),
                    })
                })
                .collect())
        }
        "getbalance" => {
            let lock_hash = address_param(node, params, 0)?;
            balance_json(node, &lock_hash)
        }
        "getfundinfo" => Ok(json!({
            "dev_fund": fund_json(node, &node.params.dev_fund_lock)?,
            "liquidity_pool": fund_json(node, &node.params.lp_lock)?,
        })),
        // The registered helper nodes (`docs/spec/delegation.md` §3), with
        // their own stake and the stake counted against the cap.
        "getservicenodes" => {
            use keystead_consensus::delegation::{NodeKey, Pending};
            // Copied out, then worked over without the chain lock, in one
            // pass over the stakes (review of ADR 0116, M2).
            let (height, state, stakes) = {
                let chain = lock(&node.chain);
                (
                    chain.height(),
                    chain.delegation_state().map_err(RpcError::failed)?,
                    chain.stakes().map_err(RpcError::failed)?,
                )
            };
            #[derive(Default)]
            struct Sums {
                own: u64,
                claimed: u64,
                delegated: u64,
                pending: u64,
            }
            let mut sums: BTreeMap<NodeKey, Sums> = BTreeMap::new();
            for s in &stakes {
                let entry = state.entries.get(&s.outpoint);
                let current = entry.and_then(|e| e.current);
                let pending = entry.and_then(|e| match e.pending {
                    Some(Pending::To(key)) => Some(key),
                    _ => None,
                });
                let units = s.amount.units();
                if current.is_none() && state.nodes.contains_key(&s.vote_key) {
                    let n = sums.entry(s.vote_key).or_default();
                    n.own = n.own.saturating_add(units);
                    n.claimed = n.claimed.saturating_add(units);
                }
                if let Some(key) = current {
                    let n = sums.entry(key).or_default();
                    n.claimed = n.claimed.saturating_add(units);
                    n.delegated += 1;
                }
                if let Some(key) = pending.filter(|k| Some(*k) != current) {
                    let n = sums.entry(key).or_default();
                    n.claimed = n.claimed.saturating_add(units);
                    n.pending += 1;
                }
            }
            let nodes: Vec<Value> = state
                .nodes
                .iter()
                .map(|(key, n)| {
                    let sum = sums.get(key);
                    json!({
                        "node_key": hex::encode(key),
                        "seq": n.seq,
                        "commission_bp": n.commission,
                        "pending_commission": n.pending_commission.map(|c| json!({
                            "commission_bp": c.commission, "from": c.from,
                        })),
                        "reward_address": address_of(node, &n.reward_lock),
                        "services": n.services,
                        // The operator's text, as given: shown only after
                        // making it safe (control and bidi characters).
                        "address": String::from_utf8_lossy(&n.address),
                        "new": n.new,
                        "retiring": n.retiring,
                        "active": n.active,
                        "degraded": n.degraded,
                        "degraded_epochs": n.degraded_epochs,
                        "inactive_epochs": n.inactive_epochs,
                        "seats": n.seats,
                        "carried": n.carried,
                        "self_stake_units": sum.map_or(0, |s| s.own),
                        "claimed_units": sum.map_or(0, |s| s.claimed),
                        "delegated_stakes": sum.map_or(0, |s| s.delegated),
                        "pending_stakes": sum.map_or(0, |s| s.pending),
                    })
                })
                .collect();
            Ok(json!({
                "height": height,
                "min_self_stake_units": state.meta.min_self_stake.units(),
                "active_count": state.meta.active_count,
                "nodes": nodes,
            }))
        }
        "getstakeinfo" => {
            let chain = lock(&node.chain);
            let stakes = chain.stakes().map_err(RpcError::failed)?;
            // What will count in the next block.
            let height = chain.height() + 1;
            let total = Amount::checked_sum(stakes.iter().map(|s| s.amount))
                .ok_or_else(|| RpcError::failed("stake total overflow"))?;
            let eligible = eligible_total(&stakes, height, node.params)
                .ok_or_else(|| RpcError::failed("stake total overflow"))?;
            Ok(json!({
                    "stakes": stakes.len(),
                    "staked_units": total.units(),
                    "eligible_stakes": stakes.iter().filter(|s| s.is_eligible(height, node.params)).count(),
                    "eligible_units": eligible.units(),
                    "epoch": epoch_of(height, node.params),
                    "voting_active": chain
                        .voting_in_force(&chain.tip_hash())
                        .map_err(RpcError::failed)?,
                    // Hundredths of a percent a year, gross, at the next block.
                    "staking_apr_basis_points": chain.staking_rate().map_err(RpcError::failed)?.0,
                    "voting_stake_units": chain.staking_rate().map_err(RpcError::failed)?.1.units(),
                    "min_voting_stakes": node.params.min_voting_stakes,
            "voting_start_height": node.params.voting_start_height,
            "first_voting_height": keystead_consensus::stake::first_voting_height(node.params),
                    "min_stake_units": node.params.min_stake.units(),
                    "stake_age_blocks": node.params.stake_age,
                    "unlock_delay_blocks": node.params.unbonding_delay,
                }))
        }
        "sendrawtransaction" => {
            let bytes = hex::decode(str_param(params, 0, "transaction hex")?)
                .map_err(|_| RpcError::invalid_params("transaction is not valid hex"))?;
            let tx = Tx::from_bytes(&bytes).map_err(RpcError::invalid_params_from)?;
            let txid = node.submit_tx(tx, None).map_err(RpcError::failed)?;
            Ok(json!(txid.to_string()))
        }
        // One transaction waiting to be mined, for explorers: its fee and
        // where it pays; null if it isn't waiting.
        "getmempoolentry" => {
            let txid = hash_param(params, 0, "txid")?;
            let (tx, fee) = {
                let mempool = lock(&node.mempool);
                match (mempool.get(&txid), mempool.fee(&txid)) {
                    (Some(tx), Some(fee)) => (tx, fee),
                    _ => return Ok(Value::Null),
                }
            };
            Ok(json!({
                "txid": txid.to_string(),
                "fee_units": fee.units(),
                "outputs": tx
                    .outputs
                    .iter()
                    .map(|o| json!({
                        "address": address_of(node, &o.lock),
                        "amount_units": o.amount.units(),
                    }))
                    .collect::<Vec<_>>(),
            }))
        }
        "getrawmempool" => Ok(lock(&node.mempool)
            .txids()
            .iter()
            .map(|t| json!(t.to_string()))
            .collect()),
        // Solo mining: an unmined block paying `address`, and its return.
        "getblocktemplate" => {
            let finder = address_param(node, params, 0)?;
            // Parameter 1, optional: the algorithm (multi-algo §1).
            let algo = match params.get(1).and_then(Value::as_str) {
                None => keystead_consensus::multi::SHA256D,
                Some(name) => keystead_consensus::multi::algo_by_name(name).ok_or_else(|| {
                    RpcError::invalid_params(
                        "parameter 1 (algorithm) must be sha256d, scrypt, randomx or kawpow",
                    )
                })?,
            };
            let block = work::template_for(node, finder, algo).map_err(RpcError::failed)?;
            Ok(json!({
                "hex": hex::encode(block.to_bytes()),
                "height": lock(&node.chain).height() + 1,
                "previous_block_hash": block.header.prev_hash.to_string(),
                "bits": format!("{:08x}", block.header.bits),
                "transactions": block.txs.len(),
            }))
        }
        // Merged mining (multi-algo §5), in the form Namecoin's and
        // Dogecoin's pool interfaces take: the block hash byte-reversed (so
        // pool software that reverses it gets the leaf), the chain ID, and
        // the target little-endian.
        // The algorithm, when not given, is `--auxpow-algo`'s (SHA-256d
        // unless set): Dogecoin's form passes only the address.
        "createauxblock" => {
            let finder = address_param(node, params, 0)?;
            let algo = aux_algo_param(node, params, 1)?;
            create_aux_block(node, finder, algo)
        }
        "submitauxblock" => submit_aux_block(node, params),
        // Namecoin's form: no parameters asks for a block paying
        // `--aux-address` (the node holds no key; it only pays there), and
        // `<hash> <auxpow>` submits.
        "getauxblock" => match params.len() {
            0 => {
                let defaults = node.aux_defaults();
                let finder = defaults.address.ok_or_else(|| {
                    RpcError::failed(
                        "no payout address for getauxblock: start the node with --aux-address, \
                         or call createauxblock <address>",
                    )
                })?;
                create_aux_block(node, finder, defaults.algo)
            }
            2 => submit_aux_block(node, params),
            _ => Err(RpcError::invalid_params(
                "getauxblock takes no parameters, or a hash and an auxpow",
            )),
        },
        // The launch beacon (ADR 0126): block 1's drand signature, given by
        // hand when the node can't fetch it, and where it stands.
        "setlaunchbeacon" => {
            let sig = str_param(params, 0, "drand signature hex")?;
            let bytes = hex::decode(sig.trim())
                .map_err(|_| RpcError::invalid_params("the signature isn't hex"))?;
            lock(&node.chain)
                .set_launch_beacon(&bytes)
                .map_err(RpcError::failed)?;
            Ok(json!({"set": true}))
        }
        "getlaunchbeacon" => {
            let chain = lock(&node.chain);
            Ok(match node.params.launch_beacon {
                None => json!({"beacon": null}),
                Some(b) => json!({
                    "round": b.round,
                    "published_at": b.round_time(),
                    "chain_hash": hex::encode(b.chain_hash),
                    "have_signature": chain.launch_beacon().is_some(),
                    "needed": chain.height() == 0,
                }),
            })
        }
        "submitblock" => {
            let bytes = hex::decode(str_param(params, 0, "block hex")?)
                .map_err(|_| RpcError::invalid_params("block is not valid hex"))?;
            let block = Block::from_bytes(&bytes).map_err(RpcError::invalid_params_from)?;
            work::submit(node, &block).map_err(RpcError::failed)?;
            Ok(json!(block.id().to_string()))
        }
        "generatetoaddress" => {
            // The nonce search runs on the RPC thread with no way to
            // interrupt it, so it is only safe where blocks are instant.
            if node.params.network != Network::Regtest {
                return Err(RpcError::failed(
                    "in-process block generation is only available on regtest",
                ));
            }
            let count = u64_param(params, 0, "block count")?;
            if count > MAX_GENERATE {
                return Err(RpcError::invalid_params(format!(
                    "at most {MAX_GENERATE} blocks per call"
                )));
            }
            let finder = address_param(node, params, 1)?;
            let mut hashes = Vec::new();
            for _ in 0..count {
                let mut block = work::template(node, finder).map_err(RpcError::failed)?;
                mine(&mut block.header, node.params).map_err(RpcError::failed)?;
                node.submit_block(&block, None).map_err(RpcError::failed)?;
                hashes.push(json!(block.id().to_string()));
            }
            Ok(Value::Array(hashes))
        }
        // The operator's choice after a conflicting final checkpoint
        // (`finality.md` §9 rule 6): follow the branch ending at this block.
        "choosefinal" => {
            let tip: Hash256 = str_param(params, 0, "block hash")?
                .parse()
                .map_err(|_| RpcError::invalid_params("block hash must be 64 hex digits"))?;
            node.choose_final(tip).map_err(RpcError::failed)?;
            Ok(json!(lock(&node.chain).tip_hash().to_string()))
        }
        "addnode" => {
            let addr: SocketAddr = str_param(params, 0, "peer address")?.parse().map_err(|_| {
                RpcError::invalid_params("peer address must look like 127.0.0.1:39333")
            })?;
            node.connect(addr).map_err(RpcError::failed)?;
            Ok(Value::Null)
        }
        "getpeerinfo" => Ok(node
            .peers()
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "address": p.addr.to_string(),
                    "inbound": p.inbound,
                    // A light wallet or chat app, not a node (ADR 0048).
                    "client": p.client,
                    // Of clients, a chat connection (ADR 0102 #1).
                    "chat": p.chat,
                    // The protocol both sides speak: the lower of the two.
                    "protocol": p.protocol,
                    // What the peer announced: higher for a newer release.
                    "announced_protocol": p.announced_protocol,
                    "height_at_connect": p.height,
                    // The key the peer proved on our encrypted connection
                    // (ADR 0040). Public.
                    "key": keystead_transport::fingerprint(&p.key),
                })
            })
            .collect()),
        // This node's identity on encrypted connections (ADR 0040), for its
        // operator to read out to those who pin it. The public half only.
        "getnodekey" => Ok(json!(keystead_transport::fingerprint(&node.public_key()))),
        "stop" => {
            node.request_shutdown();
            Ok(json!("Keystead node stopping"))
        }
        other => Err(RpcError {
            code: -32601,
            message: format!("unknown method `{other}`"),
        }),
    }
}

fn balance_json(node: &Node, lock_hash: &LockHash) -> RpcResult {
    let chain = lock(&node.chain);
    // Only coins the address holds: an extension output naming its lock is
    // anyone's to spend (ADR 0047), so it is no part of its balance, nor of
    // a fund's.
    let coins: Vec<(OutPoint, UtxoEntry)> = chain
        .utxos_for(lock_hash)
        .map_err(RpcError::failed)?
        .into_iter()
        .filter(|(_, e)| e.output.is_held())
        .collect();
    let next_height = chain.height() + 1;
    let sum = |spendable_only: bool| {
        Amount::checked_sum(
            coins
                .iter()
                .filter(|(_, e)| !spendable_only || e.spendable_at(next_height, node.params))
                .map(|(_, e)| e.output.amount),
        )
        .ok_or_else(|| RpcError::failed("balance overflow"))
    };
    Ok(json!({
        "total_units": sum(false)?.units(),
        "spendable_units": sum(true)?.units(),
        "staked_units": sum_kind(&coins, |k| matches!(k, OutputKind::Stake { .. }))?.units(),
        "unlocking_units": Amount::checked_sum(
            coins
                .iter()
                .filter(|(_, e)| {
                    e.output.kind == OutputKind::Unbonding
                        && !e.spendable_at(next_height, node.params)
                })
                .map(|(_, e)| e.output.amount),
        )
        .ok_or_else(|| RpcError::failed("balance overflow"))?
        .units(),
        "coins": coins.len(),
    }))
}

fn fund_json(node: &Node, lock_hash: &LockHash) -> RpcResult {
    let mut info = balance_json(node, lock_hash)?;
    info["address"] = address_of(node, lock_hash);
    Ok(info)
}

fn sum_kind(
    coins: &[(OutPoint, UtxoEntry)],
    wanted: impl Fn(&OutputKind) -> bool,
) -> Result<Amount, RpcError> {
    Amount::checked_sum(
        coins
            .iter()
            .filter(|(_, e)| wanted(&e.output.kind))
            .map(|(_, e)| e.output.amount),
    )
    .ok_or_else(|| RpcError::failed("balance overflow"))
}

fn kind_name(kind: &OutputKind) -> &'static str {
    match kind {
        OutputKind::Pay => "pay",
        OutputKind::Stake { .. } => "stake",
        OutputKind::Unbonding => "unbonding",
        OutputKind::Data(_) => "data",
        OutputKind::Extension(_) => "extension",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// Pentest F-5: an IPv6 host has a whole /64, so it counts as one
    /// caller; an IPv4 address mapped into IPv6 is that IPv4 address.
    #[test]
    fn ipv6_callers_are_keyed_by_their_slash_64() {
        assert_eq!(source_key(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
        assert_eq!(
            source_key(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")),
            ip("2001:db8:1:2::")
        );
        assert_ne!(source_key(ip("2001:db8:1:3::1")), ip("2001:db8:1:2::"));
        assert_eq!(source_key(ip("::ffff:192.0.2.7")), ip("192.0.2.7"));
        assert_eq!(source_key(ip("192.0.2.7")), ip("192.0.2.7"));

        let now = Instant::now();
        let mut limits = MmLimits::new(now, true);
        let (_, burst) = MM_OTHER;
        for i in 0..burst {
            // Every call from another address of the same /64.
            let caller = ip(&format!("2001:db8:1:2::{:x}", i + 1));
            assert!(limits.allow(caller, MmCall::Other, now));
        }
        assert!(!limits.allow(ip("2001:db8:1:2::ffff"), MmCall::Other, now));
        // Another /64 has its own allowance.
        assert!(limits.allow(ip("2001:db8:1:3::1"), MmCall::Other, now));
    }

    /// Pentest F-5: many addresses mean many allowances, so every kind of
    /// call also has a ceiling for all callers together; it refills.
    #[test]
    fn many_callers_share_a_ceiling_per_kind_of_call() {
        let now = Instant::now();
        let mut limits = MmLimits::new(now, true);
        let (rate, burst) = MM_GLOBAL_JOBS;
        // One call from each of many addresses, each well within its own
        // allowance.
        let served = (0..burst + 50)
            .filter(|i| {
                let caller = IpAddr::from([10, 0, (i / 256) as u8, (i % 256) as u8]);
                limits.allow(caller, MmCall::Job, now)
            })
            .count() as u64;
        assert_eq!(served, burst);
        // Other kinds of call have their own ceilings.
        assert!(limits.allow(ip("10.1.0.1"), MmCall::Solution, now));
        assert!(limits.allow(ip("10.1.0.1"), MmCall::Other, now));
        // And it refills.
        let later = now + Duration::from_millis(1_000 / rate + 1);
        assert!(limits.allow(ip("10.2.0.1"), MmCall::Job, later));
    }

    /// Review of F-5: remote callers using up every ceiling don't starve a
    /// P2Pool on the node's own host, which keeps only its own allowance.
    #[test]
    fn remote_callers_cannot_starve_a_local_p2pool() {
        let now = Instant::now();
        let mut limits = MmLimits::new(now, true);
        for (call, (_, burst)) in [
            (MmCall::Job, MM_GLOBAL_JOBS),
            (MmCall::Solution, MM_GLOBAL_SOLUTIONS),
            (MmCall::Other, MM_GLOBAL_OTHER),
        ] {
            for i in 0..burst + 10 {
                let caller = IpAddr::from([10, 0, (i / 256) as u8, (i % 256) as u8]);
                limits.allow(caller, call, now);
            }
            assert!(
                !limits.allow(ip("10.9.0.1"), call, now),
                "ceiling not reached"
            );
            for local in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
                assert!(limits.allow(ip(local), call, now), "{local} starved");
            }
        }
        // Still within its own allowance.
        let (_, burst) = MM_JOBS;
        let served = (0..burst + 10)
            .filter(|_| limits.allow(ip("127.0.0.1"), MmCall::Job, now))
            .count() as u64;
        assert!(served < burst, "{served}");
        assert!(!limits.allow(ip("127.0.0.1"), MmCall::Job, now));
        assert!(is_local(source_key(ip("::1"))));
        // Only the usual loopback address is exempt: one rotating through
        // 127.0.0.0/8 counts against the ceilings like anyone else.
        assert!(is_local(ip("::ffff:127.0.0.1")));
        assert!(!is_local(ip("127.5.6.7")) && !is_local(ip("::ffff:127.0.0.9")));
        assert!(!is_local(ip("10.0.0.1")) && !is_local(ip("2001:db8::1")));
    }

    /// ADR 0086 item 15: with `--mm-local-exempt=false` (a reverse proxy on
    /// the host), loopback callers share the ceilings with everyone else,
    /// so remote callers arriving through the proxy can't use the local
    /// exemption; with it on (the default), they stand outside them.
    #[test]
    fn without_the_local_exemption_loopback_counts_like_any_caller() {
        for exempt in [true, false] {
            let now = Instant::now();
            let mut limits = MmLimits::new(now, exempt);
            let (_, burst) = MM_GLOBAL_JOBS;
            for i in 0..burst + 10 {
                let caller = IpAddr::from([10, 0, (i / 256) as u8, (i % 256) as u8]);
                limits.allow(caller, MmCall::Job, now);
            }
            for local in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
                assert_eq!(
                    limits.allow(ip(local), MmCall::Job, now),
                    exempt,
                    "{local}, exempt {exempt}"
                );
            }
        }
    }
}
