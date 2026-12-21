//! The adapter's own state (`exchange.db`, SQLite): the address index
//! (address → chain, index, label). No secret is stored here: addresses are
//! public, and the seed stays in the keystore. The database is bound to its
//! seed and network by the first deposit address, so a database from another
//! seed or network is refused instead of mixing accounts.

use std::path::Path;

use anyhow::{bail, Context, Result};
use keystead_consensus::LockHash;
use keystead_wallet_core::HdRoot;
use rusqlite::{params, Connection, OptionalExtension};

use crate::addresses::{derive, Chain, Derived};

/// The index's file in the data folder, one per network.
pub fn db_path(dir: &Path, network: keystead_consensus::Network) -> std::path::PathBuf {
    dir.join(format!("{}-exchange.db", network.name()))
}
/// Bumped when the layout changes. 2: addresses derived ahead (`given`).
const SCHEMA: i64 = 2;
/// Deposit addresses derived ahead of the last one used, by default: an
/// address given out and never paid leaves a gap, and a seed restored into
/// a new data folder finds coins only on addresses within this many of the
/// last used one.
pub const DEFAULT_DEPOSIT_LOOKAHEAD: u32 = 1_000;
/// Change addresses derived ahead: one is made per withdrawal recorded, so
/// gaps are rare.
pub const DEFAULT_CHANGE_LOOKAHEAD: u32 = 100;
/// How long a write waits for another process's to finish.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// A label (bitcoind's "account") at most, in characters.
pub const MAX_LABEL_CHARS: usize = 128;

pub struct State {
    db: Connection,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("State(..)")
    }
}

/// One address of the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressRow {
    pub chain: Chain,
    pub index: u32,
    pub address: String,
    pub label: String,
}

/// A label made safe to keep and show: one line, no control characters, at
/// most [`MAX_LABEL_CHARS`].
pub fn clean_label(label: &str) -> Result<String> {
    if label.chars().count() > MAX_LABEL_CHARS {
        bail!("a label is at most {MAX_LABEL_CHARS} characters");
    }
    if label.chars().any(char::is_control) {
        bail!("a label can't hold control characters");
    }
    Ok(label.to_string())
}

impl State {
    /// Opens (or makes) the database in `dir`, checked against `root`'s
    /// first deposit address.
    pub fn open(dir: &Path, root: &HdRoot) -> Result<Self> {
        let path = db_path(dir, root.network());
        let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        // Another process writing (a `call` beside `run`): wait for it.
        db.busy_timeout(BUSY_TIMEOUT)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS addresses (
                 chain INTEGER NOT NULL,
                 idx INTEGER NOT NULL,
                 lock BLOB NOT NULL UNIQUE,
                 address TEXT NOT NULL UNIQUE,
                 label TEXT NOT NULL,
                 created INTEGER NOT NULL,
                 -- 1: given out (getnewaddress, or a withdrawal's change);
                 -- 0: derived ahead only, so its coins are found after a
                 -- restore.
                 given INTEGER NOT NULL DEFAULT 1,
                 PRIMARY KEY (chain, idx)
             );
             -- Every block scanned on the active chain (M2): a reorganisation is
             -- found by comparing these hashes with the node's.
             CREATE TABLE IF NOT EXISTS blocks (
                 height INTEGER PRIMARY KEY,
                 hash BLOB NOT NULL,
                 time INTEGER NOT NULL,
                 cancelled INTEGER NOT NULL DEFAULT 0
             );
             -- Every output paying one of our addresses, and its spend.
             CREATE TABLE IF NOT EXISTS coins (
                 txid BLOB NOT NULL,
                 vout INTEGER NOT NULL,
                 lock BLOB NOT NULL,
                 amount INTEGER NOT NULL,
                 height INTEGER NOT NULL,
                 coinbase INTEGER NOT NULL,
                 seen INTEGER NOT NULL,
                 spent_txid BLOB,
                 spent_height INTEGER,
                 credited_told INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (txid, vout)
             );
             CREATE INDEX IF NOT EXISTS coins_height ON coins (height);
             CREATE INDEX IF NOT EXISTS coins_spent ON coins (spent_height);
             CREATE INDEX IF NOT EXISTS coins_spender ON coins (spent_txid);
             -- Withdrawals (M3), recorded before they are sent.
             CREATE TABLE IF NOT EXISTS withdrawals (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 key TEXT UNIQUE,
                 txid BLOB NOT NULL UNIQUE,
                 hex TEXT NOT NULL,
                 created INTEGER NOT NULL,
                 total_units INTEGER NOT NULL,
                 fee_units INTEGER NOT NULL,
                 recipients TEXT NOT NULL,
                 comment TEXT NOT NULL,
                 failed INTEGER NOT NULL DEFAULT 0,
                 last_sent INTEGER NOT NULL
             );
             -- The coins each withdrawal spends: held from other withdrawals.
             CREATE TABLE IF NOT EXISTS withdrawal_inputs (
                 withdrawal INTEGER NOT NULL,
                 txid BLOB NOT NULL,
                 vout INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS withdrawal_inputs_coin ON withdrawal_inputs (txid, vout);
             -- Deposits `walletnotify` was told were credited (once each,
             -- across rescans).
             CREATE TABLE IF NOT EXISTS credited_told (
                 txid BLOB NOT NULL,
                 vout INTEGER NOT NULL,
                 PRIMARY KEY (txid, vout)
             );",
        )?;
        let first = derive(root, Chain::Deposit, 0)?.address;
        let schema: Option<String> = db
            .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
                r.get(0)
            })
            .optional()?;
        match schema {
            None => {
                db.execute(
                    "INSERT INTO meta (key, value) VALUES ('schema', ?1), ('seed_address', ?2), ('network', ?3)",
                    params![SCHEMA.to_string(), first, root.network().name()],
                )?;
            }
            Some(s) if s == SCHEMA.to_string() => {
                let bound: String = db.query_row(
                    "SELECT value FROM meta WHERE key = 'seed_address'",
                    [],
                    |r| r.get(0),
                )?;
                if bound != first {
                    bail!(
                        "{} belongs to another seed or network (its first address is {bound}, this \
                         seed's {first}); use the data folder of this seed",
                        path.display()
                    );
                }
            }
            Some(s) => bail!(
                "{} has layout {s}; this version reads {SCHEMA}",
                path.display()
            ),
        }
        Ok(State { db })
    }

    /// Opens an existing index without the seed (reading it, or scanning:
    /// neither needs a key), refusing one of another network.
    pub fn open_index(
        dir: &Path,
        network: keystead_consensus::Network,
        writable: bool,
    ) -> Result<Self> {
        let path = db_path(dir, network);
        if !path.exists() {
            bail!(
                "no index in {}: give out an address first (new-address)",
                dir.display()
            );
        }
        let flags = if writable {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(&path, flags)
            .with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(BUSY_TIMEOUT)?;
        let bound: String = db
            .query_row("SELECT value FROM meta WHERE key = 'network'", [], |r| {
                r.get(0)
            })
            .context("the index has no network recorded")?;
        if bound != network.name() {
            bail!(
                "{} is a {bound} index, not {}",
                path.display(),
                network.name()
            );
        }
        Ok(State { db })
    }

    /// Runs `f` as one write transaction (`BEGIN IMMEDIATE`): all of what it
    /// writes or none of it, and no other process writes in between (so
    /// what it reads still holds when it writes). Inside another, it is
    /// simply part of that one. Rolled back on an error or a panic.
    pub(crate) fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.db.is_autocommit() {
            return f();
        }
        struct Open<'a> {
            db: &'a Connection,
            done: bool,
        }
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                if !self.done {
                    let _ = self.db.execute_batch("ROLLBACK");
                }
            }
        }
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        let mut open = Open {
            db: &self.db,
            done: false,
        };
        let value = f()?;
        self.db.execute_batch("COMMIT")?;
        open.done = true;
        Ok(value)
    }

    /// The database, for the scanner and the methods (this crate only).
    pub(crate) fn db(&self) -> &Connection {
        &self.db
    }

    /// A value of the `meta` table.
    pub(crate) fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub(crate) fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2",
            params![key, value],
        )?;
        Ok(())
    }

    /// The network this index was made for.
    pub fn network(&self) -> Result<keystead_consensus::Network> {
        let name = self
            .meta("network")?
            .context("the index has no network recorded")?;
        keystead_consensus::Network::from_name(&name).context("the index's network is unknown")
    }

    /// The next index on `chain` past every one used: given out, or paid.
    fn next_index(&self, chain: Chain) -> Result<u32> {
        let max: Option<i64> = self.db.query_row(
            "SELECT MAX(a.idx) FROM addresses a WHERE a.chain = ?1
               AND (a.given = 1 OR EXISTS (SELECT 1 FROM coins c WHERE c.lock = a.lock))",
            params![chain.number()],
            |r| r.get(0),
        )?;
        match max {
            None => Ok(0),
            Some(m) => u32::try_from(m + 1)
                .ok()
                .filter(|i| *i < (1 << 31))
                .context("this chain's addresses are used up"),
        }
    }

    /// Derives and records the next address on `chain` (bitcoind's
    /// `getnewaddress`), given out.
    pub fn new_address(
        &self,
        root: &HdRoot,
        chain: Chain,
        label: &str,
        now: u64,
    ) -> Result<Derived> {
        let label = clean_label(label)?;
        let index = self.next_index(chain)?;
        let d = derive(root, chain, index)?;
        // Derived ahead already: given out now.
        let updated = self.db.execute(
            "UPDATE addresses SET given = 1, label = ?3, created = ?4 WHERE chain = ?1 AND idx = ?2",
            params![chain.number(), index, label, now as i64],
        )?;
        if updated == 0 {
            self.db.execute(
                "INSERT INTO addresses (chain, idx, lock, address, label, created, given)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
                params![
                    chain.number(),
                    index,
                    d.lock.0.to_vec(),
                    d.address,
                    label,
                    now as i64
                ],
            )?;
        }
        Ok(d)
    }

    /// Derives addresses on `chain` until `gap` lie past the last one used,
    /// recorded but not given out, so the scanner finds coins paid to them
    /// (after a restore, or an address given out of order).
    pub fn top_up(&self, root: &HdRoot, chain: Chain, gap: u32) -> Result<()> {
        let want = u64::from(self.next_index(chain)?) + u64::from(gap);
        let have: Option<i64> = self.db.query_row(
            "SELECT MAX(idx) FROM addresses WHERE chain = ?1",
            params![chain.number()],
            |r| r.get(0),
        )?;
        let from = have.map_or(0, |m| m as u64 + 1);
        let want = want.min(1 << 31);
        for index in from..want {
            let index = index as u32;
            let d = derive(root, chain, index)?;
            self.db.execute(
                "INSERT INTO addresses (chain, idx, lock, address, label, created, given)
                 VALUES (?1, ?2, ?3, ?4, '', 0, 0)",
                params![chain.number(), index, d.lock.0.to_vec(), d.address],
            )?;
        }
        Ok(())
    }

    /// The index's entry for `lock`, if it is one of ours.
    pub fn find(&self, lock: &LockHash) -> Result<Option<AddressRow>> {
        Ok(self
            .db
            .query_row(
                "SELECT chain, idx, address, label FROM addresses WHERE lock = ?1",
                params![lock.0.to_vec()],
                |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
            .and_then(|(chain, index, address, label)| {
                Chain::from_number(chain).map(|chain| AddressRow {
                    chain,
                    index,
                    address,
                    label,
                })
            }))
    }

    /// Every address on `chain` given out (or paid), in index order: not
    /// the ones only derived ahead.
    pub fn addresses(&self, chain: Chain) -> Result<Vec<AddressRow>> {
        let mut stmt = self.db.prepare(
            "SELECT a.idx, a.address, a.label FROM addresses a WHERE a.chain = ?1
               AND (a.given = 1 OR EXISTS (SELECT 1 FROM coins c WHERE c.lock = a.lock))
             ORDER BY a.idx",
        )?;
        let rows = stmt
            .query_map(params![chain.number()], |r| {
                Ok(AddressRow {
                    chain,
                    index: r.get(0)?,
                    address: r.get(1)?,
                    label: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}
