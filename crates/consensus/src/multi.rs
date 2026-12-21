//! Multi-algorithm proof of work (`docs/spec/multi-algo.md` revision 3,
//! ADR 0068): the four algorithms' proofs, each algorithm's difficulty, the
//! cap and its escape, the work fork choice counts, and the native RandomX
//! seed.
//!
//! Everything here is a function of headers: what a block's ancestors look
//! like comes in as an [`Ancestry`], which the node and the light client
//! build from their own block indexes.

use std::collections::BTreeMap;

use keystead_common::{Encode, Hash256};
use keystead_pow_algos::{kawpow_epoch, kawpow_final, scrypt_1024_1_1, KawPowContext, RandomX};
use primitive_types::{U256, U512};

use crate::auxpow::{AUXPOW_CHAIN_ID, MAX_POW_PROOF};
use crate::block::{BlockHeader, PowProof};
use crate::error::BlockError;
use crate::monero::unique_id;
use crate::params::Params;
use crate::pow::{block_work, compact_to_target, lwma, target_to_compact, HeaderInfo};
use crate::seeds::MergedSeeds;

/// The four algorithms (§1), in id order.
pub const ALGOS: usize = 4;
pub const SHA256D: u8 = 0;
pub const SCRYPT: u8 = 1;
pub const RANDOMX: u8 = 2;
pub const KAWPOW: u8 = 3;

/// The algorithm's name, as the RPC and the miner write it.
pub fn algo_name(algo: u8) -> Option<&'static str> {
    match algo {
        SHA256D => Some("sha256d"),
        SCRYPT => Some("scrypt"),
        RANDOMX => Some("randomx"),
        KAWPOW => Some("kawpow"),
        _ => None,
    }
}

/// The algorithm with that name.
pub fn algo_by_name(name: &str) -> Option<u8> {
    (0..ALGOS as u8).find(|&a| algo_name(a) == Some(name))
}

/// LWMA's window per algorithm (§7).
pub const ALGO_LWMA_WINDOW: usize = 60;
/// Figures in an algorithm's reference (§6.1).
pub const REFERENCE_WINDOW: usize = 101;
/// Blocks an algorithm may stop before its reference fades, and over how
/// many it fades to the limit (§6.1).
pub const FADE_GRACE: u64 = 25;
pub const FADE_SPAN: u64 = 75;
/// The cap (§7, ADR 0056): no algorithm more than `CAP_LIMIT` of
/// `CAP_WINDOW` blocks, while at least `CAP_ACTIVE_ALGOS` algorithms each
/// have `CAP_ACTIVE_BLOCKS` among a block's last `CAP_WINDOW` ancestors.
pub const CAP_WINDOW: usize = 100;
pub const CAP_LIMIT: usize = 40;
pub const CAP_ACTIVE_ALGOS: usize = 3;
pub const CAP_ACTIVE_BLOCKS: usize = 10;
/// Monero's RandomX seed schedule (§8.1).
pub const SEED_EPOCH: u64 = 2_048;
pub const SEED_LAG: u64 = 64;

/// One algorithm's history among a block's ancestors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlgoHistory {
    /// Its last blocks among the ancestors, at any depth, oldest first:
    /// at least the last `REFERENCE_WINDOW` (fewer only if there are
    /// fewer). Genesis counts as no algorithm's block.
    pub samples: Vec<HeaderInfo>,
    /// The height of the latest of them.
    pub last_height: Option<u64>,
}

/// What the multi-algorithm rules need about the ancestors of a block at
/// `height`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ancestry {
    pub height: u64,
    /// The algorithms of its last `CAP_WINDOW` ancestors, oldest first
    /// (fewer near genesis, which isn't counted).
    pub window: Vec<u8>,
    pub algos: [AlgoHistory; ALGOS],
    /// The merged-seed state after the parent (§8.2).
    pub seeds: MergedSeeds,
}

impl Ancestry {
    /// The ancestry of the block after `header`, which sits at `height`
    /// with `native_seed` its native RandomX seed: `header` appended to the
    /// window and to its algorithm's history, and the merged-seed state
    /// moved on if it names a merged seed. Exactly what reading the next
    /// block's ancestors from an index would give (genesis isn't counted).
    pub fn advance(
        &mut self,
        header: &BlockHeader,
        height: u64,
        native_seed: &Hash256,
    ) -> Result<(), BlockError> {
        if header.algo == RANDOMX && header.extra != *native_seed {
            self.seeds = self.seeds.apply(&header.extra, height)?.0;
        }
        self.height = height + 1;
        self.window.push(header.algo);
        if self.window.len() > CAP_WINDOW {
            self.window.remove(0);
        }
        let history = &mut self.algos[algo_index(header.algo)?];
        history.samples.push(HeaderInfo::from(header));
        if history.samples.len() > REFERENCE_WINDOW {
            history.samples.remove(0);
        }
        history.last_height = Some(height);
        Ok(())
    }
}

/// The required bits for the next block of `algo` (§7): LWMA-1 over that
/// algorithm's last 61 blocks at `algo_spacing`, never easier than its
/// limit; its starting bits with fewer than `params.start_hold` of them
/// (the harder of the starting bits and the limit); on mainnet, through
/// its 61st block, within `params.warmup_step_limit` of its previous
/// block's target; and always the limit on regtest.
pub fn next_bits(algo: u8, ancestry: &Ancestry, params: &Params) -> Result<u32, BlockError> {
    let a = algo_index(algo)?;
    let limit = params.pow_limits[a];
    if params.no_retarget {
        return Ok(limit);
    }
    if ancestry.algos[a].samples.len() < params.start_hold {
        let start = params.start_bits[a];
        return Ok(match (compact_to_target(start), compact_to_target(limit)) {
            (Some(s), Some(l)) if s <= l => start,
            _ => limit,
        });
    }
    let samples = &ancestry.algos[a].samples;
    let bits = lwma(samples, ALGO_LWMA_WINDOW, params.algo_spacing, limit);
    // Warm-up (mainnet): until the lane has a full window, its target moves
    // at most `warmup_step_limit`x from its previous block's, either way,
    // and never past the limit. A block stamped up to the future limit
    // ahead makes the next few honest solves count as 1 s (timestamps are
    // made monotonic), which without this made the next target tens of
    // times too hard (separate review of b39c4ba).
    let step = params.warmup_step_limit;
    if step == 0 || samples.len() > ALGO_LWMA_WINDOW {
        return Ok(bits);
    }
    let (Some(next), Some(prev), Some(limit_target)) = (
        compact_to_target(bits),
        samples.last().and_then(|s| compact_to_target(s.bits)),
        compact_to_target(limit),
    ) else {
        return Ok(bits);
    };
    let step = U256::from(step);
    let hardest = (prev / step).max(U256::one());
    let easiest = prev.saturating_mul(step).min(limit_target);
    Ok(if next < hardest {
        target_to_compact(hardest)
    } else if next > easiest {
        target_to_compact(easiest)
    } else {
        bits
    })
}

fn algo_index(algo: u8) -> Result<usize, BlockError> {
    if usize::from(algo) < ALGOS {
        Ok(usize::from(algo))
    } else {
        Err(BlockError::BadAlgo(algo))
    }
}

/// Whether the cap is in force for the next block (§7): at least 3
/// algorithms each have at least 10 blocks among its last 100 ancestors.
pub fn cap_in_force(ancestry: &Ancestry) -> bool {
    let mut counts = [0usize; ALGOS];
    for &a in last(&ancestry.window, CAP_WINDOW) {
        if let Some(c) = counts.get_mut(usize::from(a)) {
            *c += 1;
        }
    }
    counts.iter().filter(|&&c| c >= CAP_ACTIVE_BLOCKS).count() >= CAP_ACTIVE_ALGOS
}

/// Whether a block of `algo` would break the cap: it is in force, and the
/// block with its 99 ancestors would hold more than 40 of that algorithm.
pub fn breaks_cap(algo: u8, ancestry: &Ancestry) -> bool {
    cap_in_force(ancestry)
        && 1 + last(&ancestry.window, CAP_WINDOW - 1)
            .iter()
            .filter(|&&a| a == algo)
            .count()
            > CAP_LIMIT
}

/// The escape (§7, ADR 0056): a block stamped at least `cap_escape_secs`
/// after its parent's timestamp. It is exempt from the cap and adds no
/// work, whether or not it needed the escape (the literal wording, kept
/// after measuring its honest cost; §12 question 7).
pub fn is_escape(parent_time: u64, time: u64, params: &Params) -> bool {
    time >= parent_time.saturating_add(params.cap_escape_secs)
}

fn last<T>(items: &[T], n: usize) -> &[T] {
    &items[items.len().saturating_sub(n)..]
}

/// The work a block of `algo` at `bits` adds before the no-work rules
/// (§6.1): its difficulty relative to its algorithm's reference, times the
/// geometric mean of all four references, at most that mean.
pub fn relative_work(
    algo: u8,
    bits: u32,
    ancestry: &Ancestry,
    params: &Params,
) -> Result<U256, BlockError> {
    let a = algo_index(algo)?;
    let own = block_work(bits);
    let mut refs = [U256::zero(); ALGOS];
    for (b, reference) in refs.iter_mut().enumerate() {
        let ref0 = block_work(params.pow_limits[b]);
        let history = &ancestry.algos[b];
        let mut figures: Vec<U256> = last(&history.samples, REFERENCE_WINDOW)
            .iter()
            .map(|s| block_work(s.bits))
            .collect();
        let age = if b == a {
            figures.push(own);
            Some(0)
        } else {
            history
                .last_height
                .map(|h| ancestry.height.saturating_sub(h))
        };
        *reference = match age {
            None => ref0,
            Some(age) => {
                let figures = last(&figures, REFERENCE_WINDOW);
                let mut all: Vec<U256> = figures.to_vec();
                all.resize(REFERENCE_WINDOW, ref0);
                all.sort_unstable();
                let median = all[(REFERENCE_WINDOW - 1) / 2];
                let decay = if age <= FADE_GRACE {
                    0
                } else {
                    (age - FADE_GRACE).min(FADE_SPAN)
                };
                let faded = median - mul_div(median, U256::from(decay), U256::from(FADE_SPAN));
                faded.max(ref0)
            }
        };
    }
    let g = common_scale(&refs);
    // R_a is at least REF0_a, which is at least 1 (§10's limits).
    let scaled = mul_div(g, own, refs[a].max(U256::one()));
    Ok(scaled.min(g))
}

/// `G = isqrt(isqrt(R0 × R1) × isqrt(R2 × R3))` (§6.1).
pub fn common_scale(refs: &[U256; ALGOS]) -> U256 {
    let left = isqrt(U512::from(refs[0]) * U512::from(refs[1]));
    let right = isqrt(U512::from(refs[2]) * U512::from(refs[3]));
    // Each root is below 2^256, so their product fits 512 bits, and its
    // root fits 256.
    isqrt(U512::from(left) * U512::from(right))
}

/// `floor(a × b / c)` without overflow; `c` must not be zero.
fn mul_div(a: U256, b: U256, c: U256) -> U256 {
    narrow((U512::from(a) * U512::from(b)) / U512::from(c))
}

/// A U512 known to fit 256 bits (every caller's bound is stated).
fn narrow(x: U512) -> U256 {
    U256::try_from(x).unwrap_or(U256::MAX)
}

/// The largest `r` with `r² ≤ n`: Newton's method from above, integers only.
pub fn isqrt(n: U512) -> U256 {
    if n.is_zero() {
        return U256::zero();
    }
    let mut x = U512::one() << n.bits().div_ceil(2);
    loop {
        let y = (x + n / x) >> 1;
        if y >= x {
            break;
        }
        x = y;
    }
    narrow(x)
}

/// The work a block adds to its chain for fork choice (§6.1 and the
/// no-work rules): none if it waited out the vote timeout where its
/// parent's period could have voters (header-v4 §4.2, ADR 0054), none if
/// it is stamped at least `cap_escape_secs` after its parent (§7), and
/// otherwise its relative work.
pub fn header_work(
    header: &BlockHeader,
    parent: &BlockHeader,
    parent_height: u64,
    ancestry: &Ancestry,
    params: &Params,
) -> Result<U256, BlockError> {
    if (crate::stake::voting_possible(parent_height, params)
        && crate::vote::timed_out(parent.time, header.time, params))
        || is_escape(parent.time, header.time, params)
    {
        return Ok(U256::zero());
    }
    relative_work(header.algo, header.bits, ancestry, params)
}

/// The height whose block hash keys a native RandomX block at `height`
/// (§8.1, Monero's schedule): 0 (genesis) up to 2,048 + 64, then each
/// 2,048-block boundary, 64 blocks late.
pub fn seed_height(height: u64) -> u64 {
    if height <= SEED_EPOCH + SEED_LAG {
        0
    } else {
        (height - SEED_LAG - 1) & !(SEED_EPOCH - 1)
    }
}

/// How a proof's 32-byte result is read as a number (§3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByteOrder {
    /// Byte 0 most significant: SHA-256d (as today) and KawPow.
    Big,
    /// Byte 31 most significant: Scrypt (as Litecoin) and RandomX (as
    /// Monero).
    Little,
}

/// The byte order each algorithm's result is read in (§3).
pub fn result_order(algo: u8) -> Result<ByteOrder, BlockError> {
    match algo {
        SHA256D | KAWPOW => Ok(ByteOrder::Big),
        SCRYPT | RANDOMX => Ok(ByteOrder::Little),
        other => Err(BlockError::BadAlgo(other)),
    }
}

/// Whether `result`, read in `order`, is at most `target`.
pub fn meets_target(result: &[u8; 32], order: ByteOrder, target: U256) -> bool {
    let value = match order {
        ByteOrder::Big => U256::from_big_endian(result),
        ByteOrder::Little => U256::from_little_endian(result),
    };
    value <= target
}

/// KawPow's header hash for a KSTD header (§3): SHA-256d of the header with
/// `nonce` and `extra` zeroed, in the order produced. Unlike Ravencoin, not
/// byte-reversed.
pub fn kawpow_header_hash(header: &BlockHeader) -> [u8; 32] {
    let mut h0 = *header;
    h0.nonce = 0;
    h0.extra = Hash256::ZERO;
    Hash256::sha256d(&h0.to_bytes()).0
}

/// Where proof checks get RandomX VMs and KawPow contexts, which are
/// expensive to build: a cache that keeps a few of each.
pub trait PowEngines {
    fn randomx(&mut self, seed: &Hash256) -> Result<&mut RandomX, BlockError>;
    fn kawpow(&mut self, epoch: u64) -> Result<&KawPowContext, BlockError>;

    /// RandomX keyed by `seed` over `input`: its output if it meets
    /// `target` (read little-endian), [`BlockError::InsufficientWork`] if
    /// not. Checked here and now by default; a light client may record it
    /// and check a batch's RandomX proofs grouped by seed instead (§8.4 A),
    /// returning `Ok(None)` now, as long as it refuses the batch if any
    /// fails and takes each output from the deferred check (ADR 0114).
    fn randomx_work(
        &mut self,
        seed: &Hash256,
        input: &[u8],
        target: U256,
    ) -> Result<Option<Hash256>, BlockError> {
        let result = self.randomx(seed)?.hash(input);
        if meets_target(&result, ByteOrder::Little, target) {
            Ok(Some(Hash256(result)))
        } else {
            Err(BlockError::InsufficientWork)
        }
    }
}

/// Up to five RandomX seeds by default (two native around a boundary, three
/// merged, §8.2) and two KawPow epochs; the least recently used goes first.
/// A cache miss rebuilds, never refuses (§8.2).
pub struct PowCache {
    randomx: BTreeMap<Hash256, (u64, RandomX)>,
    kawpow: BTreeMap<u64, (u64, KawPowContext)>,
    clock: u64,
    randomx_kept: usize,
    /// RandomX VMs built so far: what a cache miss costs (tests and logs).
    randomx_builds: u64,
    kawpow_kept: usize,
}

const RANDOMX_KEPT: usize = 5;
const KAWPOW_KEPT: usize = 2;

impl Default for PowCache {
    fn default() -> Self {
        PowCache::with_capacity(RANDOMX_KEPT, KAWPOW_KEPT)
    }
}

impl PowCache {
    /// RandomX VMs built so far.
    pub fn randomx_builds(&self) -> u64 {
        self.randomx_builds
    }

    /// Whether a RandomX VM for `seed` is kept (nothing is built).
    pub fn has_randomx(&self, seed: &Hash256) -> bool {
        self.randomx.contains_key(seed)
    }

    /// Whether a KawPow context for `epoch` is kept (nothing is built).
    pub fn has_kawpow(&self, epoch: u64) -> bool {
        self.kawpow.contains_key(&epoch)
    }

    /// Keeps at most `randomx` RandomX VMs (256 MB each) and `kawpow`
    /// KawPow contexts; at least one of each.
    pub fn with_capacity(randomx: usize, kawpow: usize) -> Self {
        PowCache {
            randomx: BTreeMap::new(),
            kawpow: BTreeMap::new(),
            clock: 0,
            randomx_kept: randomx.max(1),
            randomx_builds: 0,
            kawpow_kept: kawpow.max(1),
        }
    }
}

impl PowEngines for PowCache {
    fn randomx(&mut self, seed: &Hash256) -> Result<&mut RandomX, BlockError> {
        self.clock += 1;
        let clock = self.clock;
        if !self.randomx.contains_key(seed) {
            if self.randomx.len() >= self.randomx_kept {
                let oldest = self
                    .randomx
                    .iter()
                    .min_by_key(|(_, (used, _))| *used)
                    .map(|(k, _)| *k);
                if let Some(oldest) = oldest {
                    self.randomx.remove(&oldest);
                }
            }
            let vm =
                RandomX::new(seed.as_bytes()).map_err(|e| BlockError::PowEngine(e.to_string()))?;
            self.randomx.insert(*seed, (clock, vm));
            self.randomx_builds += 1;
        }
        let entry = self
            .randomx
            .get_mut(seed)
            .ok_or_else(|| BlockError::PowEngine("a RandomX VM went missing".into()))?;
        entry.0 = clock;
        Ok(&mut entry.1)
    }

    fn kawpow(&mut self, epoch: u64) -> Result<&KawPowContext, BlockError> {
        self.clock += 1;
        let clock = self.clock;
        if !self.kawpow.contains_key(&epoch) {
            if self.kawpow.len() >= self.kawpow_kept {
                let oldest = self
                    .kawpow
                    .iter()
                    .min_by_key(|(_, (used, _))| *used)
                    .map(|(k, _)| *k);
                if let Some(oldest) = oldest {
                    self.kawpow.remove(&oldest);
                }
            }
            let context =
                KawPowContext::new(epoch).map_err(|e| BlockError::PowEngine(e.to_string()))?;
            self.kawpow.insert(epoch, (clock, context));
        }
        let entry = self
            .kawpow
            .get_mut(&epoch)
            .ok_or_else(|| BlockError::PowEngine("a KawPow context went missing".into()))?;
        entry.0 = clock;
        Ok(&entry.1)
    }
}

/// The target `bits` encodes, refused if it's easier than the header's
/// algorithm's limit.
fn checked_target(header: &BlockHeader, params: &Params) -> Result<U256, BlockError> {
    let a = algo_index(header.algo)?;
    let target = compact_to_target(header.bits).ok_or(BlockError::BadBits)?;
    let limit = compact_to_target(params.pow_limits[a]).ok_or(BlockError::BadBits)?;
    if target > limit {
        return Err(BlockError::BadBits);
    }
    Ok(target)
}

/// A proof's work output (ADR 0114): the exact value compared against the
/// target, as the proof's algorithm produced it. It seeds the block's
/// draws ([`crate::vote::draw_seed`]). `None` only where an engine defers
/// a RandomX check ([`PowEngines::randomx_work`]); the caller then takes
/// the output from the deferred check.
pub type WorkOutput = Option<Hash256>;

/// Checks a block's proof of work, whichever kind it carries (§2, §4): a
/// native proof by [`check_pow`]; an AuxPoW proof for SHA-256d and Scrypt
/// blocks only, with the header's nonce zero. Fails with the same errors
/// whichever proof was wrong, and none of them makes the header invalid:
/// the same header may come back with a valid proof (§2; under ADR 0114
/// that is another block). Returns the work output.
pub fn check_proof(
    header: &BlockHeader,
    proof: &PowProof,
    height: u64,
    native_seed: &Hash256,
    seeds: &MergedSeeds,
    engines: &mut dyn PowEngines,
    params: &Params,
) -> Result<WorkOutput, BlockError> {
    match proof {
        PowProof::Native => check_pow(header, height, native_seed, engines, params),
        PowProof::AuxPow(aux) => {
            if header.algo != SHA256D && header.algo != SCRYPT {
                return Err(BlockError::ProofNotAllowed(header.algo));
            }
            if header.nonce != 0 {
                return Err(BlockError::MergedNonce);
            }
            // A validity rule however the block arrived (§2), not only a
            // decoding limit: a proof built in memory (the aux-block RPC)
            // is held to it too.
            if aux.proof_len() > MAX_POW_PROOF {
                return Err(BlockError::BadAuxPow("the proof is over 101,000 bytes"));
            }
            // ADR 0114: the one field the check ignores is fixed, so the
            // proof's encoding, and so the block's id, can't vary without
            // new work.
            if header.has_proof_bound_id() && aux.parent_hash != Hash256::ZERO {
                return Err(BlockError::BadAuxPow("parent_hash must be zero"));
            }
            let target = checked_target(header, params)?;
            aux.check(&header.commitment(), AUXPOW_CHAIN_ID, header.algo, target)
                .map(Some)
        }
        PowProof::Monero(proof) => {
            if header.algo != RANDOMX {
                return Err(BlockError::ProofNotAllowed(header.algo));
            }
            if header.nonce != 0 {
                return Err(BlockError::MergedNonce);
            }
            // The seed (§8.2), before any RandomX work: the native one, or
            // a merged one the rule allows here.
            if header.extra != *native_seed {
                seeds.classify(&header.extra, height)?;
            }
            let target = checked_target(header, params)?;
            // Everything but RandomX first, so a malformed proof costs no
            // RandomX work (§2's order).
            let blob = proof.hashing_blob(&header.commitment(), &unique_id(params.magic))?;
            engines.randomx_work(&header.extra, &blob, target)
        }
    }
}

/// The header's own proof of work (§3), for a native proof: `bits` decodes
/// to a target no easier than its algorithm's limit, and the algorithm's
/// result meets it. `native_seed` is the id of the block at
/// [`seed_height`] on this header's chain (used by RandomX only). Cheap
/// checks run first: KawPow's final hash from the claimed mix before the
/// full verification. Returns the work output: for KawPow the full
/// verification's final hash (ADR 0114), never the cheap pre-check's.
pub fn check_pow(
    header: &BlockHeader,
    height: u64,
    native_seed: &Hash256,
    engines: &mut dyn PowEngines,
    params: &Params,
) -> Result<WorkOutput, BlockError> {
    let target = checked_target(header, params)?;
    let order = result_order(header.algo)?;
    let out = match header.algo {
        SHA256D => header.commitment().0,
        SCRYPT => scrypt_1024_1_1(&header.to_bytes()),
        RANDOMX => {
            if header.extra != *native_seed {
                return Err(BlockError::BadSeed);
            }
            debug_assert_eq!(order, ByteOrder::Little);
            return engines.randomx_work(&header.extra, &header.to_bytes(), target);
        }
        _ => {
            let header_hash = kawpow_header_hash(header);
            let mix = header.extra.0;
            let pre = kawpow_final(height, &header_hash, &mix, header.nonce)
                .map_err(|e| BlockError::PowEngine(e.to_string()))?;
            if !meets_target(&pre, order, target) {
                return Err(BlockError::InsufficientWork);
            }
            let result = engines
                .kawpow(kawpow_epoch(height))?
                .hash(height, &header_hash, header.nonce)
                .map_err(|e| BlockError::PowEngine(e.to_string()))?;
            if result.mix != mix {
                return Err(BlockError::BadMix);
            }
            result.final_hash
        }
    };
    if meets_target(&out, order, target) {
        Ok(Some(Hash256(out)))
    } else {
        Err(BlockError::InsufficientWork)
    }
}

/// Grinds `header` (for KawPow, putting each try's mix in `extra`) until
/// its proof passes. For regtest, tests and tooling only: real mining lives
/// in the `miner` crate. `height` and `native_seed` as for [`check_pow`].
pub fn mine(
    header: &mut BlockHeader,
    height: u64,
    native_seed: &Hash256,
    engines: &mut dyn PowEngines,
    params: &Params,
) -> Result<(), BlockError> {
    loop {
        if header.algo == KAWPOW {
            let mix = engines
                .kawpow(kawpow_epoch(height))?
                .hash(height, &kawpow_header_hash(header), header.nonce)
                .map_err(|e| BlockError::PowEngine(e.to_string()))?
                .mix;
            header.extra = Hash256(mix);
        }
        match check_pow(header, height, native_seed, engines, params) {
            Ok(_) => return Ok(()),
            Err(BlockError::InsufficientWork) => header.nonce = header.nonce.wrapping_add(1),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The checks without their work output, as these tests compare them.
    fn pow(
        h: &BlockHeader,
        height: u64,
        seed: &Hash256,
        engines: &mut dyn PowEngines,
        params: &Params,
    ) -> Result<(), BlockError> {
        check_pow(h, height, seed, engines, params).map(|_| ())
    }

    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    fn proof_ok(
        h: &BlockHeader,
        proof: &PowProof,
        height: u64,
        seed: &Hash256,
        seeds: &MergedSeeds,
        engines: &mut dyn PowEngines,
        params: &Params,
    ) -> Result<(), BlockError> {
        check_proof(h, proof, height, seed, seeds, engines, params).map(|_| ())
    }
    use crate::params::Network;

    fn regtest() -> &'static Params {
        Network::Regtest.params()
    }

    /// Grinds `header` (of its algorithm) until its proof passes at
    /// regtest's easy limit; for KawPow it puts each try's mix in `extra`.
    fn mine(header: &mut BlockHeader, height: u64, seed: &Hash256, cache: &mut PowCache) {
        for nonce in 0..1_000u64 {
            header.nonce = nonce;
            if header.algo == KAWPOW {
                let mix = cache
                    .kawpow(kawpow_epoch(height))
                    .unwrap()
                    .hash(height, &kawpow_header_hash(header), nonce)
                    .unwrap()
                    .mix;
                header.extra = Hash256(mix);
            }
            if pow(header, height, seed, cache, regtest()).is_ok() {
                return;
            }
        }
        panic!("no proof in 1,000 tries at the regtest limit");
    }

    /// Option A (owner, 2026-12-18): a lane's first `start_hold` blocks
    /// are at its starting bits, not its limit; then LWMA over its own
    /// blocks, from 10 solve times. Never easier than the limit; regtest
    /// always at the limit.
    #[test]
    fn a_lane_starts_at_its_starting_bits_then_follows_lwma() {
        let p = Network::Mainnet.params();
        let mut anc = Ancestry::default();
        for a in 0..ALGOS {
            let algo = u8::try_from(a).unwrap();
            assert_eq!(next_bits(algo, &anc, p).unwrap(), p.start_bits[a]);
            assert_ne!(p.start_bits[a], p.pow_limits[a]);
        }
        // SHA-256d blocks at its starting bits, 240 s apart (on target),
        // except the second, stamped 1 s after the first (a gamed stamp).
        let mut h = p.genesis_block().header;
        h.algo = SHA256D;
        h.bits = p.start_bits[0];
        h.time = p.genesis_time + 60;
        for height in 1..=p.start_hold as u64 {
            assert_eq!(
                next_bits(SHA256D, &anc, p).unwrap(),
                p.start_bits[0],
                "block {height}"
            );
            anc.advance(&h, height, &Hash256::ZERO).unwrap();
            h.time += if height == 1 { 1 } else { 240 };
        }
        // The 12th: LWMA over 10 solve times. The gamed second barely
        // moves it (one solve of ten, the lightest weight): within 10% of
        // the start, where with the old two-block hold it would be 240x.
        let next = next_bits(SHA256D, &anc, p).unwrap();
        assert_eq!(
            next,
            lwma(
                &anc.algos[0].samples,
                ALGO_LWMA_WINDOW,
                p.algo_spacing,
                p.pow_limits[0]
            )
        );
        let t = |b: u32| compact_to_target(b).unwrap();
        assert!(t(next) <= t(p.start_bits[0]));
        assert!(t(next) >= t(p.start_bits[0]) * 90 / 100, "{next:08x}");
        // The other lanes are untouched: still their starting bits.
        assert_eq!(next_bits(SCRYPT, &anc, p).unwrap(), p.start_bits[1]);

        // Starting bits easier than the limit are never used.
        let mut easy = p.clone();
        easy.start_bits[2] = 0x207f_ffff;
        assert_eq!(
            next_bits(RANDOMX, &Ancestry::default(), &easy).unwrap(),
            easy.pow_limits[2]
        );
        // Regtest: always the limit.
        let r = regtest();
        assert_eq!(
            next_bits(KAWPOW, &Ancestry::default(), r).unwrap(),
            r.pow_limits[3]
        );
    }

    /// The warm-up step limit (§7; separate review of b39c4ba): a lane's
    /// first block stamped 359 s ahead forces the next fast honest stamps
    /// up to it, so LWMA alone would ask for a target tens of times harder;
    /// through the lane's first 61 blocks it moves at most 4x a block.
    /// The test networks have no limit.
    #[test]
    fn a_warming_up_lane_moves_at_most_4x_a_block() {
        let p = Network::Mainnet.params();
        let t = |b: u32| compact_to_target(b).unwrap();
        let mut anc = Ancestry::default();
        let mut h = p.genesis_block().header;
        h.algo = SCRYPT;
        let mut clock = p.genesis_time;
        let mut prev = None;
        for height in 1..=70u64 {
            let bits = next_bits(SCRYPT, &anc, p).unwrap();
            if let Some(prev) = prev {
                let lane_blocks = anc.algos[1].samples.len();
                if (p.start_hold..=ALGO_LWMA_WINDOW).contains(&lane_blocks) {
                    // The bound as encoded in bits (encoding rounds down).
                    let hardest = t(target_to_compact(t(prev) / 4));
                    assert!(t(bits) >= hardest, "block {height} more than 4x harder");
                    assert!(t(bits) <= t(prev) * 4, "block {height} more than 4x easier");
                }
            }
            clock += 36;
            h.bits = bits;
            h.time = if height == 1 { clock + 359 } else { clock };
            anc.advance(&h, height, &Hash256::ZERO).unwrap();
            prev = Some(bits);
        }
        // Unlimited, the 12th block's target would have been far harder.
        let mut anc = Ancestry::default();
        let mut clock = p.genesis_time;
        h.bits = p.start_bits[1];
        for height in 1..=p.start_hold as u64 {
            clock += 36;
            h.time = if height == 1 { clock + 359 } else { clock };
            anc.advance(&h, height, &Hash256::ZERO).unwrap();
        }
        let raw = lwma(
            &anc.algos[1].samples,
            ALGO_LWMA_WINDOW,
            p.algo_spacing,
            p.pow_limits[1],
        );
        assert!(t(raw) < t(p.start_bits[1]) / 20, "{raw:08x}");
        assert_eq!(
            next_bits(SCRYPT, &anc, p).unwrap(),
            target_to_compact(t(p.start_bits[1]) / 4)
        );
        // Testnet: no step limit.
        assert_eq!(Network::Testnet.params().warmup_step_limit, 0);
    }

    proptest::proptest! {
        /// Any timestamps a lane's miners choose (from 1 s after the
        /// previous block to 359 s ahead): through its 61st block a
        /// mainnet lane's target moves at most 4x a block (the encoded
        /// bound) and is never easier than the limit.
        #[test]
        fn the_warm_up_step_limit_holds_for_any_timestamps(
            gaps in proptest::collection::vec(0u64..2_000, 70),
            ahead in proptest::collection::vec(proptest::bool::weighted(0.2), 70),
        ) {
            let p = Network::Mainnet.params();
            let t = |b: u32| compact_to_target(b).unwrap();
            let limit = t(p.pow_limits[0]);
            let mut anc = Ancestry::default();
            let mut h = p.genesis_block().header;
            h.algo = SHA256D;
            let mut clock = p.genesis_time;
            let mut prev: Option<u32> = None;
            for (i, (gap, ahead)) in gaps.iter().zip(&ahead).enumerate() {
                let bits = next_bits(SHA256D, &anc, p).unwrap();
                proptest::prop_assert!(t(bits) <= limit);
                let n = anc.algos[0].samples.len();
                if let (Some(prev), true) = (prev, (p.start_hold..=ALGO_LWMA_WINDOW).contains(&n)) {
                    proptest::prop_assert!(t(bits) >= t(target_to_compact(t(prev) / 4)));
                    let easiest: U256 = (t(prev) * U256::from(4u8)).min(limit);
                    proptest::prop_assert!(t(bits) <= easiest);
                }
                clock += gap;
                h.bits = bits;
                h.time = if *ahead { clock + 359 } else { clock.max(h.time + 1) };
                anc.advance(&h, i as u64 + 1, &Hash256::ZERO).unwrap();
                prev = Some(bits);
            }
        }
    }

    fn header(algo: u8, seed: &Hash256) -> BlockHeader {
        let mut h = regtest().genesis_block().header;
        h.algo = algo;
        h.bits = regtest().pow_limits[usize::from(algo)];
        h.extra = if algo == RANDOMX {
            *seed
        } else {
            Hash256::ZERO
        };
        h
    }

    #[test]
    fn each_algorithm_proves_and_its_proof_is_checked() {
        let mut cache = PowCache::default();
        let seed = regtest().genesis_block().header.commitment();
        for algo in [SHA256D, SCRYPT, RANDOMX, KAWPOW] {
            let mut h = header(algo, &seed);
            mine(&mut h, 5, &seed, &mut cache);
            assert_eq!(
                pow(&h, 5, &seed, &mut cache, regtest()),
                Ok(()),
                "algo {algo}"
            );
            // Easier than the algorithm's limit: refused before any hashing.
            let mut easy = h;
            easy.bits = 0x2100ffff;
            assert_eq!(
                pow(&easy, 5, &seed, &mut cache, regtest()),
                Err(BlockError::BadBits)
            );
        }
        let mut h = header(SHA256D, &seed);
        h.algo = 4;
        assert_eq!(
            pow(&h, 5, &seed, &mut cache, regtest()),
            Err(BlockError::BadAlgo(4))
        );
    }

    #[test]
    fn randomx_needs_the_chains_seed_and_kawpow_its_own_mix() {
        let mut cache = PowCache::default();
        let seed = regtest().genesis_block().header.commitment();
        let mut rx = header(RANDOMX, &seed);
        mine(&mut rx, 5, &seed, &mut cache);
        let other = Hash256::sha256(b"another seed");
        assert_eq!(
            pow(&rx, 5, &other, &mut cache, regtest()),
            Err(BlockError::BadSeed)
        );
        let mut kp = header(KAWPOW, &seed);
        mine(&mut kp, 5, &seed, &mut cache);
        let mut wrong = kp;
        wrong.extra.0[0] ^= 1;
        // A changed mix fails the pre-check or the full check.
        assert!(matches!(
            pow(&wrong, 5, &seed, &mut cache, regtest()),
            Err(BlockError::BadMix | BlockError::InsufficientWork)
        ));
    }

    #[test]
    fn results_are_read_in_each_algorithms_byte_order() {
        let mut one_high = [0u8; 32];
        one_high[0] = 1;
        let target = U256::one() << 200;
        // 0x01 then zeros: 2^248 big-endian, 1 little-endian.
        assert!(!meets_target(&one_high, ByteOrder::Big, target));
        assert!(meets_target(&one_high, ByteOrder::Little, target));
        assert_eq!(result_order(SHA256D), Ok(ByteOrder::Big));
        assert_eq!(result_order(SCRYPT), Ok(ByteOrder::Little));
        assert_eq!(result_order(RANDOMX), Ok(ByteOrder::Little));
        assert_eq!(result_order(KAWPOW), Ok(ByteOrder::Big));
    }

    #[test]
    fn kawpows_header_hash_ignores_nonce_and_extra_and_isnt_reversed() {
        let seed = Hash256::ZERO;
        let mut h = header(KAWPOW, &seed);
        let base = kawpow_header_hash(&h);
        h.nonce = 99;
        h.extra = Hash256::sha256(b"mix");
        assert_eq!(kawpow_header_hash(&h), base);
        let mut h0 = h;
        h0.nonce = 0;
        h0.extra = Hash256::ZERO;
        assert_eq!(base, Hash256::sha256d(&h0.to_bytes()).0);
    }

    #[test]
    fn isqrt_is_exact_at_its_edges() {
        for n in [0u64, 1, 2, 3, 4, 15, 16, 17, 1 << 40, u64::MAX] {
            let r = isqrt(U512::from(n));
            let r = U512::from(r);
            assert!(r * r <= U512::from(n));
            assert!((r + 1) * (r + 1) > U512::from(n));
        }
        let max = U512::from(U256::MAX) * U512::from(U256::MAX);
        assert_eq!(isqrt(max), U256::MAX);
    }

    #[test]
    fn the_cache_keeps_a_few_and_rebuilds_on_a_miss() {
        let mut cache = PowCache::default();
        for i in 0..7u8 {
            cache.randomx(&Hash256([i; 32])).unwrap();
        }
        assert_eq!(cache.randomx.len(), RANDOMX_KEPT);
        // The oldest was dropped; asking again rebuilds it.
        assert!(!cache.randomx.contains_key(&Hash256([0; 32])));
        cache.randomx(&Hash256([0; 32])).unwrap();
        assert!(cache.randomx.contains_key(&Hash256([0; 32])));
    }
}
