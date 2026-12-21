//! Jobs and shares. A job is a block template the node made paying the
//! pool, plus a share target easier than the block's. A share is a nonce
//! (and for KawPow the mix) whose proof of work meets the share target;
//! one that also meets the block's target is a block.
//!
//! The proof is checked here with the same pieces and byte orders as
//! consensus (`keystead_consensus::multi::check_pow`; multi-algo §3), only
//! against the share target as well. Consensus itself is not changed: the
//! node checks every block the pool hands it again in full.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Mutex;

use keystead_common::{Encode, Hash256};
use keystead_consensus::multi::{
    self, kawpow_header_hash, meets_target, result_order, ByteOrder, PowEngines,
};
use keystead_consensus::{Block, BlockHeader, LockHash};
use keystead_pow_algos::{kawpow_epoch, kawpow_final, scrypt_1024_1_1};
use primitive_types::U256;

use crate::pplns::difficulty;

/// The most distinct shares one session may send for one job; past it,
/// that session's shares for the job are refused (others' are not).
pub const MAX_SEEN_PER_JOB: usize = 100_000;
/// Bits of the nonce a session's prefix fills (review of the pool, H2):
/// each session mines its own range, so two miners never send the same
/// share, and one can't crowd another out.
pub const PREFIX_SHIFT: u32 = 48;
/// Jobs kept per algorithm: a share for an older job is refused.
pub const JOBS_KEPT: usize = 8;

/// A block template being mined by the pool's miners.
pub struct Job {
    /// 8 lowercase hex characters.
    pub id: String,
    pub algo: u8,
    pub height: u64,
    pub block: Block,
    pub share_target: U256,
    pub block_target: U256,
    /// What the block pays the pool, in base units.
    pub reward: u64,
    /// Each share's weight (its difficulty, [`difficulty`]).
    pub share_weight: u64,
    /// The block's own difficulty: how far back its PPLNS window reaches.
    pub block_weight: u64,
}

impl Job {
    /// A job from a template paying `pool`: refused if the template pays it
    /// nothing or its target is unreadable. The share target is never
    /// harder than the block's.
    pub fn new(
        id: u32,
        block: Block,
        height: u64,
        pool: LockHash,
        share_target: U256,
        limit: U256,
    ) -> Result<Job, String> {
        let block_target = keystead_consensus::pow::compact_to_target(block.header.bits)
            .ok_or("the template's bits are malformed")?;
        let reward = block
            .txs
            .first()
            .map(|cb| {
                cb.outputs
                    .iter()
                    .filter(|o| o.lock == pool)
                    .fold(0u64, |s, o| s.saturating_add(o.amount.units()))
            })
            .unwrap_or(0);
        if reward == 0 {
            return Err("the template pays the pool nothing".into());
        }
        let share_target = share_target.max(block_target);
        Ok(Job {
            id: format!("{id:08x}"),
            algo: block.header.algo,
            height,
            share_weight: difficulty(limit, share_target),
            block_weight: difficulty(limit, block_target),
            block,
            share_target,
            block_target,
            reward,
        })
    }

    /// The header miners hash (nonce and, but for RandomX's seed, extra
    /// zeroed), as sent in a notice.
    pub fn header_bytes(&self) -> Vec<u8> {
        let mut h = self.block.header;
        h.nonce = 0;
        if h.algo != multi::RANDOMX {
            h.extra = Hash256::default();
        }
        h.to_bytes()
    }

    /// The share target as 32 bytes, big-endian.
    pub fn target_bytes(&self) -> [u8; 32] {
        let mut out = [0u8; 32];
        self.share_target.to_big_endian(&mut out);
        out
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShareError {
    #[error("unknown or stale job")]
    Stale,
    #[error("duplicate share")]
    Duplicate,
    #[error("low difficulty share")]
    LowDifficulty,
    #[error("a KawPow share needs its mix, and only KawPow shares carry one")]
    BadMix,
    #[error("the job takes no more shares from this session")]
    Full,
    #[error("the nonce is outside this session's range")]
    OutOfRange,
    #[error("the share couldn't be checked: {0}")]
    Engine(String),
    /// ASIC lanes: the header's time is outside what the job allows.
    #[error("ntime out of range")]
    BadTime,
    /// ASIC lanes: version bits outside the agreed mask (BIP310).
    #[error("version bits outside the agreed mask")]
    BadVersion,
}

/// A share that met the share target: its header, and whether it is a
/// block too.
#[derive(Debug)]
pub struct Accepted {
    pub header: BlockHeader,
    pub block: bool,
}

/// Shares seen, per job id: (nonce, mix).
type SeenByJob = HashMap<String, HashSet<(u64, [u8; 32])>>;

/// One session's shares, per job, to refuse one sent twice. Only the jobs
/// still kept are remembered.
#[derive(Default)]
pub struct Seen(Mutex<SeenByJob>);

impl Seen {
    /// Records a share, refusing one already seen, and any past
    /// [`MAX_SEEN_PER_JOB`] for the job. `keep`: whether a job id is still
    /// current (older ones are forgotten).
    pub fn insert(
        &self,
        job: &str,
        nonce: u64,
        mix: Option<[u8; 32]>,
        keep: impl Fn(&str) -> bool,
    ) -> Result<(), ShareError> {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() > JOBS_KEPT * 4 {
            seen.retain(|id, _| keep(id));
        }
        let set = seen.entry(job.to_string()).or_default();
        let key = (nonce, mix.unwrap_or_default());
        if set.contains(&key) {
            return Err(ShareError::Duplicate);
        }
        if set.len() >= MAX_SEEN_PER_JOB {
            return Err(ShareError::Full);
        }
        set.insert(key);
        Ok(())
    }
}

/// Checks a share for `job`, cheap checks first. `engines` is locked only
/// for RandomX and KawPow, which need its caches (review H4): SHA-256d and
/// Scrypt shares never wait on them.
pub fn check<E: PowEngines>(
    job: &Job,
    nonce: u64,
    mix: Option<[u8; 32]>,
    engines: &Mutex<E>,
) -> Result<Accepted, ShareError> {
    let kawpow = job.algo == multi::KAWPOW;
    if kawpow != mix.is_some() {
        return Err(ShareError::BadMix);
    }
    let engines = || engines.lock().unwrap_or_else(|e| e.into_inner());
    let mut header = job.block.header;
    header.nonce = nonce;
    let order = result_order(job.algo).map_err(|e| ShareError::Engine(e.to_string()))?;
    let result: [u8; 32] = match job.algo {
        multi::SHA256D => header.commitment().0,
        multi::SCRYPT => scrypt_1024_1_1(&header.to_bytes()),
        multi::RANDOMX => engines()
            .randomx(&header.extra)
            .map_err(|e| ShareError::Engine(e.to_string()))?
            .hash(&header.to_bytes()),
        _ => {
            let mix = mix.unwrap_or_default();
            header.extra = Hash256(mix);
            let header_hash = kawpow_header_hash(&header);
            // The cheap final hash from the claimed mix first.
            let pre = kawpow_final(job.height, &header_hash, &mix, nonce)
                .map_err(|e| ShareError::Engine(e.to_string()))?;
            if !meets_target(&pre, ByteOrder::Big, job.share_target) {
                return Err(ShareError::LowDifficulty);
            }
            let full = engines()
                .kawpow(kawpow_epoch(job.height))
                .map_err(|e| ShareError::Engine(e.to_string()))?
                .hash(job.height, &header_hash, nonce)
                .map_err(|e| ShareError::Engine(e.to_string()))?;
            if full.mix != mix {
                return Err(ShareError::LowDifficulty);
            }
            full.final_hash
        }
    };
    if !meets_target(&result, order, job.share_target) {
        return Err(ShareError::LowDifficulty);
    }
    Ok(Accepted {
        header,
        block: meets_target(&result, order, job.block_target),
    })
}

/// The jobs miners may submit to, per algorithm, newest last; and the tip
/// they build on (a job on another tip is stale).
#[derive(Default)]
pub struct Jobs {
    by_algo: BTreeMap<u8, VecDeque<std::sync::Arc<Job>>>,
    next: u32,
}

impl Jobs {
    pub fn next_id(&mut self) -> u32 {
        self.next = self.next.wrapping_add(1);
        self.next
    }

    /// Adds a job; jobs on another tip than its are dropped (their shares
    /// are stale), and at most [`JOBS_KEPT`] kept.
    pub fn add(&mut self, job: Job) -> std::sync::Arc<Job> {
        let job = std::sync::Arc::new(job);
        let list = self.by_algo.entry(job.algo).or_default();
        list.retain(|j| j.block.header.prev_hash == job.block.header.prev_hash);
        list.push_back(std::sync::Arc::clone(&job));
        while list.len() > JOBS_KEPT {
            list.pop_front();
        }
        job
    }

    pub fn get(&self, algo: u8, id: &str) -> Option<std::sync::Arc<Job>> {
        self.by_algo
            .get(&algo)?
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    /// Drops `algo`'s jobs that don't build on `tip`, and says how many.
    /// For a new tip the node gives no template for yet (waiting for stake
    /// votes, say): a block found on an older tip can only be refused, so
    /// shares on those jobs are stale rather than credited as found blocks.
    pub fn retire(&mut self, algo: u8, tip: &Hash256) -> usize {
        let Some(list) = self.by_algo.get_mut(&algo) else {
            return 0;
        };
        let before = list.len();
        list.retain(|j| j.block.header.prev_hash == *tip);
        before - list.len()
    }

    pub fn latest(&self, algo: u8) -> Option<std::sync::Arc<Job>> {
        self.by_algo.get(&algo)?.back().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::multi::PowCache;
    use keystead_consensus::{Network, TxOut};

    fn pool() -> LockHash {
        LockHash([7; 32])
    }

    /// A SHA-256d block paying the pool 1,000 units at `bits`.
    fn template(bits: u32, prev: u8) -> Block {
        let mut block = Network::Regtest.params().genesis_block();
        block.header.prev_hash = Hash256([prev; 32]);
        block.header.bits = bits;
        block.header.algo = multi::SHA256D;
        block.txs[0].outputs = vec![TxOut::pay(Amount::from_units(1_000), pool())];
        block
    }

    #[test]
    fn a_share_is_checked_against_the_share_target_and_the_block_s() {
        // The block target is nearly impossible; the share target trivial.
        let job = Job::new(1, template(0x0300_0001, 1), 5, pool(), U256::MAX, U256::MAX).unwrap();
        assert_eq!(job.reward, 1_000);
        let engines = Mutex::new(PowCache::default());
        let a = check(&job, 1, None, &engines).unwrap();
        assert!(!a.block);
        assert_eq!(a.header.nonce, 1);
        assert_eq!(
            check(&job, 2, Some([0; 32]), &engines).unwrap_err(),
            ShareError::BadMix
        );
        // A share target of zero: nothing meets it.
        let hard = Job::new(
            2,
            template(0x0300_0001, 1),
            5,
            pool(),
            U256::zero(),
            U256::MAX,
        )
        .unwrap();
        // The share target is never harder than the block's.
        assert_eq!(hard.share_target, hard.block_target);
        assert_eq!(
            check(&hard, 3, None, &engines).unwrap_err(),
            ShareError::LowDifficulty
        );
    }

    #[test]
    fn a_share_that_meets_the_block_target_is_a_block() {
        // bits for the easiest target: every hash meets it.
        let job = Job::new(1, template(0x2100_ffff, 1), 5, pool(), U256::MAX, U256::MAX).unwrap();
        let a = check(&job, 9, None, &Mutex::new(PowCache::default())).unwrap();
        assert!(a.block);
    }

    #[test]
    fn a_share_sent_twice_by_one_session_is_refused_not_another_s() {
        let (mine, theirs) = (Seen::default(), Seen::default());
        mine.insert("00000001", 5, None, |_| true).unwrap();
        assert_eq!(
            mine.insert("00000001", 5, None, |_| true),
            Err(ShareError::Duplicate)
        );
        // Another session, or another job: its own.
        theirs.insert("00000001", 5, None, |_| true).unwrap();
        mine.insert("00000002", 5, None, |_| true).unwrap();
    }

    #[test]
    fn a_template_paying_the_pool_nothing_is_refused() {
        assert!(Job::new(
            1,
            template(0x2100_ffff, 1),
            5,
            LockHash([1; 32]),
            U256::MAX,
            U256::MAX
        )
        .is_err());
    }

    #[test]
    fn jobs_on_an_old_tip_go_and_at_most_a_few_are_kept() {
        let mut jobs = Jobs::default();
        let a = Job::new(
            jobs.next_id(),
            template(0x2100_ffff, 1),
            5,
            pool(),
            U256::MAX,
            U256::MAX,
        )
        .unwrap();
        let a_id = a.id.clone();
        jobs.add(a);
        assert!(jobs.get(multi::SHA256D, &a_id).is_some());
        for _ in 0..(JOBS_KEPT + 2) {
            let j = Job::new(
                jobs.next_id(),
                template(0x2100_ffff, 1),
                5,
                pool(),
                U256::MAX,
                U256::MAX,
            )
            .unwrap();
            jobs.add(j);
        }
        assert!(jobs.get(multi::SHA256D, &a_id).is_none());
        // A new tip: every job on the old one is stale.
        let old = jobs.latest(multi::SHA256D).unwrap().id.clone();
        let b = Job::new(
            jobs.next_id(),
            template(0x2100_ffff, 2),
            6,
            pool(),
            U256::MAX,
            U256::MAX,
        )
        .unwrap();
        jobs.add(b);
        assert!(jobs.get(multi::SHA256D, &old).is_none());
    }

    #[test]
    fn retiring_drops_only_that_lanes_jobs_on_another_tip() {
        let mut jobs = Jobs::default();
        let job = |jobs: &mut Jobs, prev: u8, algo: u8| {
            let mut block = template(0x2100_ffff, prev);
            block.header.algo = algo;
            Job::new(jobs.next_id(), block, 5, pool(), U256::MAX, U256::MAX).unwrap()
        };
        let old = job(&mut jobs, 1, multi::SHA256D);
        let old_id = old.id.clone();
        jobs.add(old);
        let other = job(&mut jobs, 1, multi::SCRYPT);
        let other_id = other.id.clone();
        jobs.add(other);

        // The tip is still the jobs' own: nothing goes.
        assert_eq!(jobs.retire(multi::SHA256D, &Hash256([1; 32])), 0);
        assert!(jobs.get(multi::SHA256D, &old_id).is_some());
        // A new tip with no template for it yet: the lane's old job goes,
        // the other lane's stays until its own refresh.
        assert_eq!(jobs.retire(multi::SHA256D, &Hash256([2; 32])), 1);
        assert!(jobs.get(multi::SHA256D, &old_id).is_none());
        assert!(jobs.get(multi::SCRYPT, &other_id).is_some());
        // A lane with no jobs at all.
        assert_eq!(jobs.retire(multi::RANDOMX, &Hash256([2; 32])), 0);
    }
}
