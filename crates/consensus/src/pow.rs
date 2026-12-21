//! Proof of work: compact targets, chain work, and LWMA difficulty.
//!
//! Phase 1 runs a single SHA-256d algorithm. Multi-algo and AuxPoW arrive in
//! roadmap phase 5 and will need a header version bump.

use keystead_common::Hash256;
use primitive_types::{U256, U512};

use crate::block::BlockHeader;
use crate::error::BlockError;
use crate::params::Params;

/// Number of recent timestamps whose median a new block must exceed.
pub const MEDIAN_TIME_SPAN: usize = 11;

/// The `(time, bits, algo)` of an ancestor header, which is all difficulty
/// and the cap need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeaderInfo {
    pub time: u64,
    pub bits: u32,
    pub algo: u8,
}

impl From<&BlockHeader> for HeaderInfo {
    fn from(h: &BlockHeader) -> Self {
        HeaderInfo {
            time: h.time,
            bits: h.bits,
            algo: h.algo,
        }
    }
}

/// Decodes Bitcoin-style compact bits. `None` for negative, zero, or
/// overflowing encodings.
pub fn compact_to_target(bits: u32) -> Option<U256> {
    let size = (bits >> 24) as usize;
    let word = bits & 0x007f_ffff;
    if bits & 0x0080_0000 != 0 || word == 0 {
        return None;
    }
    let target = if size <= 3 {
        U256::from(word >> (8 * (3 - size)))
    } else {
        if size > 34 || (word > 0xff && size > 33) || (word > 0xffff && size > 32) {
            return None;
        }
        U256::from(word) << (8 * (size - 3))
    };
    if target.is_zero() {
        None
    } else {
        Some(target)
    }
}

/// Encodes a target as compact bits, truncating to 3 significant bytes.
pub fn target_to_compact(target: U256) -> u32 {
    let mut size = target.bits().div_ceil(8);
    let mut word = if size <= 3 {
        (target.low_u64() << (8 * (3 - size))) as u32
    } else {
        (target >> (8 * (size - 3))).low_u64() as u32
    };
    // The top mantissa bit is a sign bit; shift down to keep the value positive.
    if word & 0x0080_0000 != 0 {
        word >>= 8;
        size += 1;
    }
    word | ((size as u32) << 24)
}

/// Checks that `bits` is a valid target no easier than the network's
/// SHA-256d limit and that `hash`, read big-endian, meets it.
///
/// **SHA-256d only.** Consensus checks every algorithm's proof with
/// [`crate::multi::check_pow`]; this stays for the SHA-256d miner (until
/// P5-4f) and its tests.
pub fn check_pow(hash: &Hash256, bits: u32, params: &Params) -> Result<(), BlockError> {
    let target = compact_to_target(bits).ok_or(BlockError::BadBits)?;
    let limit = compact_to_target(params.pow_limit_bits).ok_or(BlockError::BadBits)?;
    if target > limit {
        return Err(BlockError::BadBits);
    }
    if U256::from_big_endian(hash.as_bytes()) > target {
        return Err(BlockError::InsufficientWork);
    }
    Ok(())
}

/// Expected number of hashes to find a block at `bits`: `2^256 / (target+1)`.
/// Invalid bits count as zero work.
pub fn block_work(bits: u32) -> U256 {
    match compact_to_target(bits) {
        // 2^256 does not fit in 256 bits, so use (~t / (t+1)) + 1, which is
        // the same value. t+1 cannot overflow: compact targets are < 2^256-1.
        Some(target) => match target.checked_add(U256::one()) {
            Some(t1) => (!target / t1) + U256::one(),
            None => U256::one(),
        },
        None => U256::zero(),
    }
}

/// Median timestamp of the last [`MEDIAN_TIME_SPAN`] ancestors.
/// `recent` is in ascending height order and ends at the parent.
pub fn median_time_past(recent: &[HeaderInfo]) -> u64 {
    let start = recent.len().saturating_sub(MEDIAN_TIME_SPAN);
    let mut times: Vec<u64> = recent[start..].iter().map(|h| h.time).collect();
    times.sort_unstable();
    times.get(times.len() / 2).copied().unwrap_or(0)
}

/// Required bits for the block that follows `recent`, as if every block
/// were one algorithm.
///
/// **Not the consensus rule since multi-algo (ADR 0068):** consensus uses
/// [`crate::multi::next_bits`], each algorithm's own LWMA. This stays for
/// single-algorithm tools and tests until P5-4f.
///
///
/// `recent` holds up to `lwma_window + 1` ancestors in ascending height
/// order, ending at the parent. Algorithm: LWMA-1 (zawy12). Each of the last
/// N solve times is weighted by its recency (1..=N), so difficulty reacts
/// within a few blocks when hashrate jumps:
///
/// ```text
/// next = avg_target * sum(i * solvetime_i) / (T * N*(N+1)/2)
/// ```
///
/// Rounding: integer division truncates, then the result is truncated again
/// to compact form. Both round the target down (slightly harder).
pub fn next_bits(recent: &[HeaderInfo], params: &Params) -> u32 {
    if params.no_retarget {
        return params.pow_limit_bits;
    }
    lwma(
        recent,
        params.lwma_window as usize,
        params.target_spacing,
        params.pow_limit_bits,
    )
}

/// LWMA-1 over the last `window` solve times of `recent` (ascending, ending
/// at the last sample), at `spacing` seconds, never easier than
/// `limit_bits`. Fewer than two samples give the limit.
pub fn lwma(recent: &[HeaderInfo], window: usize, spacing: u64, limit_bits: u32) -> u32 {
    let start = recent.len().saturating_sub(window + 1);
    let recent = &recent[start..];
    // Need at least one solve time (two headers) to measure anything.
    if recent.len() < 2 {
        return limit_bits;
    }
    let n = (recent.len() - 1) as u64;

    let mut weighted_time: u64 = 0;
    let mut target_sum = U512::zero();
    let mut prev_time = recent[0].time;
    for (i, header) in recent.iter().enumerate().skip(1) {
        // Timestamps may go backwards (only the median must advance), so
        // force them monotonic. Cap each solve time at 6T so one very late
        // block cannot crash the difficulty.
        let this_time = header.time.max(prev_time.saturating_add(1));
        let solve_time = (this_time - prev_time).min(6 * spacing);
        prev_time = this_time;
        // Bounded by 6T * N^2, far below u64::MAX for any sane parameters.
        weighted_time = weighted_time.saturating_add(solve_time.saturating_mul(i as u64));
        // Headers in `recent` were validated, so their bits decode.
        let target = compact_to_target(header.bits).unwrap_or_default();
        target_sum = target_sum.saturating_add(U512::from(target));
    }

    // next = (target_sum / n) * weighted_time / (spacing * n*(n+1)/2),
    // done as one division in 512 bits so nothing overflows or loses precision.
    let denominator = U512::from(n) * U512::from(spacing.saturating_mul(n * (n + 1) / 2));
    let limit = compact_to_target(limit_bits).unwrap_or(U256::MAX);
    if denominator.is_zero() {
        return limit_bits;
    }
    let next = target_sum.saturating_mul(U512::from(weighted_time)) / denominator;
    let next = match U256::try_from(next) {
        Ok(t) if t <= limit => t,
        _ => limit,
    };
    if next.is_zero() {
        return target_to_compact(U256::one());
    }
    target_to_compact(next)
}

/// Grinds the nonce until the header meets its own target. For regtest,
/// tests, and genesis creation only: real mining lives in the `miner` crate.
pub fn mine(header: &mut BlockHeader, params: &Params) -> Result<(), BlockError> {
    loop {
        match check_pow(&header.commitment(), header.bits, params) {
            Ok(()) => return Ok(()),
            Err(BlockError::InsufficientWork) => {
                header.nonce = header.nonce.wrapping_add(1);
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;
    use proptest::prelude::*;

    #[test]
    fn compact_known_values() {
        // Bitcoin difficulty-1 target.
        let t = compact_to_target(0x1d00ffff).unwrap();
        assert_eq!(t, U256::from(0xffffu64) << 208);
        assert_eq!(target_to_compact(t), 0x1d00ffff);
        assert_eq!(compact_to_target(0x01123456), Some(U256::from(0x12u64)));
        assert_eq!(compact_to_target(0x04923456), None); // sign bit set
        assert_eq!(compact_to_target(0x01003456), None); // zero
        assert_eq!(compact_to_target(0xff123456), None); // overflow
        assert_eq!(target_to_compact(U256::from(0x80u64)), 0x02008000);
    }

    proptest! {
        #[test]
        fn compact_round_trips_and_rounds_down(bytes: [u8; 32]) {
            let target = U256::from_big_endian(&bytes);
            prop_assume!(!target.is_zero());
            let bits = target_to_compact(target);
            let back = compact_to_target(bits).unwrap();
            prop_assert!(back <= target);
            prop_assert_eq!(target_to_compact(back), bits);
        }
    }

    fn chain(n: usize, spacing: u64, bits: u32) -> Vec<HeaderInfo> {
        (0..n)
            .map(|i| HeaderInfo {
                time: 1_000_000 + i as u64 * spacing,
                bits,
                algo: 0,
            })
            .collect()
    }

    #[test]
    fn on_schedule_blocks_keep_difficulty_steady() {
        let p = Network::Mainnet.params();
        let bits = 0x1c00ffff;
        let next = next_bits(&chain(61, p.target_spacing, bits), p);
        assert_eq!(next, bits);
    }

    #[test]
    fn fast_blocks_raise_difficulty_and_slow_blocks_lower_it() {
        let p = Network::Mainnet.params();
        let bits = 0x1c00ffff;
        let base = compact_to_target(bits).unwrap();
        let fast = compact_to_target(next_bits(&chain(61, p.target_spacing / 2, bits), p));
        let slow = compact_to_target(next_bits(&chain(61, p.target_spacing * 2, bits), p));
        assert!(fast.unwrap() < base);
        assert!(slow.unwrap() > base);
    }

    #[test]
    fn never_easier_than_the_limit() {
        let p = Network::Mainnet.params();
        let next = next_bits(&chain(61, p.target_spacing * 100, p.pow_limit_bits), p);
        assert_eq!(next, p.pow_limit_bits);
    }

    #[test]
    fn short_history_and_regtest_use_the_limit() {
        let p = Network::Mainnet.params();
        assert_eq!(next_bits(&chain(1, 60, 0x1c00ffff), p), p.pow_limit_bits);
        let r = Network::Regtest.params();
        assert_eq!(next_bits(&chain(61, 1, 0x1c00ffff), r), r.pow_limit_bits);
    }

    #[test]
    fn backwards_timestamps_do_not_panic() {
        let p = Network::Mainnet.params();
        let mut c = chain(61, p.target_spacing, 0x1c00ffff);
        c[30].time = 0;
        c[31].time = u64::MAX;
        let _ = next_bits(&c, p);
    }

    #[test]
    fn median_time() {
        let mut c = chain(11, 10, 1);
        assert_eq!(median_time_past(&c), 1_000_050);
        c[10].time = 0; // one bad timestamp cannot move the median far
        assert_eq!(median_time_past(&c), 1_000_040);
        assert_eq!(median_time_past(&[]), 0);
    }

    #[test]
    fn work_grows_as_target_shrinks() {
        assert!(block_work(0x1c00ffff) > block_work(0x1d00ffff));
        assert_eq!(block_work(0), U256::zero());
        // Difficulty-1 work is 2^32 / (1 - tiny) ~= 0x100010001.
        assert_eq!(block_work(0x1d00ffff), U256::from(0x1_0001_0001u64));
    }
}
