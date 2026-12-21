//! Outside prices: the reference price, the circuit breaker, the guard band
//! and the liquidity minimums. All pure functions over caller-supplied
//! quotes; the engine never fetches anything.
//!
//! An outside price never sets what a trade fills at. Trades always fill on
//! the pool's own curve; a reference only refuses or pauses
//! (market-engine.md). KSTD pools never use one at all: not to price,
//! guard, or trip the circuit breaker (the operator can still pause one by
//! hand).

use thiserror::Error;

use crate::asset::{Asset, Pair};
use crate::error::MarketError;
use crate::price::{deviation_bps, Price, MICRO_USD};

/// Swaps on a pool pause when its price strays more than 10% from the
/// reference (ADR 0016 #21).
pub const CIRCUIT_BREAKER_BPS: u128 = 1_000;

/// A first deposit into, or the opening of, a pool without KSTD is refused
/// when it is more than this far from the reference (ADR 0069 #26).
// DECISION #16: "about 0.5%" (ADR 0069 "Still open"); 50 bps exactly.
pub const REFERENCE_TOLERANCE_BPS: u128 = 50;

/// At least this many fresh, agreeing sources make a reference
/// (the guard-band rule, market-engine.md: "at least 3 sources"). Never
/// one feed alone.
pub const MIN_REFERENCE_SOURCES: usize = 3;

/// A source quote older than this is ignored.
// DECISION #16: the approved guard-band rule says "older than a few
// seconds" (market-engine.md).
// Recommended 10 s: long enough for exchange REST polling, short enough
// that a frozen feed drops out within a few batches of swaps.
pub const MAX_SOURCE_AGE_SECS: u64 = 10;

/// A source further than this from the median of all fresh sources is
/// ignored as an outlier.
// DECISION #16: the approved guard-band rule says "far from the others"
// (market-engine.md). Recommended
// 1%: twice the reference tolerance, so one bad feed is dropped well
// before it can move the median enough to matter.
pub const SOURCE_OUTLIER_BPS: u128 = 100;

/// Guard band while a pool is thin (the approved guard-band rule
/// proposes 2-3%; market-engine.md).
// DECISION #16: recommended 2.5%, the middle of the proposed range.
pub const GUARD_BAND_THIN_BPS: u128 = 250;
/// Guard band once the buy side holds [`GUARD_WIDEN_MULTIPLE`] times the
/// pool's minimum liquidity.
// DECISION #16: "widening as the pool deepens", amounts to confirm.
// Recommended 5% from 2x the minimum.
pub const GUARD_BAND_WIDE_BPS: u128 = 500;
// DECISION #16: see GUARD_BAND_WIDE_BPS.
pub const GUARD_WIDEN_MULTIPLE: u128 = 2;
/// The band switches off once the buy side holds this many times the
/// pool's minimum liquidity; the circuit breaker stays on.
// DECISION #16: "a published depth threshold". Recommended 5x the minimum
// ($500k for BTC/ETH/USDC pairs, $250k for the others).
pub const GUARD_OFF_MULTIPLE: u128 = 5;

/// Buy-side minimum before a pool without KSTD trades: $100k for
/// BTC/ETH/USDC pairs (ADR 0069 #26).
pub const MIN_LIQUIDITY_MAJOR_MICRO_USD: u128 = 100_000 * MICRO_USD;
/// ... and $50k for XMR/LTC/DOGE pairs.
pub const MIN_LIQUIDITY_MINOR_MICRO_USD: u128 = 50_000 * MICRO_USD;

/// The buy-side minimum of a pair without KSTD.
// DECISION #16: ADR 0069 #26 doesn't say which figure a mixed pair such as
// XMR/BTC needs. Used: the stricter $100k whenever either side is BTC, ETH
// or USDC; $50k only when both sides are XMR, LTC or DOGE. The minimum
// exists to stop trades moving the price wildly, and a mixed pair's price
// matters to the major side's holders as much as to the minor side's.
pub fn min_liquidity_micro_usd(pair: Pair) -> u128 {
    let major = |a: Asset| matches!(a, Asset::Btc | Asset::Eth | Asset::Usdc);
    if major(pair.a()) || major(pair.b()) {
        MIN_LIQUIDITY_MAJOR_MICRO_USD
    } else {
        MIN_LIQUIDITY_MINOR_MICRO_USD
    }
}

/// One outside source's price for a pair, oriented like the pool (side B's
/// base units per side A's base unit), and when it was observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceQuote {
    pub price: Price,
    pub observed_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReferenceError {
    #[error("only {fresh} fresh sources; at least {MIN_REFERENCE_SOURCES} are needed")]
    TooFewFreshSources { fresh: usize },
    #[error("only {agreeing} sources agree; at least {MIN_REFERENCE_SOURCES} are needed")]
    SourcesDisagree { agreeing: usize },
}

/// Median of sorted, non-empty prices: the middle one, or the floor of the
/// mean of the two middle ones.
fn median(sorted: &[Price]) -> Price {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        let lo = sorted[n / 2 - 1].scaled();
        let hi = sorted[n / 2].scaled();
        Price::from_scaled(lo + (hi - lo) / 2)
    }
}

/// The reference price from several sources (market-engine.md):
/// 1. drop quotes older than [`MAX_SOURCE_AGE_SECS`] at `now`;
/// 2. take the median of the rest, and drop any further than
///    [`SOURCE_OUTLIER_BPS`] from it;
/// 3. the reference is the median of what is left.
///
/// Fewer than [`MIN_REFERENCE_SOURCES`] at either step is an error, and the
/// caller must then pause the pool (never fall back to one feed).
pub fn aggregate_reference(quotes: &[SourceQuote], now: u64) -> Result<Price, ReferenceError> {
    let mut fresh: Vec<Price> = quotes
        .iter()
        .filter(|q| q.observed_at <= now && now - q.observed_at <= MAX_SOURCE_AGE_SECS)
        .filter(|q| q.price.scaled() > 0)
        .map(|q| q.price)
        .collect();
    if fresh.len() < MIN_REFERENCE_SOURCES {
        return Err(ReferenceError::TooFewFreshSources { fresh: fresh.len() });
    }
    fresh.sort();
    let first = median(&fresh);
    let agreeing: Vec<Price> = fresh
        .into_iter()
        .filter(|p| matches!(deviation_bps(*p, first), Ok(d) if d <= SOURCE_OUTLIER_BPS))
        .collect();
    if agreeing.len() < MIN_REFERENCE_SOURCES {
        return Err(ReferenceError::SourcesDisagree {
            agreeing: agreeing.len(),
        });
    }
    Ok(median(&agreeing))
}

/// The circuit breaker's verdict for a pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakerDecision {
    Run,
    Pause { deviation_bps: u128 },
}

/// Pause when the pool's price is more than [`CIRCUIT_BREAKER_BPS`] from
/// the reference (exactly 10% still runs).
pub fn circuit_breaker(
    pool_price: Price,
    reference: Price,
) -> Result<BreakerDecision, MarketError> {
    let deviation_bps = deviation_bps(pool_price, reference)?;
    Ok(if deviation_bps > CIRCUIT_BREAKER_BPS {
        BreakerDecision::Pause { deviation_bps }
    } else {
        BreakerDecision::Run
    })
}

/// The guard band for a pool without KSTD whose buy side is worth
/// `buy_side_micro_usd`, or `None` once it is deep enough to switch off.
pub fn guard_band_bps(buy_side_micro_usd: u128, min_micro_usd: u128) -> Option<u128> {
    if buy_side_micro_usd >= min_micro_usd.saturating_mul(GUARD_OFF_MULTIPLE) {
        None
    } else if buy_side_micro_usd >= min_micro_usd.saturating_mul(GUARD_WIDEN_MULTIPLE) {
        Some(GUARD_BAND_WIDE_BPS)
    } else {
        Some(GUARD_BAND_THIN_BPS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(price: u128, at: u64) -> SourceQuote {
        SourceQuote {
            price: Price::from_scaled(price),
            observed_at: at,
        }
    }

    #[test]
    fn median_of_fresh_agreeing_sources() {
        let quotes = [q(1_000_000, 100), q(1_002_000, 100), q(999_000, 99)];
        assert_eq!(
            aggregate_reference(&quotes, 105),
            Ok(Price::from_scaled(1_000_000))
        );
    }

    #[test]
    fn one_bad_source_among_several_changes_nothing() {
        let good = [q(1_000_000, 100), q(1_002_000, 100), q(999_000, 99)];
        let mut with_bad = good.to_vec();
        with_bad.push(q(5_000_000, 100));
        assert_eq!(
            aggregate_reference(&with_bad, 100),
            aggregate_reference(&good, 100)
        );
        let mut with_low = good.to_vec();
        with_low.push(q(1, 100));
        assert_eq!(
            aggregate_reference(&with_low, 100),
            aggregate_reference(&good, 100)
        );
    }

    #[test]
    fn stale_or_disagreeing_sources_give_no_reference() {
        let stale = [q(1_000_000, 100), q(1_000_000, 100), q(1_000_000, 89)];
        assert_eq!(
            aggregate_reference(&stale, 100),
            Err(ReferenceError::TooFewFreshSources { fresh: 2 })
        );
        // Exactly MAX_SOURCE_AGE_SECS old is still fresh.
        let edge = [q(1_000_000, 90), q(1_000_000, 90), q(1_000_000, 90)];
        assert!(aggregate_reference(&edge, 100).is_ok());
        // A quote from the future is not trusted.
        let future = [q(1_000_000, 100), q(1_000_000, 100), q(1_000_000, 101)];
        assert!(aggregate_reference(&future, 100).is_err());
        let split = [
            q(1_000_000, 100),
            q(1_000_000, 100),
            q(2_000_000, 100),
            q(2_000_000, 100),
        ];
        assert!(matches!(
            aggregate_reference(&split, 100),
            Err(ReferenceError::SourcesDisagree { .. })
        ));
    }

    #[test]
    fn breaker_trips_strictly_above_ten_percent() {
        let r = Price::from_scaled(1_000_000);
        let at = |p| circuit_breaker(Price::from_scaled(p), r).unwrap();
        assert_eq!(at(1_100_000), BreakerDecision::Run);
        assert_eq!(at(900_000), BreakerDecision::Run);
        assert_eq!(
            at(1_100_001),
            BreakerDecision::Pause {
                deviation_bps: 1_001
            }
        );
        assert_eq!(
            at(899_999),
            BreakerDecision::Pause {
                deviation_bps: 1_001
            }
        );
    }

    #[test]
    fn band_widens_then_switches_off() {
        let min = MIN_LIQUIDITY_MAJOR_MICRO_USD;
        assert_eq!(guard_band_bps(min, min), Some(GUARD_BAND_THIN_BPS));
        assert_eq!(guard_band_bps(2 * min - 1, min), Some(GUARD_BAND_THIN_BPS));
        assert_eq!(guard_band_bps(2 * min, min), Some(GUARD_BAND_WIDE_BPS));
        assert_eq!(guard_band_bps(5 * min - 1, min), Some(GUARD_BAND_WIDE_BPS));
        assert_eq!(guard_band_bps(5 * min, min), None);
    }

    #[test]
    fn minimums_by_pair() {
        let p = |x, y| Pair::new(x, y).unwrap();
        assert_eq!(
            min_liquidity_micro_usd(p(Asset::Btc, Asset::Usdc)),
            100_000 * MICRO_USD
        );
        assert_eq!(
            min_liquidity_micro_usd(p(Asset::Xmr, Asset::Btc)),
            100_000 * MICRO_USD
        );
        assert_eq!(
            min_liquidity_micro_usd(p(Asset::Ltc, Asset::Doge)),
            50_000 * MICRO_USD
        );
    }
}
