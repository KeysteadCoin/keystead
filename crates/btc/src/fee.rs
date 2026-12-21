//! Guards against paying far too much in fees.
//!
//! A fee rate limit alone does not protect a small payment: 1,000 sat/vB
//! (the highest rate allowed) on a 1,000-sat payment costs about 141,000
//! sat. So every payment this crate signs also checks the fee in satoshis
//! against what is being sent.

use bitcoin::{Amount, FeeRate, Weight};

/// Lowest fee rate a payment may use: Bitcoin Core's default minimum relay
/// fee (1 sat/vB). Anything lower would never leave this computer.
pub const MIN_FEE_RATE: FeeRate = FeeRate::from_sat_per_vb_u32(1);

/// Highest fee rate a payment may use, 1,000 sat/vB. Even the worst fee
/// spikes so far stayed well below it, so a higher rate is almost certainly
/// a typo. (rust-bitcoin's own guard, 25,000 sat/vB, is far too loose.)
pub const MAX_FEE_RATE: FeeRate = FeeRate::from_sat_per_vb_u32(1_000);

/// A fee up to this many satoshis is never "too high" for a payment of at
/// least this size: 100,000 sat is a normal fee for a large, many-input
/// payment in a fee spike.
pub const HIGH_FEE_FLOOR: Amount = Amount::from_sat(100_000);

/// Above [`HIGH_FEE_FLOOR`], the fee may be up to this share of the amount
/// sent, in percent (2%).
pub const HIGH_FEE_PERCENT: u64 = 2;

/// Whether a fee above [`fee_limit`] is refused or allowed.
///
/// `Allow` is for a deliberate choice the user confirmed (for example,
/// emptying dust or a stuck swap refund in a fee spike); the app must show
/// the fee in large type before passing it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HighFee {
    #[default]
    Refuse,
    Allow,
}

/// The largest fee allowed without [`HighFee::Allow`] for a payment of
/// `amount`: never more than the amount itself, and otherwise the larger of
/// [`HIGH_FEE_FLOOR`] and [`HIGH_FEE_PERCENT`]% of the amount (rounded down,
/// integer satoshis).
pub fn fee_limit(amount: Amount) -> Amount {
    // amount <= 21e6 BTC = 2.1e15 sat, so the multiplication cannot
    // overflow; saturate anyway rather than trust the caller.
    let share = Amount::from_sat(amount.to_sat().saturating_mul(HIGH_FEE_PERCENT) / 100);
    amount.min(HIGH_FEE_FLOOR.max(share))
}

/// How many recent blocks a fee estimate looks at (ADR 0090 #10).
pub const FEE_ESTIMATE_BLOCKS: usize = 6;

/// The smallest step a replacement may add to the fee rate: Bitcoin Core's
/// default incremental relay fee (BIP125 rule 4), 1 sat/vB.
pub const INCREMENTAL_RELAY_FEE_RATE: FeeRate = FeeRate::from_sat_per_vb_u32(1);

/// Each fee bump raises the rate by at least this share, in percent of the
/// previous rate (ADR 0090 #10: "at least the previous fee rate plus 25%").
pub const BUMP_PERCENT: u64 = 125;

/// `rate` brought inside [`MIN_FEE_RATE`]..=[`MAX_FEE_RATE`].
pub fn clamp_fee_rate(rate: FeeRate) -> FeeRate {
    rate.max(MIN_FEE_RATE).min(MAX_FEE_RATE)
}

/// The fee rate for a claim, refund or payment, from the chain alone.
///
/// `recent_block_avgs` are the average fee rates of the latest blocks,
/// newest first; only the first [`FEE_ESTIMATE_BLOCKS`] are used. The
/// estimate is their median (for an even count, the upper of the two middle
/// values: when unsure, pay enough to confirm), raised to the peers'
/// minimum relay rate `min_relay` when that is higher, and always within
/// the crate's bounds.
///
/// `min_relay` is what peers say (BIP133 `feefilter`), and one hostile peer
/// can say anything. So it counts only up to [`RELAY_FLOOR_MEDIAN_MULTIPLE`]
/// times the block median (never less than [`MIN_FEE_RATE`]), or, with no
/// block data, only up to [`RELAY_FLOOR_CAP_WITHOUT_BLOCKS`]: a lying peer
/// cannot drag a claim or refund to the ceiling on its own. Block averages
/// come from blocks checked against proof-of-work headers, so they are the
/// part that can raise the estimate further.
///
/// With no block data the estimate is the minimum: the larger of the
/// (capped) `min_relay` and [`MIN_FEE_RATE`]. A guessed higher default
/// could overpay badly, while too low a fee is corrected by bumping (RBF)
/// if it has not confirmed within 3 blocks; callers can tell this case
/// apart, since they passed no rates (see `sync::estimate_fee`, which
/// reports the count).
pub fn estimate_fee_rate(recent_block_avgs: &[FeeRate], min_relay: Option<FeeRate>) -> FeeRate {
    let mut rates: Vec<FeeRate> = recent_block_avgs
        .iter()
        .take(FEE_ESTIMATE_BLOCKS)
        .copied()
        .collect();
    rates.sort_unstable();
    let median = rates.get(rates.len() / 2).copied();
    let relay_cap = match median {
        Some(m) => FeeRate::from_sat_per_kwu(
            m.to_sat_per_kwu()
                .saturating_mul(RELAY_FLOOR_MEDIAN_MULTIPLE),
        )
        .max(MIN_FEE_RATE),
        None => RELAY_FLOOR_CAP_WITHOUT_BLOCKS,
    };
    let relay = min_relay.unwrap_or(MIN_FEE_RATE).min(relay_cap);
    clamp_fee_rate(median.unwrap_or(MIN_FEE_RATE).max(relay))
}

/// How far above the block median the peers' minimum relay rate may lift
/// an estimate (see [`estimate_fee_rate`]).
pub const RELAY_FLOOR_MEDIAN_MULTIPLE: u64 = 2;

/// The most the peers' minimum relay rate counts for when there is no
/// block data (see [`estimate_fee_rate`]).
pub const RELAY_FLOOR_CAP_WITHOUT_BLOCKS: FeeRate = FeeRate::from_sat_per_vb_u32(5);

/// The lowest fee rate a replacement of a transaction paying `prev` may use:
/// at least `prev` plus [`BUMP_PERCENT`] - 100 percent (rounded up), and at
/// least `prev` plus [`INCREMENTAL_RELAY_FEE_RATE`], never above
/// [`MAX_FEE_RATE`].
///
/// At the top of the range this returns [`MAX_FEE_RATE`] itself, which is
/// not a bump: the replacement is then refused when it is built. The
/// absolute guard ([`fee_limit`]) still applies to every bumped spend when
/// it is built, so a bump can never pay more than the guard allows without
/// [`HighFee::Allow`].
pub fn next_bump(prev: FeeRate) -> FeeRate {
    let prev = prev.to_sat_per_kwu();
    // Integer sat/kwu; saturating, as a rate near u64::MAX is clamped below
    // anyway.
    let by_share = prev.saturating_mul(BUMP_PERCENT).div_ceil(100);
    let by_step = prev.saturating_add(INCREMENTAL_RELAY_FEE_RATE.to_sat_per_kwu());
    clamp_fee_rate(FeeRate::from_sat_per_kwu(by_share.max(by_step)))
}

/// The rate `fee` pays over `weight`, rounded down; `None` for a zero
/// weight or on overflow (rust-bitcoin's `Amount / Weight` panics on both).
pub(crate) fn fee_rate_of(fee: Amount, weight: Weight) -> Option<FeeRate> {
    fee.to_sat()
        .checked_mul(1_000)?
        .checked_div(weight.to_wu())
        .map(FeeRate::from_sat_per_kwu)
}

/// `Err(limit)` when `fee` is over [`fee_limit`] and not allowed.
pub(crate) fn check_fee(fee: Amount, amount: Amount, high_fee: HighFee) -> Result<(), Amount> {
    let limit = fee_limit(amount);
    if fee > limit && high_fee == HighFee::Refuse {
        return Err(limit);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_is_the_amount_then_the_floor_then_two_percent() {
        let sat = Amount::from_sat;
        // Small payments: the fee can never exceed the amount.
        assert_eq!(fee_limit(sat(1_000)), sat(1_000));
        assert_eq!(fee_limit(sat(99_999)), sat(99_999));
        // Middle: the floor.
        assert_eq!(fee_limit(sat(100_000)), sat(100_000));
        assert_eq!(fee_limit(sat(4_000_000)), sat(100_000));
        // Large: 2%, rounded down.
        assert_eq!(fee_limit(sat(5_000_001)), sat(100_000));
        assert_eq!(fee_limit(sat(5_000_050)), sat(100_001));
        assert_eq!(fee_limit(Amount::MAX_MONEY), sat(42_000_000_000_000));
        assert_eq!(fee_limit(Amount::ZERO), Amount::ZERO);
    }

    #[test]
    fn check_refuses_only_above_the_limit_unless_allowed() {
        let sat = Amount::from_sat;
        assert_eq!(check_fee(sat(1_000), sat(1_000), HighFee::Refuse), Ok(()));
        assert_eq!(
            check_fee(sat(1_001), sat(1_000), HighFee::Refuse),
            Err(sat(1_000))
        );
        assert_eq!(check_fee(sat(141_000), sat(1_000), HighFee::Allow), Ok(()));
    }

    fn vb(n: u32) -> FeeRate {
        FeeRate::from_sat_per_vb_u32(n)
    }

    #[test]
    fn estimate_is_the_median_of_six_blocks_within_bounds() {
        // Upper median of the first six (newest first); the seventh ignored.
        let blocks = [vb(5), vb(1), vb(9), vb(3), vb(7), vb(2), vb(500)];
        assert_eq!(estimate_fee_rate(&blocks, None), vb(5));
        // Odd count: the true median.
        assert_eq!(estimate_fee_rate(&[vb(4), vb(40), vb(2)], None), vb(4));
        // One outlier block cannot move it.
        let spike = [vb(10), vb(10), vb(10), vb(10), vb(10), vb(900)];
        assert_eq!(estimate_fee_rate(&spike, None), vb(10));
        // Never below the peers' minimum relay rate.
        assert_eq!(estimate_fee_rate(&blocks, Some(vb(8))), vb(8));
        // Clamped both ways: empty blocks (rate 0) and an absurd rate.
        assert_eq!(estimate_fee_rate(&[FeeRate::ZERO; 6], None), MIN_FEE_RATE);
        assert_eq!(estimate_fee_rate(&[vb(5_000); 6], None), MAX_FEE_RATE);
        // No data: the minimum, or the peers' relay floor up to 5 sat/vB.
        assert_eq!(estimate_fee_rate(&[], None), MIN_FEE_RATE);
        assert_eq!(estimate_fee_rate(&[], Some(vb(3))), vb(3));
        assert_eq!(estimate_fee_rate(&[], Some(vb(5))), vb(5));
        assert_eq!(estimate_fee_rate(&[], Some(vb(6))), vb(5));
        assert_eq!(estimate_fee_rate(&[], Some(FeeRate::ZERO)), MIN_FEE_RATE);
    }

    #[test]
    fn a_hostile_feefilter_cannot_drag_the_estimate_up() {
        // Normal blocks (median 10 sat/vB) and one peer claiming 1,000.
        let normal = [vb(10), vb(9), vb(11), vb(10), vb(12), vb(8)];
        assert_eq!(estimate_fee_rate(&normal, Some(vb(1_000))), vb(20));
        assert_eq!(estimate_fee_rate(&normal, Some(vb(1_000_000))), vb(20));
        // Up to twice the median, the relay rate still counts in full.
        assert_eq!(estimate_fee_rate(&normal, Some(vb(15))), vb(15));
        assert_eq!(estimate_fee_rate(&normal, Some(vb(20))), vb(20));
        // Empty blocks (median 0): the relay rate counts up to the minimum.
        assert_eq!(
            estimate_fee_rate(&[FeeRate::ZERO; 6], Some(vb(1_000))),
            MIN_FEE_RATE
        );
        // No blocks: at most 5 sat/vB.
        assert_eq!(estimate_fee_rate(&[], Some(vb(1_000))), vb(5));
        // Blocks themselves can still raise it (they carry proof of work).
        assert_eq!(estimate_fee_rate(&[vb(300); 6], Some(vb(1_000))), vb(600));
    }

    #[test]
    fn a_bump_adds_a_quarter_and_at_least_one_sat_per_vbyte() {
        // Low rates: +1 sat/vB is the larger step.
        assert_eq!(next_bump(vb(1)), vb(2));
        assert_eq!(next_bump(vb(4)), vb(5));
        // From 4 sat/vB up, 25% is: 10 -> 12.5, 100 -> 125.
        assert_eq!(next_bump(vb(10)), FeeRate::from_sat_per_kwu(3_125));
        assert_eq!(next_bump(vb(100)), vb(125));
        // Rounded up, never down: 1,001 sat/kwu * 1.25 = 1,251.25.
        assert_eq!(
            next_bump(FeeRate::from_sat_per_kwu(1_001)),
            FeeRate::from_sat_per_kwu(1_252)
        );
        // Capped at the top of the range, and no overflow.
        assert_eq!(next_bump(vb(900)), MAX_FEE_RATE);
        assert_eq!(next_bump(MAX_FEE_RATE), MAX_FEE_RATE);
        assert_eq!(next_bump(FeeRate::from_sat_per_kwu(u64::MAX)), MAX_FEE_RATE);
        // Every bump below the cap is strictly higher by both rules.
        for r in 1..800u32 {
            let next = next_bump(vb(r));
            assert!(next >= vb(r + 1));
            assert!(next.to_sat_per_kwu() * 100 >= vb(r).to_sat_per_kwu() * 125);
        }
    }
}
