//! Prices as integer fixed point, and USD valuation for the caps and the
//! liquidity minimums.
//!
//! A [`Price`] is "base units of the quote asset per base unit of the other
//! asset", times [`PRICE_SCALE`]. Base units, not whole coins, so no decimal
//! conversion is ever needed inside the engine: a pool's price is simply
//! `reserve_b * PRICE_SCALE / reserve_a`. Comparisons that decide money
//! (limits, the guard band, the reference check) cross-multiply against the
//! reserves in wide integers instead of comparing two rounded prices.

use std::collections::BTreeMap;

use keystead_common::fixed::{mul_div_ceil_u128, mul_div_floor_u128};
use primitive_types::{U256, U512};

use crate::asset::{Asset, Units};
use crate::error::MarketError;

/// Fixed-point scale of [`Price`]: 18 decimals. The smallest cross-asset
/// ratio among the launch assets (BTC satoshis per wei, about 5e-12) still
/// keeps about seven significant digits, far finer than any tolerance here
/// (the tightest is 0.5%).
pub const PRICE_SCALE: u128 = 1_000_000_000_000_000_000;

/// Basis points: 10,000 = 100%.
pub const BPS: u128 = 10_000;

/// Quote base units per base unit, times [`PRICE_SCALE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Price(u128);

impl Price {
    pub const fn from_scaled(scaled: u128) -> Price {
        Price(scaled)
    }

    pub const fn scaled(self) -> u128 {
        self.0
    }

    /// `floor(quote * PRICE_SCALE / base)`.
    pub fn from_ratio(quote: Units, base: Units) -> Result<Price, MarketError> {
        mul_div_floor_u128(quote.get(), PRICE_SCALE, base.get())
            .map(Price)
            .ok_or(MarketError::Overflow)
    }
}

/// How far `price` is from `reference`, in basis points of the reference,
/// rounded **up**. Rounding up makes "more than N bps" exact: a deviation of
/// 10.00001% reads 1,001 and trips a 1,000 bps limit; exactly 10% reads 1,000
/// and doesn't.
pub fn deviation_bps(price: Price, reference: Price) -> Result<u128, MarketError> {
    if reference.0 == 0 {
        return Err(MarketError::ZeroPrice);
    }
    let diff = price.0.abs_diff(reference.0);
    mul_div_ceil_u128(diff, BPS, reference.0).ok_or(MarketError::Overflow)
}

/// Deviation, in bps rounded up, of the exact ratio `quote / base` from
/// `reference`, without rounding the ratio first:
/// `ceil(|quote * SCALE - reference * base| * BPS / (reference * base))`.
pub fn ratio_deviation_bps(
    quote: Units,
    base: Units,
    reference: Price,
) -> Result<u128, MarketError> {
    if reference.0 == 0 {
        return Err(MarketError::ZeroPrice);
    }
    if base.is_zero() {
        return Err(MarketError::ZeroAmount);
    }
    let actual = U256::from(quote.get()).full_mul(U256::from(PRICE_SCALE));
    let expected = U256::from(reference.0).full_mul(U256::from(base.get()));
    let diff = if actual > expected {
        actual - expected
    } else {
        expected - actual
    };
    ceil_div_u512(diff, expected, BPS)
}

/// `ceil(num * factor / den)` on 512-bit inputs whose product with `factor`
/// still fits, returned as `u128`.
pub(crate) fn ceil_div_u512(num: U512, den: U512, factor: u128) -> Result<u128, MarketError> {
    if den.is_zero() {
        return Err(MarketError::Overflow);
    }
    let num = num
        .checked_mul(U512::from(factor))
        .ok_or(MarketError::Overflow)?;
    let (q, r) = num.div_mod(den);
    let q = if r.is_zero() { q } else { q + U512::one() };
    u128::try_from(q).map_err(|_| MarketError::Overflow)
}

/// Micro-dollars (1e-6 USD) per **whole coin**. Supplied by the caller from
/// the multi-exchange median (ADR 0085 Values #8); KSTD is priced at the
/// pool's own price once trading opens and at zero before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UsdPrice(pub u128);

/// One micro-dollar unit per dollar.
pub const MICRO_USD: u128 = 1_000_000;

/// The caller's USD prices, one per asset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsdPrices(BTreeMap<Asset, UsdPrice>);

impl UsdPrices {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, asset: Asset, price: UsdPrice) -> Self {
        self.0.insert(asset, price);
        self
    }

    pub fn set(&mut self, asset: Asset, price: UsdPrice) {
        self.0.insert(asset, price);
    }

    pub fn get(&self, asset: Asset) -> Result<UsdPrice, MarketError> {
        self.0
            .get(&asset)
            .copied()
            .ok_or(MarketError::MissingUsdPrice(asset))
    }

    /// Value in micro-USD, rounded **up**: the caps and minimums count a
    /// deposit at no less than it is worth, so rounding never lets a cap be
    /// passed. (For the liquidity minimum, see [`Self::value_floor`].)
    pub fn value_ceil(&self, asset: Asset, units: Units) -> Result<u128, MarketError> {
        let price = self.get(asset)?;
        mul_div_ceil_u128(units.get(), price.0, asset.one()).ok_or(MarketError::Overflow)
    }

    /// Value in micro-USD, rounded **down**: a minimum is met only by value
    /// that is surely there.
    pub fn value_floor(&self, asset: Asset, units: Units) -> Result<u128, MarketError> {
        let price = self.get(asset)?;
        mul_div_floor_u128(units.get(), price.0, asset.one()).ok_or(MarketError::Overflow)
    }

    /// The fewest units of `asset` whose [`Self::value_floor`] is at least
    /// `micro_usd`: `ceil(micro_usd * 10^decimals / price)`. A zero price
    /// never reaches it (`u128::MAX`).
    pub fn units_worth_at_least(
        &self,
        asset: Asset,
        micro_usd: u128,
    ) -> Result<Units, MarketError> {
        let price = self.get(asset)?;
        if price.0 == 0 {
            return Ok(Units::new(u128::MAX));
        }
        mul_div_ceil_u128(micro_usd, asset.one(), price.0)
            .map(Units::new)
            .ok_or(MarketError::Overflow)
    }

    /// The most units of `asset` whose rounded-up value fits in
    /// `room_micro_usd`: `floor(room * 10^decimals / price)`. Exact at the
    /// boundary: one unit more would be worth more than the room. A zero
    /// price (KSTD before its pool opens) fits without limit.
    pub fn units_fitting(&self, asset: Asset, room_micro_usd: u128) -> Result<Units, MarketError> {
        let price = self.get(asset)?;
        if price.0 == 0 {
            return Ok(Units::new(u128::MAX));
        }
        Ok(Units::new(
            mul_div_floor_u128(room_micro_usd, asset.one(), price.0).unwrap_or(u128::MAX),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deviation_rounds_up_so_limits_are_exact() {
        let r = Price::from_scaled(1_000);
        assert_eq!(deviation_bps(Price::from_scaled(1_100), r).unwrap(), 1_000);
        assert_eq!(deviation_bps(Price::from_scaled(900), r).unwrap(), 1_000);
        let r = Price::from_scaled(1_000_000);
        assert_eq!(
            deviation_bps(Price::from_scaled(1_100_001), r).unwrap(),
            1_001
        );
        assert_eq!(
            deviation_bps(r, Price::from_scaled(0)),
            Err(MarketError::ZeroPrice)
        );
    }

    #[test]
    fn ratio_deviation_is_exact() {
        // 1 BTC (1e8 sat) at 60,000 USDC (6e10 units): 600 units per sat.
        let reference = Price::from_scaled(600 * PRICE_SCALE);
        let dev = |q: u128, b: u128| ratio_deviation_bps(Units::new(q), Units::new(b), reference);
        assert_eq!(dev(60_000_000_000, 100_000_000).unwrap(), 0);
        assert_eq!(dev(60_300_000_000, 100_000_000).unwrap(), 50);
        assert_eq!(dev(60_300_000_001, 100_000_000).unwrap(), 51);
        assert_eq!(dev(59_700_000_000, 100_000_000).unwrap(), 50);
    }

    #[test]
    fn usd_values_round_toward_the_cap() {
        // KSTD at $0.50: 50 cents = 500,000 micro-USD per coin.
        let prices = UsdPrices::new().with(Asset::Kstd, UsdPrice(500_000));
        assert_eq!(
            prices.value_ceil(Asset::Kstd, Units::new(1)).unwrap(),
            1,
            "a dust amount still counts"
        );
        assert_eq!(prices.value_floor(Asset::Kstd, Units::new(1)).unwrap(), 0);
        // $500 of room fits exactly 1,000 KSTD.
        let fit = prices.units_fitting(Asset::Kstd, 500 * MICRO_USD).unwrap();
        assert_eq!(fit, Units::new(1_000 * 100_000_000));
        assert_eq!(
            prices.value_ceil(Asset::Kstd, fit).unwrap(),
            500 * MICRO_USD
        );
        assert_eq!(
            prices
                .value_ceil(Asset::Kstd, Units::new(fit.get() + 1))
                .unwrap(),
            500 * MICRO_USD + 1
        );
        assert_eq!(
            prices.get(Asset::Btc),
            Err(MarketError::MissingUsdPrice(Asset::Btc))
        );
    }
}
