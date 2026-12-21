//! The ASIC lanes (docs/plans/asic-lanes.md, parts 2 to 4): SHA-256d and
//! Scrypt mining machines connect on a port of their own, speak Bitcoin's
//! stratum ([`crate::asic_protocol`]) and hash a parent header
//! ([`crate::parent`]); a share that meets KSTD's target becomes a merged-
//! mining proof the node takes through `submitauxblock`.
//!
//! The rest is the pool's, shared with the KSTD lanes: one PPLNS window
//! per algorithm, the ledger and its 1% fee, the connection limits, bans
//! and stats. A lane is either a KSTD lane or an ASIC lane, never both, so
//! each algorithm still has one window.
//!
//! Consensus is not changed: a proof is checked with consensus's own
//! `AuxPow::check` before it is handed over, and the node checks it again.
//!
//! Every connection is hostile, as on the KSTD lanes: lines bounded before
//! they are read, rates capped, a session's shares checked against its own
//! extranonce and the difficulty it was sent for each job, duplicates
//! refused before hashing, and abusers dropped and turned away.

use std::collections::HashSet;
use std::sync::atomic::AtomicU32;

use keystead_consensus::auxpow::AUXPOW_CHAIN_ID;
use keystead_consensus::multi::{meets_target, ByteOrder, SCRYPT, SHA256D};

use super::*;
use crate::asic_protocol::{self, AsicRequest, Difficulty};
use crate::chain::AuxTemplate;
use crate::parent::{
    marker_once, pow_hash, rolled_version, send_tag, ChainTree, ParentWork, EXTRANONCE1_LEN,
    SEND_TAG_LEN, VERSION_ROLLING_MASK,
};
use crate::parent_chain::{ParentRpc, ParentTemplate};
use crate::pplns::difficulty;
use crate::share::{JOBS_KEPT, MAX_SEEN_PER_JOB};

/// An ASIC lane's difficulty: where a new session starts, and the bounds
/// vardiff keeps to; and its real parent, if it has one (B: BTC testnet4
/// for SHA-256d, LTC testnet for Scrypt), else a standalone parent.
#[derive(Clone, Debug)]
pub struct AsicLane {
    pub start: Difficulty,
    pub min: Difficulty,
    pub max: Difficulty,
    pub parent: Option<Arc<ParentSource>>,
}

/// A real parent chain for a lane: its node on this machine, and the
/// pool's address there, which the parent coinbase pays.
pub struct ParentSource {
    pub rpc: ParentRpc,
    pub payout_script: Vec<u8>,
    pub payout_address: String,
    /// The chain name the node must report (`getblockchaininfo`).
    pub chain: &'static str,
}

impl std::fmt::Debug for ParentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParentSource")
            .field("coin", &self.rpc.coin)
            .field("payout_address", &self.payout_address)
            .field("chain", &self.chain)
            .finish()
    }
}

impl ParentSource {
    /// A template, if the node is on the expected chain and caught up
    /// (merged-mining-pool.md §4): otherwise the lane mines KSTD alone until it
    /// is.
    fn template(&self) -> Result<ParentTemplate, String> {
        let (chain, syncing) = self.rpc.chain()?;
        if chain != self.chain {
            return Err(format!(
                "the {} node is on {chain}, not {}",
                self.rpc.coin.ticker(),
                self.chain
            ));
        }
        if syncing {
            return Err(format!(
                "the {} node is still catching up",
                self.rpc.coin.ticker()
            ));
        }
        self.rpc.template()
    }
}

impl AsicLane {
    /// Starting at `start`, going down to 1/1,024th of it and up without
    /// a practical bound.
    pub fn starting_at(start: Difficulty) -> AsicLane {
        AsicLane {
            start,
            min: Difficulty((start.0 / 1024).max(1)),
            max: Difficulty(u64::MAX >> 2),
            parent: None,
        }
    }
}

/// Mining machines behind one address (a farm behind one router) may be
/// many; the pool's total still bounds them.
pub const MAX_ASIC_PER_ADDRESS: usize = 64;
/// Vardiff: a share every 12 seconds; a new difficulty after 8 shares or a
/// minute, moved at most 4× at once, and only when it changes by more than
/// a quarter. A session silent for a minute is halved, down to the minimum.
const SHARE_SECS: u64 = 12;
const RETARGET_SHARES: u32 = 8;
const RETARGET_SECS: u64 = 60;
const MAX_STEP: u64 = 4;
/// How far past the job's time a share's ntime may be (Bitcoin allows two
/// hours ahead; a machine rolls a few seconds).
const NTIME_SPAN: u32 = 600;

/// One ASIC job: KSTD's merged-mining block and the parent work around it.
pub(super) struct AsicJob {
    pub id: String,
    pub algo: u8,
    /// KSTD's block, or `None` while the node gives none for this lane
    /// (the 40% cap in force, say): the machine then merge-mines the real
    /// parent alone rather than sit idle, and no share is a KSTD block.
    pub kstd: Option<AuxTemplate>,
    pub block_target: U256,
    pub block_weight: u64,
    pub tree: ChainTree,
    pub work: ParentWork,
    /// The real parent's template this job's work came from, if any.
    pub parent: Option<Arc<ParentTemplate>>,
}

/// The ASIC lanes' own state.
#[derive(Default)]
pub(super) struct AsicState {
    jobs: Mutex<BTreeMap<u8, VecDeque<Arc<AsicJob>>>>,
    sessions: Mutex<Vec<Arc<AsicSession>>>,
    next_extranonce1: AtomicU32,
    next_job: AtomicU32,
    /// Each real parent's best block when last asked, by lane.
    parent_tips: Mutex<BTreeMap<u8, String>>,
    /// The last problem said for each lane and kind, so a refusal that
    /// repeats every refresh is said once, and its end once.
    notes: Mutex<BTreeMap<(u8, &'static str), String>>,
    /// Each lane's PPLNS window for its parent's blocks: every counted
    /// share, sized to the parent's own difficulty. KSTD's window takes
    /// only shares from jobs carrying a KSTD block, so work that couldn't
    /// find KSTD earns no KSTD (review of parent-only jobs, H1, M1).
    parent_windows: Mutex<BTreeMap<u8, crate::pplns::Window<LockHash>>>,
    /// The KSTD blocks (by their leaf) a proof was sent for, newest last:
    /// the node takes one proof per block and drops the template, so a
    /// second winning share for it isn't a block, nor recorded as one
    /// (ADR 0114 review, L1: from format 5 it would have its own id).
    submitted: Mutex<VecDeque<Hash256>>,
}

/// Leaves [`AsicState::submitted`] remembers: far more than the jobs kept.
const SUBMITTED_KEPT: usize = 64;

/// The node's refusal while consensus's 40% cap holds an algorithm back
/// (`node/src/miner.rs`): the one KSTD refusal after which a lane goes on
/// merge-mining its parent alone (owner, 2026-11-19). Any other failure
/// stops the lane: KSTD is never dropped (merged-mining-pool.md §4).
const CAP_REFUSAL: &str = "while the cap is in force";

/// Whether the node's refusal `error` lets a lane merge-mine its parent
/// alone: only the 40% cap's.
fn parent_alone_allowed(error: &str) -> bool {
    error.contains(CAP_REFUSAL)
}

/// A job as one session was sent it. Each sending gets its own id, so a
/// new difficulty comes with a new id and shares on the old one are still
/// held to the difficulty it was sent with (review of the mainnet ASIC
/// lanes, M1: re-sending the same id at a higher difficulty refused the
/// valid shares a machine had in flight).
struct SentJob {
    /// What the machine sees: unique within the session.
    id: String,
    /// The pool's job ([`AsicJob::id`]).
    job: String,
    difficulty: Difficulty,
    /// This sending's tag in the coinbase ([`crate::parent::send_tag`]):
    /// each id is different work, so a machine re-sent a job never
    /// searches the same work twice, and the same nonce under two ids is
    /// two different shares (the ASIC hour, 2026-12-20).
    tag: [u8; SEND_TAG_LEN],
}

/// Shares a session sent for one job: (tag, extranonce2, ntime, nonce,
/// version). One share is one header: it can't count twice.
type SeenShares = HashSet<([u8; SEND_TAG_LEN], [u8; 4], u32, u32, u32)>;

struct AsicSession {
    algo: u8,
    writer: Mutex<TcpStream>,
    extranonce1: [u8; EXTRANONCE1_LEN],
    state: Mutex<SessionState>,
}

struct SessionState {
    subscribed: bool,
    miner: Option<LockHash>,
    /// The login's worker name ([`super::worker_tag`]).
    worker: u64,
    /// The version-rolling mask agreed with `mining.configure`.
    mask: Option<u32>,
    difficulty: Difficulty,
    /// The jobs sent, newest last: a share is held to the difficulty its
    /// job id was sent with.
    sent: VecDeque<SentJob>,
    /// The next session job id ([`SentJob::id`]).
    next_id: u32,
    seen: BTreeMap<String, SeenShares>,
    shares: u32,
    since: Instant,
}

impl AsicSession {
    fn send(&self, line: &str) -> bool {
        let mut w = lock(&self.writer);
        w.write_all(line.as_bytes()).is_ok() && w.write_all(b"\n").is_ok()
    }

    /// Ready for jobs: subscribed and authorized.
    fn ready(&self) -> bool {
        let s = lock(&self.state);
        s.subscribed && s.miner.is_some()
    }

    /// Sends `job`, after a new difficulty if there is one, and records
    /// the difficulty the job was sent with.
    fn send_job(&self, job: &AsicJob, clean: bool, new_difficulty: Option<Difficulty>) -> bool {
        let scrypt = self.algo == SCRYPT;
        let (id, difficulty, tag) = {
            let mut s = lock(&self.state);
            if let Some(d) = new_difficulty {
                s.difficulty = d;
            }
            let d = s.difficulty;
            let id = format!("{:08x}", s.next_id);
            let tag = send_tag(s.next_id);
            s.next_id = s.next_id.wrapping_add(1);
            s.sent.push_back(SentJob {
                id: id.clone(),
                job: job.id.clone(),
                difficulty: d,
                tag,
            });
            while s.sent.len() > JOBS_KEPT * 2 {
                s.sent.pop_front();
            }
            (id, d, tag)
        };
        // Difficulty first: miners apply it to the jobs that follow.
        self.send(&asic_protocol::set_difficulty(difficulty, scrypt))
            && self.send(&asic_protocol::notify(&id, &job.work, &tag, clean))
    }
}

/// The next difficulty after a share, if vardiff moves it.
fn retarget(
    current: Difficulty,
    shares: u32,
    elapsed: Duration,
    lane: &AsicLane,
) -> Option<Difficulty> {
    let secs = elapsed.as_secs().max(1);
    if shares < RETARGET_SHARES && secs < RETARGET_SECS {
        return None;
    }
    // The difficulty at which these shares would have come every
    // SHARE_SECS: current × rate × SHARE_SECS, integers only.
    let wanted =
        u128::from(current.0) * u128::from(shares) * u128::from(SHARE_SECS) / u128::from(secs);
    let low = u128::from(current.0) / u128::from(MAX_STEP);
    let high = u128::from(current.0) * u128::from(MAX_STEP);
    let wanted = wanted.clamp(low.max(1), high);
    let wanted = u64::try_from(wanted)
        .unwrap_or(u64::MAX)
        .clamp(lane.min.0, lane.max.0);
    let change = u128::from(wanted.abs_diff(current.0)) * 4;
    (change > u128::from(current.0)).then_some(Difficulty(wanted))
}

impl Pool {
    fn asic_lane(&self, algo: u8) -> Option<&AsicLane> {
        self.cfg.asic_lanes.get(&algo)
    }

    /// Says `problem` for `algo`'s lane and `kind` only when it differs
    /// from the last one said, and says once when it's over (`None`).
    /// Whether anything was printed.
    fn asic_note(&self, algo: u8, kind: &'static str, problem: Option<String>) -> bool {
        let name = keystead_consensus::multi::algo_name(algo).unwrap_or("?");
        let mut notes = lock(&self.asic.notes);
        match problem {
            Some(text) if notes.get(&(algo, kind)) != Some(&text) => {
                eprintln!("kstd-pool: {name} lane: {text}");
                notes.insert((algo, kind), text);
                true
            }
            None if notes.remove(&(algo, kind)).is_some() => {
                eprintln!("kstd-pool: {name} lane: {kind} back");
                true
            }
            _ => false,
        }
    }

    /// New jobs for every ASIC lane on the current tip; returned to be
    /// sent. A lane the node gives no KSTD block for merge-mines its real
    /// parent alone, if it has one answering; otherwise it is skipped
    /// this time.
    ///
    /// Also whether a lane changed between carrying a KSTD block and not:
    /// the jobs then go out clean, since the old ones are dropped here
    /// (review M3).
    pub(super) fn refresh_asic_jobs(&self) -> (Vec<Arc<AsicJob>>, bool) {
        let mut made = Vec::new();
        let mut switched = false;
        for algo in self.cfg.asic_lanes.keys() {
            let kstd = match self.chain.aux_template(&self.cfg.pool_address, *algo) {
                Ok(t) if t.reward == 0 => {
                    Err("the node's merged-mining block pays the pool nothing".to_string())
                }
                Ok(t) => match compact_to_target(t.bits) {
                    Some(target) => Ok((t, target)),
                    None => Err("the node's merged-mining block has a bad target".to_string()),
                },
                Err(e) => Err(format!("no KSTD block: {e}")),
            };
            let capped = matches!(&kstd, Err(e) if parent_alone_allowed(e));
            if let Err(e) = &kstd {
                if !capped {
                    self.asic_note(*algo, "KSTD", Some(format!("{e}; the lane waits")));
                    continue;
                }
            }
            let leaf = kstd.as_ref().map_or(Hash256([0; 32]), |(t, _)| t.leaf);
            let tree = ChainTree::kstd_only(leaf);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
            // The real parent's work if it answers properly; otherwise a
            // standalone parent, so KSTD is never dropped (asic-lanes.md
            // §5).
            let real = self
                .asic_lane(*algo)
                .and_then(|l| l.parent.as_ref())
                .map(|src| {
                    src.template()
                        .and_then(|t| Ok((t.work(&tree, &src.payout_script)?, t)))
                        .map_err(|e| (src.rpc.coin, e))
                });
            let parent_ticker = self
                .asic_lane(*algo)
                .and_then(|l| l.parent.as_ref())
                .map(|src| src.rpc.coin.ticker());
            let (work, parent) = match real {
                Some(Ok((work, t))) => {
                    self.asic_note(*algo, "parent", None);
                    (work, Some(Arc::new(t)))
                }
                other => {
                    if let Some(Err((coin, e))) = other {
                        self.asic_note(
                            *algo,
                            "parent",
                            Some(format!("no {} parent for now ({e})", coin.ticker())),
                        );
                    }
                    let Ok((t, _)) = &kstd else {
                        // Neither KSTD nor a parent: nothing to mine.
                        if let Err(e) = &kstd {
                            self.asic_note(*algo, "KSTD", Some(format!("{e}; nothing to mine")));
                        }
                        continue;
                    };
                    let Ok(work) = ParentWork::standalone(t.height, &tree, t.prev.0, now) else {
                        continue;
                    };
                    (work, None)
                }
            };
            match &kstd {
                Ok(_) => self.asic_note(*algo, "KSTD", None),
                Err(e) => self.asic_note(
                    *algo,
                    "KSTD",
                    Some(format!(
                        "{e}; merge-mining {} alone meanwhile",
                        parent_ticker.unwrap_or("its parent")
                    )),
                ),
            };
            let (kstd, block_target) = match kstd {
                Ok((t, target)) => (Some(t), target),
                // No KSTD block: no share is one ([`AsicJob::kstd`]).
                Err(_) => (None, U256::zero()),
            };
            let limit = self.limit(*algo);
            let block_weight = if kstd.is_some() {
                difficulty(limit, block_target)
            } else {
                0
            };
            let reach = u128::from(block_weight) * u128::from(self.cfg.window_factor.max(1));
            if let Some(w) = lock(&self.windows).get_mut(algo) {
                w.keep_at_least(reach.saturating_mul(2));
            }
            if let Some(t) = work.parent_target {
                let parent_reach =
                    u128::from(difficulty(limit, t)) * u128::from(self.cfg.window_factor.max(1));
                lock(&self.asic.parent_windows)
                    .entry(*algo)
                    .or_insert_with(|| crate::pplns::Window::new(1))
                    .keep_at_least(parent_reach.saturating_mul(2));
            }
            let id = format!("{:08x}", self.asic.next_job.fetch_add(1, Ordering::Relaxed));
            let job = Arc::new(AsicJob {
                id,
                algo: *algo,
                kstd,
                block_target,
                block_weight,
                tree,
                work,
                parent,
            });
            let mut jobs = lock(&self.asic.jobs);
            let list = jobs.entry(*algo).or_default();
            // Jobs on another KSTD tip are stale, and so are jobs with a
            // KSTD block once there is none, or the other way round.
            let tip = |j: &AsicJob| j.kstd.as_ref().map(|k| k.prev);
            switched |= list
                .back()
                .is_some_and(|last| last.kstd.is_some() != job.kstd.is_some());
            list.retain(|j| tip(j) == tip(&job));
            list.push_back(Arc::clone(&job));
            while list.len() > JOBS_KEPT {
                list.pop_front();
            }
            made.push(job);
        }
        (made, switched)
    }

    /// Whether any real parent's best block has moved since last asked
    /// (its jobs are then remade, as for a new KSTD tip).
    pub(super) fn asic_parent_moved(&self) -> bool {
        let mut moved = false;
        for (algo, lane) in &self.cfg.asic_lanes {
            let Some(src) = &lane.parent else { continue };
            let Ok(best) = src.rpc.best_hash() else {
                continue;
            };
            // Only a parent the lane's work is built on makes it stale: one
            // still catching up moves every second, and remaking the jobs
            // (clean) each time would only throw the machines' work away.
            let in_use = lock(&self.asic.jobs)
                .get(algo)
                .and_then(|l| l.back())
                .is_some_and(|j| j.parent.is_some());
            let mut tips = lock(&self.asic.parent_tips);
            if tips.get(algo) != Some(&best) {
                tips.insert(*algo, best);
                moved |= in_use;
            }
        }
        moved
    }

    /// Settles each real parent's pending blocks against its chain.
    pub(super) fn settle_parents(&self) {
        for lane in self.cfg.asic_lanes.values() {
            let Some(src) = &lane.parent else { continue };
            let snapshot = lock(&self.parent_ledger).clone();
            let mut settled = snapshot;
            match settled.settle(src.rpc.coin, &src.rpc) {
                Ok(0) => {}
                Ok(_) => {
                    let mut ledger = lock(&self.parent_ledger);
                    // Only the settled states and credits change; blocks
                    // found meanwhile are kept.
                    for b in &settled.blocks {
                        if let Some(mine) = ledger
                            .blocks
                            .iter_mut()
                            .find(|x| x.coin == b.coin && x.hash == b.hash)
                        {
                            mine.state = b.state;
                        }
                    }
                    ledger.balances = settled.balances;
                    ledger.funds = settled.funds;
                    self.save_parents(&ledger);
                }
                Err(e) => eprintln!(
                    "kstd-pool: couldn't settle {} blocks: {e}",
                    src.rpc.coin.ticker()
                ),
            }
        }
    }

    /// Sends the jobs to the ready sessions of their lanes, lowering the
    /// difficulty of sessions that have gone quiet; sessions that can't be
    /// written to go.
    pub(super) fn broadcast_asic(&self, jobs: &[Arc<AsicJob>], clean: bool) {
        let sessions: Vec<Arc<AsicSession>> = lock(&self.asic.sessions).clone();
        let mut dead = Vec::new();
        for s in sessions {
            let Some(job) = jobs.iter().find(|j| j.algo == s.algo) else {
                continue;
            };
            if !s.ready() {
                continue;
            }
            let quiet = {
                let mut st = lock(&s.state);
                let lane = self.asic_lane(s.algo).cloned();
                match lane {
                    Some(lane)
                        if st.shares == 0
                            && st.since.elapsed() >= Duration::from_secs(RETARGET_SECS)
                            && st.difficulty > lane.min =>
                    {
                        st.since = Instant::now();
                        Some(Difficulty((st.difficulty.0 / 2).max(lane.min.0)))
                    }
                    _ => None,
                }
            };
            if !s.send_job(job, clean, quiet) {
                dead.push(s);
            }
        }
        if !dead.is_empty() {
            lock(&self.asic.sessions).retain(|s| !dead.iter().any(|d| Arc::ptr_eq(s, d)));
        }
    }

    /// Accepts mining machines for the ASIC lane `algo` on `listener` until
    /// the process ends.
    pub fn serve_asic(self: &Arc<Self>, algo: u8, listener: TcpListener) {
        if self.asic_lane(algo).is_none() {
            eprintln!("kstd-pool: not an ASIC lane of this pool");
            return;
        }
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let Ok(ip) = stream.peer_addr().map(|a| super::client_key(a.ip())) else {
                continue;
            };
            if self.banned(ip)
                || self.connections.load(Ordering::SeqCst) >= self.cfg.max_connections
            {
                continue;
            }
            {
                let mut per = lock(&self.per_address);
                let n = per.entry(ip).or_insert(0);
                if *n >= MAX_ASIC_PER_ADDRESS {
                    continue;
                }
                *n += 1;
            }
            self.connections.fetch_add(1, Ordering::SeqCst);
            let pool = Arc::clone(self);
            std::thread::spawn(move || {
                let _ = pool.handle_asic(algo, stream, ip);
                pool.connections.fetch_sub(1, Ordering::SeqCst);
                let mut per = lock(&pool.per_address);
                if let Some(n) = per.get_mut(&ip) {
                    *n -= 1;
                    if *n == 0 {
                        per.remove(&ip);
                    }
                }
            });
        }
    }

    /// One mining machine's connection, to its end.
    pub fn handle_asic(
        self: &Arc<Self>,
        algo: u8,
        stream: TcpStream,
        ip: IpAddr,
    ) -> std::io::Result<()> {
        let lane = self
            .asic_lane(algo)
            .cloned()
            .ok_or_else(|| std::io::Error::other("not an ASIC lane"))?;
        stream.set_read_timeout(Some(IDLE))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let n = self.asic.next_extranonce1.fetch_add(1, Ordering::Relaxed);
        let session = Arc::new(AsicSession {
            algo,
            writer: Mutex::new(stream.try_clone()?),
            extranonce1: n.to_be_bytes(),
            state: Mutex::new(SessionState {
                subscribed: false,
                miner: None,
                worker: super::worker_tag(""),
                mask: None,
                difficulty: lane.start,
                sent: VecDeque::new(),
                // Distinct across sessions and reconnects (re-review, Low):
                // a share resubmitted after a reconnect is stale, not a
                // different job's.
                next_id: n.wrapping_shl(20),
                seen: BTreeMap::new(),
                shares: 0,
                since: Instant::now(),
            }),
        });
        lock(&self.asic.sessions).push(Arc::clone(&session));
        let (result, abused) = self.asic_loop(&session, &lane, stream);
        lock(&self.asic.sessions).retain(|s| !Arc::ptr_eq(s, &session));
        let _ = lock(&session.writer).shutdown(std::net::Shutdown::Both);
        if abused {
            self.strike(ip);
        }
        result
    }

    /// Sends the latest job once a session is both subscribed and
    /// authorized.
    fn start_jobs(&self, session: &AsicSession) {
        if !session.ready() {
            return;
        }
        let latest = lock(&self.asic.jobs)
            .get(&session.algo)
            .and_then(|l| l.back().cloned());
        if let Some(job) = latest {
            session.send_job(&job, true, None);
        }
    }

    fn asic_loop(
        self: &Arc<Self>,
        session: &Arc<AsicSession>,
        lane: &AsicLane,
        stream: TcpStream,
    ) -> (std::io::Result<()>, bool) {
        let mut reader = BufReader::new(stream);
        let mut bad_in_a_row = 0u32;
        let mut second = Instant::now();
        let (mut lines, mut submits) = (0u32, 0u32);
        let scrypt = session.algo == SCRYPT;
        loop {
            let mut line = Vec::new();
            let n = match (&mut reader)
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(n) => n,
                Err(e) => return (Err(e), false),
            };
            if n == 0 {
                return (Ok(()), false);
            }
            if line.last() != Some(&b'\n') {
                session.send(&protocol::error(&Id(json!(null)), -32600, "line too long"));
                return (Ok(()), true);
            }
            if second.elapsed() >= Duration::from_secs(1) {
                second = Instant::now();
                lines = 0;
                submits = 0;
            }
            lines += 1;
            if lines > MAX_LINES_PER_SECOND {
                session.send(&protocol::error(&Id(json!(null)), 29, "too many requests"));
                return (Ok(()), true);
            }
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let mut then_start = false;
            let reply = match asic_protocol::parse_request(line) {
                Err(e) => {
                    bad_in_a_row += 1;
                    protocol::error(&Id(json!(null)), e.code(), &e.to_string())
                }
                Ok(AsicRequest::Subscribe { id, .. }) => {
                    lock(&session.state).subscribed = true;
                    then_start = true;
                    asic_protocol::subscribed(
                        &id,
                        &hex::encode(session.extranonce1),
                        &session.extranonce1,
                    )
                }
                Ok(AsicRequest::Authorize { id, user, .. }) => {
                    // "<address>" or "<address>.<worker>". The password is
                    // not used: payout addresses on the parent chains come
                    // only in a message signed by the KSTD key
                    // (`POST /miner/<address>/addresses`), since a login
                    // proves nothing about who holds the address.
                    let (address, name) = user.split_once('.').unwrap_or((user.as_str(), ""));
                    match address::decode(self.cfg.network.params().hrp, address) {
                        Ok(lock_hash) => {
                            let mut st = lock(&session.state);
                            st.miner = Some(LockHash(lock_hash));
                            st.worker = super::worker_tag(name);
                            drop(st);
                            then_start = true;
                            protocol::result(&id, json!(true))
                        }
                        Err(_) => protocol::error(&id, 24, "not a KSTD address of this network"),
                    }
                }
                Ok(AsicRequest::Configure {
                    id,
                    extensions,
                    version_mask,
                }) => {
                    let mask = version_mask
                        .map(|m| m & VERSION_ROLLING_MASK)
                        .filter(|m| *m != 0);
                    if extensions.iter().any(|e| e == "version-rolling") {
                        lock(&session.state).mask = mask;
                    }
                    asic_protocol::configured(&id, &extensions, mask)
                }
                Ok(AsicRequest::SuggestDifficulty { id, difficulty }) => {
                    if let Some(d) = Difficulty::from_json(&difficulty, scrypt) {
                        lock(&session.state).difficulty =
                            Difficulty(d.0.clamp(lane.min.0, lane.max.0));
                    }
                    protocol::result(&id, json!(true))
                }
                Ok(AsicRequest::ExtranonceSubscribe { id }) => {
                    // Extranonce1 never changes in a session.
                    protocol::result(&id, json!(true))
                }
                Ok(AsicRequest::Submit {
                    id,
                    job,
                    extranonce2,
                    ntime,
                    nonce,
                    version_bits,
                }) => {
                    submits += 1;
                    if submits > MAX_SUBMITS_PER_SECOND {
                        protocol::error(&id, 29, "too many submits")
                    } else {
                        let (miner, worker) = {
                            let st = lock(&session.state);
                            (st.miner, st.worker)
                        };
                        match miner {
                            None => protocol::error(&id, 24, "not authorized"),
                            Some(m) => {
                                let share = AsicShare {
                                    job: &job,
                                    extranonce2,
                                    ntime,
                                    nonce,
                                    version_bits,
                                };
                                let result = self.asic_share(session, lane, m, worker, &share);
                                match &result {
                                    Ok(_) => self.stats.shares.fetch_add(1, Ordering::Relaxed),
                                    Err(_) => self.stats.rejected.fetch_add(1, Ordering::Relaxed),
                                };
                                match result {
                                    Ok(new_difficulty) => {
                                        bad_in_a_row = 0;
                                        let reply = protocol::result(&id, json!(true));
                                        if let Some(d) = new_difficulty {
                                            // Applies from the next job: sent
                                            // now, with the latest one again.
                                            if !session.send(&reply) {
                                                return (Ok(()), false);
                                            }
                                            let latest = lock(&self.asic.jobs)
                                                .get(&session.algo)
                                                .and_then(|l| l.back().cloned());
                                            if let Some(job) = latest {
                                                session.send_job(&job, false, Some(d));
                                            }
                                            continue;
                                        }
                                        reply
                                    }
                                    Err(e) => {
                                        if e != ShareError::Stale {
                                            bad_in_a_row += 1;
                                        }
                                        let code = match e {
                                            ShareError::Stale => 21,
                                            ShareError::Duplicate => 22,
                                            ShareError::LowDifficulty => 23,
                                            _ => 20,
                                        };
                                        protocol::error(&id, code, &e.to_string())
                                    }
                                }
                            }
                        }
                    }
                }
            };
            if !session.send(&reply) {
                return (Ok(()), false);
            }
            if then_start {
                self.start_jobs(session);
            }
            if bad_in_a_row > MAX_BAD_IN_A_ROW {
                return (Ok(()), true);
            }
        }
    }

    /// Checks a share, cheap checks first, credits it, and hands a KSTD
    /// block to the node. `Ok(Some(d))` when vardiff moves the session to
    /// difficulty `d`.
    fn asic_share(
        &self,
        session: &AsicSession,
        lane: &AsicLane,
        miner: LockHash,
        worker: u64,
        share: &AsicShare<'_>,
    ) -> Result<Option<Difficulty>, ShareError> {
        let (job_id, held_to, tag) = lock(&session.state)
            .sent
            .iter()
            .find(|s| s.id == share.job)
            .map(|s| (s.job.clone(), s.difficulty, s.tag))
            .ok_or(ShareError::Stale)?;
        let job = lock(&self.asic.jobs)
            .get(&session.algo)
            .and_then(|l| l.iter().find(|j| j.id == job_id).cloned())
            .ok_or(ShareError::Stale)?;
        if share.ntime < job.work.time || share.ntime > job.work.time.saturating_add(NTIME_SPAN) {
            return Err(ShareError::BadTime);
        }
        let version = {
            let mut st = lock(&session.state);
            let version = match share.version_bits {
                None => job.work.version,
                Some(bits) => rolled_version(job.work.version, bits, st.mask.unwrap_or(0))
                    .ok_or(ShareError::BadVersion)?,
            };
            // Before any hashing: a repeated share costs nothing.
            if st.seen.len() > JOBS_KEPT * 2 {
                let kept: Vec<String> = st.sent.iter().map(|s| s.job.clone()).collect();
                st.seen.retain(|id, _| kept.contains(id));
            }
            let seen = st.seen.entry(job.id.clone()).or_default();
            let key = (tag, share.extranonce2, share.ntime, share.nonce, version);
            if seen.contains(&key) {
                return Err(ShareError::Duplicate);
            }
            if seen.len() >= MAX_SEEN_PER_JOB {
                return Err(ShareError::Full);
            }
            seen.insert(key);
            version
        };
        let coinbase = job
            .work
            .coinbase(&session.extranonce1, &share.extranonce2, &tag);
        let header = job
            .work
            .header(&coinbase, share.ntime, share.nonce, version);
        let hash = pow_hash(job.algo, &header)
            .ok_or_else(|| ShareError::Engine("not an ASIC algorithm".into()))?;
        let limit = self.limit(job.algo);
        // Never easier than the lane's limit, never harder than the block.
        let share_target = held_to.target().min(limit).max(job.block_target);
        let counts = meets_target(&hash, ByteOrder::Little, share_target);
        // A parent block is handed over whatever else the share is: never
        // withheld (merged-mining-pool.md §2.4).
        let parent_hit = job
            .work
            .parent_target
            .is_some_and(|t| meets_target(&hash, ByteOrder::Little, t));
        if !counts && !parent_hit {
            return Err(ShareError::LowDifficulty);
        }
        let weight = difficulty(limit, share_target);
        let is_block = counts
            && job.kstd.is_some()
            && meets_target(&hash, ByteOrder::Little, job.block_target);
        let reach = |weight_of_block: u64| {
            u128::from(weight_of_block) * u128::from(self.cfg.window_factor.max(1))
        };
        let (credits, parent_credits) = {
            let mut windows = lock(&self.windows);
            let w = windows.get_mut(&job.algo).ok_or(ShareError::Stale)?;
            if counts {
                if job.kstd.is_some() {
                    w.push(miner, weight);
                }
                // Only work that could find a parent block earns parent
                // blocks: not a standalone job's (re-review, L1).
                if job.work.parent_target.is_some() {
                    lock(&self.asic.parent_windows)
                        .entry(job.algo)
                        .or_insert_with(|| crate::pplns::Window::new(1))
                        .push(miner, weight);
                }
                let mut recent = lock(&self.recent);
                let lane_recent = recent.entry(job.algo).or_default();
                lane_recent.push_back((Instant::now(), weight, miner, worker));
                if lane_recent.len() > MAX_RECENT_PER_LANE {
                    lane_recent.pop_front();
                }
            }
            (
                is_block.then(|| w.credits(reach(job.block_weight))),
                job.work.parent_target.filter(|_| parent_hit).map(|t| {
                    let mut parents = lock(&self.asic.parent_windows);
                    let pw = parents
                        .entry(job.algo)
                        .or_insert_with(|| crate::pplns::Window::new(1));
                    pw.credits(reach(difficulty(limit, t)))
                }),
            )
        };
        if let Some(credits) = parent_credits {
            self.found_parent_block(&job, &header, &coinbase, credits);
        }
        if let Some(credits) = credits {
            self.found_asic_block(&job, coinbase, header, credits);
        }
        // Vardiff, after the share counted.
        let mut st = lock(&session.state);
        st.shares += 1;
        let next = retarget(st.difficulty, st.shares, st.since.elapsed(), lane);
        if next.is_some() {
            st.shares = 0;
            st.since = Instant::now();
        }
        Ok(next)
    }

    /// A share that met KSTD's target: its proof, checked by consensus's
    /// own rules, goes to the node, and the block to the ledger. A share
    /// whose extranonce happens to spell a second merged-mining marker
    /// counts as work but can't be a block (`auxpow.rs` refuses it).
    fn found_asic_block(
        &self,
        job: &AsicJob,
        coinbase: Vec<u8>,
        header: [u8; 80],
        credits: BTreeMap<LockHash, u64>,
    ) {
        let Some(kstd) = &job.kstd else {
            return;
        };
        if !marker_once(&coinbase) {
            eprintln!("kstd-pool: a block-worthy share spelled the marker twice; not a block");
            return;
        }
        let proof = job.work.auxpow(coinbase, header, &job.tree);
        if let Err(e) = proof.check(&kstd.leaf, AUXPOW_CHAIN_ID, job.algo, job.block_target) {
            // A bug, not the miner's doing: said loudly, nothing submitted.
            eprintln!("kstd-pool: a pool-built proof failed consensus's check: {e}");
            return;
        }
        {
            let mut submitted = lock(&self.asic.submitted);
            if submitted.contains(&kstd.leaf) {
                // Another winning share for a block already sent: the
                // share counted as work, but there's no second block.
                return;
            }
            submitted.push_back(kstd.leaf);
            if submitted.len() > SUBMITTED_KEPT {
                submitted.pop_front();
            }
        }
        // Recorded whether or not the node answered (as on the KSTD lanes,
        // review M5): settling orphans it at maturity if the chain lacks it.
        // The block's id, as the node names it (ADR 0114): the leaf is only
        // its commitment, and from format 5 the id covers the proof too.
        let id = keystead_consensus::block::block_id_from_commitment(
            &kstd.leaf,
            self.cfg.network.params().header_format_at(kstd.height),
            &keystead_consensus::block::PowProof::AuxPow(Box::new(proof.clone())).digest(),
        );
        let taken = self.chain.aux_submit(&kstd.leaf, &proof);
        if let Err(e) = &taken {
            eprintln!("kstd-pool: the node didn't take a merged-mining block: {e}");
        }
        let weights: Vec<(LockHash, u64)> = credits.into_iter().collect();
        let split = self.cfg.fee_policy().split(kstd.reward, &weights);
        {
            let mut ledger = lock(&self.ledger);
            record_found(&mut ledger, id, kstd.height, job.algo, kstd.reward, split);
            ledger.stamp(&id, super::unix_now());
            self.save(&ledger);
        }
        if taken.is_ok() {
            self.stats.blocks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A share that met the real parent's target: the whole parent block
    /// goes to the parent's node, and its reward, split by the lane's
    /// window, to the parent ledger (merged-mining-pool.md §2.4, §3).
    fn found_parent_block(
        &self,
        job: &AsicJob,
        header: &[u8; 80],
        coinbase: &[u8],
        credits: BTreeMap<LockHash, u64>,
    ) {
        let (Some(t), Some(src)) = (
            &job.parent,
            self.asic_lane(job.algo).and_then(|l| l.parent.as_ref()),
        ) else {
            return;
        };
        let block = match t.block(header, coinbase) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("kstd-pool: couldn't build a {} block: {e}", t.coin.ticker());
                return;
            }
        };
        let taken = src.rpc.submit(&block);
        match &taken {
            Ok(()) => eprintln!(
                "kstd-pool: found a {} block at height {}",
                t.coin.ticker(),
                t.height
            ),
            Err(e) => eprintln!("kstd-pool: {e}"),
        }
        // As shown by RPC: the header's hash, byte-reversed.
        let mut shown = Hash256::sha256d(header).0;
        shown.reverse();
        let weights: Vec<(LockHash, u64)> = credits.into_iter().collect();
        let split = self.cfg.fee_policy().split(t.coinbase_value, &weights);
        let mut ledger = lock(&self.parent_ledger);
        // Recorded whether or not the node answered: settling orphans it at
        // maturity if the chain doesn't have it.
        if let Err(e) = ledger.found(
            t.coin,
            hex::encode(shown),
            t.height,
            t.coinbase_value,
            split,
        ) {
            // Never silent: the block's credit isn't recorded, so the
            // operator must look (re-review of part B, info).
            eprintln!(
                "kstd-pool: {} block {} at height {} not recorded in the parent ledger: {e}",
                t.coin.ticker(),
                hex::encode(shown),
                t.height
            );
        }
        self.save_parents(&ledger);
        if taken.is_ok() {
            self.stats.parent_blocks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The ASIC lanes in the stats: power, port and difficulty bounds.
    pub(super) fn asic_stats(
        &self,
        terms: &Terms,
        seconds: u64,
        miners: &mut BTreeSet<LockHash>,
    ) -> Vec<serde_json::Value> {
        let now = Instant::now();
        let mut lanes = Vec::new();
        let mut recent = lock(&self.recent);
        for (algo, lane) in &self.cfg.asic_lanes {
            let entries = recent.entry(*algo).or_default();
            while entries
                .front()
                .is_some_and(|(t, ..)| now.duration_since(*t) > RECENT)
            {
                entries.pop_front();
            }
            let work: u128 = entries.iter().map(|(_, w, ..)| u128::from(*w)).sum();
            miners.extend(entries.iter().map(|(_, _, m, _)| *m));
            let per_unit = U256::MAX / self.limit(*algo).max(U256::one());
            let tries = U256::from(work)
                .checked_mul(per_unit)
                .map(|t| t / U256::from(seconds))
                .unwrap_or(U256::MAX);
            let scrypt = *algo == SCRYPT;
            let port = match *algo {
                SHA256D => terms.sha256d_port,
                _ => terms.scrypt_port,
            };
            lanes.push(json!({
                "algo": keystead_consensus::multi::algo_name(*algo),
                "asic": true,
                "port": port,
                "hashes_per_second": u64::try_from(tries.min(U256::from(u64::MAX))).unwrap_or(u64::MAX),
                "workers": super::workers_in(entries),
                "start_difficulty": lane.start.to_json(scrypt),
                "min_difficulty": lane.min.to_json(scrypt),
                // The real parent merge-mined on this lane, if any.
                "parent": lane.parent.as_ref().map(|p| p.rpc.coin.ticker()),
            }));
        }
        lanes
    }
}

/// A share as a mining machine sent it.
struct AsicShare<'a> {
    job: &'a str,
    extranonce2: [u8; 4],
    ntime: u32,
    nonce: u32,
    version_bits: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lane() -> AsicLane {
        AsicLane::starting_at(Difficulty::whole(1024))
    }

    /// Only the 40% cap's refusal lets a lane mine its parent alone; any
    /// other failure stops it (owner, 2026-11-19; merged-mining-pool.md §4).
    #[test]
    fn only_the_cap_lets_a_lane_mine_its_parent_alone() {
        assert!(parent_alone_allowed(
            "no KSTD block: the node said: algorithm 0 has 40 of the last 100 blocks while the cap is in force; wait, or mine another"
        ));
        // The node's own refusals, as it words them (re-review, L2): a
        // rewording that stopped matching would fail here, not silently.
        for real in [
            keystead_node::miner::TemplateError::Capped(0).to_string(),
            keystead_consensus::BlockError::CapExceeded(0).to_string(),
        ] {
            assert!(parent_alone_allowed(&real), "{real}");
        }
        for other in [
            "no KSTD block: connection refused",
            "the node's merged-mining block pays the pool nothing",
            "the node's merged-mining block has a bad target",
            "no KSTD block: the node is still syncing",
        ] {
            assert!(!parent_alone_allowed(other), "{other}");
        }
    }

    #[test]
    fn vardiff_waits_for_enough_shares_or_time() {
        let d = Difficulty::whole(1024);
        assert_eq!(retarget(d, 3, Duration::from_secs(5), &lane()), None);
    }

    #[test]
    fn vardiff_raises_a_fast_miner_at_most_fourfold() {
        let d = Difficulty::whole(1024);
        // 8 shares in 8 seconds: 12× too fast, capped at 4×.
        assert_eq!(
            retarget(d, 8, Duration::from_secs(8), &lane()),
            Some(Difficulty::whole(4096))
        );
        // 8 shares in 48 seconds: 2× too fast.
        assert_eq!(
            retarget(d, 8, Duration::from_secs(48), &lane()),
            Some(Difficulty::whole(2048))
        );
    }

    #[test]
    fn vardiff_lowers_a_slow_miner_and_keeps_to_the_bounds() {
        let d = Difficulty::whole(1024);
        // 1 share in a minute: 5× too slow, capped at 4×.
        assert_eq!(
            retarget(d, 1, Duration::from_secs(60), &lane()),
            Some(Difficulty::whole(256))
        );
        // Already at the minimum: no lower.
        let min = lane().min;
        assert_eq!(retarget(min, 1, Duration::from_secs(600), &lane()), None);
    }

    #[test]
    fn vardiff_leaves_a_miner_close_to_its_rate_alone() {
        let d = Difficulty::whole(1024);
        // 8 shares in 90 s: wants about 1.07×, not worth a change.
        assert_eq!(retarget(d, 8, Duration::from_secs(90), &lane()), None);
    }
}
