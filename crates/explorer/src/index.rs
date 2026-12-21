//! The public explorer's transaction and address index (ADR 0110,
//! option (a)): built from the active chain's blocks, read over the node's
//! RPC, and kept in a SQLite file next to the API. The node stays as it
//! is; only the public server pays for the index.
//!
//! What it records, per active-chain block: its time, each transaction
//! (with its size), each output (its lock, amount and kind), and each
//! spend (the output spent, in input order, with that output's lock and
//! amount copied in, so an address's balance is two sums). A block's
//! transactions can be cancelled by the next block's votes (ADR 0008):
//! they did not happen, so every answer counts only blocks not cancelled.
//! That flag is only known once the next block exists, and is set again
//! each time a child is indexed.
//!
//! Reorganisations: before following the chain, the index walks back from
//! its own top until the node agrees on the hash at that height, and
//! drops everything above. A walk deeper than [`MAX_REORG_WALK`] (a
//! testnet restarted from the same genesis, say) rebuilds from genesis.
//!
//! Known gap: stake burned by finality evidence disappears without a
//! spend, so the index still counts it in its owner's balance.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::{Block, OutputKind};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::backend::{Backend, BackendError};
use crate::route::Cursor;

/// Bumped whenever the tables change; an index of another format is
/// rebuilt from genesis. 2: block times, transaction sizes, input order
/// and output kinds. 3: each block's commitment, so one pasted from a pool
/// screen finds its block (ADR 0114).
const INDEX_FORMAT: i64 = 3;
/// Heights walked back looking for where the node's chain and the index's
/// agree; past this the index starts again from genesis.
pub const MAX_REORG_WALK: u64 = 1_000;
/// Transactions [`Index::address`] lists (the first page).
pub const MAX_RECENT: usize = 50;
/// A cancellation needs at least three committee members rejecting
/// (consensus.md, ADR 0008): with fewer rejecting votes in all, the
/// parent stands and the node isn't asked.
const REJECTS_TO_CANCEL: u64 = 3;

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("index database: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("node: {0}")]
    Node(#[from] BackendError),
    /// The node answered something that doesn't fit (a block whose bytes
    /// don't match its hash, say): nothing from it is kept.
    #[error("unexpected answer from the node: {0}")]
    Unexpected(&'static str),
}

/// One input of a mined transaction: the output it spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputInfo {
    pub prev_txid: Hash256,
    pub prev_vout: u32,
    pub lock: [u8; 32],
    pub amount: u64,
}

/// One output of a mined transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputInfo {
    pub lock: [u8; 32],
    pub amount: u64,
    /// `pay`, `stake`, `unbonding`, `data` or `extension`.
    pub kind: String,
}

/// A mined transaction, as the index has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxInfo {
    pub height: u64,
    pub block_hash: Hash256,
    /// Its block's timestamp.
    pub time: u64,
    pub coinbase: bool,
    /// Its serialized size, in bytes.
    pub size: u64,
    /// Inputs' amounts less outputs'; 0 for a coinbase.
    pub fee: u64,
    /// In input order.
    pub inputs: Vec<InputInfo>,
    /// In output order.
    pub outputs: Vec<OutputInfo>,
}

/// One transaction touching an address: what it changed the address's
/// coins by (received less spent), in base units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressTx {
    pub txid: Hash256,
    pub height: u64,
    /// Its place in its block.
    pub position: u64,
    /// Its block's timestamp.
    pub time: u64,
    pub change: i64,
}

impl AddressTx {
    /// Where the list continues after this transaction.
    pub fn cursor(&self) -> Cursor {
        Cursor {
            height: self.height,
            position: Some(self.position),
        }
    }
}

/// An address, as the index has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressInfo {
    pub balance: u64,
    /// Every output ever paid to it, change included.
    pub total_received: u64,
    /// Every output of its ever spent.
    pub total_sent: u64,
    pub tx_count: u64,
    /// One page, newest first.
    pub txs: Vec<AddressTx>,
    /// Older transactions exist past this page.
    pub more: bool,
}

pub struct Index {
    db: Mutex<Connection>,
}

fn unexpected(what: &'static str) -> IndexError {
    IndexError::Unexpected(what)
}

/// SQLite keeps integers signed: every amount and height here is far below
/// `i64::MAX` (the supply cap is about 2^51 base units).
fn int(v: u64) -> Result<i64, IndexError> {
    i64::try_from(v).map_err(|_| unexpected("number too large"))
}

fn uint(v: i64, what: &'static str) -> Result<u64, IndexError> {
    u64::try_from(v).map_err(|_| unexpected(what))
}

fn hash_of(v: &Value) -> Result<Hash256, IndexError> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(unexpected("not a hash"))
}

fn stored_hash(bytes: &[u8]) -> Result<Hash256, IndexError> {
    Hash256::from_bytes(bytes).map_err(|_| unexpected("stored hash"))
}

fn stored_lock(bytes: Vec<u8>) -> Result<[u8; 32], IndexError> {
    bytes.try_into().map_err(|_| unexpected("stored lock"))
}

/// An output kind's name, as the node's RPC gives it.
pub fn kind_name(kind: &OutputKind) -> &'static str {
    match kind {
        OutputKind::Pay => "pay",
        OutputKind::Stake { .. } => "stake",
        OutputKind::Unbonding => "unbonding",
        OutputKind::Data(_) => "data",
        OutputKind::Extension(_) => "extension",
    }
}

/// Each transaction touching an address (`?1`), with its net change:
/// outputs to it, less its outputs that transaction spent. Blocks not
/// cancelled only, and only coins the address holds: an extension output
/// naming its lock is anyone's to spend (ADR 0047), and a data output pays
/// no one, so neither is any part of its coins, as the node counts them.
const TOUCHING: &str = "SELECT txid, height, SUM(change) AS change FROM (
         SELECT o.txid, o.height, o.amount AS change FROM outputs o
             JOIN blocks b ON b.height = o.height
             WHERE o.lock = ?1 AND b.cancelled = 0
                 AND o.kind IN ('pay', 'stake', 'unbonding')
         UNION ALL
         SELECT s.txid, s.height, -s.amount FROM spends s
             JOIN blocks b ON b.height = s.height
             WHERE s.lock = ?1 AND b.cancelled = 0
                 AND s.kind IN ('pay', 'stake', 'unbonding'))
     GROUP BY txid, height";

/// Everything ever paid to an address (`?1`) and spent from it, by the
/// same rules as [`TOUCHING`].
const RECEIVED: &str = "SELECT COALESCE(SUM(o.amount), 0) FROM outputs o
     JOIN blocks b ON b.height = o.height
     WHERE o.lock = ?1 AND b.cancelled = 0 AND o.kind IN ('pay', 'stake', 'unbonding')";
const SENT: &str = "SELECT COALESCE(SUM(s.amount), 0) FROM spends s
     JOIN blocks b ON b.height = s.height
     WHERE s.lock = ?1 AND b.cancelled = 0 AND s.kind IN ('pay', 'stake', 'unbonding')";

/// An address's totals: transactions, received, sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressTotals {
    pub tx_count: u64,
    pub total_received: u64,
    pub total_sent: u64,
}

fn totals(db: &Connection, lock: &[u8]) -> Result<Option<AddressTotals>, IndexError> {
    let tx_count: i64 =
        db.query_row(&format!("SELECT COUNT(*) FROM ({TOUCHING})"), [lock], |r| {
            r.get(0)
        })?;
    if tx_count == 0 {
        return Ok(None);
    }
    let received: i64 = db.query_row(RECEIVED, [lock], |r| r.get(0))?;
    let sent: i64 = db.query_row(SENT, [lock], |r| r.get(0))?;
    Ok(Some(AddressTotals {
        tx_count: uint(tx_count, "count")?,
        total_received: uint(received, "sum")?,
        total_sent: uint(sent, "sum")?,
    }))
}

impl Index {
    /// Opens (or makes) the index at `path`, rebuilt empty if it is of
    /// another format.
    pub fn open(path: &Path) -> Result<Index, IndexError> {
        Self::with(Connection::open(path)?)
    }

    /// An index in memory (tests).
    pub fn in_memory() -> Result<Index, IndexError> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(db: Connection) -> Result<Index, IndexError> {
        let format: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if format != INDEX_FORMAT {
            db.execute_batch(
                "DROP TABLE IF EXISTS blocks; DROP TABLE IF EXISTS txs;
                 DROP TABLE IF EXISTS outputs; DROP TABLE IF EXISTS spends;",
            )?;
        }
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS blocks (
                 height INTEGER PRIMARY KEY, hash BLOB NOT NULL,
                 cancelled INTEGER NOT NULL, time INTEGER NOT NULL,
                 -- What merged mining and native work commit to; the hash
                 -- (the block's id) also covers its proof (ADR 0114).
                 commitment BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS blocks_commitment ON blocks (commitment);
             CREATE TABLE IF NOT EXISTS txs (
                 txid BLOB NOT NULL, height INTEGER NOT NULL,
                 position INTEGER NOT NULL, coinbase INTEGER NOT NULL,
                 size INTEGER NOT NULL,
                 PRIMARY KEY (txid, height));
             CREATE TABLE IF NOT EXISTS outputs (
                 txid BLOB NOT NULL, vout INTEGER NOT NULL,
                 height INTEGER NOT NULL, lock BLOB NOT NULL,
                 amount INTEGER NOT NULL, kind TEXT NOT NULL,
                 PRIMARY KEY (txid, vout, height));
             CREATE INDEX IF NOT EXISTS outputs_lock_height ON outputs (lock, height);
             CREATE INDEX IF NOT EXISTS outputs_height ON outputs (height);
             CREATE INDEX IF NOT EXISTS txs_height ON txs (height);
             CREATE TABLE IF NOT EXISTS spends (
                 prev_txid BLOB NOT NULL, prev_vout INTEGER NOT NULL,
                 txid BLOB NOT NULL, height INTEGER NOT NULL,
                 vin INTEGER NOT NULL,
                 lock BLOB NOT NULL, amount INTEGER NOT NULL, kind TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS spends_tx ON spends (txid, height);
             CREATE INDEX IF NOT EXISTS spends_lock_height ON spends (lock, height);
             CREATE INDEX IF NOT EXISTS spends_height ON spends (height);",
        )?;
        db.execute_batch(&format!("PRAGMA user_version = {INDEX_FORMAT}"))?;
        Ok(Index { db: Mutex::new(db) })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves SQLite consistent (every
        // change is in a transaction), so a poisoned lock is still usable.
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The highest block indexed, and its hash.
    pub fn top(&self) -> Result<Option<(u64, Hash256)>, IndexError> {
        let row: Option<(i64, Vec<u8>)> = self
            .db()
            .query_row(
                "SELECT height, hash FROM blocks ORDER BY height DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(h, hash)| Ok((uint(h, "stored height")?, stored_hash(&hash)?)))
            .transpose()
    }

    /// Drops every block at `height` and above.
    fn drop_from(&self, height: u64) -> Result<(), IndexError> {
        let h = int(height)?;
        let mut db = self.db();
        let tx = db.transaction()?;
        for table in ["blocks", "txs", "outputs", "spends"] {
            tx.execute(&format!("DELETE FROM {table} WHERE height >= ?1"), [h])?;
        }
        // The new top has no child any more, so nothing has cancelled its
        // transactions; a child indexed later decides again.
        tx.execute("UPDATE blocks SET cancelled = 0 WHERE height = ?1", [h - 1])?;
        tx.commit()?;
        Ok(())
    }

    /// Follows the node's active chain by up to `max_blocks` blocks: first
    /// back to where the two agree, then forward. The blocks indexed.
    pub fn sync(&self, node: &dyn Backend, max_blocks: u64) -> Result<u64, IndexError> {
        let tip = node
            .rpc("getblockcount", json!([]))?
            .as_u64()
            .ok_or(unexpected("block count"))?;
        let mut walked = 0;
        while let Some((height, hash)) = self.top()? {
            if height <= tip && self.node_hash(node, height)? == hash {
                break;
            }
            walked += 1;
            if walked > MAX_REORG_WALK {
                self.drop_from(0)?;
                break;
            }
            self.drop_from(height)?;
        }
        let next = self.top()?.map_or(0, |(h, _)| h + 1);
        let mut indexed = 0;
        let mut height = next;
        while height <= tip && indexed < max_blocks {
            if !self.index_block(node, height)? {
                // The node's chain moved while we read it: next round
                // walks back first.
                break;
            }
            indexed += 1;
            height += 1;
        }
        Ok(indexed)
    }

    fn node_hash(&self, node: &dyn Backend, height: u64) -> Result<Hash256, IndexError> {
        hash_of(&node.rpc("getblockhash", json!([height]))?)
    }

    /// Indexes the active-chain block at `height`, whose parent is the
    /// index's top. False if the node's chain no longer fits that.
    fn index_block(&self, node: &dyn Backend, height: u64) -> Result<bool, IndexError> {
        let hash = self.node_hash(node, height)?;
        let got = node.rpc("getblock", json!([hash.to_string()]))?;
        if got["in_active_chain"] != true || got["height"].as_u64() != Some(height) {
            return Ok(false);
        }
        let bytes = got["hex"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .ok_or(unexpected("block hex"))?;
        let block = Block::from_bytes(&bytes).map_err(|_| unexpected("block bytes"))?;
        if block.id() != hash {
            return Err(unexpected("block bytes don't match its hash"));
        }
        let parent = self.top()?;
        match parent {
            Some((h, parent_hash)) if h + 1 == height => {
                if block.header.prev_hash != parent_hash {
                    return Ok(false);
                }
            }
            None if height == 0 => {}
            _ => return Err(unexpected("indexing out of order")),
        }
        let cancelled = got["transactions_cancelled"] == true;
        // Whether this block's votes cancelled its parent's transactions,
        // decided now that it exists (and again if it is replaced).
        let parent_cancelled = match parent {
            Some((_, parent_hash))
                if got["votes_rejecting_parent"].as_u64().unwrap_or(0) >= REJECTS_TO_CANCEL =>
            {
                node.rpc("getblock", json!([parent_hash.to_string()]))?["transactions_cancelled"]
                    == true
            }
            _ => false,
        };
        let h = int(height)?;
        let mut db = self.db();
        let tx = db.transaction()?;
        if height > 0 {
            tx.execute(
                "UPDATE blocks SET cancelled = ?1 WHERE height = ?2",
                params![parent_cancelled, h - 1],
            )?;
        }
        tx.execute(
            "INSERT INTO blocks (height, hash, cancelled, time, commitment)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                h,
                hash.0.to_vec(),
                cancelled,
                int(block.header.time)?,
                block.header.commitment().0.to_vec()
            ],
        )?;
        for (position, t) in block.txs.iter().enumerate() {
            let txid = t.txid().0.to_vec();
            tx.execute(
                "INSERT INTO txs (txid, height, position, coinbase, size)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    txid,
                    h,
                    int(position as u64)?,
                    t.is_coinbase(),
                    int(t.to_bytes().len() as u64)?
                ],
            )?;
            for (vin, input) in t.inputs.iter().enumerate() {
                let prev = input.prevout.txid.0.to_vec();
                // The output spent: its latest copy (a transaction mined
                // again after its block was cancelled has two).
                let (lock, amount, kind): (Vec<u8>, i64, String) = tx
                    .query_row(
                        "SELECT lock, amount, kind FROM outputs WHERE txid = ?1 AND vout = ?2
                         ORDER BY height DESC LIMIT 1",
                        params![prev, input.prevout.vout],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .ok_or(unexpected("a spend of an output never indexed"))?;
                tx.execute(
                    "INSERT INTO spends (prev_txid, prev_vout, txid, height, vin, lock, amount, kind)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        prev,
                        input.prevout.vout,
                        txid,
                        h,
                        int(vin as u64)?,
                        lock,
                        amount,
                        kind
                    ],
                )?;
            }
            for (vout, out) in t.outputs.iter().enumerate() {
                tx.execute(
                    "INSERT INTO outputs (txid, vout, height, lock, amount, kind)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        txid,
                        int(vout as u64)?,
                        h,
                        out.lock.0.to_vec(),
                        int(out.amount.units())?,
                        kind_name(&out.kind)
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// The ids of the indexed blocks whose header has this commitment
    /// (ADR 0114): what a pool shows, not what names the block. The index
    /// follows the active chain, which holds at most one.
    pub fn by_commitment(&self, commitment: &Hash256) -> Result<Vec<Hash256>, IndexError> {
        let db = self.db();
        let mut query =
            db.prepare("SELECT hash FROM blocks WHERE commitment = ?1 ORDER BY height")?;
        let rows = query.query_map([commitment.0.to_vec()], |r| r.get::<_, Vec<u8>>(0))?;
        rows.map(|row| stored_hash(&row?)).collect()
    }

    /// A mined transaction in a block not cancelled.
    pub fn tx(&self, txid: &Hash256) -> Result<Option<TxInfo>, IndexError> {
        let db = self.db();
        let id = txid.0.to_vec();
        let found: Option<(i64, bool, i64, Vec<u8>, i64)> = db
            .query_row(
                "SELECT t.height, t.coinbase, t.size, b.hash, b.time
                 FROM txs t JOIN blocks b ON b.height = t.height
                 WHERE t.txid = ?1 AND b.cancelled = 0 ORDER BY t.height DESC LIMIT 1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((height, coinbase, size, block_hash, time)) = found else {
            return Ok(None);
        };
        let mut stmt = db.prepare(
            "SELECT lock, amount, kind FROM outputs WHERE txid = ?1 AND height = ?2 ORDER BY vout",
        )?;
        let outputs = stmt
            .query_map(params![id, height], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(lock, amount, kind)| {
                Ok(OutputInfo {
                    lock: stored_lock(lock)?,
                    amount: uint(amount, "amount")?,
                    kind,
                })
            })
            .collect::<Result<Vec<_>, IndexError>>()?;
        let mut stmt = db.prepare(
            "SELECT prev_txid, prev_vout, lock, amount FROM spends
             WHERE txid = ?1 AND height = ?2 ORDER BY vin",
        )?;
        let inputs = stmt
            .query_map(params![id, height], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(prev, vout, lock, amount)| {
                Ok(InputInfo {
                    prev_txid: stored_hash(&prev)?,
                    prev_vout: vout,
                    lock: stored_lock(lock)?,
                    amount: uint(amount, "amount")?,
                })
            })
            .collect::<Result<Vec<_>, IndexError>>()?;
        let fee = if coinbase {
            0
        } else {
            let spent: u64 = inputs.iter().map(|i| i.amount).sum();
            let paid: u64 = outputs.iter().map(|o| o.amount).sum();
            spent
                .checked_sub(paid)
                .ok_or(unexpected("outputs above inputs"))?
        };
        Ok(Some(TxInfo {
            height: uint(height, "stored height")?,
            block_hash: stored_hash(&block_hash)?,
            time: uint(time, "stored time")?,
            coinbase,
            size: uint(size, "stored size")?,
            fee,
            inputs,
            outputs,
        }))
    }

    /// What each transaction of the block at `height` spent, by txid, if
    /// the index has that block as `hash` (it can be a moment behind the
    /// node, or on a branch the node just left): `None` otherwise.
    pub fn block_spent(
        &self,
        height: u64,
        hash: &Hash256,
    ) -> Result<Option<BTreeMap<Hash256, u64>>, IndexError> {
        let db = self.db();
        let h = int(height)?;
        let stored: Option<Vec<u8>> = db
            .query_row("SELECT hash FROM blocks WHERE height = ?1", [h], |r| {
                r.get(0)
            })
            .optional()?;
        if stored.as_deref() != Some(&hash.0[..]) {
            return Ok(None);
        }
        let mut stmt =
            db.prepare("SELECT txid, SUM(amount) FROM spends WHERE height = ?1 GROUP BY txid")?;
        let rows = stmt
            .query_map([h], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = BTreeMap::new();
        for (txid, spent) in rows {
            out.insert(stored_hash(&txid)?, uint(spent, "amount")?);
        }
        Ok(Some(out))
    }

    /// Addresses that paid or were paid (pay, stake or unbonding outputs)
    /// in blocks stamped at `since` or later whose transactions weren't
    /// cancelled: the "active" half of the post-launch triggers' active
    /// wallets (`/summary`, `/network`; docs/design/network-stats.md). An
    /// address counts once however often it moved coins.
    pub fn active_addresses(&self, since: u64) -> Result<u64, IndexError> {
        let db = self.db();
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM (
                 SELECT o.lock FROM outputs o JOIN blocks b ON b.height = o.height
                  WHERE b.time >= ?1 AND b.cancelled = 0
                    AND o.kind IN ('pay', 'stake', 'unbonding')
                 UNION
                 SELECT s.lock FROM spends s JOIN blocks b ON b.height = s.height
                  WHERE b.time >= ?1 AND b.cancelled = 0
                    AND s.kind IN ('pay', 'stake', 'unbonding'))",
            [since as i64],
            |row| row.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// `lock`'s totals alone, without listing its transactions; `None` if
    /// nothing ever touched it.
    pub fn address_totals(&self, lock: &[u8; 32]) -> Result<Option<AddressTotals>, IndexError> {
        totals(&self.db(), lock)
    }

    /// `lock`'s coins and its first page of transactions, at most
    /// [`MAX_RECENT`].
    pub fn address(&self, lock: &[u8; 32]) -> Result<Option<AddressInfo>, IndexError> {
        self.address_page(lock, MAX_RECENT, None)
    }

    /// Everything about `lock`'s coins in blocks not cancelled, with up to
    /// `limit` of its transactions older than `before` (newest first);
    /// `None` if no such block ever touched it.
    pub fn address_page(
        &self,
        lock: &[u8; 32],
        limit: usize,
        before: Option<Cursor>,
    ) -> Result<Option<AddressInfo>, IndexError> {
        let db = self.db();
        let lock = lock.to_vec();
        let Some(AddressTotals {
            tx_count,
            total_received,
            total_sent,
        }) = totals(&db, &lock)?
        else {
            return Ok(None);
        };
        let balance = total_received
            .checked_sub(total_sent)
            .ok_or(unexpected("negative balance"))?;
        let before_height = before.map(|c| int(c.height)).transpose()?;
        let before_position = before.and_then(|c| c.position).map(int).transpose()?;
        // One more than asked for, to know whether more follow.
        let fetch = int(limit as u64 + 1)?;
        let mut stmt = db.prepare(&format!(
            "SELECT t.txid, t.height, x.position, b.time, t.change FROM ({TOUCHING}) t
             JOIN txs x ON x.txid = t.txid AND x.height = t.height
             JOIN blocks b ON b.height = t.height
             WHERE ?2 IS NULL OR t.height < ?2
                OR (t.height = ?2 AND ?3 IS NOT NULL AND x.position < ?3)
             ORDER BY t.height DESC, x.position DESC LIMIT ?4"
        ))?;
        let mut txs = stmt
            .query_map(params![lock, before_height, before_position, fetch], |r| {
                Ok((
                    r.get::<_, Vec<u8>>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(txid, height, position, time, change)| {
                Ok(AddressTx {
                    txid: stored_hash(&txid)?,
                    height: uint(height, "stored height")?,
                    position: uint(position, "stored position")?,
                    time: uint(time, "stored time")?,
                    change,
                })
            })
            .collect::<Result<Vec<_>, IndexError>>()?;
        let more = txs.len() > limit;
        txs.truncate(limit);
        Ok(Some(AddressInfo {
            balance,
            total_received,
            total_sent,
            tx_count,
            txs,
            more,
        }))
    }
}
