//! `kstd-payout`'s JSON-RPC methods (payout plan §2.5), served by the
//! shared hardened server (`keystead_common::rpc_server`) as Bitcoin Core
//! serves its wallet RPC, so stock pool software pays KSTD unchanged.
//!
//! - Requests: `POST /` (or `/wallet/<name>`), a call or a batch of at most
//!   [`MAX_BATCH`], params as an array or an object (named, as Core).
//! - Replies: `{"result", "error", "id"}`; HTTP 200, 500 on an RPC error,
//!   404 for an unknown method (Core's); within a batch, 200.
//! - Amounts: read from their JSON text and written with 8 decimals,
//!   never through a float ([`super::amount`]).
//! - Never offered: key export or import, raw signing, message signing.
//! - A fixed allow-list of read and mining methods is forwarded to the node
//!   ([`FORWARDED`]), so stock software needs one endpoint per coin.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use keystead_common::rpc_server::RpcHandler;
use keystead_common::{address, Encode, Hash256};
use keystead_consensus::{LockHash, Params};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};

use super::amount;
use super::build::{build_payout, BuildError, PayoutRequest, SpendableCoin, MAX_OUTPUTS};
use super::follow;
use super::journal::{Journal, PaidOutput, Payout, PayoutState};
use super::node::{NodeClient, NodeCoin};
use crate::payout::PayoutKey;

/// Calls one batch may hold (as the node).
pub const MAX_BATCH: usize = 16;
/// Confirmations a coin needs before it is spent (Q8): past the next
/// block's cancellation vote. `minconf` can raise it, never lower it.
pub const CONFIRMATION_FLOOR: u64 = 2;
/// The longest comment kept (in the journal only, never on chain).
const MAX_COMMENT: usize = 256;
/// The longest address looked at before it is refused.
const MAX_ADDRESS: usize = 128;

/// The node methods forwarded as they are (Q3). Nothing else is: never
/// `stop`, `addnode`, `generatetoaddress`, `sendrawtransaction` from outside,
/// or anything the node adds later.
pub const FORWARDED: [&str; 10] = [
    "getblockchaininfo",
    "getblockcount",
    "getbestblockhash",
    "getblockhash",
    "getblock",
    "getblocktemplate",
    "submitblock",
    "createauxblock",
    "submitauxblock",
    "getauxblock",
];

/// Wallet methods refused by name (Q4): never offered.
pub const NEVER: [&str; 6] = [
    "dumpprivkey",
    "dumpwallet",
    "importprivkey",
    "signmessage",
    "signrawtransactionwithwallet",
    "importwallet",
];

/// The service's limits and settings.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Base units per byte for payouts without a `fee_rate`.
    pub fee_rate: u64,
    /// The most one payout's fee may be.
    pub max_fee: u64,
    /// The most sent (excluding change) in any 24 hours (Q7).
    pub daily_limit: u64,
    /// Seconds within which an identical `sendmany` returns the earlier
    /// payout's txid instead of paying again (Q6); 0 turns it off.
    pub repeat_window: u64,
}

/// An RPC error as Core returns one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

fn err(code: i32, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
    }
}

type RpcResult = Result<Value, RpcError>;

/// The service: the key, its journal and its node.
pub struct Service {
    pub key: PayoutKey,
    pub params: &'static Params,
    pub settings: Settings,
    pub node: NodeClient,
    pub journal: Mutex<Journal>,
    /// One payout is signed at a time (§2.5).
    pub sending: Mutex<()>,
    pub stopping: std::sync::atomic::AtomicBool,
    /// The last poll's alerts (conflicts, halts), shown in `kstd_status`.
    pub alerts: Mutex<Vec<String>>,
    /// When the follower last followed every block the node had (review
    /// M3): sends are refused while it lags.
    pub followed_at: Mutex<Option<std::time::Instant>>,
}

/// How long sends wait on a follower that hasn't caught up.
pub const FOLLOWER_STALE_SECS: u64 = 60;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A JSON object read as its pairs in order, so a repeated key is seen
/// (serde_json's own map keeps the last silently).
struct Pairs(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Pairs {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Pairs;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Pairs, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = map.next_entry::<String, Box<RawValue>>()? {
                    if out.len() >= 1_000 {
                        return Err(de::Error::custom("too many entries"));
                    }
                    out.push((k, v));
                }
                Ok(Pairs(out))
            }
        }
        d.deserialize_map(V)
    }
}

/// Params as Core takes them: an array (positional) or an object (named).
enum Given {
    Positional(Vec<Box<RawValue>>),
    Named(Vec<(String, Box<RawValue>)>),
}

/// A positional list too long for any method here.
struct Positional(Vec<Box<RawValue>>);

impl<'de> Deserialize<'de> for Positional {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Positional;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Positional, A::Error> {
                let mut out = Vec::new();
                while let Some(v) = seq.next_element::<Box<RawValue>>()? {
                    if out.len() >= 32 {
                        return Err(de::Error::custom("too many parameters"));
                    }
                    out.push(v);
                }
                Ok(Positional(out))
            }
        }
        d.deserialize_seq(V)
    }
}

/// The arguments of one call, by position, for a method whose parameters
/// are `names` (named params mapped onto them as Core does).
fn args(params: Option<&RawValue>, names: &[&str]) -> Result<Vec<Option<Box<RawValue>>>, RpcError> {
    let parsed = match params {
        None => Given::Positional(Vec::new()),
        Some(raw) => {
            let text = raw.get().trim_start();
            if text.starts_with('[') {
                Given::Positional(
                    serde_json::from_str::<Positional>(raw.get())
                        .map_err(|_| err(-32600, "params must be an array or an object"))?
                        .0,
                )
            } else if text.starts_with('{') {
                Given::Named(
                    serde_json::from_str::<Pairs>(raw.get())
                        .map_err(|_| err(-32600, "params must be an array or an object"))?
                        .0,
                )
            } else if text == "null" {
                Given::Positional(Vec::new())
            } else {
                return Err(err(-32600, "params must be an array or an object"));
            }
        }
    };
    let mut out: Vec<Option<Box<RawValue>>> = vec![None; names.len()];
    match parsed {
        Given::Positional(list) => {
            if list.len() > names.len() {
                return Err(err(-1, "too many parameters"));
            }
            for (i, v) in list.into_iter().enumerate() {
                out[i] = Some(v);
            }
        }
        Given::Named(pairs) => {
            for (name, v) in pairs {
                let i = names.iter().position(|n| *n == name).ok_or_else(|| {
                    err(-8, format!("Unknown named parameter {}", clean(&name, 40)))
                })?;
                if out[i].is_some() {
                    return Err(err(-8, "Parameter given twice"));
                }
                out[i] = Some(v);
            }
        }
    }
    // An explicit null is the same as absent, as Core.
    for v in out.iter_mut() {
        if v.as_ref().is_some_and(|r| r.get().trim() == "null") {
            *v = None;
        }
    }
    Ok(out)
}

/// Text from a caller, shortened and stripped of control and direction
/// characters, for an error message or the journal.
fn clean(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'))
        .take(max)
        .collect()
}

fn as_str(v: &Option<Box<RawValue>>, what: &str) -> Result<Option<String>, RpcError> {
    match v {
        None => Ok(None),
        Some(raw) => serde_json::from_str::<String>(raw.get())
            .map(Some)
            .map_err(|_| err(-3, format!("Expected type string for {what}"))),
    }
}

fn as_u64(v: &Option<Box<RawValue>>, what: &str) -> Result<Option<u64>, RpcError> {
    match v {
        None => Ok(None),
        Some(raw) => serde_json::from_str::<u64>(raw.get())
            .map(Some)
            .map_err(|_| err(-3, format!("Expected type number for {what}"))),
    }
}

fn as_bool(v: &Option<Box<RawValue>>, what: &str) -> Result<Option<bool>, RpcError> {
    match v {
        None => Ok(None),
        Some(raw) => serde_json::from_str::<bool>(raw.get())
            .map(Some)
            .map_err(|_| err(-3, format!("Expected type bool for {what}"))),
    }
}

/// The start and end of an amount written into a reply's JSON text as a
/// string, then turned into a bare number by [`exact_amounts`]. Control
/// characters never come from callers (their text is cleaned) nor from
/// the service's own strings.
const AMOUNT_MARK: &str = "\u{1}kstd-amount:";

/// `units` as a reply amount: printed later as `12.50000000`, exactly.
fn amt(units: u64) -> Value {
    Value::String(format!("{AMOUNT_MARK}{}\u{1}", amount::format(units)))
}

/// As [`amt`], negative (Core shows sends and fees negative).
fn amt_neg(units: u64) -> Value {
    Value::String(format!(
        "{AMOUNT_MARK}{}\u{1}",
        amount::format_negative(units)
    ))
}

/// Turns every marked amount string in `json` (as serde_json escapes it)
/// into a bare JSON number with its exact decimals.
pub fn exact_amounts(json: &str) -> String {
    const START: &str = "\"\\u0001kstd-amount:";
    const END: &str = "\\u0001\"";
    let mut out = String::with_capacity(json.len());
    let mut rest = json;
    while let Some(i) = rest.find(START) {
        let after = &rest[i + START.len()..];
        match after.find(END) {
            Some(j)
                if after[..j]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-') =>
            {
                out.push_str(&rest[..i]);
                out.push_str(&after[..j]);
                rest = &after[j + END.len()..];
            }
            _ => {
                out.push_str(&rest[..i + START.len()]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn raw_json(raw: &RawValue) -> Value {
    serde_json::from_str(raw.get()).unwrap_or(Value::Null)
}

impl Service {
    /// The service's address.
    pub fn address(&self) -> String {
        self.key.address()
    }

    /// `address` decoded for this network, or why not.
    fn decode(&self, address: &str) -> Result<LockHash, String> {
        if address.len() > MAX_ADDRESS {
            return Err("Invalid address".into());
        }
        match address::decode(self.params.hrp, address) {
            Ok(lock) => Ok(LockHash(lock)),
            Err(address::AddressError::WrongNetwork { .. }) => {
                Err("address is for a different network".into())
            }
            Err(_) => Err("Invalid address".into()),
        }
    }

    /// One call. Returns the result, or an error.
    pub fn dispatch(&self, method: &str, params: Option<&RawValue>) -> RpcResult {
        match method {
            "validateaddress" => self.validateaddress(args(params, &["address"])?),
            "getbalance" => self.getbalance(args(
                params,
                &["dummy", "minconf", "include_watchonly", "avoid_reuse"],
            )?),
            "sendmany" => self.sendmany(args(
                params,
                &[
                    "dummy",
                    "amounts",
                    "minconf",
                    "comment",
                    "subtractfeefrom",
                    "replaceable",
                    "conf_target",
                    "estimate_mode",
                    "fee_rate",
                    "verbose",
                ],
            )?),
            "sendtoaddress" => self.sendtoaddress(args(
                params,
                &[
                    "address",
                    "amount",
                    "comment",
                    "comment_to",
                    "subtractfeefromamount",
                    "replaceable",
                    "conf_target",
                    "estimate_mode",
                    "avoid_reuse",
                    "fee_rate",
                    "verbose",
                ],
            )?),
            "gettransaction" => {
                self.gettransaction(args(params, &["txid", "include_watchonly", "verbose"])?)
            }
            "kstd_status" => self.status(),
            "walletpassphrase" | "walletlock" | "walletpassphrasechange" => Err(err(
                -15,
                "Error: running with an unencrypted wallet, but walletpassphrase was called.",
            )),
            m if FORWARDED.contains(&m) => {
                let forwarded = params.map_or(json!([]), raw_json);
                self.node
                    .call(m, forwarded)
                    .map_err(|e| err(-1, clean(&e.0, 200)))
            }
            m if NEVER.contains(&m) => Err(err(-32601, "Method not offered by kstd-payout")),
            _ => Err(err(-32601, "Method not found")),
        }
    }

    fn validateaddress(&self, a: Vec<Option<Box<RawValue>>>) -> RpcResult {
        let address = as_str(&a[0], "address")?.ok_or_else(|| err(-1, "address is required"))?;
        match self.decode(&address) {
            Ok(lock) => {
                let program = hex::encode(lock.0);
                Ok(json!({
                    "isvalid": true,
                    "address": address,
                    "scriptPubKey": program,
                    "isscript": false,
                    "iswitness": true,
                    "witness_version": 0,
                    "witness_program": program,
                    "ismine": lock == self.key.lock(),
                    "iswatchonly": false,
                }))
            }
            Err(e) if e.contains("different network") => Ok(json!({"isvalid": false, "error": e})),
            Err(_) => Ok(json!({"isvalid": false})),
        }
    }

    /// The coins `sendmany` may spend now with `minconf`, and the tip.
    fn spendable(
        &self,
        minconf: u64,
    ) -> Result<(Vec<SpendableCoin>, Vec<NodeCoin>, u64), RpcError> {
        let tip = self.node.block_count().map_err(|e| err(-1, e.0))?;
        let coins = self
            .node
            .unspent(&self.address())
            .map_err(|e| err(-1, e.0))?;
        let locked = lock(&self.journal)
            .locked_inputs()
            .map_err(|e| err(-4, e.to_string()))?;
        let floor = minconf.max(CONFIRMATION_FLOOR);
        let usable = coins
            .iter()
            .filter(|c| {
                c.kind == "pay"
                    && c.spendable
                    && tip.saturating_sub(c.height).saturating_add(1) >= floor
                    && !locked.contains(&c.outpoint)
            })
            .map(|c| SpendableCoin {
                outpoint: c.outpoint,
                amount: c.amount,
            })
            .collect();
        Ok((usable, coins, tip))
    }

    fn getbalance(&self, a: Vec<Option<Box<RawValue>>>) -> RpcResult {
        if let Some(dummy) = as_str(&a[0], "dummy")? {
            if dummy != "*" && !dummy.is_empty() {
                return Err(err(
                    -32,
                    "dummy first argument must be excluded or set to \"*\".",
                ));
            }
        }
        let minconf = as_u64(&a[1], "minconf")?.unwrap_or(0);
        as_bool(&a[2], "include_watchonly")?;
        let (usable, _, _) = self.spendable(minconf)?;
        let total = usable.iter().fold(0u64, |s, c| s.saturating_add(c.amount));
        Ok(amt(total))
    }

    fn sendtoaddress(&self, a: Vec<Option<Box<RawValue>>>) -> RpcResult {
        let address = as_str(&a[0], "address")?.ok_or_else(|| err(-1, "address is required"))?;
        let value = a[1].clone().ok_or_else(|| err(-1, "amount is required"))?;
        let subtract = as_bool(&a[4], "subtractfeefromamount")?.unwrap_or(false);
        let comment = as_str(&a[2], "comment")?;
        as_str(&a[3], "comment_to")?;
        self.refuse_unsupported(&a[5], "replaceable")?;
        self.refuse_unsupported(&a[6], "conf_target")?;
        self.refuse_unsupported(&a[7], "estimate_mode")?;
        self.refuse_unsupported(&a[8], "avoid_reuse")?;
        let amount =
            amount::parse_raw(&value).map_err(|e| err(-3, format!("Invalid amount: {e}")))?;
        let fee_rate = as_u64(&a[9], "fee_rate")?;
        let verbose = as_bool(&a[10], "verbose")?.unwrap_or(false);
        let outputs = vec![(address.clone(), amount)];
        let subtract_from = if subtract { vec![address] } else { Vec::new() };
        self.send(outputs, subtract_from, comment, 1, fee_rate, verbose)
    }

    fn refuse_unsupported(&self, v: &Option<Box<RawValue>>, what: &str) -> Result<(), RpcError> {
        if v.is_some() {
            return Err(err(-8, format!("{what} is not supported by kstd-payout")));
        }
        Ok(())
    }

    fn sendmany(&self, a: Vec<Option<Box<RawValue>>>) -> RpcResult {
        // Core's rule: the dummy must be "".
        match as_str(&a[0], "dummy")? {
            Some(d) if d.is_empty() => {}
            None => {}
            Some(_) => return Err(err(-8, "Dummy value must be set to \"\"")),
        }
        let amounts = a[1]
            .as_ref()
            .ok_or_else(|| err(-1, "amounts is required"))?;
        let pairs = serde_json::from_str::<Pairs>(amounts.get())
            .map_err(|_| err(-3, "Expected type object for amounts"))?
            .0;
        if pairs.len() > MAX_OUTPUTS {
            return Err(err(-8, format!("at most {MAX_OUTPUTS} outputs per call")));
        }
        let mut seen = BTreeSet::new();
        let mut outputs = Vec::with_capacity(pairs.len());
        for (address, value) in pairs {
            if !seen.insert(address.clone()) {
                return Err(err(
                    -8,
                    format!(
                        "Invalid parameter, duplicated address: {}",
                        clean(&address, 100)
                    ),
                ));
            }
            let units =
                amount::parse_raw(&value).map_err(|e| err(-3, format!("Invalid amount: {e}")))?;
            outputs.push((address, units));
        }
        let minconf = as_u64(&a[2], "minconf")?.unwrap_or(1);
        let comment = as_str(&a[3], "comment")?;
        let subtract_from: Vec<String> = match &a[4] {
            None => Vec::new(),
            Some(raw) => serde_json::from_str(raw.get())
                .map_err(|_| err(-3, "Expected type array for subtractfeefrom"))?,
        };
        self.refuse_unsupported(&a[5], "replaceable")?;
        self.refuse_unsupported(&a[6], "conf_target")?;
        self.refuse_unsupported(&a[7], "estimate_mode")?;
        let fee_rate = as_u64(&a[8], "fee_rate")?;
        let verbose = as_bool(&a[9], "verbose")?.unwrap_or(false);
        self.send(outputs, subtract_from, comment, minconf, fee_rate, verbose)
    }

    /// The shared path of `sendmany` and `sendtoaddress`: checks, repeat
    /// detection, the daily cap, build and sign, journal, then broadcast.
    fn send(
        &self,
        outputs: Vec<(String, u64)>,
        subtract_from: Vec<String>,
        comment: Option<String>,
        minconf: u64,
        fee_rate: Option<u64>,
        verbose: bool,
    ) -> RpcResult {
        let _one_at_a_time = lock(&self.sending);
        // The follower must be keeping up: it is what sees conflicts,
        // cancellations and unknown spends (review M3).
        let fresh =
            lock(&self.followed_at).is_some_and(|t| t.elapsed().as_secs() <= FOLLOWER_STALE_SECS);
        if !fresh {
            return Err(err(
                -4,
                "payouts paused: kstd-payout isn't keeping up with the node; see kstd_status",
            ));
        }
        if let Some(reason) = lock(&self.journal)
            .halted()
            .map_err(|e| err(-4, e.to_string()))?
        {
            return Err(err(
                -4,
                format!("payouts halted: {}; see kstd_status", clean(&reason, 150)),
            ));
        }
        if outputs.is_empty() {
            return Err(err(-8, "Invalid parameter, no outputs"));
        }
        let mut locks = Vec::with_capacity(outputs.len());
        let mut seen_locks = BTreeSet::new();
        for (address, units) in &outputs {
            let lock_hash = self
                .decode(address)
                .map_err(|e| err(-5, format!("{e}: {}", clean(address, 100))))?;
            // The same address written differently (letter case) is still
            // the same address (review L7).
            if !seen_locks.insert(lock_hash) {
                return Err(err(
                    -8,
                    format!(
                        "Invalid parameter, duplicated address: {}",
                        clean(address, 100)
                    ),
                ));
            }
            if *units == 0 {
                return Err(err(-3, "Invalid amount for send"));
            }
            locks.push((lock_hash, *units));
        }
        let mut subtract_idx = Vec::new();
        for s in &subtract_from {
            let i = outputs.iter().position(|(a, _)| a == s).ok_or_else(|| {
                err(
                    -8,
                    "Invalid parameter, subtractfeefrom address not among the outputs",
                )
            })?;
            if subtract_idx.contains(&i) {
                return Err(err(
                    -8,
                    "Invalid parameter, duplicated subtractfeefrom address",
                ));
            }
            subtract_idx.push(i);
        }
        let comment = comment.map(|c| clean(&c, MAX_COMMENT));
        let request_key = request_key(&outputs, &subtract_from, comment.as_deref());
        let total: u64 = outputs.iter().fold(0u64, |s, (_, u)| s.saturating_add(*u));
        let now = now();
        {
            let journal = lock(&self.journal);
            // Repeat detection (Q6).
            if self.settings.repeat_window > 0 {
                let since = now.saturating_sub(self.settings.repeat_window);
                let recent = journal
                    .payouts_since(since)
                    .map_err(|e| err(-4, e.to_string()))?;
                let pending = journal.pending().map_err(|e| err(-4, e.to_string()))?;
                if let Some(p) = recent
                    .iter()
                    .chain(pending.iter())
                    .find(|p| p.request_key == request_key && p.state != PayoutState::Conflicted)
                {
                    log(&format!("repeat of payout {} not paid again", p.txid));
                    return Ok(self.send_reply(p.txid, verbose));
                }
            }
            // The rolling 24-hour cap (Q7).
            // Conflicted payouts count too, until resolved by hand (review
            // H2): one may yet have paid.
            let sent: u64 = journal
                .payouts_since(now.saturating_sub(86_400))
                .map_err(|e| err(-4, e.to_string()))?
                .iter()
                .fold(0u64, |s, p| s.saturating_add(p.total));
            if sent.saturating_add(total) > self.settings.daily_limit {
                alert(&self.alerts, "daily limit reached: a payout was refused");
                return Err(err(-4, "daily limit reached; see kstd_status"));
            }
        }
        let (usable, _, _) = self.spendable(minconf)?;
        let request = PayoutRequest {
            outputs: locks,
            subtract_from: subtract_idx,
            fee_rate: fee_rate.unwrap_or(self.settings.fee_rate).max(1),
            max_fee: self.settings.max_fee,
        };
        let built = build_payout(&request, &usable, &self.key, self.params)
            .map_err(|e: BuildError| err(e.code(), e.to_string()))?;
        let txid = built.tx.txid();
        let payout = Payout {
            txid,
            raw: built.tx.to_bytes(),
            created: now,
            state: PayoutState::Pending,
            block: None,
            fee: built.fee,
            total: built.paid.iter().fold(0u64, |s, a| s.saturating_add(*a)),
            change: built.change,
            comment,
            request_key,
            outputs: outputs
                .iter()
                .zip(&built.paid)
                .enumerate()
                .map(|(vout, ((address, _), paid))| PaidOutput {
                    address: address.clone(),
                    amount: *paid,
                    vout: u32::try_from(vout).unwrap_or(u32::MAX),
                })
                .collect(),
            inputs: built.inputs.iter().map(|c| c.outpoint).collect(),
        };
        // Write-ahead: journaled (inputs locked, synced) before broadcast.
        lock(&self.journal)
            .record_payout(&payout)
            .map_err(|e| err(-4, e.to_string()))?;
        match self.node.send(&built.tx) {
            Ok(_) => {}
            // The node refused it. Forgotten (its coins unlocked) only if the
            // node truly doesn't hold it: a refusal can also mean "already in
            // the mempool" (review H1). Nothing else broadcasts it meanwhile:
            // the follower runs under the same send lock.
            Err(e) if e.0.starts_with("the node said") => {
                if self.node.in_mempool(&txid).unwrap_or(true) {
                    log(&format!("payout {txid}: the node already holds it"));
                } else {
                    let _ = lock(&self.journal).delete_payout(&txid);
                    return Err(err(-25, clean(&e.0, 200)));
                }
            }
            // Unreachable, or the reply was lost: it stays journaled and is
            // rebroadcast by the follower until it confirms. The same bytes,
            // so it can't pay twice.
            Err(e) => log(&format!(
                "payout {txid} journaled; broadcast to be retried: {}",
                e.0
            )),
        }
        log(&format!(
            "payout {txid}: {} outputs, {} KSTD, fee {}",
            payout.outputs.len(),
            amount::format(payout.total),
            amount::format(payout.fee)
        ));
        Ok(self.send_reply(txid, verbose))
    }

    fn send_reply(&self, txid: Hash256, verbose: bool) -> Value {
        if verbose {
            json!({"txid": txid.to_string(), "fee_reason": "fixed"})
        } else {
            json!(txid.to_string())
        }
    }

    fn gettransaction(&self, a: Vec<Option<Box<RawValue>>>) -> RpcResult {
        let txid: Hash256 = as_str(&a[0], "txid")?
            .ok_or_else(|| err(-1, "txid is required"))?
            .parse()
            .map_err(|_| err(-8, "txid must be 64 hex characters"))?;
        as_bool(&a[1], "include_watchonly")?;
        if as_bool(&a[2], "verbose")? == Some(true) {
            return Err(err(-8, "verbose is not supported by kstd-payout"));
        }
        let tip = self.node.block_count().map_err(|e| err(-1, e.0))?;
        let final_height = self.node.final_height().unwrap_or(None);
        let journal = lock(&self.journal);
        if let Some(p) = journal.payout(&txid).map_err(|e| err(-4, e.to_string()))? {
            let confirmations: i64 = match (p.state, p.block) {
                (PayoutState::Conflicted, _) => -1,
                (PayoutState::Confirmed, Some(b)) => {
                    i64::try_from(tip.saturating_sub(b.height).saturating_add(1))
                        .unwrap_or(i64::MAX)
                }
                _ => 0,
            };
            let mut reply = json!({
                "amount": amt_neg(p.total),
                "fee": amt_neg(p.fee),
                "confirmations": confirmations,
                "txid": txid.to_string(),
                "time": p.created,
                "timereceived": p.created,
                "bip125-replaceable": "no",
                "trusted": p.state != PayoutState::Conflicted,
                "details": p.outputs.iter().map(|o| json!({
                    "address": o.address,
                    "category": "send",
                    "amount": amt_neg(o.amount),
                    "vout": o.vout,
                    "fee": amt_neg(p.fee),
                    "abandoned": false,
                })).collect::<Vec<_>>(),
                "hex": hex::encode(&p.raw),
            });
            if let Some(c) = &p.comment {
                reply["comment"] = json!(c);
            }
            if let Some(b) = p.block.filter(|_| p.state == PayoutState::Confirmed) {
                reply["blockhash"] = json!(b.hash.to_string());
                reply["blockheight"] = json!(b.height);
                reply["blockindex"] = json!(b.index);
                reply["blocktime"] = json!(b.time);
                if let Some(f) = final_height {
                    reply["final"] = json!(b.height <= f);
                }
            }
            return Ok(reply);
        }
        let received = journal
            .received_by(&txid)
            .map_err(|e| err(-4, e.to_string()))?;
        let Some(first) = received.first().copied() else {
            return Err(err(-5, "Invalid or non-wallet transaction id"));
        };
        let total = received
            .iter()
            .fold(0u64, |s, r| s.saturating_add(r.amount));
        let depth = tip.saturating_sub(first.block.height).saturating_add(1);
        let category = if first.coinbase {
            if first.cancelled {
                "orphan"
            } else if depth < self.params.coinbase_maturity {
                "immature"
            } else {
                "generate"
            }
        } else {
            "receive"
        };
        let confirmations: i64 = if first.cancelled {
            -1
        } else {
            i64::try_from(depth).unwrap_or(i64::MAX)
        };
        let address = self.address();
        let mut reply = json!({
            "amount": amt(total),
            "confirmations": confirmations,
            "blockhash": first.block.hash.to_string(),
            "blockheight": first.block.height,
            "blockindex": first.block.index,
            "blocktime": first.block.time,
            "txid": txid.to_string(),
            "time": first.block.time,
            "timereceived": first.block.time,
            "bip125-replaceable": "no",
            "details": received.iter().map(|r| json!({
                "address": address,
                "category": category,
                "amount": amt(r.amount),
                "vout": r.outpoint.vout,
            })).collect::<Vec<_>>(),
        });
        if first.coinbase {
            reply["generated"] = json!(true);
        }
        if let Some(f) = final_height {
            reply["final"] = json!(!first.cancelled && first.block.height <= f);
        }
        Ok(reply)
    }

    /// `kstd_status` (§2.12): what the service holds and is doing.
    pub fn status(&self) -> RpcResult {
        let tip = self.node.block_count().map_err(|e| err(-1, e.0))?;
        let coins = self
            .node
            .unspent(&self.address())
            .map_err(|e| err(-1, e.0))?;
        let journal = lock(&self.journal);
        let locked = journal
            .locked_inputs()
            .map_err(|e| err(-4, e.to_string()))?;
        let mut spendable = 0u64;
        let mut immature = 0u64;
        let mut locked_total = 0u64;
        let mut staked = 0u64;
        for c in &coins {
            if c.kind != "pay" {
                staked = staked.saturating_add(c.amount);
            } else if locked.contains(&c.outpoint) {
                locked_total = locked_total.saturating_add(c.amount);
            } else if c.spendable
                && tip.saturating_sub(c.height).saturating_add(1) >= CONFIRMATION_FLOOR
            {
                spendable = spendable.saturating_add(c.amount);
            } else {
                immature = immature.saturating_add(c.amount);
            }
        }
        let day = journal
            .payouts_since(now().saturating_sub(86_400))
            .map_err(|e| err(-4, e.to_string()))?;
        let sent_24h = day.iter().fold(0u64, |s, p| s.saturating_add(p.total));
        let pending = journal.pending().map_err(|e| err(-4, e.to_string()))?;
        Ok(json!({
            "address": self.address(),
            "network": self.params.network.name(),
            "node_height": tip,
            "last_block_followed": journal.tip().ok().flatten().map(|(h, _)| h),
            "spendable": amt(spendable),
            "immature": amt(immature),
            "locked": amt(locked_total),
            "staked": amt(staked),
            "pending": pending.iter().map(|p| p.txid.to_string()).collect::<Vec<_>>(),
            "conflicted": day.iter().filter(|p| p.state == PayoutState::Conflicted).map(|p| p.txid.to_string()).collect::<Vec<_>>(),
            "sent_24h": amt(sent_24h),
            "daily_limit": amt(self.settings.daily_limit),
            "halted": journal.halted().ok().flatten(),
            "following": lock(&self.followed_at)
                .map(|t| t.elapsed().as_secs() <= FOLLOWER_STALE_SECS)
                .unwrap_or(false),
            "alerts": lock(&self.alerts).clone(),
        }))
    }

    /// One follower poll, logging what it saw and keeping its alerts.
    pub fn follow_once(&self) -> Result<(), String> {
        // Never beside a send (review H1).
        let _no_sends = lock(&self.sending);
        let mut journal = lock(&self.journal);
        let report = follow::poll(&mut journal, &self.node, &self.key.lock(), &self.address())
            .map_err(|e| e.to_string())?;
        drop(journal);
        if report.caught_up {
            *lock(&self.followed_at) = Some(std::time::Instant::now());
        }
        for (t, why) in &report.refused {
            alert(
                &self.alerts,
                &format!(
                    "payout {t} pending: the node refused it again: {}",
                    clean(why, 150)
                ),
            );
        }
        if let Some(fork) = report.rewound_to {
            log(&format!(
                "reorganisation: followed again from height {fork}"
            ));
        }
        for t in &report.confirmed {
            log(&format!("payout {t} confirmed"));
        }
        for t in &report.uncancelled {
            log(&format!(
                "payout {t}: its block was cancelled; waiting again"
            ));
        }
        for t in &report.rebroadcast {
            log(&format!("payout {t} rebroadcast"));
        }
        for t in &report.conflicted {
            alert(
                &self.alerts,
                &format!("payout {t} conflicted: a coin it spends was spent elsewhere"),
            );
        }
        if let Some(reason) = &report.halted {
            alert(&self.alerts, &format!("payouts halted: {reason}"));
        }
        Ok(())
    }
}

/// What repeat detection compares: the outputs in order, the
/// subtractfeefrom list and the comment.
fn request_key(outputs: &[(String, u64)], subtract: &[String], comment: Option<&str>) -> String {
    let mut key = String::new();
    for (a, u) in outputs {
        key.push_str(&format!("{a}={u};"));
    }
    key.push('|');
    for s in subtract {
        key.push_str(s);
        key.push(';');
    }
    key.push('|');
    key.push_str(comment.unwrap_or(""));
    Hash256::sha256(key.as_bytes()).to_string()
}

/// One line on stderr for journald. Never a secret: callers pass txids,
/// amounts, counts and reasons only.
pub fn log(line: &str) {
    eprintln!("kstd-payout: {line}");
}

fn alert(alerts: &Mutex<Vec<String>>, message: &str) {
    eprintln!("kstd-payout: error: {message}");
    let mut list = lock(alerts);
    list.push(message.to_string());
    let len = list.len();
    if len > 20 {
        list.drain(..len - 20);
    }
}

/// A decoded `sendmany`'s outputs (address, base units), or why not.
pub type DecodedOutputs = Result<Vec<(String, u64)>, RpcError>;

/// What decoding a request body gives, for the fuzz target: every call's
/// method and, for `sendmany`, its outputs in base units. Runs exactly the
/// decoding the service runs (calls, batches, params by position or name,
/// the amounts object with duplicate keys seen, each amount from its text)
/// and nothing else: no node, no key.
#[doc(hidden)]
pub fn decode_for_fuzz(body: &[u8]) -> Vec<(String, DecodedOutputs)> {
    let Ok(text) = std::str::from_utf8(body) else {
        return Vec::new();
    };
    let calls: Vec<String> = if text.trim_start().starts_with('[') {
        match serde_json::from_str::<Vec<Box<RawValue>>>(text) {
            Ok(list) if list.len() <= MAX_BATCH => {
                list.iter().map(|c| c.get().to_string()).collect()
            }
            _ => return Vec::new(),
        }
    } else {
        vec![text.to_string()]
    };
    let mut out = Vec::new();
    for c in calls {
        let Ok(call) = serde_json::from_str::<Call>(&c) else {
            continue;
        };
        let method = call.method.unwrap_or("").to_string();
        let decoded = args(
            call.params.as_deref(),
            &["dummy", "amounts", "minconf", "comment", "subtractfeefrom"],
        )
        .and_then(|a| {
            let Some(amounts) = a[1].as_ref() else {
                return Ok(Vec::new());
            };
            let pairs = serde_json::from_str::<Pairs>(amounts.get())
                .map_err(|_| err(-3, "Expected type object for amounts"))?
                .0;
            let mut seen = BTreeSet::new();
            let mut outputs = Vec::new();
            for (address, value) in pairs {
                if !seen.insert(address.clone()) {
                    return Err(err(-8, "duplicated address"));
                }
                let units = amount::parse_raw(&value).map_err(|e| err(-3, e.to_string()))?;
                outputs.push((address, units));
            }
            Ok(outputs)
        });
        out.push((method, decoded));
    }
    out
}

/// One request: a call, or a batch of at most [`MAX_BATCH`].
pub fn handle_body(service: &Service, body: &[u8]) -> (u16, Value) {
    let Ok(text) = std::str::from_utf8(body) else {
        return (400, error(&Value::Null, -32700, "Parse error"));
    };
    if text.trim_start().starts_with('[') {
        let Ok(calls) = serde_json::from_str::<Vec<Box<RawValue>>>(text) else {
            return (400, error(&Value::Null, -32700, "Parse error"));
        };
        if calls.is_empty() || calls.len() > MAX_BATCH {
            return (
                500,
                error(&Value::Null, -32600, "a batch holds 1 to 16 calls"),
            );
        }
        let replies: Vec<Value> = calls.iter().map(|c| one(service, c.get()).1).collect();
        return (200, Value::Array(replies));
    }
    one(service, text)
}

#[derive(Deserialize)]
struct Call<'a> {
    #[serde(default)]
    id: Option<Box<RawValue>>,
    #[serde(borrow)]
    method: Option<&'a str>,
    #[serde(default)]
    params: Option<Box<RawValue>>,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"result": null, "error": {"code": code, "message": message}, "id": id})
}

fn one(service: &Service, text: &str) -> (u16, Value) {
    let Ok(call) = serde_json::from_str::<Call>(text) else {
        return (400, error(&Value::Null, -32700, "Parse error"));
    };
    let id = call.id.as_deref().map(raw_json).unwrap_or(Value::Null);
    let Some(method) = call.method else {
        return (400, error(&id, -32600, "Missing method"));
    };
    match service.dispatch(method, call.params.as_deref()) {
        Ok(result) => (200, json!({"result": result, "error": null, "id": id})),
        Err(e) => {
            let status = match e.code {
                -32601 => 404,
                -32600 | -32700 => 400,
                _ => 500,
            };
            if e.code != -32601 {
                log(&format!("refused {}: {}", clean(method, 40), e.message));
            }
            (status, error(&id, e.code, &e.message))
        }
    }
}

impl RpcHandler for Service {
    fn handle(&self, _source: IpAddr, body: &[u8]) -> (u16, Value) {
        handle_body(self, body)
    }

    fn handle_text(&self, _source: IpAddr, body: &[u8]) -> (u16, String) {
        let (status, value) = handle_body(self, body);
        (status, exact_amounts(&value.to_string()))
    }

    fn stopping(&self) -> bool {
        self.stopping.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(s: &str) -> Box<RawValue> {
        RawValue::from_string(s.to_string()).unwrap()
    }

    #[test]
    fn named_and_positional_params_map_alike() {
        let names = ["dummy", "amounts", "minconf"];
        let p = args(Some(&raw(r#"["", {"a": 1}, 3]"#)), &names).unwrap();
        assert_eq!(p[2].as_ref().unwrap().get(), "3");
        let n = args(Some(&raw(r#"{"minconf": 3, "amounts": {"a": 1}}"#)), &names).unwrap();
        assert!(n[0].is_none());
        assert_eq!(n[2].as_ref().unwrap().get(), "3");
        // Explicit nulls are absent.
        let z = args(Some(&raw(r#"["", null]"#)), &names).unwrap();
        assert!(z[1].is_none());
        assert_eq!(
            args(Some(&raw(r#"{"nope": 1}"#)), &names).unwrap_err().code,
            -8
        );
        assert_eq!(
            args(Some(&raw(r#"{"dummy": "", "dummy": ""}"#)), &names)
                .unwrap_err()
                .code,
            -8
        );
        assert_eq!(args(Some(&raw("[1,2,3,4]")), &names).unwrap_err().code, -1);
        assert_eq!(args(Some(&raw("5")), &names).unwrap_err().code, -32600);
    }

    /// `{"a":1,"a":2}` must be seen as a duplicate (§2.5), which a plain
    /// map would hide.
    #[test]
    fn duplicate_keys_are_seen() {
        let pairs = serde_json::from_str::<Pairs>(r#"{"a": 1, "a": 2}"#)
            .unwrap()
            .0;
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0, pairs[1].0);
    }

    #[test]
    fn the_request_key_covers_outputs_subtract_and_comment() {
        let o = vec![("a".to_string(), 1u64), ("b".to_string(), 2)];
        let k = request_key(&o, &[], None);
        assert_eq!(k, request_key(&o, &[], None));
        assert_ne!(k, request_key(&o, &["a".into()], None));
        assert_ne!(k, request_key(&o, &[], Some("x")));
        let swapped = vec![("b".to_string(), 2u64), ("a".to_string(), 1)];
        assert_ne!(k, request_key(&swapped, &[], None));
        assert_ne!(
            k,
            request_key(&[("a".to_string(), 1), ("b".to_string(), 3)], &[], None)
        );
    }

    /// Amounts reach the wire with exactly 8 decimals, never via a float,
    /// even where a float would round (16 significant digits).
    #[test]
    fn amounts_are_written_exactly() {
        let reply = json!({"amount": amt_neg(2_099_999_999_999_999), "fee": amt(312), "x": "kept"});
        let text = exact_amounts(&reply.to_string());
        assert!(text.contains(r#""amount":-20999999.99999999"#), "{text}");
        assert!(text.contains(r#""fee":0.00000312"#), "{text}");
        assert!(text.contains(r#""x":"kept""#), "{text}");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert!(parsed["fee"].is_number());
        // A marked string whose inside isn't a number is left alone.
        let odd = json!({"a": format!("{AMOUNT_MARK}x\u{1}")}).to_string();
        assert_eq!(exact_amounts(&odd), odd);
    }

    #[test]
    fn caller_text_is_cleaned() {
        assert_eq!(clean("ab\u{202E}c\nd", 10), "abcd");
        assert_eq!(clean("abcdef", 3), "abc");
    }
}
