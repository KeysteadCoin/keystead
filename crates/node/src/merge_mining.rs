//! Monero merged mining through P2Pool (multi-algo §8.3, ADR 0071): the
//! three calls of P2Pool's merge-mining interface (`docs/MERGE_MINING.MD`
//! in P2Pool's repository), answered from this node.
//!
//! A KSTD block names its RandomX seed in its header, so the template must
//! carry the seed the Monero work is done with before P2Pool says which it
//! is (it sends the seed only with a solution). The node learns Monero's
//! seed for each Monero seed epoch from the solutions it receives (the
//! coinbase holds the Monero height): a template uses the seed learned for
//! the Monero height P2Pool asks with, else the merged seed this chain used
//! last, else the native seed. A solution under another seed is refused and
//! teaches the right one, so at most one solution is lost at each Monero
//! seed change (about every 68 hours).

use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;

use keystead_common::address;
use keystead_common::Hash256;
use keystead_consensus::block::PowProof;
use keystead_consensus::monero::{merge_mining_tag, unique_id, MoneroBlock, MoneroProof};
use keystead_consensus::multi::{seed_height, PowCache, PowEngines, RANDOMX};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{Block, BlockError, LockHash};
use primitive_types::{U256, U512};
use serde_json::{json, Value};

use crate::miner::build_template_carrying;
use crate::node::{lock, unix_now, Node};
use crate::work;

/// Templates kept for P2Pool (each up to about 1 MB), on the tip: P2Pool
/// may still solve a job it was given before the latest refresh.
const MAX_TEMPLATES: usize = 8;
/// Templates kept per payout address.
const TEMPLATES_PER_ADDRESS: usize = 4;
/// Monero seeds are learned only for seed heights within two epochs of the
/// newest learned (the current and previous epochs are all that matter).
const LEARNED_SPAN: u64 = 2 * 2_048;
/// A new seed is checked (one RandomX cache build) at most this often per
/// caller (pentest F-4: once a minute for everyone let one caller's bogus
/// seed use up the minute an honest P2Pool needed).
const LEARN_EVERY_SECS: u64 = 60;
/// Seed checks for all remote callers together in any minute, so many
/// addresses can't make the node build caches nonstop: about a second of
/// one core each. A caller on the node's own host (P2Pool, normally) isn't
/// counted, so remote callers can't use up its checks.
pub const SEED_CHECKS_PER_MINUTE: usize = 10;
/// A template is rebuilt at least this often, for new transactions.
const TEMPLATE_SECS: u64 = 30;

/// What the node keeps between P2Pool's calls.
#[derive(Default)]
pub struct MoneroWork {
    /// Templates by KSTD block hash (the aux hash), with when they were
    /// built and the address they pay.
    templates: BTreeMap<Hash256, (Block, u64, LockHash)>,
    /// Monero seed height -> seed, from solutions whose work under it
    /// checked out.
    learned: BTreeMap<u64, Hash256>,
    /// Who had seed checks, and when.
    seed_checks: SeedChecks,
    /// A seed check is running; its cache is out of the lock meanwhile.
    checking: bool,
    /// One RandomX cache, for checking a new seed's work.
    cache: Option<PowCache>,
}

/// The limits on seed checks (pentest F-4): one a minute per caller (by
/// [`crate::rpc::source_key`], so an IPv6 /64 is one caller) and
/// [`SEED_CHECKS_PER_MINUTE`] for every remote caller together (a local
/// one isn't counted there: [`crate::rpc::is_local`]). Every check is
/// charged, passed or not: a failed one cost the cache build too.
#[derive(Default)]
pub(crate) struct SeedChecks {
    /// Callers checked within the last minute, and when.
    by_caller: BTreeMap<IpAddr, u64>,
    /// When each check of the last minute was made, oldest first.
    recent: VecDeque<u64>,
}

impl SeedChecks {
    /// Whether `caller` may have a seed check at `now` (unix seconds); if
    /// so, it is counted. With `local_exempt` off (`--mm-local-exempt=false`,
    /// ADR 0086 item 15), a loopback caller counts like any other.
    pub(crate) fn admit(
        &mut self,
        caller: IpAddr,
        local_exempt: bool,
        now: u64,
    ) -> Result<(), &'static str> {
        // Only checks within the minute matter; the rest go, so both stay
        // no larger than a minute's checks.
        self.by_caller
            .retain(|_, at| now.saturating_sub(*at) < LEARN_EVERY_SECS);
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_sub(*at) >= LEARN_EVERY_SECS)
        {
            self.recent.pop_front();
        }
        if self.by_caller.contains_key(&caller) {
            return Err(
                "a new Monero seed from this address was checked less than a minute ago; \
                 try again shortly",
            );
        }
        let local = local_exempt && crate::rpc::is_local(caller);
        if !local && self.recent.len() >= SEED_CHECKS_PER_MINUTE {
            return Err("too many new Monero seeds were checked this minute; try again shortly");
        }
        self.by_caller.insert(caller, now);
        if !local {
            self.recent.push_back(now);
        }
        Ok(())
    }
}

/// Marks the end of a seed check when dropped, also if the check panics,
/// so learning can't stop for good.
struct Checking<'a>(&'a Node);

impl Drop for Checking<'_> {
    fn drop(&mut self) {
        lock(&self.0.monero).checking = false;
    }
}

/// An error answer: P2Pool shows the message.
pub struct MmError(pub String);

fn param<'a>(params: &'a Value, name: &str) -> Result<&'a str, MmError> {
    params[name]
        .as_str()
        .ok_or_else(|| MmError(format!("missing or invalid {name}")))
}

fn hash_param(params: &Value, name: &str) -> Result<Hash256, MmError> {
    param(params, name)?
        .parse()
        .map_err(|_| MmError(format!("{name} must be 64 hex characters")))
}

/// `merge_mining_get_chain_id`: KSTD's ID among aux chains on this network.
pub fn chain_id(node: &Node) -> Value {
    json!({
        "chain_id": unique_id(node.params.magic).to_string(),
        "ticker": "KSTD",
        "denomination": 100_000_000u64,
    })
}

/// P2Pool's difficulty for a KSTD target: it submits when the RandomX
/// result times this is below 2^256. `ceil(2^256 / (target + 1))` makes
/// every result that meets the target qualify; for large targets a few that
/// don't qualify too, and are refused by the node. Saturates at u64::MAX,
/// where P2Pool then submits more than needed (review L2).
fn difficulty(target: U256) -> u64 {
    let num = U512::one() << 256;
    let den = U512::from(target) + U512::one();
    let d = (num + den - U512::one()) / den;
    if d > U512::from(u64::MAX) {
        u64::MAX
    } else {
        d.low_u64()
    }
}

/// `merge_mining_get_aux_block`: a block for `address`, merged under the
/// Monero block at `height`. Answers `{}` when the template P2Pool holds
/// (`aux_hash`) is still current.
pub fn get_aux_block(node: &Node, params: &Value) -> Result<Value, MmError> {
    let finder = address::decode(node.params.hrp, param(params, "address")?)
        .map(LockHash)
        .map_err(|e| MmError(e.to_string()))?;
    let monero_height = params["height"]
        .as_u64()
        .ok_or_else(|| MmError("missing or invalid height".into()))?;
    let held = params["aux_hash"]
        .as_str()
        .and_then(|h| h.parse::<Hash256>().ok());
    let now = unix_now();

    // Fetched before the chain lock: it takes that lock itself.
    let votes = node.votes_for_tip();
    // The evidence's signatures, checked before the chain lock is taken.
    node.check_template_evidence();
    let chain = lock(&node.chain);
    let tip = chain.tip_hash();
    let ancestry = chain.ancestry(&tip).map_err(|e| MmError(e.to_string()))?;
    let height = ancestry.height;
    // Locked after `chain` and `mempool`, like every node lock it's last.
    let learned = lock(&node.monero)
        .learned
        .get(&seed_height(monero_height))
        .copied();
    let native = chain
        .native_seed(&tip, height)
        .map_err(|e| MmError(e.to_string()))?;
    let seed = learned
        .or_else(|| ancestry.seeds.most_recent(height))
        .unwrap_or(native);
    // A block naming a seed the rule refuses here can't be accepted
    // (review M3): say so rather than hand out work that's lost.
    if seed != native {
        ancestry.seeds.classify(&seed, height).map_err(|_| {
            MmError(format!(
                "Monero's current seed can't be used at KSTD height {height}: another seed \
                 was introduced fewer than 129 blocks ago (multi-algo §8.2)"
            ))
        })?;
    }
    // The one P2Pool holds, if it's still on the tip, under that seed, and
    // fresh enough.
    if let Some(held) = held {
        if let Some((block, built, _)) = lock(&node.monero).templates.get(&held) {
            if block.header.prev_hash == tip
                && block.header.extra == seed
                && now.saturating_sub(*built) < TEMPLATE_SECS
            {
                return Ok(json!({}));
            }
        }
    }
    let finality = node.finality_for(&chain);
    let mempool = lock(&node.mempool);
    let mut block =
        build_template_carrying(&chain, &mempool, finder, now, &votes, RANDOMX, &finality)
            .map_err(|e| MmError(e.to_string()))?;
    drop(mempool);
    let mut mm = lock(&node.monero);
    block.header.extra = seed;
    block.header.nonce = 0;
    let target = compact_to_target(block.header.bits)
        .ok_or_else(|| MmError("the template's bits are malformed".into()))?;
    // What P2Pool commits to: the header's commitment (ADR 0114: merged-mining
    // interfaces keep it; the block's id covers the proof P2Pool hasn't made yet).
    let hash = block.header.commitment();
    let reward = block.txs.first().map_or(0, |tx| {
        tx.outputs
            .iter()
            .filter(|o| o.lock == finder)
            .map(|o| o.amount.units())
            .sum::<u64>()
    });
    // Keep recent jobs on this tip (P2Pool may still solve one), up to a few
    // per address (review M2).
    mm.templates
        .retain(|_, (b, _, _)| b.header.prev_hash == tip);
    let mine: Vec<(u64, Hash256)> = mm
        .templates
        .iter()
        .filter(|(_, (_, _, to))| *to == finder)
        .map(|(h, (_, t, _))| (*t, *h))
        .collect();
    if mine.len() >= TEMPLATES_PER_ADDRESS {
        if let Some((_, oldest)) = mine.iter().min() {
            mm.templates.remove(oldest);
        }
    }
    while mm.templates.len() >= MAX_TEMPLATES {
        let oldest = mm
            .templates
            .iter()
            .min_by_key(|(_, (_, t, _))| *t)
            .map(|(h, _)| *h);
        match oldest {
            Some(h) => mm.templates.remove(&h),
            None => break,
        };
    }
    mm.templates.insert(hash, (block, now, finder));
    Ok(json!({
        // Opaque to P2Pool: the template's ID, which is its hash.
        "aux_blob": hash.to_string(),
        "aux_hash": hash.to_string(),
        "aux_diff": difficulty(target),
        "aux_height": height,
        "aux_reward": reward,
    }))
}

/// `merge_mining_submit_solution`: a Monero block holding the merge-mining
/// tag, with KSTD's branch in the aux tree. The node builds the proof from
/// the block itself; P2Pool's `path` isn't used (the branch's shape comes
/// from KSTD's slot, §8.3).
/// Whether a solution names a job this node issued and still holds: the
/// cheap check made before a solution is charged against the listener's
/// rate limit, so junk can't use up an honest P2Pool's allowance.
pub fn names_a_job(node: &Node, params: &Value) -> bool {
    hash_param(params, "aux_blob").is_ok_and(|id| lock(&node.monero).templates.contains_key(&id))
}

/// `caller` is the caller's [`crate::rpc::source_key`], which a new seed's
/// check is charged to; `local_exempt` is the listener's
/// `--mm-local-exempt` setting.
pub fn submit_solution(
    node: &Node,
    params: &Value,
    caller: IpAddr,
    local_exempt: bool,
) -> Result<Value, MmError> {
    let id = hash_param(params, "aux_blob")?;
    if hash_param(params, "aux_hash")? != id {
        return Err(MmError("aux_hash isn't the template's".into()));
    }
    let seed = hash_param(params, "seed_hash")?;
    let blob = hex::decode(param(params, "blob")?).map_err(|_| MmError("blob isn't hex".into()))?;
    let monero = MoneroBlock::parse(&blob).map_err(|e| MmError(e.into()))?;
    let aux_branch = params["merkle_proof"]
        .as_array()
        .ok_or_else(|| MmError("missing merkle_proof".into()))?
        .iter()
        .map(|h| {
            h.as_str()
                .and_then(|s| s.parse::<Hash256>().ok())
                .map(|h| h.0)
                .ok_or_else(|| MmError("merkle_proof must be 64-hex-character hashes".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let tag = merge_mining_tag(&monero.coinbase[monero.coinbase_tx.extra.clone()])
        .map_err(|e| MmError(e.into()))?;

    let mut block = lock(&node.monero)
        .templates
        .get(&id)
        .map(|(b, _, _)| b.clone())
        .ok_or_else(|| MmError("unknown or expired aux block".into()))?;
    let aux_index = keystead_consensus::monero::aux_slot(
        &unique_id(node.params.magic),
        tag.aux_nonce,
        tag.n_aux_chains,
    );
    let monero_height = monero.coinbase_tx.height;
    let proof = MoneroProof {
        tx_count: monero.tx_count(),
        tx_branch: monero.tx_branch(),
        monero_header: monero.header,
        coinbase: monero.coinbase,
        aux_index,
        aux_count: tag.n_aux_chains,
        aux_branch,
    };
    if block.header.extra != seed {
        learn(
            node,
            &block,
            &proof,
            seed,
            monero_height,
            caller,
            local_exempt,
        )?;
        return Err(MmError(
            "the template was built for another Monero seed; the next one uses this seed".into(),
        ));
    }
    block.pow_proof = PowProof::Monero(Box::new(proof));
    work::submit(node, &block).map_err(|e| MmError(e.to_string()))?;
    lock(&node.monero).templates.remove(&id);
    Ok(json!({"status": "accepted"}))
}

/// Learns Monero's seed for the epoch of `monero_height` from a solution
/// built under it, but only if the work checks out: RandomX keyed by `seed`
/// over the solution's hashing blob meets the template's target (review M1:
/// otherwise anyone reaching the listener could name a false seed and have
/// P2Pool's real work refused). Each new seed costs a RandomX cache build,
/// so checks are limited ([`SeedChecks`]) and run one at a time, with the
/// cache built outside the `node.monero` lock so other merge-mining calls
/// don't wait on it.
fn learn(
    node: &Node,
    block: &Block,
    proof: &MoneroProof,
    seed: Hash256,
    monero_height: u64,
    caller: IpAddr,
    local_exempt: bool,
) -> Result<(), MmError> {
    let epoch = seed_height(monero_height);
    let target = compact_to_target(block.header.bits)
        .ok_or_else(|| MmError("the template's bits are malformed".into()))?;
    let blob = proof
        .hashing_blob(&block.header.commitment(), &unique_id(node.params.magic))
        .map_err(|e| MmError(e.to_string()))?;
    let mut cache = {
        let mut mm = lock(&node.monero);
        if mm.learned.get(&epoch) == Some(&seed) {
            return Ok(());
        }
        if let Some(&newest) = mm.learned.keys().next_back() {
            if epoch + LEARNED_SPAN < newest {
                return Err(MmError("a Monero height far behind the ones seen".into()));
            }
        }
        // One at a time: each holds a RandomX cache (256 MiB) while it runs.
        // Not charged to the caller, who may try again at once.
        if mm.checking {
            return Err(MmError(
                "another new Monero seed is being checked; try again shortly".into(),
            ));
        }
        mm.seed_checks
            .admit(caller, local_exempt, unix_now())
            .map_err(|e| MmError(e.into()))?;
        mm.checking = true;
        mm.cache
            .take()
            .unwrap_or_else(|| PowCache::with_capacity(1, 1))
    };
    let meets = {
        let _checking = Checking(node);
        match cache.randomx_work(&seed, &blob, target) {
            Ok(_) => Ok(true),
            Err(BlockError::InsufficientWork) => Ok(false),
            Err(e) => Err(e),
        }
    };
    let mut mm = lock(&node.monero);
    mm.cache = Some(cache);
    let meets = meets.map_err(|e| MmError(e.to_string()))?;
    if !meets {
        return Err(MmError(
            "the solution's work under that seed doesn't meet the target".into(),
        ));
    }
    mm.learned.insert(epoch, seed);
    let newest = *mm.learned.keys().next_back().unwrap_or(&epoch);
    mm.learned.retain(|h, _| *h + LEARNED_SPAN >= newest);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// Pentest F-4: one caller's seed check doesn't use up another's; each
    /// caller has one a minute, and everyone together
    /// [`SEED_CHECKS_PER_MINUTE`].
    #[test]
    fn seed_checks_are_limited_per_caller_and_in_all() {
        let mut checks = SeedChecks::default();
        let now = 1_000_000;
        assert!(checks.admit(ip("192.0.2.1"), true, now).is_ok());
        // The same caller again within the minute: refused.
        let e = checks.admit(ip("192.0.2.1"), true, now + 59).unwrap_err();
        assert!(e.contains("this address") && e.contains("try again shortly"));
        // Another caller in the same minute: checked.
        assert!(checks.admit(ip("192.0.2.2"), true, now + 1).is_ok());
        for i in 3..=SEED_CHECKS_PER_MINUTE {
            assert!(checks
                .admit(IpAddr::from([192, 0, 2, i as u8]), true, now + 2)
                .is_ok());
        }
        // The minute's checks are used up, for any caller.
        let e = checks.admit(ip("198.51.100.1"), true, now + 3).unwrap_err();
        assert!(e.contains("this minute"));
        // A minute on, both limits have room again, and nothing is kept
        // beyond the minute.
        assert!(checks.admit(ip("192.0.2.1"), true, now + 60).is_ok());
        assert!(checks.admit(ip("198.51.100.1"), true, now + 61).is_ok());
        assert!(checks.by_caller.len() <= SEED_CHECKS_PER_MINUTE);
    }

    /// Review of F-4: remote callers using up the minute's checks don't
    /// starve a P2Pool on the node's own host, which still has only one a
    /// minute itself, and isn't counted against the remote ones.
    #[test]
    fn remote_seed_checks_cannot_starve_a_local_p2pool() {
        let mut checks = SeedChecks::default();
        let now = 1_000_000;
        for i in 1..=SEED_CHECKS_PER_MINUTE {
            assert!(checks
                .admit(IpAddr::from([192, 0, 2, i as u8]), true, now)
                .is_ok());
        }
        assert!(checks.admit(ip("198.51.100.1"), true, now).is_err());
        assert!(checks.admit(ip("127.0.0.1"), true, now + 1).is_ok());
        let e = checks.admit(ip("127.0.0.1"), true, now + 2).unwrap_err();
        assert!(e.contains("this address"));
        // IPv6 loopback, keyed as the listener keys it.
        let v6 = crate::rpc::source_key(ip("::1"));
        assert!(checks.admit(v6, true, now + 3).is_ok());
        // Another 127.x address isn't exempt: the minute's checks are used.
        assert!(checks.admit(ip("127.9.9.9"), true, now + 3).is_err());
        assert_eq!(checks.recent.len(), SEED_CHECKS_PER_MINUTE);
    }

    /// ADR 0086 item 15: with the local exemption off, a loopback caller's
    /// seed check counts against the minute's checks for everyone, and
    /// waits once they're used up.
    #[test]
    fn without_the_local_exemption_loopback_seed_checks_are_counted() {
        let mut checks = SeedChecks::default();
        let now = 1_000_000;
        assert!(checks.admit(ip("127.0.0.1"), false, now).is_ok());
        assert_eq!(checks.recent.len(), 1, "counted");
        for i in 2..=SEED_CHECKS_PER_MINUTE {
            assert!(checks
                .admit(IpAddr::from([192, 0, 2, i as u8]), false, now)
                .is_ok());
        }
        let v6 = crate::rpc::source_key(ip("::1"));
        let e = checks.admit(v6, false, now + 1).unwrap_err();
        assert!(e.contains("this minute"), "{e}");
    }
}
