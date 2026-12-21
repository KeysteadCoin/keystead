//! The deposit scanner (`docs/exchange/kstd-exchange.md`, "When a deposit is
//! safe to credit"). It reads the node's blocks in height order, records
//! every output paying one of our addresses and every spend of one, and
//! keeps the facts crediting needs: each block's hash (to find a
//! reorganisation), its time, and whether its transactions were cancelled.
//!
//! Nothing here credits anything: crediting is a rule over these facts,
//! applied when they are read ([`crate::status`]), so it can't drift from
//! what was recorded.

use anyhow::{bail, Result};
use keystead_common::Hash256;
use keystead_consensus::{OutPoint, OutputKind};
use rusqlite::{params, OptionalExtension};

use crate::node::{BlockData, ChainInfo, NodeApi};
use crate::state::State;

/// Blocks read in one pass at most, so a long catch-up still returns (and
/// records its progress) often.
/// Each pass is one write transaction: kept short, so calls and other
/// processes wait little behind a catch-up.
pub const MAX_BLOCKS_PER_PASS: u64 = 200;
/// Where a first scan starts, below the tip it finds, when no address has
/// been given out yet (nothing older can pay us). Once one has, a first
/// scan reads from genesis instead: an address given out before the
/// adapter first scanned may already have been paid. An imported seed is
/// rescanned from an earlier height with `--rescan-from`.
const FIRST_SCAN_MARGIN: u64 = 10;

/// How many addresses to derive ahead on each chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gaps {
    pub deposit: u32,
    pub change: u32,
}

impl Default for Gaps {
    fn default() -> Self {
        Gaps {
            deposit: crate::state::DEFAULT_DEPOSIT_LOOKAHEAD,
            change: crate::state::DEFAULT_CHANGE_LOOKAHEAD,
        }
    }
}

/// Addresses to derive ahead while scanning (the scanner needs the seed for
/// that): coins paid to an address not yet given out are found, and a
/// restored seed finds its coins. Without it, only addresses already in the
/// index are watched.
pub struct Lookahead<'a> {
    pub root: &'a keystead_wallet_core::HdRoot,
    pub deposit: u32,
    pub change: u32,
}

impl Lookahead<'_> {
    fn top_up(&self, state: &State) -> Result<()> {
        state.top_up(self.root, crate::addresses::Chain::Deposit, self.deposit)?;
        state.top_up(self.root, crate::addresses::Chain::Change, self.change)
    }
}

/// What one pass found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub tip: u64,
    pub final_height: Option<u64>,
    /// Transactions paying us seen for the first time (for `walletnotify`).
    pub new_txids: Vec<Hash256>,
    /// Heights rolled back by a reorganisation, if any (from, to].
    pub rolled_back: Option<(u64, u64)>,
    /// Whether the pass reached the tip.
    pub caught_up: bool,
}

fn txid_bytes(h: &Hash256) -> Vec<u8> {
    h.0.to_vec()
}

/// Where scanning resumes: the next height to read.
fn next_height(state: &State) -> Result<Option<u64>> {
    Ok(state.meta("next_height")?.and_then(|v| v.parse().ok()))
}

/// Starts (or restarts) scanning from `height`: blocks from there are read
/// again, and everything recorded from there is forgotten first.
pub fn rescan_from(state: &State, height: u64) -> Result<()> {
    state.atomic(|| {
        forget_from(state, height)?;
        state.set_meta("next_height", &height.to_string())
    })
}

/// Forgets every block, coin and spend at or above `height`.
fn forget_from(state: &State, height: u64) -> Result<()> {
    let db = state.db();
    let h = height as i64;
    db.execute("DELETE FROM blocks WHERE height >= ?1", params![h])?;
    db.execute("DELETE FROM coins WHERE height >= ?1", params![h])?;
    db.execute(
        "UPDATE coins SET spent_txid = NULL, spent_height = NULL WHERE spent_height >= ?1",
        params![h],
    )?;
    Ok(())
}

fn stored_hash(state: &State, height: u64) -> Result<Option<Hash256>> {
    let raw: Option<Vec<u8>> = state
        .db()
        .query_row(
            "SELECT hash FROM blocks WHERE height = ?1",
            params![height as i64],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .map(Hash256))
}

/// The highest height whose stored block is still the node's, at or below
/// `from`. A disagreement below the final height the adapter last saw is
/// refused: final history is never rewritten, so the node is on another
/// chain than before (another network, or a node to be looked at).
fn common_height(
    state: &State,
    node: &dyn NodeApi,
    from: u64,
    known_final: Option<u64>,
) -> Result<Option<u64>> {
    let mut h = from;
    loop {
        let Some(ours) = stored_hash(state, h)? else {
            // Nothing stored this low: the start of the scan.
            return Ok(Some(h));
        };
        if node.block_hash(h)? == Some(ours) {
            return Ok(Some(h));
        }
        if known_final.is_some_and(|f| h <= f) {
            bail!(
                "the node's block at height {h} differs from the one this adapter read, at or below \
                 the final checkpoint it saw: final history doesn't change, so the node is on another \
                 chain. Stopped; check the node before going on"
            );
        }
        if h == 0 {
            return Ok(None);
        }
        h -= 1;
    }
}

/// One pass: catch up with the node, up to [`MAX_BLOCKS_PER_PASS`] blocks.
/// All of a pass is recorded or none of it: a pass that fails midway (the
/// node restarting, say) leaves the index as it was before it.
pub fn scan(
    state: &State,
    node: &dyn NodeApi,
    network: &str,
    now: u64,
    lookahead: Option<&Lookahead>,
) -> Result<ScanReport> {
    state.atomic(|| scan_pass(state, node, network, now, lookahead))
}

fn scan_pass(
    state: &State,
    node: &dyn NodeApi,
    network: &str,
    now: u64,
    lookahead: Option<&Lookahead>,
) -> Result<ScanReport> {
    let info: ChainInfo = node.info()?;
    if info.network != network {
        bail!("the node is on {}, this adapter on {network}", info.network);
    }
    // Something else answering on the node's port, or a node of another
    // chain, gives itself away here: its genesis isn't the network's.
    let genesis = state.network()?.params().genesis_block().id();
    if node.block_hash(0)? != Some(genesis) {
        bail!(
            "the node's genesis block isn't {network}'s: whatever answers on its RPC port is not a              {network} node. Stopped"
        );
    }
    if !info.synced {
        bail!("the node is still catching up (below the release's minimum chain work): not read until it has");
    }
    let known_final: Option<u64> = state.meta("final_height")?.and_then(|v| v.parse().ok());
    // Final history never changes, so the final height never goes down. A
    // node saying a lower one (or none) is another node, one still loading,
    // or one to look at: reading it would let a rewrite below what was
    // credited through. Credits stand.
    if let Some(k) = known_final {
        if info.final_height.is_none_or(|f| f < k) {
            bail!(
                "the node's final height went down from {k} to {}: final history doesn't change, so this is another node, one still loading, or one to look at. Stopped; credits stand",
                info.final_height.map_or("none".to_string(), |f| f.to_string())
            );
        }
    }
    let mut report = ScanReport {
        tip: info.height,
        final_height: info.final_height,
        ..ScanReport::default()
    };

    let mut next = match next_height(state)? {
        Some(n) => n,
        None => {
            let given_out: i64 = state.db().query_row(
                "SELECT COUNT(*) FROM addresses WHERE given = 1",
                [],
                |r| r.get(0),
            )?;
            let start = if given_out == 0 {
                info.height.saturating_sub(FIRST_SCAN_MARGIN)
            } else {
                0
            };
            state.set_meta("next_height", &start.to_string())?;
            start
        }
    };

    // A reorganisation: the last block read no longer the node's.
    if next > 0 && stored_hash(state, next - 1)?.is_some() {
        let common = common_height(state, node, next - 1, known_final)?;
        let resume = common.map_or(0, |c| c + 1);
        if resume < next {
            report.rolled_back = Some((resume, next - 1));
            forget_from(state, resume)?;
            next = resume;
        }
    }

    let last = info
        .height
        .min(next.saturating_add(MAX_BLOCKS_PER_PASS - 1));
    if let Some(l) = lookahead {
        l.top_up(state)?;
    }
    let mut h = next;
    // Each block must follow the one read before it: if the node changes
    // branch between two reads, the pass stops there, and the next one
    // finds the fork (above) and rolls back to it.
    let mut below = match h {
        0 => None,
        _ => stored_hash(state, h - 1)?,
    };
    while h <= last {
        let Some(hash) = node.block_hash(h)? else {
            break;
        };
        let block = node.block(&hash)?;
        if block.height != h {
            bail!(
                "the node gave block {hash} as height {h}, but it says {}",
                block.height
            );
        }
        if below.is_some_and(|b| b != block.prev) {
            // Nothing read yet this pass: the node is inconsistent with
            // itself (the block below was checked just now). An error, so
            // the loop waits instead of asking again at once.
            if h == next {
                bail!(
                    "the node's block at height {h} doesn't follow its block at {}: an inconsistent \
                     node; trying again shortly",
                    h - 1
                );
            }
            break;
        }
        let found = report.new_txids.len();
        record_block(state, &block, now, &mut report)?;
        // A coin on an address derived ahead: derive further, for the
        // blocks after this one.
        if let (Some(l), true) = (lookahead, report.new_txids.len() > found) {
            l.top_up(state)?;
        }
        below = Some(block.hash);
        h += 1;
    }
    state.set_meta("next_height", &h.to_string())?;
    report.caught_up = h > info.height;

    // From the final height known before this pass, not the node's new
    // one: a block that turned final during this pass may have learnt of
    // its cancellation in it too, and must not be credited unread
    // (caught by `a_cancellation_known_only_later_is_picked_up_before_finality`).
    refresh_cancelled(state, node, known_final, info.height)?;

    // What crediting reads: the tip and the final height as of this pass.
    state.set_meta("tip_height", &info.height.to_string())?;
    state.set_meta("tip_hash", &info.best_block_hash.to_string())?;
    match info.final_height {
        Some(f) => state.set_meta("final_height", &f.to_string())?,
        None => state.set_meta("final_height", "")?,
    }
    state.set_meta("scanned_at", &now.to_string())?;
    Ok(report)
}

/// Records block `b`: its hash and time, outputs paying us, spends of our
/// coins.
fn record_block(state: &State, b: &BlockData, now: u64, report: &mut ScanReport) -> Result<()> {
    let db = state.db();
    db.execute(
        "INSERT OR REPLACE INTO blocks (height, hash, time, cancelled) VALUES (?1, ?2, ?3, ?4)",
        params![
            b.height as i64,
            b.hash.0.to_vec(),
            b.time as i64,
            b.cancelled as i64
        ],
    )?;
    for tx in &b.txs {
        let txid = tx.txid();
        if !tx.is_coinbase() {
            for input in &tx.inputs {
                spend(state, &input.prevout, &txid, b.height)?;
            }
        }
        let mut ours = false;
        for (vout, out) in tx.outputs.iter().enumerate() {
            // Only a plain payment is a deposit: a stake or an unbonding
            // output naming our lock is locked, not ours to pay out.
            if out.kind != OutputKind::Pay {
                continue;
            }
            let known: bool = db
                .query_row(
                    "SELECT 1 FROM addresses WHERE lock = ?1",
                    params![out.lock.0.to_vec()],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !known {
                continue;
            }
            // The same output seen again (its block's transactions were
            // cancelled and it was mined again): the latest sighting
            // stands; it was "seen" (and told of) when first seen.
            let known_coin = db
                .query_row(
                    "SELECT 1 FROM coins WHERE txid = ?1 AND vout = ?2",
                    params![txid_bytes(&txid), vout as i64],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            db.execute(
                "INSERT INTO coins (txid, vout, lock, amount, height, coinbase, seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(txid, vout) DO UPDATE SET height = ?5, lock = ?3, amount = ?4, coinbase = ?6",
                params![
                    txid_bytes(&txid),
                    vout as i64,
                    out.lock.0.to_vec(),
                    out.amount.units() as i64,
                    b.height as i64,
                    tx.is_coinbase() as i64,
                    now as i64
                ],
            )?;
            ours |= !known_coin;
        }
        if ours && !report.new_txids.contains(&txid) {
            report.new_txids.push(txid);
        }
    }
    Ok(())
}

fn spend(state: &State, prevout: &OutPoint, by: &Hash256, height: u64) -> Result<()> {
    state.db().execute(
        "UPDATE coins SET spent_txid = ?1, spent_height = ?2 WHERE txid = ?3 AND vout = ?4",
        params![
            txid_bytes(by),
            height as i64,
            txid_bytes(&prevout.txid),
            prevout.vout as i64
        ],
    )?;
    Ok(())
}

/// A block's transactions can be cancelled by the next block's votes, and
/// that can change while the next block can still be replaced. So every
/// block above `final_height` (the final height known before this pass)
/// that holds one of our coins, or a spend of one, is read again each pass,
/// until a pass begins with it final.
fn refresh_cancelled(
    state: &State,
    node: &dyn NodeApi,
    final_height: Option<u64>,
    tip: u64,
) -> Result<()> {
    // From the final height itself: that block's cancellation is decided
    // by the block after it, which isn't final yet.
    let floor = final_height.unwrap_or(0);
    let heights: Vec<i64> = {
        let mut stmt = state.db().prepare(
            "SELECT height FROM coins WHERE height >= ?1
             UNION SELECT spent_height FROM coins WHERE spent_height >= ?1",
        )?;
        let rows = stmt.query_map(params![floor as i64], |r| r.get::<_, i64>(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for h in heights {
        let h = h as u64;
        if h > tip {
            continue;
        }
        let Some(hash) = stored_hash(state, h)? else {
            continue;
        };
        // No longer the node's block there (it changed branch): left for
        // the next pass, which rolls it back first.
        if node.block_hash(h)? != Some(hash) {
            continue;
        }
        let cancelled = node.block(&hash)?.cancelled;
        state.db().execute(
            "UPDATE blocks SET cancelled = ?1 WHERE height = ?2",
            params![cancelled as i64, h as i64],
        )?;
    }
    Ok(())
}
