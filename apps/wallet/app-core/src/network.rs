//! The network strip (ADR 0096): how hard each mining lane is being mined,
//! and how much of the supply is staked. Display only, never consensus.
//!
//! The lane rates come from block headers alone (difficulty and time),
//! which both modes have checked themselves, so they are never a server's
//! word. Each lane's rate is the work its recent blocks represent over the
//! time they took: the same window as its difficulty (multi-algo §7), each
//! gap at least 1 second (timestamps may run backwards) and at most 6 block
//! times (so a stall doesn't read as nobody mining for an hour after it).
//! A lane with no block among the last 100 reads zero: its miners have
//! left, whatever its last blocks took (review).
//! A rate per lane only: a hash on one algorithm is no measure of a hash on
//! another, so lanes are never added up.

use keystead_consensus::multi::{
    algo_name, ALGOS, ALGO_LWMA_WINDOW, CAP_ACTIVE_ALGOS, CAP_ACTIVE_BLOCKS, CAP_LIMIT, CAP_WINDOW,
};
use keystead_consensus::pow::{block_work, HeaderInfo};
use primitive_types::U256;
use serde::Serialize;

/// Headers walked back from the tip, at most: enough for every lane's
/// window when all four are mined; a lane with no block among them reads
/// zero.
pub const MAX_WALK: usize = 1_000;

/// One mining lane's figures.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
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

/// The strip's figures for the overview.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct NetworkStrip {
    /// One per lane, in algorithm order.
    pub lanes: Vec<LaneRate>,
    /// Coins staked, in hundredths of a percent of coins issued so far.
    /// `None` when not known (a light wallet without two agreeing nodes).
    pub staked_share_bp: Option<u32>,
    /// Stake that counts for voting at the next block, in hundredths of a
    /// percent of coins issued so far. It is the voter period's snapshot,
    /// so just after an unstake it can be above `staked_share_bp`.
    pub voting_share_bp: Option<u32>,
    /// Where the two shares come from: worked out here, or reported by
    /// nodes (the lanes are always checked here).
    pub shares_from: crate::Figures,
    /// Whether the 40-of-100 cap is in force for the next block (ADR 0056):
    /// only then is a lane near 40 near a limit. See [`cap_in_force`].
    pub cap_in_force: bool,
    /// The cap's figures, so the page words them from the rule itself.
    pub cap_limit: u32,
    pub cap_active_algos: u32,
    pub cap_active_blocks: u32,
}

/// Whether the cap is in force for the block after the last 100 these
/// lanes counted: at least 3 lanes each with at least 10 of them, as
/// consensus decides it (`keystead_consensus::multi::cap_in_force`, from
/// the same window of the same headers).
pub fn cap_in_force(lanes: &[LaneRate]) -> bool {
    lanes
        .iter()
        .filter(|l| usize::try_from(l.blocks_of_last_100).is_ok_and(|n| n >= CAP_ACTIVE_BLOCKS))
        .count()
        >= CAP_ACTIVE_ALGOS
}

/// The cap's figures for [`NetworkStrip`]: (limit, lanes needed, blocks
/// each needs). Small constants, so the conversions can't fail.
pub fn cap_figures() -> (u32, u32, u32) {
    let n = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    (n(CAP_LIMIT), n(CAP_ACTIVE_ALGOS), n(CAP_ACTIVE_BLOCKS))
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

/// `part` of `whole` in hundredths of a percent, rounded down; `None` with
/// nothing issued.
pub fn share_bp(part: u64, whole: u64) -> Option<u32> {
    if whole == 0 {
        return None;
    }
    let bp = u128::from(part).saturating_mul(10_000) / u128::from(whole);
    Some(u32::try_from(bp.min(10_000)).unwrap_or(10_000))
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
    /// pass, not its last rate (review).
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

    /// The strip's cap reading agrees with consensus's own rule on the same
    /// last 100 headers: one or two lanes mined (88 RandomX blocks) is no
    /// cap; three lanes with 10 each is.
    #[test]
    fn the_cap_reads_as_consensus_decides_it() {
        use keystead_consensus::multi::{cap_in_force as consensus_cap, Ancestry};
        let check = |recent: &[HeaderInfo]| {
            let ancestry = Ancestry {
                window: recent.iter().map(|h| h.algo).collect(),
                ..Default::default()
            };
            let ours = cap_in_force(&lane_rates(recent, SPACING));
            assert_eq!(ours, consensus_cap(&ancestry));
            ours
        };
        let mut recent: Vec<HeaderInfo> = Vec::new();
        for i in 0..100u64 {
            let algo = if i < 88 { RANDOMX } else { KAWPOW };
            recent.push(header(1_000 + i * 60, algo));
        }
        assert!(!check(&recent));
        // A third lane reaching 10 of the last 100 switches it on.
        for i in 0..10u64 {
            recent.push(header(20_000 + i * 60, SHA256D));
        }
        let last: Vec<HeaderInfo> = recent[recent.len() - 100..].to_vec();
        let counts = |algo| last.iter().filter(|h| h.algo == algo).count();
        assert!(counts(KAWPOW) >= 10 && counts(SHA256D) >= 10 && counts(RANDOMX) >= 10);
        assert!(check(&recent));
        assert_eq!(cap_figures(), (40, 3, 10));
    }

    #[test]
    fn shares_are_hundredths_of_a_percent_of_coins_issued() {
        assert_eq!(share_bp(0, 1_000), Some(0));
        assert_eq!(share_bp(380, 1_000), Some(3_800));
        assert_eq!(share_bp(1, 3), Some(3_333));
        assert_eq!(share_bp(1_000, 1_000), Some(10_000));
        assert_eq!(share_bp(u64::MAX, u64::MAX), Some(10_000));
        // Nothing issued yet: no share to show.
        assert_eq!(share_bp(0, 0), None);
    }
}
