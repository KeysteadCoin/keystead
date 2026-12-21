//! Where a new wallet starts scanning (ADR 0059 #5), so it doesn't scan
//! from 2014.
//!
//! A new wallet estimates today's Monero height from the clock, as
//! `wallet2::get_approximate_blockchain_height` does: a release-pinned block
//! and its time, plus one block per 120 seconds since, minus a week (5,040
//! blocks) of margin. A fast clock must never skip money, so the estimate is
//! only provisional: at the first sync it is clamped to the agreed tip less
//! the same margin, and that is what is stored. A slow clock only costs
//! scan time. Restored wallets ask the user instead (ADR 0059 #5, with the
//! screens).

use crate::network::MoneroNetwork;

/// A week of blocks, the margin both ways.
pub const MARGIN: u64 = 5_040;
/// Seconds per Monero block.
const BLOCK_SECS: u64 = 120;
/// Seconds per mainnet block before its version 2 fork (2016).
const EARLY_BLOCK_SECS: u64 = 60;

/// A release-pinned block of each network: its number and Unix time.
/// Stagenet's: block 2,240,000 (hash `d22151e4…27d0ae`), time 1793373114,
/// the same from two operators (2026-10-30). Mainnet's: block 3,800,000
/// (hash `b2ce21fb…31dee5`), time 1793914755, the same from three
/// operators (Cake Wallet, Seth for Privacy, Stack Wallet; 2026-12-06).
fn anchor(network: MoneroNetwork) -> Option<(u64, u64)> {
    match network {
        MoneroNetwork::Stagenet => Some((2_240_000, 1_793_373_114)),
        MoneroNetwork::Mainnet => Some((3_800_000, 1_793_914_755)),
        MoneroNetwork::Testnet => None,
    }
}

/// Mainnet's first 120-second block, the version 2 fork: block 1,009,827
/// (hash `a344b5ef…1bf789`), time 1458748658, from the same three
/// operators. Blocks before it came every 60 seconds.
const MAINNET_V2: (u64, u64) = (1_009_827, 1_458_748_658);

/// The provisional start for a wallet made at Unix time `now`: never below
/// the anchor less the margin, whatever the clock says (a clock set back
/// before the release only costs scan time).
pub fn estimate(network: MoneroNetwork, now: u64) -> u64 {
    let Some((height, time)) = anchor(network) else {
        return 0;
    };
    let since = now.saturating_sub(time) / BLOCK_SECS;
    height.saturating_add(since).saturating_sub(MARGIN)
}

/// Where to start for a date the user gives ("about when did you make this
/// wallet?", ADR 0059 #5): the block about `time`, less the week's margin.
/// A date before the network began gives 0, scanning everything.
///
/// A date before the anchor is counted back from the nearest pinned block
/// after it, at that era's block time: real blocks come a little slower
/// than their target, so counting back only ever lands earlier (more to
/// scan), never later (money skipped). Measured on mainnet: from the
/// 3,800,000 anchor back to the v2 fork, 120 s blocks give 2,877 blocks
/// too early; from the fork back to block 500,000, 60 s blocks give 6,233
/// too early. Stagenet has had 120 s blocks throughout.
pub fn height_at(network: MoneroNetwork, time: u64) -> u64 {
    let Some((height, at)) = anchor(network) else {
        return 0;
    };
    let block = if time >= at {
        height.saturating_add((time - at) / BLOCK_SECS)
    } else if network == MoneroNetwork::Mainnet && time < MAINNET_V2.1 {
        let (fork, fork_at) = MAINNET_V2;
        fork.saturating_sub((fork_at - time) / EARLY_BLOCK_SECS)
    } else {
        height.saturating_sub((at - time) / BLOCK_SECS)
    };
    block.saturating_sub(MARGIN)
}

/// The start to store, once two operators agree the newest block is `tip`:
/// the estimate, never past `tip` less the margin (a fast clock).
pub fn clamp(estimate: u64, tip: u64) -> u64 {
    estimate.min(tip.saturating_sub(MARGIN))
}

#[cfg(test)]
mod tests {
    use super::*;

    const YEAR: u64 = 365 * 24 * 3600;

    #[test]
    fn a_date_either_side_of_the_anchor_starts_a_week_before_it() {
        let (height, time) = anchor(MoneroNetwork::Stagenet).unwrap();
        assert_eq!(height_at(MoneroNetwork::Stagenet, time), height - MARGIN);
        // A day either way: 720 blocks.
        assert_eq!(
            height_at(MoneroNetwork::Stagenet, time + 24 * 3600),
            height + 720 - MARGIN
        );
        assert_eq!(
            height_at(MoneroNetwork::Stagenet, time - 24 * 3600),
            height - 720 - MARGIN
        );
        // Before the network began, and a network with no anchor: everything.
        assert_eq!(height_at(MoneroNetwork::Stagenet, 0), 0);
        assert_eq!(height_at(MoneroNetwork::Testnet, time), 0);
    }

    /// Mainnet's real blocks (2026-12-06, three operators): every date
    /// lands at or before its block, and the 60-second era before the
    /// 2016 fork is counted at 60 seconds.
    #[test]
    fn a_mainnet_date_never_starts_after_its_block() {
        let real = [
            (1u64, 1_397_818_193u64),
            (500_000, 1_427_785_048),
            (1_009_827, 1_458_748_658),
            (3_500_000, 1_757_868_614),
            (3_800_000, 1_793_914_755),
        ];
        for (block, time) in real {
            let start = height_at(MoneroNetwork::Mainnet, time);
            assert!(start <= block, "{block}: {start}");
            // And not absurdly early: within a margin and the measured drift.
            assert!(block - start <= MARGIN + 7_000, "{block}: {start}");
        }
        // Counted at 120 s, block 500,000's date would land about 249,000 blocks
        // late; at 60 s it lands before it.
        assert!(height_at(MoneroNetwork::Mainnet, 1_427_785_048) < 500_000);
    }

    #[test]
    fn a_skewed_clock_never_skips_money() {
        let (height, time) = anchor(MoneroNetwork::Stagenet).unwrap();
        // A day after the anchor, the tip 720 blocks on.
        let now = time + 24 * 3600;
        let tip = height + 720;
        assert_eq!(estimate(MoneroNetwork::Stagenet, now), tip - MARGIN);
        assert_eq!(
            clamp(estimate(MoneroNetwork::Stagenet, now), tip),
            tip - MARGIN
        );
        // A clock a year fast: the estimate is 262,800 blocks too far, and
        // the clamp brings it back to a week before the real tip.
        let fast = estimate(MoneroNetwork::Stagenet, now + YEAR);
        assert!(fast > tip);
        assert_eq!(clamp(fast, tip), tip - MARGIN);
        // A clock a year slow: only an earlier start (more to scan), never
        // below the anchor less the margin.
        let slow = estimate(MoneroNetwork::Stagenet, now - YEAR);
        assert_eq!(slow, height - MARGIN);
        assert_eq!(clamp(slow, tip), height - MARGIN);
    }
}
