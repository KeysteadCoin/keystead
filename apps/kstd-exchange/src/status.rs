//! The crediting rule (`docs/exchange/kstd-exchange.md`), in one place,
//! applied to what the scanner recorded each time coins are read:
//!
//! - **credited** once the coin's block is final (`final_height ≥ b + 1`),
//!   its transactions weren't cancelled, and (for a mined coin) it has
//!   matured;
//! - **cancelled** if the next block's votes cancelled its block's
//!   transactions: it didn't happen;
//! - otherwise **pending**, or **review** once it is `--fallback-depth`
//!   blocks deep while finality stalls (never credited by itself).
//!
//! bitcoind-style `confirmations` is 0 until credited, then the real count,
//! so tooling that credits at "1 confirmation" credits at finality.

use anyhow::Result;
use keystead_common::Hash256;
use rusqlite::{params, OptionalExtension};

use crate::state::State;

/// Blocks finality may trail the tip before the adapter says it stalled
/// (holding deposits, alerting): about 4 hours. The testnet has run 60 to
/// 90 behind.
pub const DEFAULT_STALL_BLOCKS: u64 = 240;

/// The operator's policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub stall_blocks: u64,
    /// While finality stalls, a coin this deep is marked for manual review
    /// (still not credited). Off by default.
    pub fallback_depth: Option<u64>,
    pub coinbase_maturity: u64,
}

impl Policy {
    pub fn for_network(network: keystead_consensus::Network) -> Self {
        Policy {
            stall_blocks: DEFAULT_STALL_BLOCKS,
            fallback_depth: None,
            coinbase_maturity: network.params().coinbase_maturity,
        }
    }
}

/// The chain as of the last scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainView {
    pub tip: u64,
    pub tip_hash: Option<Hash256>,
    pub final_height: Option<u64>,
    /// Blocks read so far: the next height to read, less one.
    pub scanned_to: Option<u64>,
}

impl ChainView {
    pub fn read(state: &State) -> Result<Self> {
        let num =
            |k: &str| -> Result<Option<u64>> { Ok(state.meta(k)?.and_then(|v| v.parse().ok())) };
        Ok(ChainView {
            tip: num("tip_height")?.unwrap_or(0),
            tip_hash: state.meta("tip_hash")?.and_then(|v| v.parse().ok()),
            final_height: num("final_height")?,
            scanned_to: num("next_height")?.and_then(|n| n.checked_sub(1)),
        })
    }

    /// Finality trails the tip by more than the policy allows (or there is
    /// none): deposits are held.
    pub fn stalled(&self, policy: &Policy) -> bool {
        match self.final_height {
            Some(f) => self.tip.saturating_sub(f) > policy.stall_blocks,
            None => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoinState {
    Pending,
    Credited,
    Cancelled,
    Review,
}

impl CoinState {
    pub fn name(self) -> &'static str {
        match self {
            CoinState::Pending => "pending",
            CoinState::Credited => "credited",
            CoinState::Cancelled => "cancelled",
            CoinState::Review => "review",
        }
    }
}

/// One of our coins, with its status worked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coin {
    pub txid: Hash256,
    pub vout: u32,
    pub address: String,
    pub label: String,
    pub change: bool,
    pub amount_units: u64,
    pub height: u64,
    pub block_hash: Option<Hash256>,
    pub block_time: u64,
    pub seen: u64,
    pub coinbase: bool,
    /// Spent by a transaction in a block whose transactions stand.
    pub spent: Option<Hash256>,
    pub status: CoinState,
    /// Blocks deep (tip + 1 − height).
    pub blocks_deep: u64,
    /// Final, as the rule reads it (`final_height ≥ b + 1`).
    pub is_final: bool,
}

impl Coin {
    /// bitcoind-style confirmations: 0 until credited.
    pub fn confirmations(&self) -> u64 {
        if self.status == CoinState::Credited {
            self.blocks_deep
        } else {
            0
        }
    }
}

fn hash(b: Option<Vec<u8>>) -> Option<Hash256> {
    b.and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
        .map(Hash256)
}

/// Every coin we hold or held, oldest first, with its status.
pub fn coins(state: &State, view: &ChainView, policy: &Policy) -> Result<Vec<Coin>> {
    let mut stmt = state.db().prepare(
        "SELECT c.txid, c.vout, a.address, a.label, a.chain, c.amount, c.height, c.coinbase, c.seen,
                c.spent_txid, b.hash, b.time, b.cancelled, sb.cancelled
         FROM coins c
         JOIN addresses a ON a.lock = c.lock
         LEFT JOIN blocks b ON b.height = c.height
         LEFT JOIN blocks sb ON sb.height = c.spent_height
         ORDER BY c.height, c.txid, c.vout",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Vec<u8>>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, Option<Vec<u8>>>(9)?,
            r.get::<_, Option<Vec<u8>>>(10)?,
            r.get::<_, Option<i64>>(11)?,
            r.get::<_, Option<i64>>(12)?,
            r.get::<_, Option<i64>>(13)?,
        ))
    })?;
    let stalled = view.stalled(policy);
    let mut out = Vec::new();
    for row in rows {
        let (
            txid,
            vout,
            address,
            label,
            chain,
            amount,
            height,
            coinbase,
            seen,
            spent,
            bhash,
            btime,
            bcancel,
            scancel,
        ) = row?;
        let height = height as u64;
        let is_final = view.final_height.is_some_and(|f| f > height);
        let blocks_deep = view.tip.saturating_add(1).saturating_sub(height);
        let cancelled = bcancel.unwrap_or(0) != 0;
        let matured = coinbase == 0 || blocks_deep > policy.coinbase_maturity;
        let status = if cancelled {
            CoinState::Cancelled
        } else if is_final && matured {
            CoinState::Credited
        } else if stalled && policy.fallback_depth.is_some_and(|d| blocks_deep >= d) {
            CoinState::Review
        } else {
            CoinState::Pending
        };
        // A spend in a block whose transactions were cancelled didn't happen.
        let spent = hash(spent).filter(|_| scancel.unwrap_or(0) == 0);
        out.push(Coin {
            txid: hash(Some(txid)).unwrap_or(Hash256([0; 32])),
            vout: vout as u32,
            address,
            label,
            change: chain == 1,
            amount_units: amount as u64,
            height,
            block_hash: hash(bhash),
            block_time: btime.unwrap_or(0) as u64,
            seen: seen as u64,
            coinbase: coinbase != 0,
            spent,
            status,
            blocks_deep,
            is_final,
        });
    }
    Ok(out)
}

/// The height of the block `hash`, if the scanner read it.
pub fn height_of(state: &State, hash: &Hash256) -> Result<Option<u64>> {
    Ok(state
        .db()
        .query_row(
            "SELECT height FROM blocks WHERE hash = ?1",
            params![hash.0.to_vec()],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .map(|h| h as u64))
}

/// The hash of the block read at `height`.
pub fn hash_at(state: &State, height: u64) -> Result<Option<Hash256>> {
    let raw: Option<Vec<u8>> = state
        .db()
        .query_row(
            "SELECT hash FROM blocks WHERE height = ?1",
            params![height as i64],
            |r| r.get(0),
        )
        .optional()?;
    Ok(hash(raw))
}
