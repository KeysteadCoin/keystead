//! The bitcoind-shaped methods (`docs/exchange/kstd-exchange.md`, "RPC
//! reference") and their dispatcher: the command line calls it now, the
//! JSON-RPC server (M4) wraps it.
//!
//! Amounts go out as bitcoind sends them (JSON numbers, KSTD, 8 decimals:
//! `units / 10^8` is exact to that many decimals as printed) and, beside
//! them, as integer `amount_units`, which is what to do arithmetic on.
//! Amounts coming in are read from their decimal text, never through a
//! float. Inside, every amount is integer base units.

use keystead_common::Amount;
use keystead_consensus::Network;
use keystead_wallet_core::HdRoot;
use serde_json::{json, Map, Value};

use crate::addresses::{parse_any, Chain};
use crate::node::NodeApi;
use crate::state::State;
use crate::status::{coins, hash_at, height_of, ChainView, Coin, CoinState, Policy};
use crate::withdraw::{self, Limits, Request, Withdrawal};

/// A method's refusal, with bitcoind's error code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for RpcError {
    fn from(e: anyhow::Error) -> Self {
        RpcError::new(code::WALLET_ERROR, e.to_string())
    }
}

pub type RpcResult = Result<Value, RpcError>;

/// bitcoind's codes used here.
pub mod code {
    pub const MISC: i64 = -1;
    pub const TYPE_ERROR: i64 = -3;
    pub const WALLET_ERROR: i64 = -4;
    pub const INVALID_ADDRESS_OR_KEY: i64 = -5;
    pub const WALLET_INSUFFICIENT_FUNDS: i64 = -6;
    pub const INVALID_PARAMETER: i64 = -8;
    pub const WALLET_UNLOCK_NEEDED: i64 = -13;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const PARSE_ERROR: i64 = -32700;
}

/// What a call can use.
pub struct Ctx<'a> {
    pub state: &'a State,
    /// The unlocked seed; `getnewaddress` and the sends need it.
    pub root: Option<&'a HdRoot>,
    pub network: Network,
    pub policy: Policy,
    pub limits: Limits,
    /// The node: `getblockchaininfo`'s live figures, and the sends.
    pub node: Option<&'a dyn NodeApi>,
    pub now: u64,
}

/// KSTD as bitcoind writes amounts.
pub fn kstd(units: u64) -> Value {
    // An f64 holds every integer below 2^53 exactly; the supply cap (2.1·10^15
    // units) is below it, and dividing by 10^8 then prints the 8 decimals.
    json!(units as f64 / 100_000_000.0)
}

/// A call's parameters, by position or (bitcoind's named parameters) by
/// name, in the method's own order.
struct Params<'p> {
    positional: &'p [Value],
    named: Option<&'p Map<String, Value>>,
    names: &'static [&'static str],
}

impl<'p> Params<'p> {
    fn new(params: &'p Value, names: &'static [&'static str]) -> Result<Self, RpcError> {
        match params {
            Value::Array(a) => Ok(Params {
                positional: a,
                named: None,
                names,
            }),
            Value::Object(o) => {
                if let Some(unknown) = o.keys().find(|k| !names.contains(&k.as_str())) {
                    return Err(RpcError::new(
                        code::INVALID_PARAMETER,
                        format!("unknown named parameter {unknown}"),
                    ));
                }
                Ok(Params {
                    positional: &[],
                    named: Some(o),
                    names,
                })
            }
            Value::Null => Ok(Params {
                positional: &[],
                named: None,
                names,
            }),
            _ => Err(RpcError::new(
                code::INVALID_PARAMETER,
                "params must be a list or an object",
            )),
        }
    }

    fn get(&self, i: usize) -> Option<&'p Value> {
        let v = match self.named {
            Some(o) => o.get(self.names[i]),
            None => self.positional.get(i),
        };
        v.filter(|v| !v.is_null())
    }

    fn str(&self, i: usize, default: &str) -> Result<String, RpcError> {
        match self.get(i) {
            None => Ok(default.to_string()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(RpcError::new(
                code::TYPE_ERROR,
                format!("{} must be a string", self.names[i]),
            )),
        }
    }

    fn u64(&self, i: usize, default: u64) -> Result<u64, RpcError> {
        match self.get(i) {
            None => Ok(default),
            Some(v) => v.as_u64().ok_or_else(|| {
                RpcError::new(
                    code::TYPE_ERROR,
                    format!("{} must be a whole number", self.names[i]),
                )
            }),
        }
    }

    fn bool(&self, i: usize) -> Result<bool, RpcError> {
        match self.get(i) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(RpcError::new(
                code::TYPE_ERROR,
                format!("{} must be true or false", self.names[i]),
            )),
        }
    }
}

/// An amount in KSTD, from a JSON number or string, read exactly from its
/// decimal text (at most 8 decimals, more than zero).
pub fn amount_units(v: &Value) -> Result<u64, RpcError> {
    let text = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.trim().to_string(),
        _ => {
            return Err(RpcError::new(
                code::TYPE_ERROR,
                "an amount is a number of KSTD",
            ))
        }
    };
    let units = Amount::parse_kstd(&text)
        .ok_or_else(|| {
            RpcError::new(
                code::TYPE_ERROR,
                format!("{text} isn't an amount of KSTD (at most 8 decimals)"),
            )
        })?
        .units();
    if units == 0 {
        return Err(RpcError::new(
            code::TYPE_ERROR,
            "the amount must be more than zero",
        ));
    }
    Ok(units)
}

const ADDRESS: &[&str] = &["address"];
const LABEL: &[&str] = &["label"];
const TXID: &[&str] = &["txid"];
const BLOCKHASH: &[&str] = &["blockhash"];
const LISTUNSPENT: &[&str] = &["minconf", "maxconf"];
const LISTTRANSACTIONS: &[&str] = &["label", "count", "skip"];
const SETTXFEE: &[&str] = &["amount"];
/// bitcoind's order, with `idempotency_key` after its own (named, usually).
const SENDTOADDRESS: &[&str] = &[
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
    "idempotency_key",
];
const SENDMANY: &[&str] = &[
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
    "idempotency_key",
];
const NONE: &[&str] = &[];

/// Runs `method` with `params` (a list, by position, or an object, by name).
pub fn dispatch(ctx: &Ctx, method: &str, params: &Value) -> RpcResult {
    match method {
        "getnewaddress" => getnewaddress(ctx, &Params::new(params, LABEL)?.str(0, "")?),
        "validateaddress" => validateaddress(ctx, &Params::new(params, ADDRESS)?.str(0, "")?),
        "getbalance" => getbalance(ctx),
        "getunconfirmedbalance" => getunconfirmedbalance(ctx),
        "listunspent" => {
            let p = Params::new(params, LISTUNSPENT)?;
            listunspent(ctx, p.u64(0, 1)?, p.u64(1, 9_999_999)?)
        }
        "listtransactions" => {
            let p = Params::new(params, LISTTRANSACTIONS)?;
            listtransactions(ctx, &p.str(0, "*")?, p.u64(1, 10)?, p.u64(2, 0)?)
        }
        "listsinceblock" => listsinceblock(ctx, &Params::new(params, BLOCKHASH)?.str(0, "")?),
        "gettransaction" => gettransaction(ctx, &Params::new(params, TXID)?.str(0, "")?),
        "getblockchaininfo" => {
            Params::new(params, NONE)?;
            getblockchaininfo(ctx)
        }
        "sendtoaddress" => sendtoaddress(ctx, &Params::new(params, SENDTOADDRESS)?),
        "sendmany" => sendmany(ctx, &Params::new(params, SENDMANY)?),
        "settxfee" => settxfee(ctx, &Params::new(params, SETTXFEE)?),
        "abandontransaction" => abandontransaction(ctx, &Params::new(params, TXID)?.str(0, "")?),
        _ => Err(RpcError::new(
            code::METHOD_NOT_FOUND,
            format!("unknown method {method}"),
        )),
    }
}

fn all_coins(ctx: &Ctx) -> Result<(ChainView, Vec<Coin>), RpcError> {
    let view = ChainView::read(ctx.state)?;
    let list = coins(ctx.state, &view, &ctx.policy)?;
    Ok((view, list))
}

fn unlocked<'a>(ctx: &Ctx<'a>) -> Result<&'a HdRoot, RpcError> {
    ctx.root
        .ok_or_else(|| RpcError::new(code::WALLET_UNLOCK_NEEDED, "the seed isn't unlocked"))
}

/// `getnewaddress [label]`: the next deposit address, recorded under
/// `label` (an exchange's account or user id).
pub fn getnewaddress(ctx: &Ctx, label: &str) -> RpcResult {
    let root = unlocked(ctx)?;
    let d = ctx
        .state
        .new_address(root, Chain::Deposit, label, ctx.now)
        .map_err(|e| RpcError::new(code::INVALID_PARAMETER, e.to_string()))?;
    Ok(json!(d.address))
}

/// `validateaddress addr`: whether it is a well-formed address of this
/// network, and whether it is one of ours. A good address of another
/// network is `isvalid: false` here (a payment to it would be lost), with
/// the network it belongs to said.
pub fn validateaddress(ctx: &Ctx, text: &str) -> RpcResult {
    let Ok(parsed) = parse_any(text) else {
        return Ok(json!({ "isvalid": false }));
    };
    if parsed.network != ctx.network {
        return Ok(json!({
            "isvalid": false,
            "error": format!("a {} address, not {}", parsed.network.name(), ctx.network.name()),
        }));
    }
    let mine = ctx.state.find(&parsed.lock)?;
    Ok(json!({
        "isvalid": true,
        "address": text.trim().to_ascii_lowercase(),
        "lock_hash": hex::encode(parsed.lock.0),
        "ismine": mine.is_some(),
        "ischange": mine.as_ref().is_some_and(|m| m.chain == Chain::Change),
        "label": mine.map(|m| m.label),
    }))
}

fn unspent(c: &Coin) -> bool {
    c.spent.is_none() && c.status != CoinState::Cancelled
}

/// `getbalance`: credited (final), unspent. Coins held by a withdrawal in
/// flight are spent as far as the balance goes once it is mined; until
/// then they still count here, as in bitcoind.
pub fn getbalance(ctx: &Ctx) -> RpcResult {
    let (_, list) = all_coins(ctx)?;
    let units: u64 = list
        .iter()
        .filter(|c| unspent(c) && c.status == CoinState::Credited)
        .map(|c| c.amount_units)
        .sum();
    Ok(kstd(units))
}

/// `getunconfirmedbalance`: seen, not yet credited, unspent.
pub fn getunconfirmedbalance(ctx: &Ctx) -> RpcResult {
    let (_, list) = all_coins(ctx)?;
    let units: u64 = list
        .iter()
        .filter(|c| unspent(c) && c.status != CoinState::Credited)
        .map(|c| c.amount_units)
        .sum();
    Ok(kstd(units))
}

fn coin_json(c: &Coin) -> Value {
    json!({
        "txid": c.txid.to_string(),
        "vout": c.vout,
        "address": c.address,
        "label": c.label,
        "amount": kstd(c.amount_units),
        "amount_units": c.amount_units,
        "confirmations": c.confirmations(),
        "blocks_deep": c.blocks_deep,
        "final": c.is_final,
        "status": c.status.name(),
        "spendable": c.status == CoinState::Credited,
    })
}

/// `listunspent [minconf] [maxconf]`: our unspent coins. With bitcoind's
/// default `minconf` of 1, only credited ones.
pub fn listunspent(ctx: &Ctx, minconf: u64, maxconf: u64) -> RpcResult {
    let (_, list) = all_coins(ctx)?;
    Ok(Value::Array(
        list.iter()
            .filter(|c| unspent(c))
            .filter(|c| (minconf..=maxconf).contains(&c.confirmations()))
            .map(coin_json)
            .collect(),
    ))
}

/// One receive entry, as bitcoind's `listtransactions` writes it. A
/// cancelled one shows `confirmations: -1` (bitcoind's "conflicted").
fn receive_json(c: &Coin) -> Value {
    let confirmations: i64 = if c.status == CoinState::Cancelled {
        -1
    } else {
        c.confirmations() as i64
    };
    json!({
        "address": c.address,
        "category": "receive",
        "amount": kstd(c.amount_units),
        "amount_units": c.amount_units,
        "label": c.label,
        "vout": c.vout,
        "confirmations": confirmations,
        "blocks_deep": c.blocks_deep,
        "final": c.is_final,
        "status": c.status.name(),
        "blockhash": c.block_hash.map(|h| h.to_string()),
        "blockheight": c.height,
        "blocktime": c.block_time,
        "txid": c.txid.to_string(),
        // The block's time once mined (all of ours are), else when seen.
        "time": if c.block_time > 0 { c.block_time } else { c.seen },
        "timereceived": c.seen,
        "generated": c.coinbase,
    })
}

/// One send entry per payee, as bitcoind writes them: negative amounts,
/// and the fee (negative) on each.
fn send_json(w: &Withdrawal) -> Vec<Value> {
    w.payees
        .iter()
        .enumerate()
        .map(|(vout, (address, units))| {
            json!({
                "address": address,
                "category": "send",
                "amount": -(*units as f64 / 100_000_000.0),
                "amount_units": -(*units as i64),
                "fee": -(w.fee_units as f64 / 100_000_000.0),
                "fee_units": -(w.fee_units as i64),
                "vout": vout,
                "confirmations": w.confirmations(),
                "blocks_deep": w.blocks_deep,
                "final": w.is_final,
                "status": w.status(),
                "blockhash": w.block_hash.map(|h| h.to_string()),
                "blockheight": w.height,
                "txid": w.txid.to_string(),
                "time": w.created,
                "timereceived": w.created,
                "comment": w.comment,
                "abandoned": w.failed,
            })
        })
        .collect()
}

/// Deposits only: our change isn't money received.
fn received(list: &[Coin]) -> impl Iterator<Item = &Coin> {
    list.iter().filter(|c| !c.change)
}

/// Every entry (deposits and withdrawals), oldest first.
fn entries(ctx: &Ctx, label: &str) -> Result<Vec<(u64, Value)>, RpcError> {
    let (view, list) = all_coins(ctx)?;
    let mut out: Vec<(u64, Value)> = received(&list)
        .filter(|c| label == "*" || c.label == label)
        .map(|c| {
            (
                if c.block_time > 0 {
                    c.block_time
                } else {
                    c.seen
                },
                receive_json(c),
            )
        })
        .collect();
    // Sends have no label: listed under "*" only.
    if label == "*" {
        for w in withdraw::withdrawals(ctx.state, &view)? {
            out.extend(send_json(&w).into_iter().map(|e| (w.created, e)));
        }
    }
    out.sort_by_key(|(time, _)| *time);
    Ok(out)
}

/// `listtransactions [label] [count] [skip]`: the latest `count` entries
/// (deposits of `label`, or everything with "*"), skipping the latest
/// `skip`, oldest first.
pub fn listtransactions(ctx: &Ctx, label: &str, count: u64, skip: u64) -> RpcResult {
    let all = entries(ctx, label)?;
    let end = all.len().saturating_sub(skip as usize);
    let start = end.saturating_sub(count as usize);
    Ok(Value::Array(
        all[start..end].iter().map(|(_, v)| v.clone()).collect(),
    ))
}

/// `listsinceblock [blockhash]`: deposits in blocks after `blockhash` (all
/// without one). `lastblock` is the final block, not the tip: passing it
/// next time lists again everything not yet credited, so a deposit is seen
/// until it is (bitcoind's `target_confirmations`, at finality).
pub fn listsinceblock(ctx: &Ctx, blockhash: &str) -> RpcResult {
    let (view, list) = all_coins(ctx)?;
    let since = if blockhash.is_empty() {
        None
    } else {
        let hash = blockhash
            .parse()
            .map_err(|_| RpcError::new(code::INVALID_PARAMETER, "blockhash isn't a block hash"))?;
        Some(
            height_of(ctx.state, &hash)?
                .ok_or_else(|| RpcError::new(code::INVALID_ADDRESS_OR_KEY, "block not found"))?,
        )
    };
    let transactions: Vec<Value> = received(&list)
        .filter(|c| since.is_none_or(|s| c.height > s))
        .map(receive_json)
        .collect();
    // `lastblock`: the highest block below which nothing will change for
    // the caller. Not above the final block (a reorganisation can't reach
    // it, so no deposit can appear at or below it), not above the scanned
    // tip, and below every deposit not yet credited (one in the final block
    // itself, a mined one still maturing), so each is listed again until
    // it is. Never below the first block read.
    let first: Option<i64> = ctx
        .state
        .db()
        .query_row("SELECT MIN(height) FROM blocks", [], |r| r.get(0))
        .map_err(anyhow::Error::from)?;
    // Waiting: not credited yet, and could still be (pending, under review,
    // or cancelled in a block whose cancellation can still change).
    let changeable = |c: &&Coin| match c.status {
        CoinState::Pending | CoinState::Review => true,
        CoinState::Cancelled => view.final_height.is_none_or(|f| c.height >= f),
        CoinState::Credited => false,
    };
    let last = match (first, view.scanned_to) {
        (Some(first), Some(scanned)) => {
            let first = first as u64;
            let mut l = Some(scanned.min(view.final_height.unwrap_or(first)));
            if let Some(waiting) = received(&list).filter(changeable).map(|c| c.height).min() {
                // In the first block read itself: no block below it to
                // resume from, so none (list everything next time).
                l = l.map(|l| l.min(waiting.saturating_sub(1)));
                if waiting <= first {
                    l = None;
                }
            }
            match l {
                Some(l) => hash_at(ctx.state, l.max(first))?,
                None => None,
            }
        }
        _ => None,
    };
    Ok(json!({
        "transactions": transactions,
        "removed": [],
        "lastblock": last.map(|h| h.to_string()),
    }))
}

/// `gettransaction txid`: a deposit's outputs to us, or a withdrawal.
pub fn gettransaction(ctx: &Ctx, txid: &str) -> RpcResult {
    let (view, list) = all_coins(ctx)?;
    let ours: Vec<&Coin> = received(&list)
        .filter(|c| c.txid.to_string() == txid)
        .collect();
    if let Some(first) = ours.first() {
        let units: u64 = ours.iter().map(|c| c.amount_units).sum();
        let mut entry = receive_json(first);
        entry["amount"] = kstd(units);
        entry["amount_units"] = json!(units);
        entry["details"] = Value::Array(ours.iter().map(|c| receive_json(c)).collect());
        return Ok(entry);
    }
    if let Some(w) = withdraw::withdrawals(ctx.state, &view)?
        .into_iter()
        .find(|w| w.txid.to_string() == txid)
    {
        let details = send_json(&w);
        let mut entry = details.first().cloned().unwrap_or_else(|| json!({}));
        entry["amount"] = json!(-(w.total_units as f64 / 100_000_000.0));
        entry["amount_units"] = json!(-(w.total_units as i64));
        entry["details"] = Value::Array(details);
        return Ok(entry);
    }
    Err(RpcError::new(
        code::INVALID_ADDRESS_OR_KEY,
        "Invalid or non-wallet transaction id",
    ))
}

/// `getblockchaininfo`: the node's own answer, with the adapter's view
/// beside it (how far it has read, finality as it last saw it, stalled).
pub fn getblockchaininfo(ctx: &Ctx) -> RpcResult {
    let view = ChainView::read(ctx.state)?;
    let mut out = match ctx.node {
        Some(node) => {
            node.info()
                .map_err(|e| RpcError::new(code::MISC, e.to_string()))?
                .raw
        }
        None => json!({ "network": ctx.network.name(), "height": view.tip }),
    };
    out["adapter_scanned_height"] = json!(view.scanned_to);
    out["adapter_final_height"] = json!(view.final_height);
    out["finality_stalled"] = json!(view.stalled(&ctx.policy));
    Ok(out)
}

fn send(ctx: &Ctx, request: Request) -> RpcResult {
    let root = unlocked(ctx)?;
    let node = ctx
        .node
        .ok_or_else(|| RpcError::new(code::MISC, "no node to send through"))?;
    let sent = withdraw::withdraw(
        ctx.state,
        root,
        node,
        &ctx.policy,
        &ctx.limits,
        &request,
        ctx.now,
    )
    .map_err(|e| {
        let text = format!("{e:#}");
        let code = if text.contains("not enough credited coins") {
            code::WALLET_INSUFFICIENT_FUNDS
        } else {
            code::WALLET_ERROR
        };
        RpcError::new(code, text)
    })?;
    Ok(json!(sent.txid.to_string()))
}

fn idempotency_key(p: &Params, i: usize) -> Result<Option<String>, RpcError> {
    match p.get(i) {
        None => Ok(None),
        Some(Value::String(k))
            if !k.is_empty() && k.len() <= 128 && !k.chars().any(char::is_control) =>
        {
            Ok(Some(k.clone()))
        }
        Some(_) => Err(RpcError::new(
            code::INVALID_PARAMETER,
            "idempotency_key is a string of 1 to 128 printable characters",
        )),
    }
}

/// `sendtoaddress address amount [comment] [comment_to]
/// [subtractfeefromamount] ... [idempotency_key]`: one payment. bitcoind's
/// `replaceable`, `conf_target`, `estimate_mode`, `avoid_reuse`, `fee_rate`
/// and `verbose` are accepted and ignored (`settxfee` sets the rate).
fn sendtoaddress(ctx: &Ctx, p: &Params) -> RpcResult {
    let address = p.str(0, "")?;
    let units = amount_units(
        p.get(1)
            .ok_or_else(|| RpcError::new(code::INVALID_PARAMETER, "amount is required"))?,
    )?;
    let payee = withdraw::payee(ctx.network, &address, units)
        .map_err(|e| RpcError::new(code::INVALID_ADDRESS_OR_KEY, e.to_string()))?;
    let comment = p.str(2, "")?;
    let request = Request {
        payees: vec![payee],
        subtract_fee_from: if p.bool(4)? { vec![0] } else { vec![] },
        comment: clean_comment(&comment)?,
        idempotency_key: idempotency_key(p, 11)?,
    };
    send(ctx, request)
}

/// `sendmany "" {address: amount, ...} [minconf] [comment]
/// [subtractfeefrom] ... [idempotency_key]`: one transaction, several
/// payees.
fn sendmany(ctx: &Ctx, p: &Params) -> RpcResult {
    let Some(Value::Object(amounts)) = p.get(1) else {
        return Err(RpcError::new(
            code::TYPE_ERROR,
            "amounts is an object of address: amount",
        ));
    };
    let mut payees = Vec::with_capacity(amounts.len());
    for (address, amount) in amounts {
        let payee = withdraw::payee(ctx.network, address, amount_units(amount)?)
            .map_err(|e| RpcError::new(code::INVALID_ADDRESS_OR_KEY, format!("{address}: {e}")))?;
        if payees
            .iter()
            .any(|q: &withdraw::Payee| q.lock == payee.lock)
        {
            return Err(RpcError::new(
                code::INVALID_PARAMETER,
                format!("{address} is named twice"),
            ));
        }
        payees.push(payee);
    }
    let subtract_fee_from = match p.get(4) {
        None => vec![],
        Some(Value::Array(list)) => {
            let mut idx = Vec::new();
            for a in list {
                let a = a.as_str().ok_or_else(|| {
                    RpcError::new(code::TYPE_ERROR, "subtractfeefrom lists addresses")
                })?;
                let i = payees
                    .iter()
                    .position(|q| q.address == a.trim().to_ascii_lowercase())
                    .ok_or_else(|| {
                        RpcError::new(
                            code::INVALID_PARAMETER,
                            format!("{a} isn't one of the payees"),
                        )
                    })?;
                if !idx.contains(&i) {
                    idx.push(i);
                }
            }
            idx
        }
        Some(_) => {
            return Err(RpcError::new(
                code::TYPE_ERROR,
                "subtractfeefrom lists addresses",
            ))
        }
    };
    let request = Request {
        payees,
        subtract_fee_from,
        comment: clean_comment(&p.str(3, "")?)?,
        idempotency_key: idempotency_key(p, 10)?,
    };
    send(ctx, request)
}

fn clean_comment(text: &str) -> Result<String, RpcError> {
    if text.chars().count() > 256 || text.chars().any(char::is_control) {
        return Err(RpcError::new(
            code::INVALID_PARAMETER,
            "a comment is at most 256 characters, with no control characters",
        ));
    }
    Ok(text.to_string())
}

/// `abandontransaction txid`: gives up a withdrawal the node refuses for
/// good, freeing its coins: only one in no block and not waiting in the
/// node's mempool (see [`withdraw::abandon`] for why that is the line).
fn abandontransaction(ctx: &Ctx, txid: &str) -> RpcResult {
    let node = ctx
        .node
        .ok_or_else(|| RpcError::new(code::MISC, "no node to ask"))?;
    let txid = txid
        .parse()
        .map_err(|_| RpcError::new(code::INVALID_PARAMETER, "txid isn't a transaction id"))?;
    withdraw::abandon(ctx.state, node, &txid)
        .map_err(|e| RpcError::new(code::INVALID_ADDRESS_OR_KEY, e.to_string()))?;
    Ok(Value::Null)
}

/// `settxfee rate`: base units per byte for later withdrawals (not
/// bitcoind's BTC per kB).
fn settxfee(ctx: &Ctx, p: &Params) -> RpcResult {
    let rate = p.u64(0, 0)?;
    withdraw::set_fee_rate(ctx.state, &ctx.limits, rate)
        .map_err(|e| RpcError::new(code::INVALID_PARAMETER, e.to_string()))?;
    Ok(json!(true))
}
