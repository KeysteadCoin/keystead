//! Withdrawals (`docs/exchange/kstd-exchange.md`): choosing coins,
//! building, signing with wallet-core, sending through the node, and
//! following each one to finality.
//!
//! Safeguards, all before anything is signed:
//! - **only credited coins** (final, not cancelled, matured) are spent, and
//!   none already used by a withdrawal still in flight;
//! - **each input is checked against the node** (`gettxout`): unspent, with
//!   the amount and lock recorded here. (A signature also commits to the
//!   coin it spends, so an edited record can only make a withdrawal invalid,
//!   never pay out more than the coin holds; this makes it fail plainly.)
//! - **each key is derived again and must give the coin's recorded lock**;
//! - **the caps**: at most `max_withdrawal` in one call, `max_daily` (amounts
//!   and fees) in any 24 hours, a fee rate of at most `max_fee_rate` (all set
//!   at start, so raised only by a restart with the password);
//! - **an idempotency key** (required on mainnet) returns the first call's
//!   transaction instead of paying twice.
//!
//! Everything up to the send is one database transaction: the checks, the
//! change address, the record and the coins it holds are kept together or
//! not at all, and no other process can choose the same coins or slip under
//! the caps in between.

use std::collections::BTreeSet;

use anyhow::{bail, Context, Result};
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::tx::MAX_TX_SIZE;
use keystead_consensus::{LockHash, Network, OutPoint, SpendCondition, Tx, TxIn, TxOut, Witness};
use keystead_wallet_core::wallet::{MAX_CHOSEN_COINS, MAX_FEE_PER_BYTE, MIN_FEE_PER_BYTE};
use keystead_wallet_core::{sign_input, HdRoot};
use rusqlite::{params, OptionalExtension};
use serde_json::json;

use crate::addresses::{parse_any, Chain};
use crate::node::{NodeApi, NodeRefused};
use crate::state::State;
use crate::status::{coins, ChainView, Coin, CoinState, Policy};

/// A change output below this goes to the fee instead (the desktop
/// wallet's dust limit).
pub const DUST: u64 = 1_000;
/// The most fee one withdrawal pays, 0.1 KSTD: a 500-input withdrawal at
/// the default rate is about 0.0015 KSTD, so more is a mistake.
pub const MAX_FEE_UNITS: u64 = 10_000_000;
/// Recipients in one withdrawal at most.
pub const MAX_RECIPIENTS: usize = 200;
/// Default caps, in KSTD.
pub const DEFAULT_MAX_WITHDRAWAL_KSTD: u64 = 1_000;
pub const DEFAULT_MAX_DAILY_KSTD: u64 = 10_000;
const DAY_SECS: u64 = 24 * 60 * 60;

/// The most `settxfee` may set by default, base units per byte (five times
/// the desktop wallet's rate).
pub const DEFAULT_MAX_FEE_RATE: u64 = 10;

/// The withdrawal policy, fixed at start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_withdrawal_units: u64,
    /// Amounts and fees together, in any 24 hours.
    pub max_daily_units: u64,
    /// Base units per byte, until `settxfee` changes it (until a restart).
    pub fee_rate: u64,
    /// The most `settxfee` may set.
    pub max_fee_rate: u64,
    /// Refuse a withdrawal without an idempotency key (mainnet's default).
    pub require_idempotency_key: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_withdrawal_units: DEFAULT_MAX_WITHDRAWAL_KSTD * 100_000_000,
            max_daily_units: DEFAULT_MAX_DAILY_KSTD * 100_000_000,
            fee_rate: keystead_wallet_core::wallet::FEE_PER_BYTE,
            max_fee_rate: DEFAULT_MAX_FEE_RATE,
            require_idempotency_key: false,
        }
    }
}

/// One payee.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payee {
    pub address: String,
    pub lock: LockHash,
    pub units: u64,
}

/// What a withdrawal asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub payees: Vec<Payee>,
    /// Take the fee out of these payees' amounts (equally), not on top.
    pub subtract_fee_from: Vec<usize>,
    pub comment: String,
    pub idempotency_key: Option<String>,
}

/// Parses `address` for `network` and `amount_units` into a payee.
pub fn payee(network: Network, address: &str, amount_units: u64) -> Result<Payee> {
    let parsed = parse_any(address).ok().context("invalid address")?;
    if parsed.network != network {
        bail!(
            "a {} address, not {}",
            parsed.network.name(),
            network.name()
        );
    }
    if amount_units == 0 {
        bail!("the amount must be more than zero");
    }
    Ok(Payee {
        address: address.trim().to_ascii_lowercase(),
        lock: parsed.lock,
        units: amount_units,
    })
}

/// The fee rate in force: `settxfee`'s since the last start, or the
/// start-up one; never above the cap.
pub fn fee_rate(state: &State, limits: &Limits) -> Result<u64> {
    Ok(state
        .meta("fee_rate")?
        .and_then(|v| v.parse().ok())
        .unwrap_or(limits.fee_rate)
        .min(limits.max_fee_rate))
}

/// `settxfee`: base units per byte, from the network's floor up to the cap
/// set at start (`--max-fee-rate`). Lasts until the next start.
pub fn set_fee_rate(state: &State, limits: &Limits, rate: u64) -> Result<()> {
    let most = limits.max_fee_rate.min(MAX_FEE_PER_BYTE);
    if !(MIN_FEE_PER_BYTE..=most).contains(&rate) {
        bail!("the fee rate is {MIN_FEE_PER_BYTE} to {most} base units a byte (--max-fee-rate)");
    }
    state.set_meta("fee_rate", &rate.to_string())
}

/// Forgets a `settxfee` rate: done at each start, so the start-up
/// `--fee-rate` is the one in force.
pub fn reset_fee_rate(state: &State) -> Result<()> {
    state
        .db()
        .execute("DELETE FROM meta WHERE key = 'fee_rate'", [])?;
    Ok(())
}

/// What a request asks for, as compared for its idempotency key: the
/// payees and amounts, and who pays the fee.
fn recipients_json(request: &Request) -> String {
    serde_json::to_string(&json!({
        "payees": request
            .payees
            .iter()
            .map(|p| json!({"address": p.address, "amount_units": p.units}))
            .collect::<Vec<_>>(),
        "subtract_fee_from": request.subtract_fee_from,
    }))
    .unwrap_or_default()
}

/// Outpoints held by withdrawals still in flight (not refused, not
/// abandoned).
fn reserved(state: &State) -> Result<BTreeSet<(Vec<u8>, i64)>> {
    let mut stmt = state.db().prepare(
        "SELECT i.txid, i.vout FROM withdrawal_inputs i JOIN withdrawals w ON w.id = i.withdrawal
         WHERE w.failed = 0",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Withdrawn in the 24 hours to `now`, fees included (refused ones don't
/// count).
fn withdrawn_today(state: &State, now: u64) -> Result<u64> {
    let total: Option<i64> = state.db().query_row(
        "SELECT SUM(total_units + fee_units) FROM withdrawals WHERE failed != 1 AND created > ?1",
        params![now.saturating_sub(DAY_SECS) as i64],
        |r| r.get(0),
    )?;
    Ok(total.unwrap_or(0) as u64)
}

/// What a withdrawal came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub txid: Hash256,
    pub fee_units: u64,
    /// True when an earlier call with the same idempotency key made it.
    pub repeated: bool,
}

/// Why a withdrawal stopped being in flight (`withdrawals.failed`).
/// Only a refusal proves it never went out, so only a refusal frees its
/// idempotency key; the others keep it bound, and count against the caps.
pub mod failed {
    /// In flight.
    pub const NO: i64 = 0;
    /// The node refused it: nothing went out.
    pub const REFUSED: i64 = 1;
    /// `abandontransaction`: given up; a copy elsewhere could still be mined.
    pub const ABANDONED: i64 = 2;
    /// A coin of it was spent by another transaction.
    pub const CONFLICTED: i64 = 3;
}

/// The caps `run` started with, kept for every other process using the
/// same data folder (a `call` beside it gets the stricter of its own and
/// these).
pub fn record_run_limits(state: &State, limits: &Limits) -> Result<()> {
    state.set_meta(
        "run_limits",
        &json!({
            "max_withdrawal_units": limits.max_withdrawal_units,
            "max_daily_units": limits.max_daily_units,
            "max_fee_rate": limits.max_fee_rate,
            "require_idempotency_key": limits.require_idempotency_key,
        })
        .to_string(),
    )
}

/// `limits`, made at least as strict as the ones `run` recorded.
fn strictest(state: &State, limits: &Limits) -> Result<Limits> {
    let Some(text) = state.meta("run_limits")? else {
        return Ok(*limits);
    };
    let run: serde_json::Value =
        serde_json::from_str(&text).context("damaged record of the service's caps")?;
    let n = |k: &str, own: u64| run[k].as_u64().map_or(own, |r| r.min(own));
    Ok(Limits {
        max_withdrawal_units: n("max_withdrawal_units", limits.max_withdrawal_units),
        max_daily_units: n("max_daily_units", limits.max_daily_units),
        max_fee_rate: n("max_fee_rate", limits.max_fee_rate),
        fee_rate: limits.fee_rate.min(n("max_fee_rate", limits.max_fee_rate)),
        require_idempotency_key: limits.require_idempotency_key
            || run["require_idempotency_key"].as_bool().unwrap_or(false),
    })
}

/// What [`prepare`] made.
enum Prepared {
    /// The same idempotency key's earlier withdrawal.
    Repeat(Sent),
    /// Recorded, its coins held, to send now.
    New { id: i64, tx: Tx, fee: u64 },
}

/// Makes, signs and sends one withdrawal.
#[allow(clippy::too_many_arguments)]
pub fn withdraw(
    state: &State,
    root: &HdRoot,
    node: &dyn NodeApi,
    policy: &Policy,
    limits: &Limits,
    request: &Request,
    now: u64,
) -> Result<Sent> {
    if request.payees.is_empty() || request.payees.len() > MAX_RECIPIENTS {
        bail!("a withdrawal pays 1 to {MAX_RECIPIENTS} addresses");
    }
    let limits = &strictest(state, limits)?;
    if limits.require_idempotency_key && request.idempotency_key.is_none() {
        bail!(
            "an idempotency_key is required (a named parameter): without one, a call whose answer \
             was lost can't be retried without paying twice"
        );
    }
    let (id, tx, fee) =
        match state.atomic(|| prepare(state, root, node, policy, limits, request, now))? {
            Prepared::Repeat(sent) => return Ok(sent),
            Prepared::New { id, tx, fee } => (id, tx, fee),
        };
    let txid = tx.txid();
    match node.send_raw(&tx) {
        Ok(_) => {}
        Err(e) if e.downcast_ref::<NodeRefused>().is_some() => {
            // Refused outright: nothing went out; its coins and key are
            // free again, and its signed copy is dropped.
            state.db().execute(
                "UPDATE withdrawals SET failed = ?2, hex = '' WHERE id = ?1",
                params![id, failed::REFUSED],
            )?;
            return Err(e.context("the node refused the withdrawal; nothing was sent"));
        }
        // Not known whether it went out (the node didn't answer): kept, and
        // sent again by `rebroadcast` until it is mined.
        Err(_) => {}
    }
    Ok(Sent {
        txid,
        fee_units: fee,
        repeated: false,
    })
}

/// Everything up to the send, inside one transaction.
#[allow(clippy::too_many_arguments)]
fn prepare(
    state: &State,
    root: &HdRoot,
    node: &dyn NodeApi,
    policy: &Policy,
    limits: &Limits,
    request: &Request,
    now: u64,
) -> Result<Prepared> {
    let total: u64 = request
        .payees
        .iter()
        .try_fold(0u64, |s, p| s.checked_add(p.units))
        .context("the amounts add up past the supply")?;
    let recipients = recipients_json(request);

    // The same key again: the first call's transaction, if it asked for the
    // same thing; refused if not.
    if let Some(key) = &request.idempotency_key {
        let earlier: Option<(Vec<u8>, String, i64, i64)> = state
            .db()
            .query_row(
                "SELECT txid, recipients, fee_units, failed FROM withdrawals WHERE key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((txid, earlier_recipients, fee, failed)) = earlier {
            if earlier_recipients != recipients {
                bail!("idempotency key {key} was used for a different withdrawal");
            }
            if failed == failed::NO {
                return Ok(Prepared::Repeat(Sent {
                    txid: Hash256(<[u8; 32]>::try_from(txid.as_slice()).context("damaged record")?),
                    fee_units: fee as u64,
                    repeated: true,
                }));
            }
            if failed != failed::REFUSED {
                bail!(
                    "idempotency key {key}'s withdrawal was abandoned or conflicted, not refused: \
                     a copy of it could still be mined, so this key isn't paid again. Check it \
                     (gettransaction) and use a new key once it can't be"
                );
            }
            // Refused by the node before (nothing went out): the key may be
            // tried again.
            state.db().execute(
                "UPDATE withdrawals SET key = NULL WHERE key = ?1",
                params![key],
            )?;
        }
    }

    if total > limits.max_withdrawal_units {
        bail!(
            "{} KSTD is over the most one withdrawal may send ({} KSTD; restart with a higher \
             --max-withdrawal to change it)",
            Amount::from_units(total).to_kstd_string(),
            Amount::from_units(limits.max_withdrawal_units).to_kstd_string()
        );
    }
    let today = withdrawn_today(state, now)?;
    if today.saturating_add(total) > limits.max_daily_units {
        bail!(
            "this would take the last 24 hours' withdrawals to {} KSTD, over the {} KSTD allowed \
             (--max-daily)",
            Amount::from_units(today.saturating_add(total)).to_kstd_string(),
            Amount::from_units(limits.max_daily_units).to_kstd_string()
        );
    }
    let rate = fee_rate(state, limits)?;

    // Credited, unspent, not held by another withdrawal: largest first.
    let view = ChainView::read(state)?;
    let held = reserved(state)?;
    let mut spendable: Vec<Coin> = coins(state, &view, policy)?
        .into_iter()
        .filter(|c| c.status == CoinState::Credited && c.spent.is_none())
        .filter(|c| !held.contains(&(c.txid.0.to_vec(), c.vout as i64)))
        .collect();
    spendable.sort_by_key(|c| std::cmp::Reverse(c.amount_units));

    let change = state.new_address(root, Chain::Change, "", now)?;
    let subtract = !request.subtract_fee_from.is_empty();
    let mut chosen: Vec<&Coin> = Vec::new();
    let mut fee = 0u64;
    let tx = loop {
        if let Some(tx) = draft(
            root,
            state,
            &chosen,
            request,
            total,
            fee,
            subtract,
            &change.lock,
        )? {
            let needed = (tx.encoded_len() as u64)
                .checked_mul(rate)
                .context("the fee rate is too high")?;
            if needed <= fee {
                break tx;
            }
            fee = needed;
            continue;
        }
        if chosen.len() >= MAX_CHOSEN_COINS {
            bail!("this needs more than {MAX_CHOSEN_COINS} coins in one transaction: withdraw less at once");
        }
        match spendable.get(chosen.len()) {
            Some(next) => chosen.push(next),
            None => {
                let have: u64 = spendable.iter().map(|c| c.amount_units).sum();
                bail!(
                    "not enough credited coins: {} KSTD spendable now, {} KSTD needed with the fee \
                     (deposits count once final)",
                    Amount::from_units(have).to_kstd_string(),
                    Amount::from_units(total.saturating_add(fee)).to_kstd_string()
                );
            }
        }
    };
    if fee > MAX_FEE_UNITS {
        bail!(
            "the fee would be {} KSTD, over the {} KSTD a withdrawal pays at most: lower the fee rate",
            Amount::from_units(fee).to_kstd_string(),
            Amount::from_units(MAX_FEE_UNITS).to_kstd_string()
        );
    }
    if tx.encoded_len() > MAX_TX_SIZE {
        bail!("the transaction would be too large: withdraw less at once");
    }

    // Each input, as the node sees it: still unspent, as recorded.
    for c in &chosen {
        let outpoint = OutPoint {
            txid: c.txid,
            vout: c.vout,
        };
        match node.txout(&outpoint)? {
            Some((units, lock)) if units == c.amount_units && lock == coin_lock(state, c)? => {}
            Some(_) => bail!(
                "the node's record of coin {}:{} differs from ours: not signing",
                c.txid,
                c.vout
            ),
            None => bail!(
                "coin {}:{} is already spent or unknown to the node: not signing",
                c.txid,
                c.vout
            ),
        }
    }

    // The fee as it is: what the inputs hold beyond the outputs (change too
    // small to keep went to it as well).
    let input_total: u64 = chosen.iter().map(|c| c.amount_units).sum();
    let output_total: u64 = tx.outputs.iter().map(|o| o.amount.units()).sum();
    let fee = input_total
        .checked_sub(output_total)
        .context("a withdrawal paying out more than its coins")?;
    if today.saturating_add(total).saturating_add(fee) > limits.max_daily_units {
        bail!(
            "with its fee this would take the last 24 hours' withdrawals over the {} KSTD allowed \
             (--max-daily)",
            Amount::from_units(limits.max_daily_units).to_kstd_string()
        );
    }

    // Recorded (with its inputs held) before it is sent, in this same
    // transaction: a crash after sending can't lose track of it or spend
    // its coins again.
    let txid = tx.txid();
    let db = state.db();
    db.execute(
        "INSERT INTO withdrawals (key, txid, hex, created, total_units, fee_units, recipients, comment, failed, last_sent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?4)",
        params![
            request.idempotency_key,
            txid.0.to_vec(),
            hex::encode(tx.to_bytes()),
            now as i64,
            total as i64,
            fee as i64,
            recipients,
            request.comment,
        ],
    )?;
    let id = db.last_insert_rowid();
    for c in &chosen {
        db.execute(
            "INSERT INTO withdrawal_inputs (withdrawal, txid, vout) VALUES (?1, ?2, ?3)",
            params![id, c.txid.0.to_vec(), c.vout as i64],
        )?;
    }
    Ok(Prepared::New { id, tx, fee })
}

fn coin_lock(state: &State, c: &Coin) -> Result<LockHash> {
    let raw: Vec<u8> = state.db().query_row(
        "SELECT lock FROM coins WHERE txid = ?1 AND vout = ?2",
        params![c.txid.0.to_vec(), c.vout as i64],
        |r| r.get(0),
    )?;
    Ok(LockHash(
        <[u8; 32]>::try_from(raw.as_slice()).context("damaged coin record")?,
    ))
}

/// A signed transaction spending `chosen` to the request's payees with
/// `fee`, or `None` if they don't cover it.
#[allow(clippy::too_many_arguments)]
fn draft(
    root: &HdRoot,
    state: &State,
    chosen: &[&Coin],
    request: &Request,
    total: u64,
    fee: u64,
    subtract: bool,
    change_lock: &LockHash,
) -> Result<Option<Tx>> {
    if chosen.is_empty() {
        return Ok(None);
    }
    let input_total = chosen
        .iter()
        .try_fold(0u64, |s, c| s.checked_add(c.amount_units))
        .context("the coins add up past the supply")?;
    let mut outputs: Vec<TxOut> = Vec::with_capacity(request.payees.len() + 1);
    // The fee shared by the payees that pay it, the remainder to the first.
    let share = |i: usize| -> u64 {
        if !subtract || !request.subtract_fee_from.contains(&i) {
            return 0;
        }
        let n = request.subtract_fee_from.len() as u64;
        fee / n
            + if Some(&i) == request.subtract_fee_from.first() {
                fee % n
            } else {
                0
            }
    };
    for (i, p) in request.payees.iter().enumerate() {
        let Some(units) = p.units.checked_sub(share(i)).filter(|u| *u >= DUST) else {
            bail!("the fee would leave too little to send to {}", p.address);
        };
        outputs.push(TxOut::pay(Amount::from_units(units), p.lock));
    }
    let needed = if subtract {
        total
    } else {
        total.saturating_add(fee)
    };
    let Some(left) = input_total.checked_sub(needed) else {
        return Ok(None);
    };
    if left >= DUST {
        outputs.push(TxOut::pay(Amount::from_units(left), *change_lock));
    }
    // (Change below dust goes to the fee: a draft paying a little more.)
    let mut tx = Tx {
        version: keystead_consensus::tx::TX_VERSION,
        inputs: chosen
            .iter()
            .map(|c| TxIn {
                prevout: OutPoint {
                    txid: c.txid,
                    vout: c.vout,
                },
                witness: Witness::direct(SpendCondition::single([0; 33]), Vec::new()),
            })
            .collect(),
        outputs,
        lock_time: 0,
        extensions: Vec::new(),
    };
    for (i, c) in chosen.iter().enumerate() {
        let recorded = coin_lock(state, c)?;
        let row = state
            .find(&recorded)?
            .context("a coin of an address we don't know")?;
        let key = root.derive(row.chain.key_chain(), row.index)?;
        let condition = SpendCondition::single(key.public_key());
        // The key derived again must give the lock the coin was recorded
        // (and checked with the node) under.
        if condition.lock_hash() != recorded {
            bail!(
                "the key derived for coin {}:{} doesn't give its lock: not signing",
                c.txid,
                c.vout
            );
        }
        let spent = TxOut::pay(Amount::from_units(c.amount_units), recorded);
        tx.inputs[i].witness = Witness::direct(condition.clone(), Vec::new());
        sign_input(
            &mut tx,
            i,
            &spent,
            &condition,
            &[&key],
            root.network().params(),
        )
        .map_err(|e| anyhow::anyhow!("signing input {i}: {e}"))?;
    }
    Ok(Some(tx))
}

/// Marks failed every withdrawal in flight one of whose coins another
/// transaction spent, in a block whose transactions stand: it can never be
/// mined, so its other coins are free again. (A reorganisation removing
/// that block would make it possible again; its coins may by then be in
/// another withdrawal, which the node would then refuse instead.)
pub fn fail_conflicted(state: &State) -> Result<Vec<Hash256>> {
    let rows: Vec<(i64, Vec<u8>)> = {
        let mut stmt = state.db().prepare(
            "SELECT DISTINCT w.id, w.txid FROM withdrawals w
             JOIN withdrawal_inputs i ON i.withdrawal = w.id
             JOIN coins c ON c.txid = i.txid AND c.vout = i.vout
             JOIN blocks b ON b.height = c.spent_height
             WHERE w.failed = 0 AND c.spent_txid IS NOT NULL AND c.spent_txid != w.txid
               AND b.cancelled = 0",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut out = Vec::new();
    for (id, txid) in rows {
        state.db().execute(
            "UPDATE withdrawals SET failed = ?2, hex = '' WHERE id = ?1",
            params![id, failed::CONFLICTED],
        )?;
        if let Ok(t) = <[u8; 32]>::try_from(txid.as_slice()) {
            out.push(Hash256(t));
        }
    }
    Ok(out)
}

/// `abandontransaction`: gives up a withdrawal that is not in a block (as
/// far as the scanner has read) and not in the node's mempool, freeing its
/// coins. Only for one the node refuses for good: if a copy is still
/// waiting somewhere else, it could yet be mined, and anything paid in its
/// place would then be paid twice. Its coins can then be spent again,
/// which also makes that copy invalid.
pub fn abandon(state: &State, node: &dyn NodeApi, txid: &Hash256) -> Result<()> {
    state.atomic(|| {
        let row: Option<(i64, i64)> = state
            .db()
            .query_row(
                "SELECT id, failed FROM withdrawals WHERE txid = ?1",
                params![txid.0.to_vec()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, failed)) = row else {
            bail!("no withdrawal {txid}");
        };
        if failed != 0 {
            bail!("withdrawal {txid} is already failed or abandoned");
        }
        let mined: bool = state
            .db()
            .query_row(
                "SELECT 1 FROM coins c JOIN blocks b ON b.height = c.spent_height
                 WHERE c.spent_txid = ?1 AND b.cancelled = 0 LIMIT 1",
                params![txid.0.to_vec()],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if mined {
            bail!("withdrawal {txid} is in a block: it can't be abandoned");
        }
        if node.in_mempool(txid)? {
            bail!("withdrawal {txid} is waiting in the node's mempool: it may still be mined");
        }
        state.db().execute(
            "UPDATE withdrawals SET failed = ?2, hex = '' WHERE id = ?1",
            params![id, failed::ABANDONED],
        )?;
        Ok(())
    })
}

/// Sends again every withdrawal not yet seen in a block (or seen only in a
/// block whose transactions were cancelled) that was last sent over
/// `every` seconds ago. The node keeps one in its mempool; this covers one
/// dropped, or a node restarted.
pub fn rebroadcast(state: &State, node: &dyn NodeApi, now: u64, every: u64) -> Result<usize> {
    let rows: Vec<(i64, Vec<u8>, String)> = {
        let mut stmt = state.db().prepare(
            "SELECT w.id, w.txid, w.hex FROM withdrawals w
             WHERE w.failed = 0 AND w.last_sent <= ?1 AND w.hex != ''
               AND NOT EXISTS (SELECT 1 FROM coins c JOIN blocks b ON b.height = c.spent_height
                               WHERE c.spent_txid = w.txid AND b.cancelled = 0)",
        )?;
        let rows = stmt.query_map(params![now.saturating_sub(every) as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    let mut sent = 0;
    for (id, _txid, hex_tx) in rows {
        let bytes = hex::decode(&hex_tx).context("damaged withdrawal record")?;
        let tx = <Tx as keystead_common::Decode>::from_bytes(&bytes)
            .map_err(|e| anyhow::anyhow!("damaged withdrawal record: {e}"))?;
        // Already waiting there, or accepted now: fine either way.
        let _ = node.send_raw(&tx);
        state.db().execute(
            "UPDATE withdrawals SET last_sent = ?1 WHERE id = ?2",
            params![now as i64, id],
        )?;
        sent += 1;
    }
    Ok(sent)
}

/// One withdrawal, with its standing worked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Withdrawal {
    pub txid: Hash256,
    pub created: u64,
    pub total_units: u64,
    pub fee_units: u64,
    pub payees: Vec<(String, u64)>,
    pub comment: String,
    pub failed: bool,
    /// The block it is in (a block whose transactions stand).
    pub height: Option<u64>,
    pub block_hash: Option<Hash256>,
    pub blocks_deep: u64,
    pub is_final: bool,
}

impl Withdrawal {
    /// What the chain says comes first: one given up (abandoned, or
    /// conflicted) that was mined after all shows as mined.
    pub fn status(&self) -> &'static str {
        if self.is_final {
            "final"
        } else if self.height.is_some() {
            "mined"
        } else if self.failed {
            "failed"
        } else {
            "sent"
        }
    }
    pub fn confirmations(&self) -> u64 {
        if self.is_final {
            self.blocks_deep
        } else {
            0
        }
    }
}

/// Every withdrawal, oldest first.
pub fn withdrawals(state: &State, view: &ChainView) -> Result<Vec<Withdrawal>> {
    let mut stmt = state.db().prepare(
        "SELECT w.txid, w.created, w.total_units, w.fee_units, w.recipients, w.comment, w.failed,
                (SELECT c.spent_height FROM coins c JOIN blocks b ON b.height = c.spent_height
                 WHERE c.spent_txid = w.txid AND b.cancelled = 0 LIMIT 1)
         FROM withdrawals w ORDER BY w.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Vec<u8>>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, Option<i64>>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (txid, created, total, fee, recipients, comment, failed, height) = row?;
        let payees: Vec<(String, u64)> = serde_json::from_str::<serde_json::Value>(&recipients)
            .ok()
            .and_then(|v| v["payees"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|p| {
                (
                    p["address"].as_str().unwrap_or_default().to_string(),
                    p["amount_units"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        let height = height.map(|h| h as u64);
        out.push(Withdrawal {
            txid: Hash256(<[u8; 32]>::try_from(txid.as_slice()).unwrap_or([0; 32])),
            created: created as u64,
            total_units: total as u64,
            fee_units: fee as u64,
            payees,
            comment,
            failed: failed != 0,
            height,
            block_hash: height.and_then(|h| crate::status::hash_at(state, h).ok().flatten()),
            blocks_deep: height.map_or(0, |h| view.tip.saturating_add(1).saturating_sub(h)),
            is_final: height.is_some_and(|h| view.final_height.is_some_and(|f| f > h)),
        });
    }
    Ok(out)
}
