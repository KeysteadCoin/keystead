//! Headers-first presync between nodes (ADR 0074, `multi-algo.md` §2).
//!
//! A peer's branch is first weighed from its headers alone, without their
//! proofs ([`BranchCheck`]): every header rule but the proof, and the work
//! the branch adds. Only a branch that would beat this node's tip, and that
//! reaches the release's minimum chain work, goes further. So a peer can't
//! make the node spend proof-of-work checks (or RandomX cache builds), or
//! disk, on a branch that couldn't win.
//!
//! Weighing keeps one hash in every [`Limits::sample`] headers, not the
//! headers, so a branch of any length is weighed in little memory (a first
//! sync's included). A branch that qualified is then fetched again with its
//! proofs, batch by batch in chain order: each batch's headers are checked
//! against the rules, then their proofs (the cheap ones first, RandomX
//! after, grouped by seed), then bound to what was weighed (each sample,
//! and the tip, commits to the headers before it), before any of its
//! blocks is asked for. The first failing proof ends the presync and gets
//! the peer banned.
//!
//! Only short steps run under the chain's lock ([`Presync::prepare`],
//! [`Presync::next_step`]); weighing ([`Presync::weigh`]) and proof checks
//! ([`Presync::check_proven`]) don't, and proof checks take the node's
//! proof engines one header at a time, so block validation is never kept
//! waiting long.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use keystead_common::Hash256;
use keystead_consensus::block::{DigestedHeader, PowProof, ProvenHeader};
use keystead_consensus::branch::BranchCheck;
use keystead_consensus::multi::{seed_height, PowCache, PowEngines, KAWPOW};
use keystead_consensus::pow::MEDIAN_TIME_SPAN;
use keystead_consensus::{BlockError, Params};
use keystead_pow_algos::{kawpow_epoch, KawPowContext, RandomX};
use keystead_wire::{MAX_HEADERS, MAX_INV, MAX_LOCATOR};
use primitive_types::{U256, U512};

use crate::chain::{proven_digest, Chain, ProofChecks};
use crate::node::{lock, unix_now};

/// A block nobody asked for is taken only if the branch it's on leaves the
/// active chain at most this far below the tip, so honest races at the tip
/// converge without a presync.
pub const NEAR_TIP: u64 = 6;

/// A presync's sizes and patience.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A branch up to this many headers keeps their hashes while it's
    /// weighed, every one bound on the second pass.
    pub hold: usize,
    /// Past that, one hash kept per this many headers weighed.
    pub sample: u64,
    /// The longest branch weighed (its samples: 32 bytes each).
    pub max_len: u64,
    /// A presync that doesn't move on for this long gives up (longer than
    /// the node's wait for a requested block).
    pub stall_secs: u64,
}

/// What the node uses: one reply held; 10 million headers (about 19 years
/// of blocks) weighed in 320 KB of samples. One presync per peer: each
/// costs well under a megabyte.
pub const LIMITS: Limits = Limits {
    hold: MAX_HEADERS,
    sample: 1_000,
    max_len: 10_000_000,
    stall_secs: 360,
};

/// Why a presync stopped.
#[derive(Debug, thiserror::Error)]
pub enum PresyncError {
    /// A header whose proof of work fails: the peer is banned (ADR 0072).
    #[error("the peer sent a header whose proof fails: {0}")]
    BadProof(String),
    /// The peer sent headers that break a rule or don't follow one
    /// another: it ends the connection.
    #[error("the peer's headers break a rule: {0}")]
    Misbehaving(String),
    /// Good headers, but not the branch that was weighed: the peer moved
    /// to another (a reorg between the two passes). Weighed again from the
    /// start; the node limits how often.
    #[error("the peer's branch changed: {0}")]
    Moved(String),
    /// Not plainly the peer's fault (a branch leaving the release's
    /// checkpoint, a local error, our clock): just stop.
    #[error("{0}")]
    Stopped(String),
}

/// What to do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    /// Ask for the headers (without proofs) after this locator.
    MoreHeaders(Vec<Hash256>),
    /// Ask for the headers with their proofs after this locator.
    MoreProven(Vec<Hash256>),
    /// Download these blocks.
    Download(Vec<Hash256>),
    /// Nothing more: the branch didn't qualify, is fully downloaded, no
    /// longer beats the tip, or a block of it didn't come.
    Done,
}

/// One peer's presync.
pub struct Presync {
    limits: Limits,
    params: &'static Params,
    fork: Hash256,
    fork_height: u64,
    fork_work: U512,
    walk: BranchCheck,
    /// The release's checkpoint (height, hash), while the branch has yet
    /// to pass it: on a node that doesn't have it, a branch forking below
    /// it qualifies only through it.
    must_pass: Option<(u64, Hash256)>,
    /// The hash at every `sample`-th height after the fork.
    samples: Vec<Hash256>,
    /// Every header's hash, while there are no more than `hold`.
    held: Vec<Hash256>,
    dropped: bool,
    /// Native seeds at or below the fork, looked up once.
    seeds_below: BTreeMap<u64, Hash256>,
    /// The peer's last reply was full: more headers may follow.
    more: bool,
    /// Once the branch qualified: fetching it again and downloading it.
    fetch: Option<Fetch>,
    /// Proofs checked so far (tests: what a fake branch costs).
    proofs_checked: u64,
    /// When the presync last moved on.
    progress: u64,
    /// Weighing stopped at a header ahead of our clock: the rest of the
    /// branch is still to come.
    cut_by_clock: bool,
    /// The presync ended because a block it asked for didn't come in.
    missed_block: bool,
    /// The answer being taken holds a block this node found invalid.
    saw_invalid: bool,
    /// The peer's claim about its tip (`Message::Justified`): its hash and
    /// the epoch its unrealised justification reaches.
    claim: Option<(Hash256, u64)>,
    /// Qualified by that claim, not by work.
    by_claim: bool,
}

/// A qualified branch, fetched again with its proofs and downloaded.
struct Fetch {
    /// The walk again, for each header's rules and proof context.
    walk: BranchCheck,
    /// Received again with a good proof, not yet bound to what was weighed.
    unverified: Vec<Hash256>,
    /// Bound, not asked for yet, in order.
    queue: VecDeque<Hash256>,
    /// The last blocks asked for.
    asked: Vec<Hash256>,
    /// Which headers of the batch being checked have their blocks stored
    /// already (their proofs were checked then), from [`Presync::prepare`].
    stored: Vec<bool>,
}

impl Presync {
    /// Starts a presync from `fork`, a block this node has (the parent of
    /// the first header the peer sent).
    pub fn start(chain: &Chain, fork: &Hash256, limits: Limits) -> Result<Presync, PresyncError> {
        // Our locator always leads to a block we have, so this is a reply
        // overtaken by a reorg (or a confused peer): nothing to punish.
        let entry = chain.entry(fork).ok_or_else(|| {
            PresyncError::Stopped("headers that connect to nothing we have".into())
        })?;
        if entry.invalid {
            return Err(PresyncError::Misbehaving(
                "headers on an invalid branch".into(),
            ));
        }
        let mut must_pass = None;
        if let Some(checkpoint) = &chain.params().assumed_checkpoint {
            let leaving =
                || PresyncError::Stopped("a branch leaving the release's checkpoint".into());
            if entry.height >= checkpoint.height {
                // At or above it: the fork point's own branch must hold it.
                if chain.hash_on_branch(fork, checkpoint.height) != Some(checkpoint.hash) {
                    return Err(leaving());
                }
            } else if chain.hash_at(checkpoint.height) == Some(checkpoint.hash) {
                return Err(leaving());
            } else {
                must_pass = Some((checkpoint.height, checkpoint.hash));
            }
        }
        Ok(Presync {
            limits,
            params: chain.params(),
            fork: *fork,
            fork_height: entry.height,
            fork_work: entry.chain_work,
            walk: walk_from(chain, fork)?,
            must_pass,
            samples: Vec::new(),
            held: Vec::new(),
            dropped: false,
            seeds_below: BTreeMap::new(),
            more: true,
            fetch: None,
            proofs_checked: 0,
            progress: unix_now(),
            cut_by_clock: false,
            missed_block: false,
            saw_invalid: false,
            claim: None,
            by_claim: false,
        })
    }

    /// The peer's latest claim about its tip (`Message::Justified`).
    pub fn set_claim(&mut self, claim: Option<(Hash256, u64)>) {
        self.claim = claim;
    }

    /// Whether the qualified branch is in: its tip's block is stored.
    pub fn fetched_all(&self, chain: &Chain) -> bool {
        self.fetch.is_some() && chain.contains(&self.walk.tip_id())
    }

    /// The hash the peer's next reply must build on.
    pub fn follows(&self) -> Hash256 {
        match &self.fetch {
            Some(fetch) => fetch.walk.tip_id(),
            None => self.walk.tip_id(),
        }
    }

    /// Whether `hash` is one of this branch's blocks, cleared to download.
    pub fn expects(&self, hash: &Hash256) -> bool {
        self.fetch.as_ref().is_some_and(|f| f.asked.contains(hash))
    }

    /// The presync moved on (a block it expected came in).
    pub fn touch(&mut self, now: u64) {
        self.progress = now;
    }

    /// Whether it hasn't moved on for too long.
    pub fn stalled(&self, now: u64) -> bool {
        now.saturating_sub(self.progress) > self.limits.stall_secs
    }

    /// Whether weighing stopped at a header ahead of our clock.
    pub fn cut_by_clock(&self) -> bool {
        self.cut_by_clock
    }

    /// Whether it ended because a block it asked for didn't come in.
    pub fn missed_block(&self) -> bool {
        self.missed_block
    }

    pub fn is_qualified(&self) -> bool {
        self.fetch.is_some()
    }

    /// Proofs checked so far.
    pub fn proofs_checked(&self) -> u64 {
        self.proofs_checked
    }

    /// The height its proven headers reach: the branch's work is shown
    /// there, with real proofs, not just claimed.
    pub fn proven_height(&self) -> u64 {
        self.fork_height.saturating_add(self.proofs_checked)
    }

    /// Headers weighed so far.
    pub fn len(&self) -> u64 {
        self.walk.len()
    }

    pub fn is_empty(&self) -> bool {
        self.walk.len() == 0
    }

    /// Under the chain's lock, before [`Self::weigh`] or
    /// [`Self::check_proven`] of `headers`: the native seeds at or below
    /// the fork they need (few, each looked up once), and which of them
    /// have their blocks stored already.
    pub fn prepare(&mut self, chain: &Chain, headers: &[Hash256]) {
        // A branch through a block known to be invalid can never win: the
        // peer sending it again is misbehaving (and would otherwise make
        // us weigh and check it over and over).
        self.saw_invalid = headers
            .iter()
            .any(|h| chain.entry(h).is_some_and(|e| e.invalid));
        let first = match &self.fetch {
            Some(fetch) => fetch.walk.tip().1,
            None => self.walk.tip().1,
        } + 1;
        for height in first..first.saturating_add(headers.len() as u64) {
            let target = seed_height(height);
            if target > self.fork_height {
                break;
            }
            if !self.seeds_below.contains_key(&target) {
                if let Some(hash) = chain.hash_on_branch(&self.fork, target) {
                    self.seeds_below.insert(target, hash);
                }
            }
        }
        if let Some(fetch) = self.fetch.as_mut() {
            fetch.stored = headers
                .iter()
                .map(|h| chain.entry(h).is_some_and(|e| !e.invalid))
                .collect();
        }
    }

    /// Weighs the next headers (no proofs) the peer sent (`full`: as many
    /// as a reply holds, so more may follow). Needs no lock; then
    /// [`Self::next_step`] says what to do.
    pub fn weigh(&mut self, headers: &[DigestedHeader], full: bool) -> Result<(), PresyncError> {
        if self.fetch.is_some() {
            return Err(PresyncError::Misbehaving(
                "headers without proofs where proofs were asked for".into(),
            ));
        }
        if self.saw_invalid {
            return Err(PresyncError::Misbehaving(
                "a branch through a block known to be invalid".into(),
            ));
        }
        let now = unix_now();
        let params = self.params;
        let seeds_below = &self.seeds_below;
        let seed_below = |h: u64| seeds_below.get(&h).copied();
        let mut more = full;
        for digested in headers {
            let header = &digested.header;
            if header.prev_hash != self.walk.tip_id() {
                return Err(PresyncError::Misbehaving(
                    "headers that don't follow one another".into(),
                ));
            }
            if self.walk.len() >= self.limits.max_len {
                return Err(PresyncError::Misbehaving(
                    "a branch longer than a presync weighs".into(),
                ));
            }
            match self
                .walk
                .push(header, &digested.proof_digest, now, params, &seed_below)
            {
                Ok(_) => self.progress = now,
                // Ahead of our clock: not the peer's fault. The branch is
                // judged up to there; the rest waits for a later sync.
                Err(BlockError::TimeTooNew) => {
                    more = false;
                    self.cut_by_clock = true;
                    break;
                }
                // A local problem: just stop.
                Err(BlockError::PowEngine(_)) => {
                    return Err(PresyncError::Stopped(
                        "a header this node can't check".into(),
                    ))
                }
                Err(e) => return Err(PresyncError::Misbehaving(e.to_string())),
            }
            let hash = self.walk.tip_id();
            let height = self.walk.tip().1;
            if let Some((at, checkpoint)) = self.must_pass {
                if height == at {
                    if hash != checkpoint {
                        return Err(PresyncError::Stopped(
                            "a branch leaving the release's checkpoint".into(),
                        ));
                    }
                    self.must_pass = None;
                }
            }
            if (height - self.fork_height).is_multiple_of(self.limits.sample) {
                self.samples.push(hash);
            }
            if !self.dropped {
                if self.held.len() < self.limits.hold {
                    self.held.push(hash);
                } else {
                    // Too many to keep: bound by the samples instead.
                    self.held = Vec::new();
                    self.dropped = true;
                }
            }
        }
        self.more = more;
        Ok(())
    }

    /// Checks the next headers of a qualified branch, with their proofs,
    /// without the chain's lock (after [`Self::prepare`]): for each header,
    /// in chain order, its rules, its binding where it falls on a kept
    /// hash, then its proof (RandomX deferred to the end of the batch and
    /// grouped by seed, in order of first use, so a fake costs no cache
    /// build while a cheap proof is still to fail); the first failing proof
    /// ends it. (KawPow isn't deferred: its cheap pre-check runs first, and
    /// its context is built only for a header that passes it.) Then the
    /// batch is bound to what was weighed. A proof found
    /// good before (by another peer's presync, or with its block) isn't
    /// checked again. Headers past the weighed tip are left for a later
    /// presync. Then [`Self::next_step`] says what to do.
    pub fn check_proven(
        &mut self,
        headers: &[ProvenHeader],
        checks: &Mutex<ProofChecks>,
        own: &Mutex<PowCache>,
    ) -> Result<(), PresyncError> {
        let now = unix_now();
        let params = self.params;
        let (end, end_hash) = (self.walk.tip().1, self.walk.tip_id());
        let Some(start) = self.fetch.as_ref().map(|f| f.walk.tip().1) else {
            return Err(PresyncError::Misbehaving(
                "headers with proofs nobody asked for".into(),
            ));
        };
        if self.saw_invalid {
            return Err(PresyncError::Misbehaving(
                "a branch through a block known to be invalid".into(),
            ));
        }
        if headers.is_empty() && start < end {
            return Err(PresyncError::Moved(
                "no more headers of the branch it sent".into(),
            ));
        }
        let count = headers.len().min(end.saturating_sub(start) as usize);
        let headers = &headers[..count];
        let seeds_below = &self.seeds_below;
        let seed_below = |h: u64| seeds_below.get(&h).copied();
        let weighed_at = |height: u64| -> Option<Hash256> {
            let offset = height - self.fork_height;
            if !self.dropped {
                self.held.get((offset - 1) as usize).copied()
            } else if height == end {
                Some(end_hash)
            } else if offset.is_multiple_of(self.limits.sample) {
                // Sample k (from 1) is at offset k × sample.
                self.samples
                    .get((offset / self.limits.sample - 1) as usize)
                    .copied()
            } else {
                None
            }
        };
        let Some((mut walk, stored)) = self
            .fetch
            .as_ref()
            .map(|f| (f.walk.clone(), f.stored.clone()))
        else {
            return Ok(());
        };
        let mut deferred: Vec<Deferral> = Vec::new();
        let mut digests = Vec::with_capacity(count);
        let mut checked = 0u64;
        for (i, proven) in headers.iter().enumerate() {
            let header = &proven.header;
            let hash = proven.id();
            if header.prev_hash != walk.tip_id() {
                return Err(PresyncError::Misbehaving(
                    "headers that don't follow one another".into(),
                ));
            }
            // A kept hash at this height: compared before anything costly.
            if weighed_at(walk.tip().1 + 1).is_some_and(|w| w != hash) {
                return Err(PresyncError::Moved(
                    "headers that differ from the ones it sent before".into(),
                ));
            }
            // A proof checked before (with its block, or by another peer's
            // presync) isn't checked again.
            let digest = proven_digest(proven);
            let known = stored.get(i).copied().unwrap_or(false) || lock(checks).is_proven(&digest);
            // The rules before the proof (§2's order).
            let before = (!known).then(|| walk.clone());
            match walk.push(header, &proven.proof.digest(), now, params, &seed_below) {
                Ok(_) => {}
                Err(BlockError::TimeTooNew) | Err(BlockError::PowEngine(_)) => {
                    return Err(PresyncError::Stopped(
                        "a header this node can't check now".into(),
                    ))
                }
                Err(e) => return Err(PresyncError::Misbehaving(e.to_string())),
            }
            let Some(before) = before else {
                continue;
            };
            // Remembered as proven only once checked (below, after the
            // whole batch passed).
            digests.push(digest);
            // The node's engines if they hold the KawPow context this
            // header needs (RandomX is deferred, other proofs need none);
            // else presync's own, so nothing the active chain uses is
            // evicted, and no build holds the node's engines.
            let epoch = (header.algo == KAWPOW && matches!(proven.proof, PowProof::Native))
                .then(|| kawpow_epoch(before.next_height()));
            let mut main = lock(checks);
            let result = if epoch.is_none_or(|e| main.pow.has_kawpow(e)) {
                let mut engines = Deferred {
                    cache: &mut main.pow,
                    randomx: &mut deferred,
                    current: hash,
                };
                before.check_next_proof(header, &proven.proof, &mut engines, params, &seed_below)
            } else {
                drop(main);
                let mut own = lock(own);
                let mut engines = Deferred {
                    cache: &mut own,
                    randomx: &mut deferred,
                    current: hash,
                };
                before.check_next_proof(header, &proven.proof, &mut engines, params, &seed_below)
            };
            let was_deferred = deferred.last().is_some_and(|d| d.header == hash);
            if !was_deferred {
                checked += 1;
            }
            match result {
                Ok(_) => {}
                Err(BlockError::PowEngine(e)) => return Err(PresyncError::Stopped(e)),
                Err(e) => {
                    self.proofs_checked += checked;
                    return Err(PresyncError::BadProof(e.to_string()));
                }
            }
        }
        let randomx = check_deferred(deferred, checks, own);
        self.proofs_checked += checked + randomx.checked;
        if let Some(e) = randomx.failed {
            return Err(e);
        }
        {
            let mut guard = lock(checks);
            for digest in digests {
                guard.mark_proven(digest);
            }
        }
        if count > 0 {
            self.progress = now;
        }
        // Bound to what was weighed: at every height while all hashes are
        // held, else at each sample and at the weighed tip. Those not bound
        // yet were received just before this batch.
        let Some(fetch) = self.fetch.as_mut() else {
            return Ok(());
        };
        let first_unverified = start + 1 - fetch.unverified.len() as u64;
        fetch
            .unverified
            .extend(headers.iter().map(ProvenHeader::id));
        let mut bound_upto = 0usize;
        for (i, hash) in fetch.unverified.iter().enumerate() {
            if let Some(weighed) = weighed_at(first_unverified + i as u64) {
                if *hash != weighed {
                    return Err(PresyncError::Moved(
                        "headers that differ from the ones it sent before".into(),
                    ));
                }
                bound_upto = i + 1;
            }
        }
        let bound: Vec<Hash256> = fetch.unverified.drain(..bound_upto).collect();
        fetch.queue.extend(bound);
        fetch.walk = walk;
        Ok(())
    }

    /// Weighs headers and says what's next, with the chain at hand (tests,
    /// and anything not minding the lock).
    pub fn add(
        &mut self,
        chain: &Chain,
        headers: &[DigestedHeader],
        full: bool,
    ) -> Result<Next, PresyncError> {
        let hashes: Vec<Hash256> = headers.iter().map(DigestedHeader::id).collect();
        self.prepare(chain, &hashes);
        self.weigh(headers, full)?;
        Ok(self.next_step(chain))
    }

    /// Checks proven headers and says what's next, with the chain at hand.
    /// For tests: the node itself must not call this, since proof checks
    /// (and engine builds) would run while it holds the chain.
    pub fn add_proven(
        &mut self,
        chain: &Chain,
        headers: &[ProvenHeader],
    ) -> Result<Next, PresyncError> {
        let hashes: Vec<Hash256> = headers.iter().map(ProvenHeader::id).collect();
        self.prepare(chain, &hashes);
        self.check_proven(headers, &chain.proof_checks(), &chain.presync_pow())?;
        Ok(self.next_step(chain))
    }

    /// Fork choice's order (`consensus.md` §4.4): more work, or as much
    /// work and more blocks; and at least the release's minimum.
    fn beats_tip(&self, chain: &Chain) -> bool {
        let Some(tip) = chain.entry(&chain.tip_hash()) else {
            return false;
        };
        let work = self.fork_work + self.walk.work();
        let height = self.walk.tip().1;
        let beats = work > tip.chain_work || (work == tip.chain_work && height > tip.height);
        // Never a branch forking below our finalized checkpoint (§9 rule 1):
        // fork choice would refuse it (f5 review N5).
        let below_final = chain.own_final_height().is_ok_and(|h| self.fork_height < h);
        beats && !below_final && work >= chain.params().min_chain_work
    }

    /// Whether the branch may beat the tip by justification (`finality.md`
    /// §9 rules 3 and 5): the peer claims its tip, this branch's tip once
    /// all of it is weighed, reaches a later justified epoch than ours, and
    /// the branch is one fork choice would evaluate: forking at or above
    /// our finalized checkpoint, at most `fork_eval_depth` long and deep,
    /// with at least `fork_eval_min_work_bp` of our work over its heights.
    /// Checked when the blocks arrive; a false claim only wastes the
    /// peer's allowance of fruitless presyncs.
    fn claims_more_justification(&self, chain: &Chain) -> bool {
        let Some((tip, epoch)) = self.claim else {
            return false;
        };
        let (_, end) = self.walk.tip();
        if self.more || self.walk.tip_id() != tip {
            return false;
        }
        let ffg = &self.params.ffg;
        let depth = ffg.fork_eval_depth;
        if end.saturating_sub(self.fork_height) > depth
            || chain.height().saturating_sub(self.fork_height) > depth
        {
            return false;
        }
        let (Ok(ours), Ok(final_height)) = (chain.tip_justified_epoch(), chain.own_final_height())
        else {
            return false;
        };
        if epoch <= ours || self.fork_height < final_height {
            return false;
        }
        let Some(own_end) = chain
            .hash_at(end.min(chain.height()))
            .and_then(|h| chain.entry(&h))
        else {
            return false;
        };
        let own = own_end.chain_work.saturating_sub(self.fork_work);
        let theirs = self.walk.work();
        theirs.saturating_mul(U512::from(10_000u64))
            >= own.saturating_mul(U512::from(ffg.fork_eval_min_work_bp))
    }

    /// Whether the branch is one rule 6 must look at (`finality.md` §9): it
    /// forks below our finalized checkpoint, so it can never become our
    /// tip, but it may have finalised a checkpoint of its own, which the
    /// node must say loudly and offer the operator. Bounded as fork choice
    /// evaluates any branch (rule 5: within `fork_eval_depth`, with at
    /// least `fork_eval_min_work_bp` of our work over its heights).
    fn may_conflict(&self, chain: &Chain) -> bool {
        let below_final = chain.own_final_height().is_ok_and(|h| self.fork_height < h);
        if !below_final || self.more {
            return false;
        }
        let ffg = &self.params.ffg;
        let depth = ffg.fork_eval_depth;
        let end = self.walk.tip().1;
        if end.saturating_sub(self.fork_height) > depth
            || chain.height().saturating_sub(self.fork_height) > depth
        {
            return false;
        }
        let Some(own_end) = chain
            .hash_at(end.min(chain.height()))
            .and_then(|h| chain.entry(&h))
        else {
            return false;
        };
        let own = own_end.chain_work.saturating_sub(self.fork_work);
        let theirs = self.walk.work();
        // And the release's minimum chain work, as any branch fetched for
        // its work needs (f8 re-review).
        self.fork_work + theirs >= chain.params().min_chain_work
            && theirs.saturating_mul(U512::from(10_000u64))
                >= own.saturating_mul(U512::from(ffg.fork_eval_min_work_bp))
    }

    /// Under the chain's lock: whether the branch qualified, and what to
    /// ask the peer for next.
    pub fn next_step(&mut self, chain: &Chain) -> Next {
        if self.fetch.is_none() {
            let by_work = self.beats_tip(chain);
            // A branch fetched for its claim, or for rule 6's check, goes on
            // to the end; fork choice judges it once it is in.
            let by_claim =
                !by_work && (self.claims_more_justification(chain) || self.may_conflict(chain));
            if self.must_pass.is_none() && (by_work || by_claim) {
                self.by_claim = by_claim;
                match walk_from(chain, &self.fork) {
                    Ok(walk) => {
                        self.fetch = Some(Fetch {
                            walk,
                            unverified: Vec::new(),
                            queue: VecDeque::new(),
                            asked: Vec::new(),
                            stored: Vec::new(),
                        })
                    }
                    Err(_) => return Next::Done,
                }
            } else {
                return if self.more {
                    // Our branch's tip, then our locator: if the peer moved
                    // off that tip, its reply forks from a block we have.
                    let mut locator = vec![self.walk.tip_id()];
                    locator.extend(chain.locator());
                    locator.truncate(MAX_LOCATOR);
                    Next::MoreHeaders(locator)
                } else {
                    Next::Done
                };
            }
        }
        // Another branch may have overtaken this one meanwhile (and once
        // this one is all in, it is the tip, so nothing beats it). One
        // fetched for its claim goes on to the end: the peer's claim moves
        // with its tip meanwhile (f5 review N4), and fork choice judges it
        // once it is in.
        if !self.by_claim && !self.beats_tip(chain) {
            return Next::Done;
        }
        let end = self.walk.tip().1;
        let Some(fetch) = self.fetch.as_mut() else {
            return Next::Done;
        };
        // A block asked for that didn't come in (refused, or not sent):
        // this presync ends, and a new one starts from the tip.
        // (Usually our clock refused it; rare, and counted against the
        // peer only within the hourly allowance.)
        if fetch.asked.iter().any(|h| !chain.contains(h)) {
            self.missed_block = true;
            return Next::Done;
        }
        let mut wanted = Vec::new();
        while wanted.len() < MAX_INV {
            let Some(hash) = fetch.queue.pop_front() else {
                break;
            };
            if !chain.contains(&hash) {
                wanted.push(hash);
            }
        }
        fetch.asked = wanted.clone();
        if !wanted.is_empty() {
            Next::Download(wanted)
        } else if fetch.walk.tip().1 < end {
            let mut locator = vec![fetch.walk.tip_id()];
            locator.extend(chain.locator());
            locator.truncate(MAX_LOCATOR);
            Next::MoreProven(locator)
        } else {
            Next::Done
        }
    }
}

/// A walk from `fork`, as the node's chain gives its context.
fn walk_from(chain: &Chain, fork: &Hash256) -> Result<BranchCheck, PresyncError> {
    let entry = chain
        .entry(fork)
        .ok_or_else(|| PresyncError::Stopped("the fork point went missing".into()))?;
    let ancestry = chain
        .ancestry(fork)
        .map_err(|e| PresyncError::Stopped(e.to_string()))?;
    Ok(BranchCheck::new(
        entry.header,
        entry.id(),
        entry.height,
        ancestry,
        chain.ancestors(fork, MEDIAN_TIME_SPAN),
    ))
}

/// A RandomX check put off to the end of its batch.
struct Deferral {
    seed: Hash256,
    input: Vec<u8>,
    target: U256,
    header: Hash256,
}

/// Proof engines for one header of a batch: RandomX checks are recorded
/// and run after the batch's other proofs, grouped by seed (as the light
/// client does, multi-algo §8.4 A), so a branch costs at most one cache
/// build per seed per batch, and the seeds a batch may name are bounded by
/// the merged-seed rule (ADR 0061), which the walk checked first.
struct Deferred<'a> {
    cache: &'a mut PowCache,
    randomx: &'a mut Vec<Deferral>,
    current: Hash256,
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
        self.randomx.push(Deferral {
            seed: *seed,
            input: input.to_vec(),
            target,
            header: self.current,
        });
        // Deferred (ADR 0114): presync only judges the proof; the block's
        // own check works its output out again when it arrives.
        Ok(None)
    }
}

/// How a batch's RandomX checks went.
struct RandomXChecked {
    checked: u64,
    failed: Option<PresyncError>,
}

/// Runs a batch's RandomX checks seed by seed, seeds in order of first use
/// and each seed's headers in chain order, taking the proof engines one
/// check at a time; stops at the first failure.
fn check_deferred(
    mut deferred: Vec<Deferral>,
    checks: &Mutex<ProofChecks>,
    own: &Mutex<PowCache>,
) -> RandomXChecked {
    let mut first_use: BTreeMap<Hash256, usize> = BTreeMap::new();
    for (i, d) in deferred.iter().enumerate() {
        first_use.entry(d.seed).or_insert(i);
    }
    deferred.sort_by_key(|d| first_use.get(&d.seed).copied().unwrap_or(0));
    let mut checked = 0;
    // Presync's own engines, held for a whole seed's checks: other
    // presyncs wait rather than evict the VM mid-group, so a batch costs at
    // most one build per seed however many peers are presyncing (ADR 0061).
    let mut held: Option<(Hash256, std::sync::MutexGuard<'_, PowCache>)> = None;
    for d in deferred {
        checked += 1;
        if held.as_ref().is_some_and(|(seed, _)| *seed != d.seed) {
            held = None;
        }
        // The node's VM for the seed if it has one (taken per check, so
        // block checks aren't kept waiting); else presync's own.
        let result = match held.as_mut() {
            Some((_, own)) => own.randomx_work(&d.seed, &d.input, d.target),
            None => {
                let mut main = lock(checks);
                if main.pow.has_randomx(&d.seed) {
                    main.pow.randomx_work(&d.seed, &d.input, d.target)
                } else {
                    drop(main);
                    let mut own = lock(own);
                    let result = own.randomx_work(&d.seed, &d.input, d.target);
                    held = Some((d.seed, own));
                    result
                }
            }
        };
        let failed = match result {
            Ok(_) => continue,
            Err(BlockError::InsufficientWork) => PresyncError::BadProof(format!(
                "header {}: its proof of work doesn't meet its target",
                d.header
            )),
            Err(BlockError::PowEngine(e)) => PresyncError::Stopped(e),
            Err(e) => PresyncError::BadProof(e.to_string()),
        };
        return RandomXChecked {
            checked,
            failed: Some(failed),
        };
    }
    RandomXChecked {
        checked,
        failed: None,
    }
}

/// Whether a block nobody asked for, whose parent this node has, is taken
/// as it comes: only on a chain that has the release's checkpoint and
/// minimum work, and only if its branch leaves the active chain within
/// [`NEAR_TIP`] of the tip (a node that's behind syncs by presync). Blocks
/// a peer announced and we asked for are held to this too.
pub fn take_unasked(chain: &Chain, parent: &Hash256) -> bool {
    let params = chain.params();
    let Some(tip) = chain.entry(&chain.tip_hash()) else {
        return false;
    };
    if tip.chain_work < params.min_chain_work {
        return false;
    }
    if let Some(checkpoint) = &params.assumed_checkpoint {
        if chain.hash_at(checkpoint.height) != Some(checkpoint.hash) {
            return false;
        }
    }
    let mut cursor = *parent;
    loop {
        let Some(entry) = chain.entry(&cursor) else {
            return false;
        };
        if entry.height.saturating_add(NEAR_TIP) < tip.height {
            return false;
        }
        if chain.is_active(&cursor) {
            return true;
        }
        cursor = entry.header.prev_hash;
    }
}
