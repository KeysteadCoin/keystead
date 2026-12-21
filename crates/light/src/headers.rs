//! The light client's chain of checked headers (ADR 0034).
//!
//! Every header is checked with the consensus crate's own rules, exactly as
//! a full node checks a block's header: link to its parent, version,
//! difficulty, timestamps and proof of work. Fork choice is
//! the spec's (§4.4): the most work, then the most blocks; a block stamped
//! at least the vote timeout after its parent, where the parent's period
//! can have voters (ADR 0036), adds no work whatever it carries (ADR 0054).
//! Work therefore comes from headers alone, exactly as a full node counts
//! it, and no votes are needed to follow the chain.
//!
//! Headers live in SQLite, not memory, so years of chain stay cheap. Side
//! branches are kept, so a heavier branch shown later is still recognised.

use std::collections::BTreeSet;
use std::path::Path;

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::block::{BlockHeader, DigestedHeader, PowProof, ProvenHeader};
use keystead_consensus::multi::{
    seed_height, AlgoHistory, Ancestry, PowCache, PowEngines, ALGOS, CAP_WINDOW, RANDOMX,
    REFERENCE_WINDOW,
};
use keystead_consensus::pow::MEDIAN_TIME_SPAN;
use keystead_consensus::pow::{block_work, HeaderInfo};
use keystead_consensus::seeds::MergedSeeds;
use keystead_consensus::validate::{check_header_contextual, header_work, HeaderContext};
use keystead_consensus::vote::{draw_seed, DrawSeed};
use keystead_consensus::{BlockError, Params};
use keystead_pow_algos::{KawPowContext, RandomX};
use primitive_types::U256;
use primitive_types::U512;
use rusqlite::{params, Connection, OptionalExtension};

use crate::stakes::{PeriodState, ProvenTail};
use crate::votes::Outcome;
use crate::LightError;

/// Hashes in a locator: dense near the tip, then sparser (fits the wire
/// format's cap of 64).
const MAX_LOCATOR: usize = 64;

/// A period whose derivation found a proven rule broken: its branch is
/// invalid (header-v4 §4.4).
pub const DERIVATION_INVALID: u8 = 2;
/// A period whose derived root differs with every proof present: its
/// branch stays pending and is never followed (header-v4 §4.4).
pub const DERIVATION_MISMATCH: u8 = 3;

/// What [`HeaderChain::accept`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accepted {
    /// New headers stored (on any branch).
    pub added: usize,
    /// The most-work header changed. The client doesn't follow it until it
    /// is checked (header-v4 §4.4): see [`HeaderChain::follow`].
    pub tip_changed: bool,
    /// If the most-work header moved to another branch: the height of the
    /// last block the two share.
    pub fork_height: Option<u64>,
    /// Headers of a fork held without being stored or their proofs checked:
    /// its work doesn't beat the best header yet (ADR 0074).
    pub weighed: usize,
}

/// A fork being weighed before anything costly is spent on it (ADR 0074):
/// its headers (with their proofs, unchecked) and the walk of every rule
/// but the proof.
struct Pending {
    walk: keystead_consensus::branch::BranchCheck,
    fork_work: U512,
    headers: Vec<ProvenHeader>,
    bytes: usize,
}

/// A pending fork's limits: headers, and bytes with their proofs.
const MAX_PENDING_HEADERS: usize = 50_000;
const MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

struct Entry {
    /// The block's id (ADR 0114): what names it, and the row's key.
    id: Hash256,
    header: BlockHeader,
    /// `SHA-256` of the proof checked, which the id covers.
    proof_digest: Hash256,
    /// The draw seed its proof's work gave (ADR 0114): what its committee
    /// and finality shuffles are drawn with. Set in the transaction that
    /// stores the header, once its proof's check has run (a deferred
    /// RandomX check runs at the batch's end), so `None` only inside it.
    seed: Option<Hash256>,
    height: u64,
    /// Chain work in 512 bits (multi-algo §6.1).
    work: U512,
    /// The latest header of each algorithm at or below this one (genesis
    /// counts as none), as the node keeps (multi-algo §7).
    last_of_algo: [Option<Hash256>; ALGOS],
    /// The latest header at or below this one naming a merged RandomX
    /// seed; its state is in `seed_states` (multi-algo §8.2).
    last_merged: Option<Hash256>,
}

pub struct HeaderChain {
    db: Connection,
    params: &'static Params,
    /// A fork being weighed (ADR 0074), not stored yet.
    pending: Option<Pending>,
    /// RandomX VMs and KawPow contexts: every header's proof is checked
    /// (multi-algo §8.4, option A).
    pow: PowCache,
    /// Block 1s whose launch beacon couldn't be checked yet because no
    /// server would send them (ADR 0126, review M-A): kept out of the
    /// most-work header like an invalid header, without being called
    /// invalid, and released once checked. In memory: retried after a
    /// restart.
    on_hold: BTreeSet<Hash256>,
}

/// Bumped when stored data changes meaning (2: late headers lose their work
/// only once voting can start, ADR 0036; 3: late headers add no work
/// whatever votes they carry, ADR 0054; 4: header v4 and new genesis
/// blocks; 5: proven block tails, vote checks, period states and their
/// derivations, header-v4 §4; 6: the best chain is the checked one the
/// client follows, kept apart from the most-work header, and invalid
/// branches are recorded, header-v4 §4.4; 7: derivation records carry the
/// client version; 8: multi-algorithm headers, 512-bit work and each
/// algorithm's back-pointers, multi-algo revision 3; 9: each header's proof
/// is checked, and only its hash kept, multi-algo §2; 10: merged RandomX
/// seed states, multi-algo §8.2; 11: period states carry the finality
/// state the client derives, `finality.md` §14; 12: issuance follows
/// finality's reward rule, `finality.md` §7, so a store whose periods have
/// no finality state couldn't derive it; 13: the finality state records
/// the epoch finality first switched on, ADR 0109; 14: headers are keyed by
/// ids that cover their proof, and each keeps its draw seed, ADR 0114). An
/// older store is refused ([`LightError::Outdated`]), never misread.
const STORE_FORMAT: u32 = 14;

/// 64 bytes, big-endian, so SQLite's blob order is the numeric order.
fn work_bytes(work: U512) -> Vec<u8> {
    let mut out = [0u8; 64];
    work.to_big_endian(&mut out);
    out.to_vec()
}

fn last_of_algo_bytes(last: &[Option<Hash256>; ALGOS]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ALGOS * 33);
    for item in last {
        match item {
            Some(hash) => {
                out.push(1);
                out.extend_from_slice(&hash.0);
            }
            None => out.extend_from_slice(&[0; 33]),
        }
    }
    out
}

fn last_of_algo_from(bytes: &[u8]) -> Result<[Option<Hash256>; ALGOS], LightError> {
    if bytes.len() != ALGOS * 33 {
        return Err(LightError::Corrupt(
            "stored back-pointers have the wrong length".into(),
        ));
    }
    let mut out = [None; ALGOS];
    for (i, chunk) in bytes.chunks(33).enumerate() {
        out[i] = match chunk[0] {
            0 => None,
            1 => Some(hash_from(chunk[1..].to_vec())?),
            _ => return Err(LightError::Corrupt("a stored back-pointer flag".into())),
        };
    }
    Ok(out)
}

fn hash_from(bytes: Vec<u8>) -> Result<Hash256, LightError> {
    Hash256::from_bytes(&bytes).map_err(|e| LightError::Corrupt(e.to_string()))
}

// Reads over a connection or an open transaction (which derefs to one), so
// `accept` can check, store and switch the best chain in one transaction.

fn tip_in(db: &Connection) -> Result<(u64, Hash256), LightError> {
    let (height, hash): (u64, Vec<u8>) = db.query_row(
        "SELECT height, hash FROM active ORDER BY height DESC LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok((height, hash_from(hash)?))
}

fn hash_at_in(db: &Connection, height: u64) -> Result<Option<Hash256>, LightError> {
    db.query_row(
        "SELECT hash FROM active WHERE height = ?1",
        params![height],
        |row| row.get::<_, Vec<u8>>(0),
    )
    .optional()?
    .map(hash_from)
    .transpose()
}

/// A `headers` row: header, height, work, back-pointers, the merged-seed
/// back-pointer, the proof's digest, the draw seed.
type HeaderRow = (
    Vec<u8>,
    u64,
    Vec<u8>,
    Vec<u8>,
    Option<Vec<u8>>,
    Vec<u8>,
    Option<Vec<u8>>,
);

fn entry_in(db: &Connection, hash: &Hash256) -> Result<Option<Entry>, LightError> {
    let row: Option<HeaderRow> = db
        .query_row(
            "SELECT header, height, work, last_of_algo, last_merged, proof_hash, seed
             FROM headers WHERE hash = ?1",
            params![hash.0.to_vec()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    row.map(|(header, height, work, last, merged, digest, seed)| {
        if work.len() != 64 {
            return Err(LightError::Corrupt(
                "stored work has the wrong length".into(),
            ));
        }
        Ok(Entry {
            id: *hash,
            header: BlockHeader::from_bytes(&header)
                .map_err(|e| LightError::Corrupt(e.to_string()))?,
            proof_digest: hash_from(digest)?,
            seed: seed.map(hash_from).transpose()?,
            height,
            work: U512::from_big_endian(&work),
            last_of_algo: last_of_algo_from(&last)?,
            last_merged: merged
                .map(|m| {
                    <[u8; 32]>::try_from(m.as_slice())
                        .map(Hash256)
                        .map_err(|_| LightError::Corrupt("a merged-seed back-pointer".into()))
                })
                .transpose()?,
        })
    })
    .transpose()
}

/// The merged-seed state after `entry` (multi-algo §8.2).
fn merged_seeds_in(db: &Connection, entry: &Entry) -> Result<MergedSeeds, LightError> {
    let Some(hash) = entry.last_merged else {
        return Ok(MergedSeeds::default());
    };
    let bytes: Vec<u8> = db
        .query_row(
            "SELECT state FROM seed_states WHERE hash = ?1",
            params![hash.0.to_vec()],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| LightError::Corrupt("a merged-seed state is missing".into()))?;
    MergedSeeds::from_bytes(&bytes).map_err(|e| LightError::Corrupt(e.to_string()))
}

/// What the multi-algorithm rules need about the ancestors of a header
/// whose parent is `parent_hash` (multi-algo §6, §7), as the node builds
/// it: each algorithm's last 101 headers through the back-pointers, and the
/// algorithms of the last 100 ancestors.
fn ancestry_in(db: &Connection, parent_hash: &Hash256) -> Result<Ancestry, LightError> {
    let missing = || LightError::Corrupt("an ancestor header is missing".into());
    let parent = entry_in(db, parent_hash)?.ok_or_else(missing)?;
    let mut window = Vec::with_capacity(CAP_WINDOW);
    let mut cursor = entry_in(db, parent_hash)?.ok_or_else(missing)?;
    while window.len() < CAP_WINDOW && cursor.height > 0 {
        window.push(cursor.header.algo);
        cursor = entry_in(db, &cursor.header.prev_hash)?.ok_or_else(missing)?;
    }
    window.reverse();
    let mut algos: [AlgoHistory; ALGOS] = Default::default();
    for (b, history) in algos.iter_mut().enumerate() {
        let mut next = parent.last_of_algo[b];
        while let Some(hash) = next {
            if history.samples.len() >= REFERENCE_WINDOW {
                break;
            }
            let entry = entry_in(db, &hash)?.ok_or_else(missing)?;
            if history.last_height.is_none() {
                history.last_height = Some(entry.height);
            }
            history.samples.push(HeaderInfo::from(&entry.header));
            let before = entry_in(db, &entry.header.prev_hash)?.ok_or_else(missing)?;
            next = before.last_of_algo[b];
        }
        history.samples.reverse();
    }
    Ok(Ancestry {
        height: parent.height + 1,
        window,
        algos,
        seeds: merged_seeds_in(db, &parent)?,
    })
}

/// The hash at `height` on the branch through `from` (at or above it).
fn branch_hash_at(db: &Connection, from: &Hash256, height: u64) -> Result<Hash256, LightError> {
    let missing = || LightError::Corrupt("an ancestor header is missing".into());
    let mut cursor = *from;
    loop {
        let entry = entry_in(db, &cursor)?.ok_or_else(missing)?;
        // On the followed chain the rest is a lookup.
        if hash_at_in(db, entry.height)? == Some(cursor) {
            return hash_at_in(db, height)?.ok_or_else(missing);
        }
        if entry.height <= height {
            return Ok(cursor);
        }
        cursor = entry.header.prev_hash;
    }
}

/// The `(time, bits)` of up to `count` headers ending at `hash`, in
/// ascending height order: what difficulty and timestamps are checked
/// against.
fn ancestors_in(
    db: &Connection,
    hash: &Hash256,
    count: usize,
) -> Result<Vec<HeaderInfo>, LightError> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = *hash;
    while out.len() < count {
        let Some(entry) = entry_in(db, &cursor)? else {
            break;
        };
        out.push(HeaderInfo::from(&entry.header));
        if entry.height == 0 {
            break;
        }
        cursor = entry.header.prev_hash;
    }
    out.reverse();
    Ok(out)
}

/// Every rule a full node applies to a block's header, given its parent's
/// id and what the rules need about its ancestors. Gives the proof's work
/// output, or `None` for a RandomX check deferred to the batch's end.
fn check_header(
    header: &BlockHeader,
    proof: &PowProof,
    parent_id: &Hash256,
    context: &HeaderContext<'_>,
    engines: &mut dyn PowEngines,
    now: u64,
    params: &Params,
) -> Result<Option<Hash256>, LightError> {
    match check_header_contextual(header, proof, parent_id, context, engines, now, params) {
        Ok(work) => Ok(work),
        // Not the node's fault: our clock may be behind.
        Err(BlockError::TimeTooNew) => Err(LightError::Network(
            "a new block is ahead of this computer's clock; check the time".into(),
        )),
        Err(BlockError::PowEngine(e)) => Err(LightError::Resource(e)),
        Err(e) => Err(LightError::Invalid(e.to_string())),
    }
}

/// Proof-of-work engines for a batch of headers: SHA-256d, Scrypt and
/// KawPow are checked at once, but each RandomX check is recorded and run
/// after the batch's other checks, grouped by seed, so the client holds one
/// RandomX cache and builds it once per seed per batch, however a branch
/// alternates seeds (multi-algo §8.4, option A). A batch is stored only if
/// all of them pass.
struct Deferred<'a> {
    cache: &'a mut PowCache,
    /// (seed, input, target, the header it's for, and its id).
    randomx: Vec<(Hash256, Vec<u8>, U256, BlockHeader, Hash256)>,
    current: (BlockHeader, Hash256),
}

impl PowEngines for Deferred<'_> {
    fn randomx(&mut self, seed: &Hash256) -> Result<&mut RandomX, BlockError> {
        self.cache.randomx(seed)
    }

    fn kawpow(&mut self, epoch: u64) -> Result<&KawPowContext, BlockError> {
        self.cache.kawpow(epoch)
    }

    fn randomx_work(
        &mut self,
        seed: &Hash256,
        input: &[u8],
        target: U256,
    ) -> Result<Option<Hash256>, BlockError> {
        let (header, id) = self.current;
        self.randomx
            .push((*seed, input.to_vec(), target, header, id));
        // Its output comes from the deferred check (ADR 0114, review M2).
        Ok(None)
    }
}

impl Deferred<'_> {
    /// Runs the recorded RandomX checks, seed by seed (a stable sort keeps
    /// each seed's headers in order). Gives each header's id and draw seed
    /// (ADR 0114).
    fn check_randomx(&mut self) -> Result<Vec<(Hash256, DrawSeed)>, LightError> {
        let mut pending = std::mem::take(&mut self.randomx);
        pending.sort_by_key(|p| p.0);
        let mut seeds = Vec::with_capacity(pending.len());
        for (seed, input, target, header, id) in pending {
            match self.cache.randomx_work(&seed, &input, target) {
                Ok(Some(work)) => seeds.push((id, draw_seed(&header, &work))),
                Ok(None) => {
                    return Err(LightError::Resource(
                        "a RandomX check gave no work output".into(),
                    ))
                }
                Err(BlockError::InsufficientWork) => {
                    return Err(LightError::Invalid(format!(
                        "header {id}: its proof of work doesn't meet its target"
                    )))
                }
                Err(BlockError::PowEngine(e)) => return Err(LightError::Resource(e)),
                Err(e) => return Err(LightError::Invalid(e.to_string())),
            }
        }
        Ok(seeds)
    }
}

/// The hash a pending fork forks from: its first header's parent, or the
/// walk's start when it has none yet.
fn pending_fork_hash(pending: &Pending) -> Hash256 {
    pending
        .headers
        .first()
        .map(|h| h.header.prev_hash)
        .unwrap_or_else(|| pending.walk.tip_id())
}

/// Whether the branch ending at `hash` passes, above height `above`,
/// through a header marked invalid or held (`on_hold`). The walk also stops
/// where the branch joins the followed chain. Callers pass the height where
/// it meets the best header's branch, which never passes through one, so
/// only the new part is walked (review L-1).
fn through_invalid_in(
    db: &Connection,
    hash: &Hash256,
    above: u64,
    on_hold: &BTreeSet<Hash256>,
) -> Result<bool, LightError> {
    let mut cursor = *hash;
    loop {
        let Some(entry) = entry_in(db, &cursor)? else {
            return Ok(false);
        };
        if entry.height <= above || hash_at_in(db, entry.height)? == Some(cursor) {
            return Ok(false);
        }
        if on_hold.contains(&cursor) {
            return Ok(true);
        }
        let invalid = db
            .query_row(
                "SELECT 1 FROM invalid WHERE hash = ?1",
                params![cursor.0.to_vec()],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if invalid {
            return Ok(true);
        }
        cursor = entry.header.prev_hash;
    }
}

fn best_in(db: &Connection) -> Result<Hash256, LightError> {
    let bytes: Vec<u8> = db.query_row("SELECT value FROM meta WHERE key = 'best'", [], |row| {
        row.get(0)
    })?;
    hash_from(bytes)
}

/// The height of the last block the branches ending at `a` and `b` share.
fn fork_in(db: &Connection, a: &Hash256, b: &Hash256) -> Result<u64, LightError> {
    let missing = || LightError::Corrupt("a header's parent is missing".into());
    let mut a = entry_in(db, a)?.ok_or_else(missing)?;
    let mut b = entry_in(db, b)?.ok_or_else(missing)?;
    while a.id != b.id {
        if a.height >= b.height {
            a = entry_in(db, &a.header.prev_hash)?.ok_or_else(missing)?;
        } else {
            b = entry_in(db, &b.header.prev_hash)?.ok_or_else(missing)?;
        }
    }
    Ok(a.height)
}

/// Makes the branch ending at `new_tip` the best chain. Returns the fork
/// height when blocks of the old best chain were replaced.
fn activate_in(db: &Connection, new_tip: &Hash256) -> Result<Option<u64>, LightError> {
    // Walk back from the new tip to the first header already on the best
    // chain: that is where the two part.
    let mut branch = Vec::new();
    let mut cursor = *new_tip;
    let fork_height = loop {
        let entry = entry_in(db, &cursor)?
            .ok_or_else(|| LightError::Corrupt("a header's parent is missing".into()))?;
        if hash_at_in(db, entry.height)? == Some(cursor) {
            break entry.height;
        }
        branch.push((entry.height, cursor));
        cursor = entry.header.prev_hash;
    };
    let (old_height, _) = tip_in(db)?;
    db.execute("DELETE FROM active WHERE height > ?1", params![fork_height])?;
    for (height, hash) in branch.iter().rev() {
        db.execute(
            "INSERT INTO active (height, hash) VALUES (?1, ?2)",
            params![height, hash.0.to_vec()],
        )?;
    }
    Ok((fork_height < old_height).then_some(fork_height))
}

impl HeaderChain {
    /// Opens (or creates) the header store at `path` for the network of
    /// `params`. A store made for another network is refused.
    pub fn open(path: &Path, params: &'static Params) -> Result<Self, LightError> {
        Self::with_connection(Connection::open(path)?, params)
    }

    /// A store that lives in memory only (tests).
    pub fn in_memory(params: &'static Params) -> Result<Self, LightError> {
        Self::with_connection(Connection::open_in_memory()?, params)
    }

    fn with_connection(db: Connection, params: &'static Params) -> Result<Self, LightError> {
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             -- Keyed by each block's id (ADR 0114).
             CREATE TABLE IF NOT EXISTS headers (
                 hash BLOB PRIMARY KEY, height INTEGER NOT NULL,
                 header BLOB NOT NULL, work BLOB NOT NULL,
                 last_of_algo BLOB NOT NULL,
                 -- The hash of the proof of work this client checked: the
                 -- proof itself isn't kept (multi-algo §2).
                 proof_hash BLOB NOT NULL,
                 -- The latest header at or below naming a merged RandomX
                 -- seed (multi-algo §8.2), or NULL.
                 last_merged BLOB,
                 -- Its draw seed (ADR 0114), from the work its proof's
                 -- check gave: NULL only inside the transaction storing it.
                 seed BLOB);
             -- The merged-seed state after each header naming a merged
             -- seed: what the next one's seed is checked against.
             CREATE TABLE IF NOT EXISTS seed_states (
                 hash BLOB PRIMARY KEY, state BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS active (
                 height INTEGER PRIMARY KEY, hash BLOB NOT NULL);
             -- Lookups by hash (is this block on the best chain?).
             CREATE INDEX IF NOT EXISTS active_by_hash ON active (hash);
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY, value BLOB NOT NULL);
             -- Blocks downloaded for the wallet, and their transactions:
             -- kept across restarts, because whether such a block is later
             -- cancelled by vote, or its payments are listed as waiting
             -- again, matters to the wallet (ADR 0034).
             CREATE TABLE IF NOT EXISTS downloaded (hash BLOB PRIMARY KEY);
             -- Which downloaded block held which transaction. A transaction
             -- counts as confirmed only while such a block is on the best
             -- chain and not cancelled: one sent back to the queue by a
             -- reorganisation or a cancelling vote is waiting again.
             CREATE TABLE IF NOT EXISTS contained (
                 txid BLOB NOT NULL, block BLOB NOT NULL,
                 PRIMARY KEY (txid, block));
             -- The first version (L2) kept txids alone, which could not
             -- tell when a block stopped counting. Never released.
             DROP TABLE IF EXISTS confirmed;
             -- Downloaded blocks whose cancellation by vote was the nodes'
             -- word, not checked, and that word: the wallet flags their
             -- payments, and must keep doing so after a restart. The verdict
             -- came from the votes `child` carried, so it holds only while
             -- that child is on the best chain.
             CREATE TABLE IF NOT EXISTS uncertain (
                 hash BLOB PRIMARY KEY, child BLOB NOT NULL,
                 cancelled INTEGER NOT NULL);
             -- The key each node named in Settings proved on its first
             -- encrypted connection (ADR 0043): it is used only while it
             -- shows the same one. Public keys, nothing secret.
             CREATE TABLE IF NOT EXISTS node_keys (
                 address TEXT PRIMARY KEY, key BLOB NOT NULL);
             -- header-v4 §4. Each block's votes and stake changes, proven
             -- against its header (B5's tail proof), on any branch.
             CREATE TABLE IF NOT EXISTS tails (
                 hash BLOB PRIMARY KEY, height INTEGER NOT NULL,
                 tail BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS tails_by_height ON tails (height);
             -- What the client holds for each voter period's first block,
             -- on any branch: the root, every unspent stake, the drawn set,
             -- who sits out.
             CREATE TABLE IF NOT EXISTS periods (
                 hash BLOB PRIMARY KEY, height INTEGER NOT NULL,
                 state BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS periods_by_height ON periods (height);
             -- What the votes each block carries say about its parent,
             -- as the client checked them itself (header-v4 §4.2, §4.3),
             -- keyed by the carrying block, on any branch.
             CREATE TABLE IF NOT EXISTS vote_checks (
                 child BLOB PRIMARY KEY, height INTEGER NOT NULL,
                 outcome INTEGER NOT NULL);
             -- Headers proven wrong (a block carrying invalid votes, or a
             -- period whose stake changes break a rule): no branch through
             -- one is ever followed (header-v4 §4.4).
             CREATE TABLE IF NOT EXISTS invalid (hash BLOB PRIMARY KEY);
             -- Headers with no child yet: the tips of every branch known.
             CREATE TABLE IF NOT EXISTS tips (hash BLOB PRIMARY KEY);
             CREATE INDEX IF NOT EXISTS headers_by_work ON headers (work);
             -- What became of deriving a period's root, where it didn't
             -- match (header-v4 §4.4): 2, a proven rule broken (the branch
             -- is invalid); 3, a root that differs with every proof
             -- present (the branch is never followed). Keyed by the
             -- period's first block, on any branch.
             -- Each with the client version that recorded it: a newer
             -- version, which may know the rule that made a root differ,
             -- derives the period again.
             CREATE TABLE IF NOT EXISTS derivations (
                 hash BLOB PRIMARY KEY, height INTEGER NOT NULL,
                 status INTEGER NOT NULL, detail TEXT NOT NULL,
                 version TEXT NOT NULL);
             -- Kept per period start, which can't tell forks inside a
             -- period apart: absence is recomputed from proven tails.
             DROP TABLE IF EXISTS attendance;",
        )?;
        let genesis_block = params.genesis_block();
        let genesis = genesis_block.header;
        // Format 4 on every network: its id is its commitment (ADR 0114).
        let genesis_hash = genesis_block.id();
        let format: Option<Vec<u8>> = db
            .query_row("SELECT value FROM meta WHERE key = 'format'", [], |row| {
                row.get(0)
            })
            .optional()?;
        let stored: Option<Vec<u8>> = db
            .query_row("SELECT value FROM meta WHERE key = 'genesis'", [], |row| {
                row.get(0)
            })
            .optional()?;
        match stored {
            Some(hash) if hash != genesis_hash.0 => return Err(LightError::WrongNetwork),
            // An existing store without this version's format: its stored
            // work may follow older rules (ADR 0036).
            Some(_) if format.as_deref() != Some(&STORE_FORMAT.to_le_bytes()[..]) => {
                return Err(LightError::Outdated)
            }
            Some(_) => {}
            None => {
                db.execute(
                    "INSERT INTO meta (key, value) VALUES ('format', ?1)",
                    params![STORE_FORMAT.to_le_bytes().to_vec()],
                )?;
                db.execute(
                    "INSERT INTO meta (key, value) VALUES ('genesis', ?1)",
                    params![genesis_hash.0.to_vec()],
                )?;
                db.execute(
                    "INSERT INTO headers (hash, height, header, work, last_of_algo, proof_hash, seed)
                     VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        genesis_hash.0.to_vec(),
                        genesis.to_bytes(),
                        work_bytes(U512::from(block_work(genesis.bits))),
                        // Genesis counts as no algorithm's block.
                        last_of_algo_bytes(&[None; ALGOS]),
                        genesis_block.pow_proof.digest().0.to_vec(),
                        // Format 4: its commitment, whatever the work.
                        draw_seed(&genesis, &Hash256::ZERO).as_hash().0.to_vec()
                    ],
                )?;
                db.execute(
                    "INSERT INTO active (height, hash) VALUES (0, ?1)",
                    params![genesis_hash.0.to_vec()],
                )?;
                db.execute(
                    "INSERT INTO meta (key, value) VALUES ('best', ?1)",
                    params![genesis_hash.0.to_vec()],
                )?;
                db.execute(
                    "INSERT INTO tips (hash) VALUES (?1)",
                    params![genesis_hash.0.to_vec()],
                )?;
                // The starting point (header-v4 §4.1): genesis, where every
                // set is empty, until a release sets a checkpoint.
                db.execute(
                    "INSERT INTO periods (hash, height, state) VALUES (?1, 0, ?2)",
                    params![genesis_hash.0.to_vec(), PeriodState::empty().to_bytes()],
                )?;
            }
        }
        Ok(HeaderChain {
            on_hold: BTreeSet::new(),
            pending: None,
            db,
            params,
            // One RandomX cache at a time (multi-algo §8.4, option A):
            // 256 MB at most. Headers come in height order, and the native
            // seed changes once per 2,048 blocks, so it is rarely rebuilt.
            pow: PowCache::with_capacity(1, 2),
        })
    }

    pub fn params(&self) -> &'static Params {
        self.params
    }

    /// The key pinned for the node at `address` (ADR 0043), if any.
    pub fn node_key(&self, address: &str) -> Result<Option<[u8; 32]>, LightError> {
        let key: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT key FROM node_keys WHERE address = ?1",
                params![address],
                |row| row.get(0),
            )
            .optional()?;
        key.map(|k| {
            k.try_into()
                .map_err(|_| LightError::Corrupt("damaged node key".into()))
        })
        .transpose()
    }

    /// Pins `key` for the node at `address`, replacing any pin it had.
    pub fn pin_node_key(&self, address: &str, key: &[u8; 32]) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO node_keys (address, key) VALUES (?1, ?2)",
            params![address, key.to_vec()],
        )?;
        Ok(())
    }

    /// Forgets the pins of every node but those at `keep`.
    pub fn keep_node_keys(&self, keep: &[String]) -> Result<(), LightError> {
        let pinned: Vec<String> = {
            let mut stmt = self.db.prepare("SELECT address FROM node_keys")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        for address in pinned.iter().filter(|a| !keep.contains(a)) {
            self.forget_node_key(address)?;
        }
        Ok(())
    }

    /// Forgets the pin of the node at `address`: its next key is pinned.
    pub fn forget_node_key(&self, address: &str) -> Result<(), LightError> {
        self.db
            .execute("DELETE FROM node_keys WHERE address = ?1", params![address])?;
        Ok(())
    }

    /// Height and hash of the best header.
    pub fn tip(&self) -> Result<(u64, Hash256), LightError> {
        tip_in(&self.db)
    }

    /// The best chain's header hash at `height`.
    pub fn hash_at(&self, height: u64) -> Result<Option<Hash256>, LightError> {
        hash_at_in(&self.db, height)
    }

    /// A stored header, on any branch.
    pub fn header(&self, hash: &Hash256) -> Result<Option<BlockHeader>, LightError> {
        Ok(entry_in(&self.db, hash)?.map(|e| e.header))
    }

    /// A stored header with its proof's digest, which its id covers.
    pub fn digested_header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, LightError> {
        Ok(entry_in(&self.db, hash)?.map(|e| DigestedHeader {
            header: e.header,
            proof_digest: e.proof_digest,
        }))
    }

    /// The draw seed of a stored header (ADR 0114), on any branch: what
    /// its committee and its finality shuffles are drawn with.
    pub fn seed(&self, hash: &Hash256) -> Result<Option<DrawSeed>, LightError> {
        entry_in(&self.db, hash)?
            .map(|e| {
                e.seed
                    .map(DrawSeed::from_stored)
                    .ok_or_else(|| LightError::Corrupt("a stored header has no draw seed".into()))
            })
            .transpose()
    }

    /// Height of a stored header, on any branch.
    pub fn height_of(&self, hash: &Hash256) -> Result<Option<u64>, LightError> {
        Ok(entry_in(&self.db, hash)?.map(|e| e.height))
    }

    /// Whether `hash` is on the best chain.
    pub fn is_active(&self, hash: &Hash256) -> Result<bool, LightError> {
        Ok(match self.height_of(hash)? {
            Some(height) => self.hash_at(height)? == Some(*hash),
            None => false,
        })
    }

    /// Records a block downloaded for the wallet, and its transactions.
    pub fn mark_downloaded(&self, block: &Hash256, txids: &[Hash256]) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR IGNORE INTO downloaded (hash) VALUES (?1)",
            params![block.0.to_vec()],
        )?;
        for txid in txids {
            self.db.execute(
                "INSERT OR IGNORE INTO contained (txid, block) VALUES (?1, ?2)",
                params![txid.0.to_vec(), block.0.to_vec()],
            )?;
        }
        Ok(())
    }

    /// Whether the wallet downloaded this block (in any session).
    pub fn was_downloaded(&self, block: &Hash256) -> Result<bool, LightError> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM downloaded WHERE hash = ?1",
                params![block.0.to_vec()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Records a block whose cancellation was taken on the nodes' word,
    /// the child whose votes raised the question, and what the nodes said
    /// (the latest answer replaces an earlier one).
    pub fn mark_uncertain(
        &self,
        block: &Hash256,
        child: &Hash256,
        cancelled: bool,
    ) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO uncertain (hash, child, cancelled) VALUES (?1, ?2, ?3)",
            params![block.0.to_vec(), child.0.to_vec(), cancelled],
        )?;
        Ok(())
    }

    /// The uncertain blocks on the best chain, as (height, hash), lowest
    /// first: those whose questioned child is on it too. A block left by a
    /// reorganisation, or whose child was replaced, is no longer listed,
    /// but is listed again if the chain returns.
    pub fn uncertain_blocks(&self) -> Result<Vec<(u64, Hash256)>, LightError> {
        let mut query = self.db.prepare(
            "SELECT active.height, active.hash FROM uncertain
             JOIN active ON active.hash = uncertain.hash
             JOIN active AS kid ON kid.hash = uncertain.child
             ORDER BY active.height",
        )?;
        let rows = query.query_map([], |row| {
            Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (height, hash) = row?;
            found.push((height, hash_from(hash)?));
        }
        Ok(found)
    }

    /// Whether a transaction is in a block downloaded for the wallet that
    /// is on the best chain and not cancelled: such a transaction is
    /// confirmed, whatever a node's queue says.
    pub fn is_confirmed_tx(&self, txid: &Hash256) -> Result<bool, LightError> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM contained
                 JOIN active ON active.hash = contained.block
                 WHERE contained.txid = ?1
                   AND contained.block NOT IN
                       (SELECT uncertain.hash FROM uncertain
                        JOIN active AS kid ON kid.hash = uncertain.child
                        WHERE uncertain.cancelled = 1)
                   -- Cancelled by its child's votes, as the client checked
                   -- them itself (header-v4 §4.2): 2 is Outcome::Rejected's
                   -- code (votes.rs).
                   AND NOT EXISTS
                       (SELECT 1 FROM vote_checks
                        JOIN active AS kid ON kid.hash = vote_checks.child
                        WHERE kid.height = active.height + 1
                          AND vote_checks.outcome = 2)
                 LIMIT 1",
                params![txid.0.to_vec()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Hashes that let a node find where its chain and ours part: the last
    /// ten, then exponentially sparser, always ending at genesis.
    pub fn locator(&self) -> Result<Vec<Hash256>, LightError> {
        let (mut height, _) = self.tip()?;
        let mut out = Vec::new();
        // The most-work header first, with its recent ancestors: the
        // client follows only what it has checked, so the best known
        // headers can run ahead of the followed chain, and a node must not
        // be asked again for those.
        // A fork being weighed first: its tip, so a node sends what comes
        // after it.
        if let Some(pending) = &self.pending {
            out.push(pending.walk.tip_id());
        }
        let mut cursor = self.best()?;
        while out.len() < 10 && !self.is_active(&cursor)? {
            out.push(cursor);
            match self.header(&cursor)? {
                Some(header) => cursor = header.prev_hash,
                None => break,
            }
        }
        let mut step = 1u64;
        loop {
            if let Some(hash) = self.hash_at(height)? {
                out.push(hash);
            }
            if height == 0 || out.len() >= MAX_LOCATOR - 1 {
                break;
            }
            if out.len() >= 10 {
                step = step.saturating_mul(2);
            }
            height = height.saturating_sub(step);
        }
        if out.last() != self.hash_at(0)?.as_ref() {
            if let Some(genesis) = self.hash_at(0)? {
                out.push(genesis);
            }
        }
        Ok(out)
    }

    /// Checks and stores consecutive `headers` (each the child of the one
    /// before; the first a child of a stored header), and switches the best
    /// chain if they make a heavier one: all in one transaction.
    ///
    /// All or nothing: one bad header and none of the batch is kept, so a
    /// node that sends one can simply be dropped.
    /// Stores a block's proven tail. The caller has checked it against the
    /// block's header.
    pub fn store_tail(
        &self,
        hash: &Hash256,
        height: u64,
        tail: &ProvenTail,
    ) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO tails (hash, height, tail) VALUES (?1, ?2, ?3)",
            params![hash.0.to_vec(), height, tail.to_bytes()],
        )?;
        Ok(())
    }

    pub fn tail(&self, hash: &Hash256) -> Result<Option<ProvenTail>, LightError> {
        let bytes: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT tail FROM tails WHERE hash = ?1",
                params![hash.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        bytes
            .map(|b| ProvenTail::from_bytes(&b).map_err(|e| LightError::Corrupt(e.to_string())))
            .transpose()
    }

    /// Up to `limit` blocks of the best chain, lowest first, from `from`
    /// up, whose tail isn't held yet.
    pub fn missing_tails(
        &self,
        from: u64,
        limit: usize,
    ) -> Result<Vec<(u64, Hash256)>, LightError> {
        let mut statement = self.db.prepare(
            "SELECT active.height, active.hash FROM active
             LEFT JOIN tails ON tails.hash = active.hash
             WHERE active.height >= ?1 AND tails.hash IS NULL
             ORDER BY active.height LIMIT ?2",
        )?;
        let rows = statement.query_map(params![from, limit as u64], |row| {
            Ok((row.get::<_, u64>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        rows.map(|row| {
            let (height, hash) = row?;
            Ok((height, hash_from(hash)?))
        })
        .collect()
    }

    /// Stores what the client holds for the period starting at `hash`.
    pub fn store_period(
        &self,
        hash: &Hash256,
        height: u64,
        state: &PeriodState,
    ) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO periods (hash, height, state) VALUES (?1, ?2, ?3)",
            params![hash.0.to_vec(), height, state.to_bytes()],
        )?;
        Ok(())
    }

    pub fn period(&self, hash: &Hash256) -> Result<Option<PeriodState>, LightError> {
        let bytes: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT state FROM periods WHERE hash = ?1",
                params![hash.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        bytes
            .map(|b| PeriodState::from_bytes(&b).map_err(|e| LightError::Corrupt(e.to_string())))
            .transpose()
    }

    fn set_meta_height(&self, key: &str, height: u64) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![key, height.to_le_bytes().to_vec()],
        )?;
        Ok(())
    }

    fn meta_height(&self, key: &str) -> Result<Option<u64>, LightError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|v| {
                <[u8; 8]>::try_from(v.as_slice())
                    .map(u64::from_le_bytes)
                    .map_err(|_| LightError::Corrupt(format!("bad {key}")))
            })
            .transpose()
    }

    /// Records that the client started from the assumed checkpoint at
    /// `height` rather than from genesis (header-v4 §4.1).
    pub fn set_started_from(&self, height: u64) -> Result<(), LightError> {
        self.set_meta_height("started_from", height)
    }

    /// The checkpoint height the client started from, if not genesis.
    pub fn started_from(&self) -> Result<Option<u64>, LightError> {
        self.meta_height("started_from")
    }

    /// Records that the chain from `height` up was followed while the
    /// client was stale and too few independent nodes agreed (header-v4
    /// §4.5): proof of work only, until a release checkpoint covers it.
    pub fn set_work_only_from(&self, height: u64) -> Result<(), LightError> {
        if self.work_only_from()?.is_none_or(|h| height < h) {
            self.set_meta_height("work_only_from", height)?;
        }
        Ok(())
    }

    pub fn work_only_from(&self) -> Result<Option<u64>, LightError> {
        self.meta_height("work_only_from")
    }

    /// Records that deriving the period starting at `hash` didn't match:
    /// [`DERIVATION_INVALID`] or [`DERIVATION_MISMATCH`].
    pub fn store_derivation(
        &self,
        hash: &Hash256,
        height: u64,
        status: u8,
        detail: &str,
    ) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO derivations (hash, height, status, detail, version)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                hash.0.to_vec(),
                height,
                status,
                detail,
                env!("CARGO_PKG_VERSION")
            ],
        )?;
        Ok(())
    }

    /// Forgets what deriving the period starting at `hash` came to, so it
    /// is derived again.
    pub fn clear_derivation(&self, hash: &Hash256) -> Result<(), LightError> {
        self.db.execute(
            "DELETE FROM derivations WHERE hash = ?1",
            params![hash.0.to_vec()],
        )?;
        Ok(())
    }

    /// What deriving the period starting at `hash` came to, if it didn't
    /// match.
    pub fn derivation(&self, hash: &Hash256) -> Result<Option<(u8, String)>, LightError> {
        Ok(self
            .db
            .query_row(
                "SELECT status, detail FROM derivations WHERE hash = ?1 AND version = ?2",
                params![hash.0.to_vec(), env!("CARGO_PKG_VERSION")],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    /// Records what the votes `child` (at `height`) carries say about its
    /// parent.
    pub fn store_vote_check(
        &self,
        child: &Hash256,
        height: u64,
        outcome: Outcome,
    ) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR REPLACE INTO vote_checks (child, height, outcome) VALUES (?1, ?2, ?3)",
            params![child.0.to_vec(), height, outcome.code()],
        )?;
        Ok(())
    }

    /// The checked outcome of the votes `child` carries, if checked yet.
    pub fn vote_check(&self, child: &Hash256) -> Result<Option<Outcome>, LightError> {
        let code: Option<u8> = self
            .db
            .query_row(
                "SELECT outcome FROM vote_checks WHERE child = ?1",
                params![child.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        code.map(|c| {
            Outcome::from_code(c).ok_or_else(|| LightError::Corrupt("unknown vote check".into()))
        })
        .transpose()
    }

    /// Forgets proven tails and vote checks below `height`, on
    /// every branch, and period states from more than a period before
    /// `height`'s period: a block's votes are governed by the state fixed
    /// a period before its own (spec §4.6), and deriving a period starts
    /// from the one before it (header-v4 §4.4).
    pub fn prune_below(&self, height: u64) -> Result<(), LightError> {
        self.db
            .execute("DELETE FROM tails WHERE height < ?1", params![height])?;
        // A cancellation is kept whatever its age: whether a downloaded
        // block's payments count depends on it (is_confirmed_tx), and a
        // block followed without one stood.
        self.db.execute(
            "DELETE FROM vote_checks WHERE height < ?1 AND outcome != 2",
            params![height],
        )?;
        let vp = self.params.voter_period;
        let keep_periods = (height - height % vp).saturating_sub(vp);
        self.db.execute(
            "DELETE FROM periods WHERE height < ?1",
            params![keep_periods],
        )?;
        Ok(())
    }

    /// Takes headers a node sent (ADR 0074): those that extend the best
    /// header are checked in full and stored at once; a fork off it is
    /// weighed first (every rule but the proof, and its work) and held,
    /// across replies, until it would beat the best header; only then are
    /// its proofs checked and its headers stored. A fork that never does
    /// costs no proof check.
    pub fn accept(&mut self, headers: &[ProvenHeader], now: u64) -> Result<Accepted, LightError> {
        let Some(first) = headers.first().map(|h| h.header) else {
            return Ok(Accepted::default());
        };
        // The next headers of the fork being weighed.
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.walk.tip_id() == first.prev_hash)
        {
            return self.weigh(headers, now);
        }
        let best = self.best()?;
        if first.prev_hash == best || entry_in(&self.db, &first.prev_hash)?.is_none() {
            // Extending the best header (or an orphan, refused inside).
            self.pending = None;
            return self.accept_now(headers, now);
        }
        // A fork off a header we have: weigh it first.
        let fork = entry_in(&self.db, &first.prev_hash)?
            .ok_or_else(|| LightError::Corrupt("a header went missing".into()))?;
        let walk = keystead_consensus::branch::BranchCheck::new(
            fork.header,
            fork.id,
            fork.height,
            ancestry_in(&self.db, &first.prev_hash)?,
            ancestors_in(&self.db, &first.prev_hash, MEDIAN_TIME_SPAN)?,
        );
        self.pending = Some(Pending {
            walk,
            fork_work: fork.work,
            headers: Vec::new(),
            bytes: 0,
        });
        self.weigh(headers, now)
    }

    /// Adds headers to the fork being weighed; takes it (proofs checked,
    /// stored) once it would beat the best header.
    fn weigh(&mut self, headers: &[ProvenHeader], now: u64) -> Result<Accepted, LightError> {
        let params = self.params;
        let Some(mut pending) = self.pending.take() else {
            return Ok(Accepted::default());
        };
        let fork_hash = pending_fork_hash(&pending);
        for proven in headers {
            let seed_below = |h: u64| branch_hash_at(&self.db, &fork_hash, h).ok();
            match pending.walk.push(
                &proven.header,
                &proven.proof.digest(),
                now,
                params,
                &seed_below,
            ) {
                Ok(_) => {}
                Err(BlockError::TimeTooNew) => {
                    return Err(LightError::Network(
                        "a new block is ahead of this computer's clock; check the time".into(),
                    ))
                }
                Err(BlockError::PowEngine(e)) => return Err(LightError::Resource(e)),
                Err(e) => return Err(LightError::Invalid(e.to_string())),
            }
            pending.bytes += keystead_common::Encode::to_bytes(proven).len();
            pending.headers.push(proven.clone());
            if pending.headers.len() > MAX_PENDING_HEADERS || pending.bytes > MAX_PENDING_BYTES {
                return Err(LightError::Network(
                    "a fork too long to weigh; trying other nodes".into(),
                ));
            }
        }
        let best = entry_in(&self.db, &self.best()?)?
            .ok_or_else(|| LightError::Corrupt("the best header went missing".into()))?;
        let work = pending.fork_work + pending.walk.work();
        let height = pending.walk.tip().1;
        let beats = work > best.work || (work == best.work && height > best.height);
        if beats {
            // Its proofs now, and stored.
            let all = std::mem::take(&mut pending.headers);
            return self.accept_now(&all, now);
        }
        let weighed = pending.headers.len();
        self.pending = Some(pending);
        Ok(Accepted {
            weighed,
            ..Accepted::default()
        })
    }

    /// Forgets a fork being weighed (a sync ended without it beating the
    /// best header).
    pub fn drop_pending(&mut self) {
        self.pending = None;
    }

    /// Checks headers in full (proofs included) and stores them.
    fn accept_now(&mut self, headers: &[ProvenHeader], now: u64) -> Result<Accepted, LightError> {
        let Some(first) = headers.first().map(|h| &h.header) else {
            return Ok(Accepted::default());
        };
        let params = self.params;
        let tx = self.db.transaction()?;
        let Some(mut parent) = entry_in(&tx, &first.prev_hash)? else {
            return Err(LightError::Orphan);
        };
        // Kept rolling through the batch rather than re-read per header:
        // the last 11 ancestors for the median time, and the per-algorithm
        // ancestry, updated exactly as a re-read would give.
        let mut recent = ancestors_in(&tx, &first.prev_hash, MEDIAN_TIME_SPAN)?;
        let mut ancestry = ancestry_in(&tx, &first.prev_hash)?;
        // RandomX seeds by height for this batch (multi-algo §8.1).
        let mut seeds: std::collections::BTreeMap<u64, Hash256> = std::collections::BTreeMap::new();
        // Every other check runs in order; RandomX proofs are checked after,
        // grouped by seed (multi-algo §8.4 A).
        let mut engines = Deferred {
            cache: &mut self.pow,
            randomx: Vec::new(),
            current: (*first, Hash256::ZERO),
        };
        let mut added = 0;
        let mut last = None;
        for ProvenHeader { header, proof } in headers {
            let proof_digest = proof.digest();
            let hash = keystead_consensus::block::block_id(header, &proof_digest);
            engines.current = (*header, hash);
            if header.prev_hash != parent.id {
                return Err(LightError::Invalid(
                    "headers do not follow one another".into(),
                ));
            }
            let entry = match entry_in(&tx, &hash)? {
                // Already checked and stored: carry on from it.
                Some(known) => known,
                None => {
                    let height = parent.height + 1;
                    let target = seed_height(height);
                    let native_seed = match seeds.get(&target) {
                        Some(seed) => *seed,
                        None => {
                            let seed = branch_hash_at(&tx, &parent.id, target)?;
                            seeds.insert(target, seed);
                            seed
                        }
                    };
                    let context = HeaderContext {
                        recent: &recent,
                        ancestry: &ancestry,
                        native_seed,
                    };
                    let work = check_header(
                        header,
                        proof,
                        &parent.id,
                        &context,
                        &mut engines,
                        now,
                        params,
                    )?;
                    // Its draw seed (ADR 0114): now, or once its deferred
                    // RandomX check has run, at the batch's end.
                    let seed = match work {
                        Some(work) => Some(*draw_seed(header, &work).as_hash()),
                        None if engines.randomx.last().is_some_and(|d| d.4 == hash) => None,
                        None => {
                            return Err(LightError::Resource(
                                "a proof check gave no work output".into(),
                            ))
                        }
                    };
                    // Every header of a voter period carries the root fixed
                    // at its first block (header-v4 §4.4): only a period's
                    // first block may change it.
                    let height = parent.height + 1;
                    if !height.is_multiple_of(params.voter_period)
                        && header.stake_root != parent.header.stake_root
                    {
                        return Err(LightError::Invalid(
                            "a header's stake root differs from its period's".into(),
                        ));
                    }
                    let added_work =
                        header_work(header, &parent.header, parent.height, &ancestry, params)
                            .map_err(|e| LightError::Invalid(e.to_string()))?;
                    let work = parent
                        .work
                        .checked_add(U512::from(added_work))
                        .ok_or_else(|| LightError::Invalid("chain work overflows".into()))?;
                    let mut last_of_algo = parent.last_of_algo;
                    last_of_algo[usize::from(header.algo)] = Some(hash);
                    // A RandomX header naming a seed other than the native
                    // one names a merged seed: its state is kept, as the
                    // node keeps it.
                    let last_merged = if header.algo == RANDOMX && header.extra != native_seed {
                        let (state, _) = ancestry
                            .seeds
                            .apply(&header.extra, height)
                            .map_err(|e| LightError::Invalid(e.to_string()))?;
                        tx.execute(
                            "INSERT OR REPLACE INTO seed_states (hash, state) VALUES (?1, ?2)",
                            params![hash.0.to_vec(), state.to_bytes()],
                        )?;
                        Some(hash)
                    } else {
                        parent.last_merged
                    };
                    tx.execute(
                        "INSERT INTO headers (hash, height, header, work, last_of_algo, proof_hash, last_merged, seed)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            hash.0.to_vec(),
                            height,
                            header.to_bytes(),
                            work_bytes(work),
                            last_of_algo_bytes(&last_of_algo),
                            proof_digest.0.to_vec(),
                            last_merged.map(|h| h.0.to_vec()),
                            seed.map(|s| s.0.to_vec())
                        ],
                    )?;
                    tx.execute(
                        "DELETE FROM tips WHERE hash = ?1",
                        params![header.prev_hash.0.to_vec()],
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO tips (hash) VALUES (?1)",
                        params![hash.0.to_vec()],
                    )?;
                    added += 1;
                    Entry {
                        id: hash,
                        header: *header,
                        proof_digest,
                        seed,
                        height,
                        work,
                        last_of_algo,
                        last_merged,
                    }
                }
            };
            recent.push(HeaderInfo::from(header));
            if recent.len() > MEDIAN_TIME_SPAN {
                recent.remove(0);
            }
            // The next header's ancestry: this one appended.
            seeds.insert(entry.height, hash);
            ancestry.height = entry.height + 1;
            ancestry.window.push(header.algo);
            if ancestry.window.len() > CAP_WINDOW {
                ancestry.window.remove(0);
            }
            let history = &mut ancestry.algos[usize::from(header.algo)];
            history.samples.push(HeaderInfo::from(header));
            if history.samples.len() > REFERENCE_WINDOW {
                history.samples.remove(0);
            }
            history.last_height = Some(entry.height);
            if entry.last_merged == Some(hash) {
                ancestry.seeds = merged_seeds_in(&tx, &entry)?;
            }
            last = Some(hash);
            parent = entry;
        }
        // The deferred checks, then the seeds they give, before the batch
        // is committed: no stored header is ever without one.
        for (id, seed) in engines.check_randomx()? {
            tx.execute(
                "UPDATE headers SET seed = ?1 WHERE hash = ?2",
                params![seed.as_hash().0.to_vec(), id.0.to_vec()],
            )?;
        }
        let mut result = Accepted {
            added,
            ..Accepted::default()
        };
        // The most-work header (spec §4.4): more work, then more blocks; on
        // an exact tie the one already known stays. It is followed only
        // once checked (header-v4 §4.4), by the source.
        let best_hash = best_in(&tx)?;
        let best = entry_in(&tx, &best_hash)?
            .ok_or_else(|| LightError::Corrupt("the best header is missing".into()))?;
        if let Some(last) = last {
            // A branch through a header proven wrong is never the best one,
            // however much work it has: a lighter honest fork must still be
            // able to beat what's left (ADR 0126, review M1).
            if (parent.work, parent.height) > (best.work, best.height)
                && !through_invalid_in(&tx, &last, fork_in(&tx, &best_hash, &last)?, &self.on_hold)?
            {
                result.tip_changed = true;
                let fork = fork_in(&tx, &best_hash, &last)?;
                result.fork_height = (fork < best.height).then_some(fork);
                tx.execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES ('best', ?1)",
                    params![last.0.to_vec()],
                )?;
            }
        }
        tx.commit()?;
        Ok(result)
    }

    /// Makes the branch ending at `tip` the chain the client follows (the
    /// wallet's chain). Returns the height of the last block it shares with
    /// the chain followed before, when blocks of that one were replaced.
    pub fn follow(&mut self, tip: &Hash256) -> Result<Option<u64>, LightError> {
        // A chain with less work than this release expects isn't the
        // network's, whatever the nodes say (ADR 0072): keep syncing.
        if let Some(entry) = entry_in(&self.db, tip)? {
            if entry.work < self.params.min_chain_work {
                return Err(LightError::Network(
                    "the chain the nodes sent has less work than this release expects; \
                     still syncing"
                        .into(),
                ));
            }
        }
        let tx = self.db.transaction()?;
        let fork = activate_in(&tx, tip)?;
        tx.commit()?;
        Ok(fork)
    }

    /// The most-work header known, followed or not.
    pub fn best(&self) -> Result<Hash256, LightError> {
        best_in(&self.db)
    }

    /// Up to `limit` branch tips (headers with no child yet), most work
    /// first.
    pub fn tips(&self, limit: usize) -> Result<Vec<Hash256>, LightError> {
        let mut statement = self.db.prepare(
            "SELECT headers.hash FROM tips JOIN headers ON headers.hash = tips.hash
             ORDER BY headers.work DESC, headers.height DESC LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as u64], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|row| hash_from(row?)).collect()
    }

    /// A header's height and chain work.
    pub fn work(&self, hash: &Hash256) -> Result<Option<(u64, U512)>, LightError> {
        Ok(entry_in(&self.db, hash)?.map(|e| (e.height, e.work)))
    }

    /// Records a header proven wrong: no branch through it is followed. If
    /// the most-work header was on such a branch, the followed tip becomes
    /// the best header again, so other forks are weighed against it rather
    /// than against the wrong branch's work (ADR 0126, review M1).
    pub fn mark_invalid(&self, hash: &Hash256) -> Result<(), LightError> {
        self.db.execute(
            "INSERT OR IGNORE INTO invalid (hash) VALUES (?1)",
            params![hash.0.to_vec()],
        )?;
        self.reset_best_if_through(hash)
    }

    /// Holds block 1 `hash` out of the most-work header until its launch
    /// beacon is checked (ADR 0126, review M-A): no server sent it, so a
    /// lighter branch with a checked block 1 must be able to win.
    pub fn hold(&mut self, hash: &Hash256) -> Result<(), LightError> {
        // Already held: 'best' was reset then and can't pass through it
        // since (review L-4).
        if !self.on_hold.insert(*hash) {
            return Ok(());
        }
        self.reset_best_if_through(hash)
    }

    /// Ends a hold: block 1 `hash` was checked.
    pub fn release(&mut self, hash: &Hash256) {
        self.on_hold.remove(hash);
    }

    /// Whether block 1 `hash` is held (its beacon not checked yet).
    pub fn is_held(&self, hash: &Hash256) -> bool {
        self.on_hold.contains(hash)
    }

    /// The block 1s held, at most `limit`, to ask for again.
    pub fn held(&self, limit: usize) -> Vec<Hash256> {
        self.on_hold.iter().take(limit).copied().collect()
    }

    /// If the most-work header's branch passes through `hash` (invalid or
    /// held), the followed tip becomes the best header again.
    fn reset_best_if_through(&self, hash: &Hash256) -> Result<(), LightError> {
        let Some(marked) = entry_in(&self.db, hash)? else {
            return Ok(());
        };
        let best = best_in(&self.db)?;
        let through = {
            let mut cursor = best;
            loop {
                match entry_in(&self.db, &cursor)? {
                    Some(e) if e.height > marked.height => cursor = e.header.prev_hash,
                    Some(e) => break e.id == *hash,
                    None => break false,
                }
            }
        };
        if through {
            let (_, tip) = tip_in(&self.db)?;
            self.db.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('best', ?1)",
                params![tip.0.to_vec()],
            )?;
        }
        Ok(())
    }

    pub fn is_invalid(&self, hash: &Hash256) -> Result<bool, LightError> {
        Ok(self
            .db
            .query_row(
                "SELECT 1 FROM invalid WHERE hash = ?1",
                params![hash.0.to_vec()],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Accepts headers (with native proofs) and follows the most-work one,
    /// as the client did before header-v4 §4.4: for the header rules' own
    /// tests.
    #[cfg(test)]
    pub fn accept_and_follow(
        &mut self,
        headers: &[BlockHeader],
        now: u64,
    ) -> Result<Accepted, LightError> {
        let proven: Vec<ProvenHeader> = headers
            .iter()
            .map(|h| ProvenHeader {
                header: *h,
                proof: PowProof::Native,
            })
            .collect();
        let accepted = self.accept(&proven, now)?;
        let best = self.best()?;
        self.follow(&best)?;
        Ok(accepted)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::pow::{mine, next_bits};
    use keystead_consensus::Network;

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    /// The id of a header with a native proof (ADR 0114): what names it.
    fn id(header: &BlockHeader) -> Hash256 {
        keystead_consensus::block::block_id(header, &PowProof::Native.digest())
    }

    /// The header format these tests' headers have: regtest's from height
    /// 1, and every header they make is above genesis (ADR 0114).
    fn version() -> u32 {
        params().header_format_at(1)
    }

    /// `count` valid headers after `from` (a chain ending at a header we
    /// know), each `gap` seconds after the last. `seed` makes branches
    /// differ.
    fn extend(from: &[BlockHeader], count: usize, gap: u64, seed: u8) -> Vec<BlockHeader> {
        let parent_id = id(from.last().unwrap());
        extend_from(from, parent_id, count, gap, seed)
    }

    /// As [`extend`], after a last header named `parent_id` (one with a
    /// merged proof, whose id covers that proof).
    fn extend_from(
        from: &[BlockHeader],
        parent_id: Hash256,
        count: usize,
        gap: u64,
        seed: u8,
    ) -> Vec<BlockHeader> {
        let mut all = from.to_vec();
        let mut out = Vec::new();
        let mut prev_hash = parent_id;
        for _ in 0..count {
            let parent = *all.last().unwrap();
            let recent: Vec<HeaderInfo> = all
                .iter()
                .rev()
                .take(params().lwma_window as usize + 1)
                .rev()
                .map(HeaderInfo::from)
                .collect();
            let mut header = BlockHeader {
                version: version(),
                prev_hash,
                merkle_root: Hash256::sha256(&[seed]),
                filter_root: Hash256::ZERO,
                reserved: Hash256::ZERO,
                // Only a period's first block may change it.
                stake_root: parent.stake_root,
                algo: 0,
                extra: Hash256::ZERO,
                time: parent.time + gap,
                bits: next_bits(&recent, params()),
                nonce: 0,
            };
            mine(&mut header, params()).unwrap();
            prev_hash = id(&header);
            all.push(header);
            out.push(header);
        }
        out
    }

    fn genesis() -> BlockHeader {
        params().genesis_block().header
    }

    const NOW: u64 = u64::MAX / 2;

    /// A merged RandomX header after `parent` naming `seed`, with its
    /// Monero proof (regtest: the limit's target).
    fn merged(parent: &ProvenHeader, seed: [u8; 32], cache: &mut PowCache) -> ProvenHeader {
        use keystead_consensus::monero::{mine_monero, unique_id};
        use keystead_consensus::pow::compact_to_target;
        let parent_id = parent.id();
        let parent = &parent.header;
        let header = BlockHeader {
            version: version(),
            prev_hash: parent_id,
            merkle_root: Hash256::sha256(&seed),
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: parent.stake_root,
            algo: RANDOMX,
            extra: Hash256(seed),
            time: parent.time + 60,
            bits: params().pow_limits[usize::from(RANDOMX)],
            nonce: 0,
        };
        let target = compact_to_target(header.bits).unwrap();
        let rx = cache.randomx(&header.extra).unwrap();
        let proof =
            mine_monero(&header.commitment(), &unique_id(params().magic), rx, target).unwrap();
        ProvenHeader {
            header,
            proof: PowProof::Monero(Box::new(proof)),
        }
    }

    fn native(headers: &[BlockHeader]) -> Vec<ProvenHeader> {
        headers
            .iter()
            .map(|h| ProvenHeader {
                header: *h,
                proof: PowProof::Native,
            })
            .collect()
    }

    /// §8.4 A: a batch whose merged headers alternate between two seeds
    /// costs one RandomX cache build per seed, not one per header, with the
    /// client holding a single cache; and the seed rule applies (a third
    /// seed within G of an introduction is refused, the batch with it).
    #[test]
    fn a_batch_checks_randomx_grouped_by_seed_under_the_seed_rule() {
        let (a, b, c) = ([0xaa; 32], [0xbb; 32], [0xcc; 32]);
        let mut maker = PowCache::default();
        let mut batch = native(&extend(&[genesis()], 5, 60, 1));
        let tip = |batch: &[ProvenHeader]| batch.last().unwrap().clone();
        batch.push(merged(&tip(&batch), a, &mut maker));
        let filler = extend_from(&[tip(&batch).header], tip(&batch).id(), 129, 60, 2);
        batch.extend(native(&filler));
        batch.push(merged(&tip(&batch), b, &mut maker));
        for i in 0..6 {
            let seed = if i % 2 == 0 { a } else { b };
            batch.push(merged(&tip(&batch), seed, &mut maker));
        }
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        assert_eq!(chain.pow.randomx_builds(), 0);
        let done = chain.accept(&batch, NOW).unwrap();
        assert_eq!(done.added, batch.len());
        assert_eq!(chain.pow.randomx_builds(), 2, "one build per seed");

        // C right after B's uses: an introduction within G of B's, refused.
        let late = merged(&tip(&batch), c, &mut maker);
        assert!(matches!(
            chain.accept(std::slice::from_ref(&late), NOW),
            Err(LightError::Invalid(m)) if m.contains("§8.2")
        ));
        // And a merged header whose proof fails: the batch is refused whole.
        let mut bad = merged(&tip(&batch), a, &mut maker);
        if let PowProof::Monero(p) = &mut bad.proof {
            p.aux_count = 2;
        }
        assert!(chain.accept(&[bad], NOW).is_err());
    }

    /// ADR 0114 (review M2), "a light batch mixing RandomX blocks": a
    /// merged RandomX header's work output exists only once the batch's
    /// deferred RandomX check has run, and its seed is stored before the
    /// batch is committed. Every header of a batch mixing native and merged
    /// RandomX headers then has the seed its own work gives, not its id.
    #[test]
    fn every_header_of_a_mixed_randomx_batch_gets_the_seed_of_its_work() {
        use keystead_consensus::monero::unique_id;
        let mut maker = PowCache::default();
        let mut batch = native(&extend(&[genesis()], 3, 60, 7));
        let tip = |batch: &[ProvenHeader]| batch.last().unwrap().clone();
        batch.push(merged(&tip(&batch), [0xaa; 32], &mut maker));
        let filler = extend_from(&[tip(&batch).header], tip(&batch).id(), 2, 60, 7);
        batch.extend(native(&filler));
        // One merged seed: a second within G of it would be refused (§8.2).
        batch.push(merged(&tip(&batch), [0xaa; 32], &mut maker));
        batch.push(merged(&tip(&batch), [0xaa; 32], &mut maker));
        let after = extend_from(&[tip(&batch).header], tip(&batch).id(), 2, 60, 7);
        batch.extend(native(&after));

        let mut chain = HeaderChain::in_memory(params()).unwrap();
        assert_eq!(chain.accept(&batch, NOW).unwrap().added, batch.len());
        let mut merged_seen = 0;
        for proven in &batch {
            let header = &proven.header;
            let work = match &proven.proof {
                PowProof::Native => header.commitment(),
                PowProof::Monero(p) => {
                    merged_seen += 1;
                    let blob = p
                        .hashing_blob(&header.commitment(), &unique_id(params().magic))
                        .unwrap();
                    Hash256(maker.randomx(&header.extra).unwrap().hash(&blob))
                }
                PowProof::AuxPow(_) => unreachable!(),
            };
            let id = proven.id();
            let seed = chain
                .seed(&id)
                .unwrap()
                .expect("every stored header has a seed");
            assert_eq!(seed, draw_seed(header, &work), "{id}");
            // Format 5: the seed comes from the work, not the id.
            assert!(header.has_proof_bound_id());
            assert_ne!(seed.as_hash(), &id);
        }
        assert_eq!(merged_seen, 3);
        // Genesis (format 4): its seed is its commitment, which is its id.
        let genesis_id = id(&genesis());
        assert_eq!(
            chain.seed(&genesis_id).unwrap().map(|s| *s.as_hash()),
            Some(genesis_id)
        );
    }

    /// A chain with less work than the release's minimum isn't followed
    /// (ADR 0072); once it has that much, it is.
    #[test]
    fn a_chain_below_the_minimum_work_is_not_followed() {
        let headers = extend(&[genesis()], 20, 60, 4);
        let mut probe = HeaderChain::in_memory(params()).unwrap();
        probe.accept_and_follow(&headers, NOW).unwrap();
        let (_, work) = probe.work(&id(&headers[19])).unwrap().unwrap();
        let strict: &'static Params = Box::leak(Box::new(Params {
            min_chain_work: work + U512::one(),
            ..params().clone()
        }));
        let mut chain = HeaderChain::in_memory(strict).unwrap();
        assert!(matches!(
            chain.accept_and_follow(&headers, NOW),
            Err(LightError::Network(m)) if m.contains("less work")
        ));
        assert_eq!(chain.tip().unwrap().0, 0);
        // One more header and the chain has enough.
        let more = extend(&headers, 1, 60, 4);
        chain.accept_and_follow(&more, NOW).unwrap();
        assert_eq!(chain.tip().unwrap(), (21, id(&more[0])));
    }

    /// ADR 0074: a fork lighter than the best header is weighed without
    /// its proofs: no RandomX cache is built and nothing is stored. Grown
    /// heavier, it's checked in full and stored.
    #[test]
    fn a_lighter_fork_costs_no_proof_checks_until_it_would_win() {
        let mut maker = PowCache::default();
        let main = extend(&[genesis()], 20, 60, 5);
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&main, NOW).unwrap();
        let builds = chain.pow.randomx_builds();
        // A fork from 10: native headers and merged RandomX ones (a fresh
        // merged seed), 6 in all, lighter than the 10 it would replace.
        let fork_at = &main[9];
        let mut fork: Vec<ProvenHeader> = Vec::new();
        let mut tip = native(&[*fork_at]).remove(0);
        for i in 0..6 {
            let next = if i % 2 == 1 {
                merged(&tip, [0x77; 32], &mut maker)
            } else {
                let h = extend_from(&[tip.header], tip.id(), 1, 60, 6)[0];
                ProvenHeader {
                    header: h,
                    proof: PowProof::Native,
                }
            };
            tip = next.clone();
            fork.push(next);
        }
        let done = chain.accept(&fork, NOW).unwrap();
        assert_eq!((done.added, done.weighed), (0, 6));
        assert_eq!(chain.pow.randomx_builds(), builds, "no RandomX cache built");
        assert!(chain.header(&fork[5].id()).unwrap().is_none());
        // Grown past the main chain: checked in full, stored.
        let more: Vec<ProvenHeader> = extend_from(&[tip.header], tip.id(), 6, 60, 6)
            .into_iter()
            .map(|header| ProvenHeader {
                header,
                proof: PowProof::Native,
            })
            .collect();
        let done = chain.accept(&more, NOW).unwrap();
        assert_eq!((done.added, done.weighed), (12, 0));
        assert!(
            chain.pow.randomx_builds() > builds,
            "the merged proofs were checked"
        );
        assert!(chain.header(&fork[5].id()).unwrap().is_some());
    }

    /// The deferred RandomX check itself (review M4): a well-formed Monero
    /// proof whose work falls short, after valid headers in the same batch,
    /// refuses the whole batch as the node's fault, and nothing is stored.
    #[test]
    fn a_batch_with_a_short_randomx_proof_is_refused_whole() {
        use keystead_consensus::monero::unique_id;
        use keystead_consensus::pow::compact_to_target;
        let mut maker = PowCache::default();
        let mut batch = native(&extend(&[genesis()], 5, 60, 3));
        let mut short = merged(batch.last().unwrap(), [0xaa; 32], &mut maker);
        let target = compact_to_target(short.header.bits).unwrap();
        let chain_id = unique_id(params().magic);
        let leaf = short.header.commitment();
        let PowProof::Monero(p) = &mut short.proof else {
            unreachable!()
        };
        // Move the Monero nonce until the work falls short of the target.
        let rx = maker.randomx(&Hash256([0xaa; 32])).unwrap();
        while p.check(&leaf, &chain_id, rx, target).is_ok() {
            p.monero_header[40] = p.monero_header[40].wrapping_add(1);
        }
        batch.push(short);
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        match chain.accept(&batch, NOW) {
            Err(LightError::Invalid(m)) => assert!(m.contains("doesn't meet"), "{m}"),
            other => panic!("{other:?}"),
        }
        // None of the batch was kept, the valid headers included.
        assert_eq!(chain.best().unwrap(), id(&genesis()));
        assert!(entry_in(&chain.db, &batch[0].id()).unwrap().is_none());
    }

    #[test]
    fn follows_a_valid_chain_and_finds_its_way_back() {
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        let headers = extend(&[genesis()], 50, 60, 1);
        let done = chain.accept_and_follow(&headers, NOW).unwrap();
        assert_eq!(
            (done.added, done.tip_changed, done.fork_height),
            (50, true, None)
        );
        assert_eq!(chain.tip().unwrap(), (50, id(&headers[49])));
        assert_eq!(chain.hash_at(17).unwrap(), Some(id(&headers[16])));
        assert!(chain.is_active(&id(&headers[16])).unwrap());
        // The same headers again add nothing.
        let again = chain.accept_and_follow(&headers, NOW).unwrap();
        assert_eq!((again.added, again.tip_changed), (0, false));
        // A locator starts at the tip and ends at genesis.
        let locator = chain.locator().unwrap();
        assert_eq!(locator.first(), Some(&id(&headers[49])));
        assert_eq!(locator.last(), Some(&id(&genesis())));
        assert!(locator.len() <= MAX_LOCATOR);
    }

    #[test]
    fn switches_to_a_heavier_branch_and_reports_where_they_part() {
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        let main = extend(&[genesis()], 40, 60, 1);
        chain.accept_and_follow(&main, NOW).unwrap();
        // A branch from height 30 that ends lower: weighed, not stored or
        // its proofs checked (ADR 0074).
        let mut base = vec![genesis()];
        base.extend_from_slice(&main[..30]);
        let short = extend(&base, 5, 61, 2);
        let done = chain.accept_and_follow(&short, NOW).unwrap();
        assert_eq!((done.added, done.weighed, done.tip_changed), (0, 5, false));
        assert!(chain.header(&id(&short[4])).unwrap().is_none());
        // The same branch grown past the main chain wins.
        let mut longer_base = base.clone();
        longer_base.extend_from_slice(&short);
        let more = extend(&longer_base, 10, 61, 2);
        let done = chain.accept_and_follow(&more, NOW).unwrap();
        assert_eq!(done.fork_height, Some(30));
        assert_eq!(chain.tip().unwrap(), (45, id(&more[9])));
        assert_eq!(chain.hash_at(31).unwrap(), Some(id(&short[0])));
        assert!(!chain.is_active(&id(&main[39])).unwrap());
        // An exact tie leaves the followed chain in place.
        let mut tie_base = vec![genesis()];
        tie_base.extend_from_slice(&main);
        let tie = extend(&tie_base, 5, 60, 1);
        let done = chain.accept_and_follow(&tie, NOW).unwrap();
        assert!(!done.tip_changed);
        assert_eq!(chain.tip().unwrap().1, id(&more[9]));
    }

    #[test]
    fn refuses_headers_that_break_the_rules_and_keeps_none_of_the_batch() {
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        let good = extend(&[genesis()], 10, 60, 1);
        chain.accept_and_follow(&good[..5], NOW).unwrap();
        let refused = |chain: &mut HeaderChain, batch: &[BlockHeader]| {
            let result = chain.accept_and_follow(batch, NOW);
            assert!(matches!(result, Err(LightError::Invalid(_))), "{result:?}");
            // Nothing from the batch was kept.
            assert_eq!(chain.tip().unwrap(), (5, id(&good[4])));
            assert!(chain.header(&id(&batch[0])).unwrap().is_none() || batch[0] == good[5]);
        };
        // Re-mined at the network's (easy) difficulty, so only the change
        // itself is wrong.
        let tamper = |change: &dyn Fn(&mut BlockHeader)| {
            let mut bad = good[5];
            change(&mut bad);
            mine(&mut bad, params()).unwrap();
            vec![bad]
        };
        // Difficulty other than the rules give. (Checked before proof of
        // work, so it is not mined: at these bits that would take hours.)
        let mut wrong_bits = good[5];
        wrong_bits.bits = 0x1d00ffff;
        refused(&mut chain, &[wrong_bits]);
        // Not later than the median of recent times.
        refused(&mut chain, &tamper(&|h| h.time = good[0].time));
        // Another version. (The reserved field takes any value, ADR 0081.)
        refused(&mut chain, &tamper(&|h| h.version += 1));
        // Proof of work missing (the hash is above the target).
        let mut no_work = good[5];
        while keystead_consensus::pow::check_pow(&no_work.commitment(), no_work.bits, params())
            .is_ok()
        {
            no_work.nonce += 1;
        }
        refused(&mut chain, &[no_work]);
        // A good header followed by one that does not follow it: the good
        // one is not kept either.
        let mut gap = good[5..8].to_vec();
        gap.remove(1);
        refused(&mut chain, &gap);
        assert!(chain.header(&id(&good[5])).unwrap().is_none());
        // A header from nowhere is an orphan, not a lie.
        assert!(matches!(
            chain.accept_and_follow(&good[7..], NOW),
            Err(LightError::Orphan)
        ));
        // A header too far ahead of our clock: a clock problem, not a lie.
        let early = good[5].time - params().max_future_secs - 1;
        assert!(matches!(
            chain.accept_and_follow(&good[5..], early),
            Err(LightError::Network(_))
        ));
        // The rest is still accepted.
        chain.accept_and_follow(&good[5..], NOW).unwrap();
        assert_eq!(chain.tip().unwrap().0, 10);
    }

    #[test]
    fn a_late_block_adds_no_work_once_voting_can_start() {
        let timeout = params().vote_timeout_secs;
        let escape = params().cap_escape_secs;
        // Before voting can start (regtest: height 20), the vote timeout
        // doesn't apply (ADR 0036), but the cap escape does (multi-algo §7,
        // the literal wording): 599 s late counts in full, 600 s doesn't.
        let early = extend(&[genesis()], 10, 60, 1);
        let mut early_base = vec![genesis()];
        early_base.extend_from_slice(&early);
        let early_on_time = extend(&early_base, 1, 60, 2);
        let early_slow = extend(&early_base, 1, escape - 1, 3);
        let early_late = extend(&early_base, 1, escape, 4);
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&early, NOW).unwrap();
        chain.accept_and_follow(&early_slow, NOW).unwrap();
        // Equal work and length: the first seen stays.
        assert!(
            !chain
                .accept_and_follow(&early_on_time, NOW)
                .unwrap()
                .tip_changed
        );
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&early, NOW).unwrap();
        chain.accept_and_follow(&early_late, NOW).unwrap();
        // No work: the on-time rival wins.
        assert!(
            chain
                .accept_and_follow(&early_on_time, NOW)
                .unwrap()
                .tip_changed
        );

        // From then on, a late block adds no work, whatever votes it
        // carries (ADR 0054): no votes are asked for, and its header alone
        // decides.
        let main = extend(&[genesis()], 25, 60, 1);
        let mut base = vec![genesis()];
        base.extend_from_slice(&main);
        let on_time = extend(&base, 1, 60, 2);
        let late = extend(&base, 1, timeout, 3);
        // Seen first, a late block is followed only for its length: an
        // on-time rival with real work then wins.
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&main, NOW).unwrap();
        chain.accept_and_follow(&late, NOW).unwrap();
        assert_eq!(chain.tip().unwrap().1, id(&late[0]));
        assert!(chain.accept_and_follow(&on_time, NOW).unwrap().tip_changed);
        // Seen second, it never displaces the on-time block.
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&main, NOW).unwrap();
        chain.accept_and_follow(&on_time, NOW).unwrap();
        assert!(!chain.accept_and_follow(&late, NOW).unwrap().tip_changed);
    }

    #[test]
    fn a_transaction_counts_as_confirmed_only_while_its_block_does() {
        let headers = extend(&[genesis()], 6, 60, 1);
        let mut base = vec![genesis()];
        base.extend_from_slice(&headers[..3]);
        // Parts after height 3, and ends higher.
        let rival = extend(&base, 6, 60, 2);
        let txid = Hash256::sha256(b"a payment");
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&headers, NOW).unwrap();
        chain.mark_downloaded(&id(&headers[4]), &[txid]).unwrap();
        assert!(chain.is_confirmed_tx(&txid).unwrap());
        // A heavier branch without that block: the payment is waiting again
        // (a node listing it in its queue is now believed).
        chain.accept_and_follow(&rival, NOW).unwrap();
        assert!(!chain.is_active(&id(&headers[4])).unwrap());
        assert!(!chain.is_confirmed_tx(&txid).unwrap());
        // Seen again in the new branch's block: confirmed again.
        chain.mark_downloaded(&id(&rival[2]), &[txid]).unwrap();
        assert!(chain.is_confirmed_tx(&txid).unwrap());
    }

    /// Whether a block was cancelled depends on the votes its child
    /// carried: a verdict stops applying when that child is replaced.
    #[test]
    fn a_cancellation_verdict_lasts_only_as_long_as_its_child() {
        let headers = extend(&[genesis()], 6, 60, 1);
        let txid = Hash256::sha256(b"a payment");
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&headers, NOW).unwrap();
        chain.mark_downloaded(&id(&headers[3]), &[txid]).unwrap();
        chain
            .mark_uncertain(&id(&headers[3]), &id(&headers[4]), true)
            .unwrap();
        assert!(!chain.is_confirmed_tx(&txid).unwrap());
        assert_eq!(
            chain.uncertain_blocks().unwrap(),
            vec![(4, id(&headers[3]))]
        );
        // A heavier branch keeps the block but replaces its child.
        let mut base = vec![genesis()];
        base.extend_from_slice(&headers[..4]);
        let rival = extend(&base, 4, 60, 2);
        chain.accept_and_follow(&rival, NOW).unwrap();
        assert!(chain.is_active(&id(&headers[3])).unwrap());
        assert!(!chain.is_active(&id(&headers[4])).unwrap());
        assert!(chain.is_confirmed_tx(&txid).unwrap());
        assert!(chain.uncertain_blocks().unwrap().is_empty());
    }

    /// One batch across the voting start (regtest: 20). A late header
    /// whose parent is below it is just slow and counts in full; the next
    /// one, whose parent is at it, adds no work.
    #[test]
    fn late_headers_lose_their_work_only_from_the_voting_start() {
        let timeout = params().vote_timeout_secs;
        let early = extend(&[genesis()], 19, 60, 1); // heights 1..=19
        let mut base = vec![genesis()];
        base.extend_from_slice(&early);
        let at_20 = extend(&base, 1, timeout, 2);
        let rival_20 = extend(&base, 1, 60, 4);
        base.extend_from_slice(&at_20);
        let at_21 = extend(&base, 1, timeout, 3);
        let rival_21 = extend(&base, 1, 60, 5);
        // At 20 the vote timeout doesn't apply yet, but the cap escape does
        // (multi-algo §7): the hour-late block adds no work either way, so an
        // on-time rival displaces it.
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&early, NOW).unwrap();
        chain.accept_and_follow(&at_20, NOW).unwrap();
        assert!(chain.accept_and_follow(&rival_20, NOW).unwrap().tip_changed);
        // At 21 it adds nothing: an on-time rival does.
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        chain.accept_and_follow(&early, NOW).unwrap();
        chain.accept_and_follow(&[at_20[0], at_21[0]], NOW).unwrap();
        assert_eq!(chain.tip().unwrap(), (21, id(&at_21[0])));
        assert!(chain.accept_and_follow(&rival_21, NOW).unwrap().tip_changed);
    }

    #[test]
    fn persists_and_refuses_another_network() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("headers.db");
        let headers = extend(&[genesis()], 12, 60, 1);
        let txid = Hash256::sha256(b"a payment");
        {
            let mut chain = HeaderChain::open(&path, params()).unwrap();
            chain.accept_and_follow(&headers, NOW).unwrap();
            assert!(!chain.was_downloaded(&id(&headers[3])).unwrap());
            chain.mark_downloaded(&id(&headers[3]), &[txid]).unwrap();
        }
        // After a restart: the downloaded block (whose cancellation must
        // still be checked) and its transactions are remembered.
        let chain = HeaderChain::open(&path, params()).unwrap();
        assert_eq!(chain.tip().unwrap(), (12, id(&headers[11])));
        assert!(chain.was_downloaded(&id(&headers[3])).unwrap());
        assert!(!chain.was_downloaded(&id(&headers[4])).unwrap());
        assert!(chain.is_confirmed_tx(&txid).unwrap());
        assert!(!chain.is_confirmed_tx(&Hash256::ZERO).unwrap());
        // ...and so is the nodes' word on a block possibly cancelled. A
        // block they say was cancelled confirms nothing.
        chain
            .mark_uncertain(&id(&headers[3]), &id(&headers[4]), true)
            .unwrap();
        drop(chain);
        let chain = HeaderChain::open(&path, params()).unwrap();
        assert_eq!(
            chain.uncertain_blocks().unwrap(),
            vec![(4, id(&headers[3]))]
        );
        assert!(!chain.is_confirmed_tx(&txid).unwrap());
        // A later answer replaces it; the block stays listed as uncertain.
        chain
            .mark_uncertain(&id(&headers[3]), &id(&headers[4]), false)
            .unwrap();
        assert!(chain.is_confirmed_tx(&txid).unwrap());
        assert_eq!(chain.uncertain_blocks().unwrap().len(), 1);
        assert!(matches!(
            HeaderChain::open(&path, Network::Testnet.params()),
            Err(LightError::WrongNetwork)
        ));
        // A store from before the format marker (or another format) is
        // refused, never misread.
        drop(chain);
        Connection::open(&path)
            .unwrap()
            .execute("DELETE FROM meta WHERE key = 'format'", [])
            .unwrap();
        assert!(matches!(
            HeaderChain::open(&path, params()),
            Err(LightError::Outdated)
        ));
    }

    /// header-v4 §4.4: inside a voter period every header carries its
    /// parent's stake root; only a period's first block may change it.
    #[test]
    fn a_stake_root_changes_only_at_a_periods_first_block() {
        let vp = params().voter_period as usize;
        let mut chain = HeaderChain::in_memory(params()).unwrap();
        let good = extend(&[genesis()], vp + 2, 60, 1);
        chain.accept_and_follow(&good[..vp - 2], NOW).unwrap();
        // Height vp - 1, mid-period, with another root: refused.
        let mut base = vec![genesis()];
        base.extend_from_slice(&good[..vp - 2]);
        let mut wrong = good[vp - 2];
        wrong.stake_root = Hash256::sha256(b"another root");
        mine(&mut wrong, params()).unwrap();
        assert!(matches!(
            chain.accept_and_follow(&[wrong], NOW),
            Err(LightError::Invalid(_))
        ));
        // Height vp opens a period: its root may change, and the next
        // header must then keep the new one.
        chain.accept_and_follow(&good[vp - 2..vp - 1], NOW).unwrap();
        let mut base = vec![genesis()];
        base.extend_from_slice(&good[..vp - 1]);
        let mut opening = extend(&base, 1, 60, 3);
        opening[0].stake_root = Hash256::sha256(b"the new root");
        mine(&mut opening[0], params()).unwrap();
        chain.accept_and_follow(&opening, NOW).unwrap();
        base.push(opening[0]);
        let next = extend(&base, 1, 60, 3);
        assert_eq!(next[0].stake_root, opening[0].stake_root);
        chain.accept_and_follow(&next, NOW).unwrap();
        assert_eq!(chain.tip().unwrap().0, vp as u64 + 1);
    }

    /// The stake records (header-v4 §4): tails and period states are
    /// stored, read back, and pruned by height.
    #[test]
    fn stake_records_are_kept_and_pruned_by_height() {
        use crate::stakes::{PeriodState, ProvenTail};
        use keystead_consensus::block::{StakeChanges, TailProof};
        let chain = HeaderChain::in_memory(params()).unwrap();
        let genesis_hash = id(&genesis());
        // Genesis starts with the empty state (header-v4 §4.1).
        assert_eq!(
            chain.period(&genesis_hash).unwrap(),
            Some(PeriodState::empty())
        );
        let tail = |n: u8| ProvenTail {
            votes: Vec::new(),
            tail: TailProof {
                changes: StakeChanges::default(),
                extensions_leaf: None,
                attestations_leaf: keystead_consensus::ffg::attestations_leaf(&[]),
                evidence_leaf: keystead_consensus::ffg::evidence_leaf(&[]),
                proof: vec![Hash256::sha256(&[n])],
                leaves: 3,
            },
        };
        for h in 1..=30u8 {
            chain
                .store_tail(&Hash256::sha256(&[h]), u64::from(h), &tail(h))
                .unwrap();
        }
        assert_eq!(chain.tail(&Hash256::sha256(&[7])).unwrap(), Some(tail(7)));
        let state = PeriodState::empty();
        chain
            .store_period(&Hash256::sha256(b"p10"), 10, &state)
            .unwrap();
        chain
            .store_period(&Hash256::sha256(b"p20"), 20, &state)
            .unwrap();
        // Below 25: tails under 25 go; period states from a period before
        // 25's (20) stay, so 10 and 20, not genesis.
        chain.prune_below(25).unwrap();
        assert!(chain.tail(&Hash256::sha256(&[24])).unwrap().is_none());
        assert!(chain.tail(&Hash256::sha256(&[25])).unwrap().is_some());
        assert!(chain.period(&genesis_hash).unwrap().is_none());
        assert!(chain.period(&Hash256::sha256(b"p10")).unwrap().is_some());
        assert!(chain.period(&Hash256::sha256(b"p20")).unwrap().is_some());
    }

    /// A cancellation verdict survives pruning (a downloaded block's
    /// payments depend on it); other verdicts don't need to.
    #[test]
    fn cancellations_outlive_pruning() {
        use crate::votes::Outcome;
        let chain = HeaderChain::in_memory(params()).unwrap();
        let (rejected, approved) = (Hash256::sha256(b"r"), Hash256::sha256(b"a"));
        chain
            .store_vote_check(&rejected, 5, Outcome::Rejected)
            .unwrap();
        chain
            .store_vote_check(&approved, 5, Outcome::Approved)
            .unwrap();
        chain.prune_below(50).unwrap();
        assert_eq!(
            chain.vote_check(&rejected).unwrap(),
            Some(Outcome::Rejected)
        );
        assert_eq!(chain.vote_check(&approved).unwrap(), None);
    }

    /// A derivation recorded by another client version is derived again:
    /// a newer version may know the rule that made a root differ.
    #[test]
    fn derivation_records_are_per_client_version() {
        let chain = HeaderChain::in_memory(params()).unwrap();
        let hash = Hash256::sha256(b"period");
        chain
            .store_derivation(&hash, 10, DERIVATION_MISMATCH, "differs")
            .unwrap();
        assert!(chain.derivation(&hash).unwrap().is_some());
        chain
            .db
            .execute("UPDATE derivations SET version = '0.0.0-old'", [])
            .unwrap();
        assert!(chain.derivation(&hash).unwrap().is_none());
    }
}
