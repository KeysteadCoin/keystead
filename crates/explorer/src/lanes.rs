//! How hard each mining lane is being mined, from block headers alone.
//! Display only, never consensus.
//!
//! [`lane_rates`] is the wallet's network strip's method
//! (`apps/wallet/app-core/src/network.rs`, ADR 0096), kept identical and
//! tested with the same cases: each lane's rate is the work its recent
//! blocks represent over the time they took, over the lane's difficulty
//! window (multi-algo §7), each gap at least 1 second (timestamps may run
//! backwards) and at most 6 block times (so a stall doesn't read as nobody
//! mining for an hour after it). A lane with no block among the last 100
//! reads zero. The copy is here because this crate can't depend on the
//! wallet's app-core; app-core should use this one instead (a follow-up).

use keystead_consensus::multi::{algo_name, ALGOS, ALGO_LWMA_WINDOW, CAP_WINDOW};
use keystead_consensus::pow::{block_work, compact_to_target, HeaderInfo};
use primitive_types::U256;

/// Headers walked back from the tip, at most: enough for every lane's
/// window when all four are mined; a lane with no block among them reads
/// zero. The same as the wallet's strip.
pub const MAX_WALK: u64 = 1_000;

/// One mining lane's figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneRate {
    /// "sha256d", "scrypt", "randomx" or "kawpow".
    pub algo: &'static str,
    /// Attempts per second across the network, as a whole number (it can
    /// pass what a JavaScript number holds exactly). "0" when unknown, or
    /// with no block of this lane among the last 100.
    pub hashes_per_second: String,
    /// The blocks the rate is worked out from (fewer than 10: an estimate).
    pub sample_blocks: u32,
    /// This lane's blocks among the last 100.
    pub blocks_of_last_100: u32,
}

/// Each lane's rate from `recent`, the headers before the tip and the tip,
/// oldest first (genesis left out), at `spacing` seconds per lane block.
pub fn lane_rates(recent: &[HeaderInfo], spacing: u64) -> Vec<LaneRate> {
    let last_100 = &recent[recent.len().saturating_sub(CAP_WINDOW)..];
    (0..ALGOS as u8)
        .map(|algo| {
            let mine: Vec<&HeaderInfo> = recent.iter().filter(|h| h.algo == algo).collect();
            let window = &mine[mine.len().saturating_sub(ALGO_LWMA_WINDOW + 1)..];
            let mut work = U256::zero();
            let mut seconds: u64 = 0;
            // At least 1 second, so a zero spacing can't make the clamp's
            // bounds cross.
            let longest = spacing.saturating_mul(6).max(1);
            for pair in window.windows(2) {
                let gap = pair[1].time.saturating_sub(pair[0].time);
                seconds = seconds.saturating_add(gap.clamp(1, longest));
                work = work.saturating_add(block_work(pair[1].bits));
            }
            let in_last_100 = last_100.iter().filter(|h| h.algo == algo).count();
            let rate = if seconds == 0 || in_last_100 == 0 {
                U256::zero()
            } else {
                work / U256::from(seconds)
            };
            LaneRate {
                algo: algo_name(algo).unwrap_or("unknown"),
                hashes_per_second: rate.to_string(),
                sample_blocks: u32::try_from(window.len().saturating_sub(1)).unwrap_or(u32::MAX),
                blocks_of_last_100: u32::try_from(in_last_100).unwrap_or(u32::MAX),
            }
        })
        .collect()
}

/// A lane's difficulty, as a whole number in a decimal string: how many
/// times harder its latest block's target (`bits`) is than the lane's
/// easiest allowed target (`limit_bits`, the network's `pow_limits`),
/// rounded down, the way Bitcoin states difficulty. "1" at the easiest
/// target; "0" if either is malformed or zero.
pub fn difficulty(bits: u32, limit_bits: u32) -> String {
    match (compact_to_target(bits), compact_to_target(limit_bits)) {
        (Some(target), Some(limit)) if !target.is_zero() => (limit / target).to_string(),
        _ => "0".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::multi::{KAWPOW, RANDOMX, SCRYPT, SHA256D};

    const SPACING: u64 = 240;
    /// The easiest RandomX/KawPow target on testnet: about 65,536 attempts
    /// a block.
    const BITS: u32 = 0x1f00_ffff;

    fn header(time: u64, algo: u8) -> HeaderInfo {
        HeaderInfo {
            time,
            bits: BITS,
            algo,
        }
    }

    fn lane<'a>(lanes: &'a [LaneRate], name: &str) -> &'a LaneRate {
        lanes.iter().find(|l| l.algo == name).unwrap()
    }

    #[test]
    fn a_steady_lane_reads_its_work_over_its_time() {
        // 11 RandomX blocks a lane-spacing apart: 10 gaps of 240 s.
        let recent: Vec<_> = (0..11)
            .map(|i| header(1_000 + i * SPACING, RANDOMX))
            .collect();
        let lanes = lane_rates(&recent, SPACING);
        assert_eq!(lanes.len(), 4);
        let randomx = lane(&lanes, "randomx");
        let expected = block_work(BITS) * U256::from(10u64) / U256::from(10 * SPACING);
        assert_eq!(randomx.hashes_per_second, expected.to_string());
        assert_eq!(randomx.sample_blocks, 10);
        assert_eq!(randomx.blocks_of_last_100, 11);
        // Lanes with no blocks read zero, from nothing.
        for name in ["sha256d", "scrypt", "kawpow"] {
            let other = lane(&lanes, name);
            assert_eq!(other.hashes_per_second, "0");
            assert_eq!(other.sample_blocks, 0);
            assert_eq!(other.blocks_of_last_100, 0);
        }
    }

    #[test]
    fn one_block_alone_gives_no_rate() {
        let lanes = lane_rates(&[header(5, KAWPOW)], SPACING);
        let kawpow = lane(&lanes, "kawpow");
        assert_eq!(kawpow.hashes_per_second, "0");
        assert_eq!(kawpow.sample_blocks, 0);
        assert_eq!(kawpow.blocks_of_last_100, 1);
    }

    /// A stall counts as at most 6 lane-spacings, so the lane doesn't read
    /// as nearly idle once blocks come again.
    #[test]
    fn a_long_gap_counts_as_six_block_times() {
        let recent = [header(0, SCRYPT), header(13 * 86_400, SCRYPT)];
        let lanes = lane_rates(&recent, SPACING);
        let expected = block_work(BITS) / U256::from(6 * SPACING);
        assert_eq!(
            lane(&lanes, "scrypt").hashes_per_second,
            expected.to_string()
        );
    }

    /// Timestamps may run backwards (only the median must advance): such a
    /// gap counts as 1 second, never zero or a wrap-around.
    #[test]
    fn an_out_of_order_pair_counts_as_one_second() {
        let recent = [header(1_000, SHA256D), header(900, SHA256D)];
        let lanes = lane_rates(&recent, SPACING);
        assert_eq!(
            lane(&lanes, "sha256d").hashes_per_second,
            block_work(BITS).to_string()
        );
        // The same for two blocks stamped the same second.
        let recent = [header(1_000, SHA256D), header(1_000, SHA256D)];
        let lanes = lane_rates(&recent, SPACING);
        assert_eq!(
            lane(&lanes, "sha256d").hashes_per_second,
            block_work(BITS).to_string()
        );
    }

    /// The rate uses the difficulty window (61 blocks, 60 gaps); the block
    /// counts look at the last 100 of all lanes.
    #[test]
    fn windows_are_the_difficulty_window_and_the_last_100() {
        let mut recent: Vec<_> = (0..200).map(|i| header(i * SPACING, RANDOMX)).collect();
        recent.extend((0..50).map(|i| header(200 * SPACING + i * 60, KAWPOW)));
        let lanes = lane_rates(&recent, SPACING);
        assert_eq!(lane(&lanes, "randomx").sample_blocks, 60);
        assert_eq!(lane(&lanes, "randomx").blocks_of_last_100, 50);
        assert_eq!(lane(&lanes, "kawpow").sample_blocks, 49);
        assert_eq!(lane(&lanes, "kawpow").blocks_of_last_100, 50);
    }

    /// A lane whose miners left reads zero once 100 blocks of other lanes
    /// pass, not its last rate.
    #[test]
    fn a_lane_with_no_recent_block_reads_zero() {
        let mut recent: Vec<_> = (0..20).map(|i| header(i * SPACING, SCRYPT)).collect();
        recent.extend((0..100).map(|i| header(20 * SPACING + i * 60, KAWPOW)));
        let lanes = lane_rates(&recent, SPACING);
        let scrypt = lane(&lanes, "scrypt");
        assert_eq!(scrypt.hashes_per_second, "0");
        assert_eq!(scrypt.sample_blocks, 19);
        assert_eq!(scrypt.blocks_of_last_100, 0);
        // One block fewer of the others: it still counts.
        let lanes = lane_rates(&recent[..119], SPACING);
        assert_ne!(lane(&lanes, "scrypt").hashes_per_second, "0");
    }

    /// SHA-256's merged rate passes 2^53, what a JavaScript number holds
    /// exactly: the string keeps every digit.
    #[test]
    fn a_huge_rate_keeps_every_digit() {
        // A mainnet-Bitcoin-like target: about 2^78 attempts a block.
        let bits = 0x1703_0000;
        let recent: Vec<_> = (0..3)
            .map(|i| HeaderInfo {
                time: i * SPACING,
                bits,
                algo: SHA256D,
            })
            .collect();
        let rate = lane_rates(&recent, SPACING)[0].hashes_per_second.clone();
        let expected = block_work(bits) * U256::from(2u64) / U256::from(2 * SPACING);
        assert_eq!(rate, expected.to_string());
        assert!(rate.len() > 16, "{rate}");
    }

    #[test]
    fn difficulty_is_the_limit_over_the_target() {
        let limit = 0x1f00_ffff;
        assert_eq!(difficulty(limit, limit), "1");
        // A target 256 times smaller (one byte lower exponent).
        assert_eq!(difficulty(0x1e00_ffff, limit), "256");
        // Twice as hard.
        assert_eq!(difficulty(0x1f00_7fff, limit), "2");
        // Malformed or zero targets read zero, never a panic.
        assert_eq!(difficulty(0, limit), "0");
        assert_eq!(difficulty(limit, 0), "0");
    }
}
