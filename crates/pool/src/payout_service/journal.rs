//! `kstd-payout`'s journal (payout plan §2.10): a SQLite file in the data
//! folder, in WAL mode with `synchronous=FULL`, created private.
//!
//! **Write-ahead.** A payout is signed, then written here with its inputs
//! locked (one SQLite transaction, synced), and only then broadcast. A
//! crash between the two leaves a journaled, unbroadcast payout, sent at the
//! next start: the same bytes, the same txid, the same inputs, so it can
//! never become two payments.
//!
//! It also keeps what the chain follower saw ([`super::follow`]): coins and
//! coinbases received, the recent blocks (to notice reorganisations), the
//! address's coins at the last poll (to notice a coin spent elsewhere), and
//! whether sending is halted and why.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use keystead_common::Hash256;
use keystead_consensus::OutPoint;
use rusqlite::{params, Connection, OptionalExtension};

/// The journal's format. A newer file is refused rather than misread.
const SCHEMA: i64 = 1;
/// Recent blocks kept to find a fork point: far deeper than any reorg the
/// node itself would follow before finality.
pub const KEPT_BLOCKS: u64 = 2_000;

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("the journal: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("the journal is for {found}, but this service is for {expected}")]
    Mismatch { found: String, expected: String },
    #[error("the journal was written by a newer kstd-payout (format {0})")]
    Newer(i64),
    #[error("the journal holds a malformed entry")]
    Malformed,
    #[error("can't create the journal: {0}")]
    Create(std::io::Error),
}

/// Where a transaction sits in the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockRef {
    pub hash: Hash256,
    pub height: u64,
    /// Its position among the block's transactions.
    pub index: u32,
    pub time: u64,
}

/// A payout's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayoutState {
    /// Waiting for a block (or put back by a cancelled block or a reorg).
    Pending,
    /// In a block of the active chain.
    Confirmed,
    /// A coin it spends was spent by another transaction: it can never
    /// confirm, and is never re-signed automatically.
    Conflicted,
}

impl PayoutState {
    fn name(self) -> &'static str {
        match self {
            PayoutState::Pending => "pending",
            PayoutState::Confirmed => "confirmed",
            PayoutState::Conflicted => "conflicted",
        }
    }

    fn from_name(s: &str) -> Result<Self, JournalError> {
        match s {
            "pending" => Ok(PayoutState::Pending),
            "confirmed" => Ok(PayoutState::Confirmed),
            "conflicted" => Ok(PayoutState::Conflicted),
            _ => Err(JournalError::Malformed),
        }
    }
}

/// One output a payout paid to someone else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaidOutput {
    pub address: String,
    pub amount: u64,
    pub vout: u32,
}

/// A payout the service signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Payout {
    pub txid: Hash256,
    /// The signed transaction, as broadcast (and rebroadcast).
    pub raw: Vec<u8>,
    /// Unix seconds when it was signed.
    pub created: u64,
    pub state: PayoutState,
    pub block: Option<BlockRef>,
    pub fee: u64,
    /// Paid to others (the change excluded).
    pub total: u64,
    pub change: u64,
    pub comment: Option<String>,
    /// What repeat detection compares (§2.10 Q6): the outputs, the
    /// subtractfeefrom list and the comment, canonically.
    pub request_key: String,
    pub outputs: Vec<PaidOutput>,
    pub inputs: Vec<OutPoint>,
}

/// A coin the service's address received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received {
    pub outpoint: OutPoint,
    pub amount: u64,
    pub coinbase: bool,
    pub block: BlockRef,
    /// The next block's votes cancelled its block's transactions.
    pub cancelled: bool,
}

/// The journal file.
pub struct Journal {
    db: Connection,
}

fn hash_text(h: &Hash256) -> String {
    h.to_string()
}

fn parse_hash(s: &str) -> Result<Hash256, JournalError> {
    s.parse().map_err(|_| JournalError::Malformed)
}

fn outpoint_text(o: &OutPoint) -> String {
    format!("{}:{}", o.txid, o.vout)
}

fn parse_outpoint(s: &str) -> Result<OutPoint, JournalError> {
    let (txid, vout) = s.split_once(':').ok_or(JournalError::Malformed)?;
    Ok(OutPoint {
        txid: parse_hash(txid)?,
        vout: vout.parse().map_err(|_| JournalError::Malformed)?,
    })
}

fn u64_of(v: i64) -> Result<u64, JournalError> {
    u64::try_from(v).map_err(|_| JournalError::Malformed)
}

fn i64_of(v: u64) -> i64 {
    // Heights, amounts and times all fit well under i64::MAX (the supply
    // is 2.1e15 base units); saturate rather than wrap if one didn't.
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl Journal {
    /// Opens (or creates) the journal at `path` for `network` and
    /// `address`. A journal of another network or address is refused: one
    /// data folder, one key.
    pub fn open(path: &Path, network: &str, address: &str) -> Result<Journal, JournalError> {
        let fresh = !path.exists();
        if fresh {
            // Created owner-only before SQLite writes a byte to it.
            keystead_wallet_core::private_file::create_new_private(path)
                .map_err(JournalError::Create)?;
        }
        let db = Connection::open(path)?;
        Self::init(db, network, address)
    }

    /// Opens an existing journal for `network` whatever its address, for
    /// commands run beside the service (`kstd-payout resume`).
    pub fn open_existing(path: &Path, network: &str) -> Result<Journal, JournalError> {
        if !path.exists() {
            return Err(JournalError::Create(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no journal in this data folder",
            )));
        }
        let db = Connection::open(path)?;
        let journal = Journal { db };
        let found = journal.meta("network")?.unwrap_or_default();
        if found != network {
            return Err(JournalError::Mismatch {
                found,
                expected: network.to_string(),
            });
        }
        Ok(journal)
    }

    /// An in-memory journal, for tests.
    #[cfg(test)]
    pub fn in_memory(network: &str, address: &str) -> Result<Journal, JournalError> {
        Self::init(Connection::open_in_memory()?, network, address)
    }

    fn init(db: Connection, network: &str, address: &str) -> Result<Journal, JournalError> {
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS payouts (
                 txid TEXT PRIMARY KEY, raw BLOB NOT NULL, created INTEGER NOT NULL,
                 state TEXT NOT NULL, block_hash TEXT, block_height INTEGER,
                 block_index INTEGER, block_time INTEGER, fee INTEGER NOT NULL,
                 total INTEGER NOT NULL, change INTEGER NOT NULL, comment TEXT,
                 request_key TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS payout_outputs (
                 txid TEXT NOT NULL REFERENCES payouts(txid), vout INTEGER NOT NULL,
                 address TEXT NOT NULL, amount INTEGER NOT NULL, PRIMARY KEY (txid, vout));
             CREATE TABLE IF NOT EXISTS payout_inputs (
                 outpoint TEXT PRIMARY KEY, txid TEXT NOT NULL REFERENCES payouts(txid));
             CREATE TABLE IF NOT EXISTS received (
                 outpoint TEXT PRIMARY KEY, txid TEXT NOT NULL, amount INTEGER NOT NULL,
                 coinbase INTEGER NOT NULL, block_hash TEXT NOT NULL,
                 block_height INTEGER NOT NULL, block_index INTEGER NOT NULL,
                 block_time INTEGER NOT NULL, cancelled INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS received_by_txid ON received(txid);
             CREATE TABLE IF NOT EXISTS blocks (height INTEGER PRIMARY KEY, hash TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS coins (outpoint TEXT PRIMARY KEY, height INTEGER NOT NULL);",
        )?;
        let journal = Journal { db };
        match journal.meta("schema")? {
            None => {
                journal.set_meta("schema", &SCHEMA.to_string())?;
                journal.set_meta("network", network)?;
                journal.set_meta("address", address)?;
            }
            Some(v) => {
                let found: i64 = v.parse().map_err(|_| JournalError::Malformed)?;
                if found > SCHEMA {
                    return Err(JournalError::Newer(found));
                }
                for (key, expected) in [("network", network), ("address", address)] {
                    let found = journal.meta(key)?.unwrap_or_default();
                    if found != expected {
                        return Err(JournalError::Mismatch {
                            found,
                            expected: expected.to_string(),
                        });
                    }
                }
            }
        }
        Ok(journal)
    }

    fn meta(&self, key: &str) -> Result<Option<String>, JournalError> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), JournalError> {
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Records a signed payout and locks its inputs, in one transaction,
    /// before it is broadcast.
    pub fn record_payout(&mut self, p: &Payout) -> Result<(), JournalError> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO payouts (txid, raw, created, state, fee, total, change, comment,
                 request_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                hash_text(&p.txid),
                p.raw,
                i64_of(p.created),
                p.state.name(),
                i64_of(p.fee),
                i64_of(p.total),
                i64_of(p.change),
                p.comment,
                p.request_key,
            ],
        )?;
        for o in &p.outputs {
            tx.execute(
                "INSERT INTO payout_outputs (txid, vout, address, amount) VALUES (?1, ?2, ?3, ?4)",
                params![hash_text(&p.txid), o.vout, o.address, i64_of(o.amount)],
            )?;
        }
        for input in &p.inputs {
            tx.execute(
                "INSERT INTO payout_inputs (outpoint, txid) VALUES (?1, ?2)",
                params![outpoint_text(input), hash_text(&p.txid)],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn payout_from_row(&self, r: &rusqlite::Row<'_>) -> Result<Payout, JournalError> {
        let txid: String = r.get(0)?;
        let txid = parse_hash(&txid)?;
        let block_hash: Option<String> = r.get(4)?;
        let block = match block_hash {
            None => None,
            Some(h) => Some(BlockRef {
                hash: parse_hash(&h)?,
                height: u64_of(r.get(5)?)?,
                index: u32::try_from(r.get::<_, i64>(6)?).map_err(|_| JournalError::Malformed)?,
                time: u64_of(r.get(7)?)?,
            }),
        };
        let state: String = r.get(3)?;
        let mut outputs = Vec::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT vout, address, amount FROM payout_outputs WHERE txid = ?1 ORDER BY vout",
        )?;
        let rows = stmt.query_map([hash_text(&txid)], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (vout, address, amount) = row?;
            outputs.push(PaidOutput {
                address,
                amount: u64_of(amount)?,
                vout: u32::try_from(vout).map_err(|_| JournalError::Malformed)?,
            });
        }
        let mut inputs = Vec::new();
        let mut stmt = self.db.prepare_cached(
            "SELECT outpoint FROM payout_inputs WHERE txid = ?1 ORDER BY outpoint",
        )?;
        for row in stmt.query_map([hash_text(&txid)], |r| r.get::<_, String>(0))? {
            inputs.push(parse_outpoint(&row?)?);
        }
        Ok(Payout {
            txid,
            raw: r.get(1)?,
            created: u64_of(r.get(2)?)?,
            state: PayoutState::from_name(&state)?,
            block,
            fee: u64_of(r.get(8)?)?,
            total: u64_of(r.get(9)?)?,
            change: u64_of(r.get(10)?)?,
            comment: r.get(11)?,
            request_key: r.get(12)?,
            outputs,
            inputs,
        })
    }

    fn payouts_where(
        &self,
        clause: &str,
        arg: &dyn rusqlite::ToSql,
    ) -> Result<Vec<Payout>, JournalError> {
        let sql = format!(
            "SELECT txid, raw, created, state, block_hash, block_height, block_index,
                 block_time, fee, total, change, comment, request_key
             FROM payouts WHERE {clause} ORDER BY created, txid"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let mut rows = stmt.query([arg])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            out.push(self.payout_from_row(r)?);
        }
        Ok(out)
    }

    /// The payout with `txid`, if the service sent it.
    pub fn payout(&self, txid: &Hash256) -> Result<Option<Payout>, JournalError> {
        Ok(self.payouts_where("txid = ?1", &hash_text(txid))?.pop())
    }

    /// Payouts not yet in a block (sent, or to be sent).
    pub fn pending(&self) -> Result<Vec<Payout>, JournalError> {
        self.payouts_where("state = ?1", &PayoutState::Pending.name())
    }

    /// Payouts signed at or after `since` (unix seconds).
    pub fn payouts_since(&self, since: u64) -> Result<Vec<Payout>, JournalError> {
        self.payouts_where("created >= ?1", &i64_of(since))
    }

    /// Payouts not settled: pending, and conflicted (which may yet turn out
    /// to be in a block).
    pub fn unresolved(&self) -> Result<Vec<Payout>, JournalError> {
        self.payouts_where("state != ?1", &PayoutState::Confirmed.name())
    }

    /// The coins of payouts that may still confirm (pending or confirmed):
    /// what the unknown-spend check excuses.
    pub fn active_inputs(&self) -> Result<BTreeSet<OutPoint>, JournalError> {
        let mut stmt = self.db.prepare(
            "SELECT i.outpoint FROM payout_inputs i JOIN payouts p ON p.txid = i.txid
             WHERE p.state != 'conflicted'",
        )?;
        let mut out = BTreeSet::new();
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            out.insert(parse_outpoint(&row?)?);
        }
        Ok(out)
    }

    /// Remembers the lowest height rewound to since the last unknown-spend
    /// check, so coins lost to it aren't taken for spends.
    pub fn note_rewind(&self, height: u64) -> Result<(), JournalError> {
        let lowest = match self.meta("rewound_to")? {
            Some(v) => v
                .parse::<u64>()
                .map_err(|_| JournalError::Malformed)?
                .min(height),
            None => height,
        };
        self.set_meta("rewound_to", &lowest.to_string())
    }

    /// The lowest height rewound to since the last check, cleared.
    pub fn take_rewind(&self) -> Result<Option<u64>, JournalError> {
        let v = self.meta("rewound_to")?;
        self.db
            .execute("DELETE FROM meta WHERE key = 'rewound_to'", [])?;
        v.map(|v| v.parse().map_err(|_| JournalError::Malformed))
            .transpose()
    }

    /// Every coin a journaled payout spends (pending, confirmed or
    /// conflicted): never offered to another payout.
    pub fn locked_inputs(&self) -> Result<BTreeSet<OutPoint>, JournalError> {
        let mut stmt = self.db.prepare("SELECT outpoint FROM payout_inputs")?;
        let mut out = BTreeSet::new();
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            out.insert(parse_outpoint(&row?)?);
        }
        Ok(out)
    }

    /// Forgets a payout the node refused outright (never sent), unlocking
    /// its coins. Only for that case: a payout that may have reached the
    /// network is never forgotten.
    pub fn delete_payout(&mut self, txid: &Hash256) -> Result<(), JournalError> {
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM payout_inputs WHERE txid = ?1",
            [hash_text(txid)],
        )?;
        tx.execute(
            "DELETE FROM payout_outputs WHERE txid = ?1",
            [hash_text(txid)],
        )?;
        tx.execute("DELETE FROM payouts WHERE txid = ?1", [hash_text(txid)])?;
        tx.commit()?;
        Ok(())
    }

    /// Sets a payout's state and block.
    pub fn set_payout_state(
        &self,
        txid: &Hash256,
        state: PayoutState,
        block: Option<BlockRef>,
    ) -> Result<(), JournalError> {
        self.db.execute(
            "UPDATE payouts SET state = ?2, block_hash = ?3, block_height = ?4,
                 block_index = ?5, block_time = ?6 WHERE txid = ?1",
            params![
                hash_text(txid),
                state.name(),
                block.map(|b| hash_text(&b.hash)),
                block.map(|b| i64_of(b.height)),
                block.map(|b| b.index),
                block.map(|b| i64_of(b.time)),
            ],
        )?;
        Ok(())
    }

    /// Records a coin received (a coinbase or a payment). Seeing it again
    /// (the same block followed twice) changes nothing.
    pub fn add_received(&self, r: &Received) -> Result<(), JournalError> {
        self.db.execute(
            "INSERT OR REPLACE INTO received (outpoint, txid, amount, coinbase, block_hash,
                 block_height, block_index, block_time, cancelled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                outpoint_text(&r.outpoint),
                hash_text(&r.outpoint.txid),
                i64_of(r.amount),
                r.coinbase,
                hash_text(&r.block.hash),
                i64_of(r.block.height),
                r.block.index,
                i64_of(r.block.time),
                r.cancelled,
            ],
        )?;
        Ok(())
    }

    /// Marks every coin received in block `hash` as cancelled (its
    /// transactions didn't happen) or not.
    pub fn set_block_cancelled(&self, hash: &Hash256, cancelled: bool) -> Result<(), JournalError> {
        self.db.execute(
            "UPDATE received SET cancelled = ?2 WHERE block_hash = ?1",
            params![hash_text(hash), cancelled],
        )?;
        Ok(())
    }

    /// The coins `txid` paid the service's address.
    pub fn received_by(&self, txid: &Hash256) -> Result<Vec<Received>, JournalError> {
        let mut stmt = self.db.prepare(
            "SELECT outpoint, amount, coinbase, block_hash, block_height, block_index,
                 block_time, cancelled FROM received WHERE txid = ?1 ORDER BY outpoint",
        )?;
        let mut rows = stmt.query([hash_text(txid)])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let outpoint: String = r.get(0)?;
            let block_hash: String = r.get(3)?;
            out.push(Received {
                outpoint: parse_outpoint(&outpoint)?,
                amount: u64_of(r.get(1)?)?,
                coinbase: r.get(2)?,
                block: BlockRef {
                    hash: parse_hash(&block_hash)?,
                    height: u64_of(r.get(4)?)?,
                    index: u32::try_from(r.get::<_, i64>(5)?)
                        .map_err(|_| JournalError::Malformed)?,
                    time: u64_of(r.get(6)?)?,
                },
                cancelled: r.get(7)?,
            });
        }
        Ok(out)
    }

    /// The last block followed: its height and hash.
    pub fn tip(&self) -> Result<Option<(u64, Hash256)>, JournalError> {
        let row: Option<(i64, String)> = self
            .db
            .query_row(
                "SELECT height, hash FROM blocks ORDER BY height DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.map(|(h, hash)| Ok((u64_of(h)?, parse_hash(&hash)?)))
            .transpose()
    }

    /// The block followed at `height`, if still kept.
    pub fn block_at(&self, height: u64) -> Result<Option<Hash256>, JournalError> {
        let hash: Option<String> = self
            .db
            .query_row(
                "SELECT hash FROM blocks WHERE height = ?1",
                [i64_of(height)],
                |r| r.get(0),
            )
            .optional()?;
        hash.map(|h| parse_hash(&h)).transpose()
    }

    /// Records the block followed at `height`, dropping ones too old to
    /// matter.
    pub fn set_block(&self, height: u64, hash: &Hash256) -> Result<(), JournalError> {
        self.db.execute(
            "INSERT OR REPLACE INTO blocks (height, hash) VALUES (?1, ?2)",
            params![i64_of(height), hash_text(hash)],
        )?;
        self.db.execute(
            "DELETE FROM blocks WHERE height < ?1",
            [i64_of(height.saturating_sub(KEPT_BLOCKS))],
        )?;
        Ok(())
    }

    /// A reorganisation left blocks above `height` off the active chain:
    /// forget them and what they held. Payouts in them go back to pending
    /// (the node returns their transactions to its mempool, or they were
    /// conflicted, which the next poll sees); coins received in them go.
    pub fn rewind_above(&mut self, height: u64) -> Result<(), JournalError> {
        let h = i64_of(height);
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM blocks WHERE height > ?1", [h])?;
        tx.execute("DELETE FROM received WHERE block_height > ?1", [h])?;
        tx.execute(
            "UPDATE payouts SET state = 'pending', block_hash = NULL, block_height = NULL,
                 block_index = NULL, block_time = NULL
             WHERE state = 'confirmed' AND block_height > ?1",
            [h],
        )?;
        // A conflict may have been the dropped branch's: judged again.
        tx.execute(
            "UPDATE payouts SET state = 'pending' WHERE state = 'conflicted'",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The address's coins at the last poll, with the height of the block
    /// that made each (to notice one spent elsewhere, and to tell that from
    /// a reorganisation); `None` before the first poll.
    pub fn coins(&self) -> Result<Option<BTreeMap<OutPoint, u64>>, JournalError> {
        if self.meta("coins_known")?.is_none() {
            return Ok(None);
        }
        let mut stmt = self.db.prepare("SELECT outpoint, height FROM coins")?;
        let mut out = BTreeMap::new();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (o, h) = row?;
            out.insert(parse_outpoint(&o)?, u64_of(h)?);
        }
        Ok(Some(out))
    }

    pub fn set_coins(&mut self, coins: &BTreeMap<OutPoint, u64>) -> Result<(), JournalError> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM coins", [])?;
        for (c, h) in coins {
            tx.execute(
                "INSERT INTO coins (outpoint, height) VALUES (?1, ?2)",
                params![outpoint_text(c), i64_of(*h)],
            )?;
        }
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('coins_known', '1')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Whether anything the journal tracks sits in block `hash` (a coin
    /// received, or a payout confirmed): only then does its cancellation
    /// matter.
    pub fn block_holds_entries(&self, hash: &Hash256) -> Result<bool, JournalError> {
        let n: i64 = self.db.query_row(
            "SELECT (SELECT COUNT(*) FROM received WHERE block_hash = ?1)
                  + (SELECT COUNT(*) FROM payouts WHERE block_hash = ?1)",
            [hash_text(hash)],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Payouts confirmed in block `hash`.
    pub fn payouts_in_block(&self, hash: &Hash256) -> Result<Vec<Payout>, JournalError> {
        self.payouts_where("block_hash = ?1", &hash_text(hash))
    }

    /// The coin `outpoint` as received, if the journal saw it arrive.
    pub fn received_coin(&self, outpoint: &OutPoint) -> Result<Option<Received>, JournalError> {
        Ok(self
            .received_by(&outpoint.txid)?
            .into_iter()
            .find(|r| r.outpoint == *outpoint))
    }

    /// Why sending is halted, if it is (§2.9 step 4).
    pub fn halted(&self) -> Result<Option<String>, JournalError> {
        self.meta("halted")
    }

    /// Halts sending, or (`None`) resumes it (`kstd-payout resume`).
    pub fn set_halted(&self, reason: Option<&str>) -> Result<(), JournalError> {
        match reason {
            Some(r) => self.set_meta("halted", r),
            None => {
                self.db
                    .execute("DELETE FROM meta WHERE key = 'halted'", [])?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> Hash256 {
        Hash256([n; 32])
    }

    fn op(n: u8, vout: u32) -> OutPoint {
        OutPoint { txid: h(n), vout }
    }

    fn payout(n: u8) -> Payout {
        Payout {
            txid: h(n),
            raw: vec![n; 10],
            created: 1_000 + u64::from(n),
            state: PayoutState::Pending,
            block: None,
            fee: 300,
            total: 5_000,
            change: 700,
            comment: Some("round 7".into()),
            request_key: format!("key-{n}"),
            outputs: vec![PaidOutput {
                address: "rkstd1x".into(),
                amount: 5_000,
                vout: 0,
            }],
            inputs: vec![op(100 + n, 0), op(100 + n, 1)],
        }
    }

    #[test]
    fn payouts_round_trip_and_lock_their_inputs() {
        let mut j = Journal::in_memory("regtest", "rkstd1me").unwrap();
        let p = payout(1);
        j.record_payout(&p).unwrap();
        assert_eq!(j.payout(&h(1)).unwrap().unwrap(), p);
        assert_eq!(j.pending().unwrap(), vec![p.clone()]);
        assert_eq!(
            j.locked_inputs().unwrap(),
            [op(101, 0), op(101, 1)].into_iter().collect()
        );
        // The same coins can't be locked twice.
        let mut clash = payout(2);
        clash.inputs = vec![op(101, 1)];
        assert!(j.record_payout(&clash).is_err());
        assert!(j.payout(&h(2)).unwrap().is_none());
        let block = BlockRef {
            hash: h(9),
            height: 50,
            index: 3,
            time: 77,
        };
        j.set_payout_state(&h(1), PayoutState::Confirmed, Some(block))
            .unwrap();
        let got = j.payout(&h(1)).unwrap().unwrap();
        assert_eq!(
            (got.state, got.block),
            (PayoutState::Confirmed, Some(block))
        );
        assert!(j.pending().unwrap().is_empty());
        // A reorg below it puts it back.
        j.set_block(50, &h(9)).unwrap();
        j.rewind_above(49).unwrap();
        let got = j.payout(&h(1)).unwrap().unwrap();
        assert_eq!((got.state, got.block), (PayoutState::Pending, None));
        assert_eq!(j.tip().unwrap(), None);
    }

    #[test]
    fn another_network_or_address_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite");
        Journal::open(&path, "testnet", "tkstd1a").unwrap();
        assert!(Journal::open(&path, "testnet", "tkstd1a").is_ok());
        assert!(matches!(
            Journal::open(&path, "mainnet", "tkstd1a"),
            Err(JournalError::Mismatch { .. })
        ));
        assert!(matches!(
            Journal::open(&path, "testnet", "tkstd1b"),
            Err(JournalError::Mismatch { .. })
        ));
    }

    #[test]
    fn received_coins_blocks_coins_and_the_halt() {
        let mut j = Journal::in_memory("regtest", "rkstd1me").unwrap();
        let block = BlockRef {
            hash: h(5),
            height: 10,
            index: 0,
            time: 1,
        };
        let r = Received {
            outpoint: op(6, 0),
            amount: 499_000_000,
            coinbase: true,
            block,
            cancelled: false,
        };
        j.add_received(&r).unwrap();
        j.add_received(&r).unwrap();
        assert_eq!(j.received_by(&h(6)).unwrap(), vec![r]);
        j.set_block_cancelled(&h(5), true).unwrap();
        assert!(j.received_by(&h(6)).unwrap()[0].cancelled);
        for height in 1..=10 {
            j.set_block(height, &h(height as u8)).unwrap();
        }
        assert_eq!(j.tip().unwrap(), Some((10, h(10))));
        assert_eq!(j.block_at(3).unwrap(), Some(h(3)));
        j.rewind_above(9).unwrap();
        assert!(j.received_by(&h(6)).unwrap().is_empty());
        assert_eq!(j.tip().unwrap(), Some((9, h(9))));

        assert_eq!(j.coins().unwrap(), None);
        let set: BTreeMap<OutPoint, u64> = [(op(1, 0), 7)].into_iter().collect();
        j.set_coins(&set).unwrap();
        assert_eq!(j.coins().unwrap(), Some(set));
        j.set_coins(&BTreeMap::new()).unwrap();
        assert_eq!(j.coins().unwrap(), Some(BTreeMap::new()));

        assert_eq!(j.halted().unwrap(), None);
        j.set_halted(Some("a coin was spent outside kstd-payout"))
            .unwrap();
        assert!(j.halted().unwrap().is_some());
        j.set_halted(None).unwrap();
        assert_eq!(j.halted().unwrap(), None);
    }
}
