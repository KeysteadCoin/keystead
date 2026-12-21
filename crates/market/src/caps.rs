//! Deposit caps until post-launch trigger 2's audit and legal review are
//! done (ADR 0085): $500 per user and $25,000 in total, at the caller's
//! USD prices. What arrives over the cap isn't credited; it is returned to
//! the caller to send back to the sender (ADR 0085 Values #9).

use crate::asset::{Asset, Units};
use crate::error::MarketError;
use crate::price::{UsdPrices, MICRO_USD};

pub const PER_USER_CAP_MICRO_USD: u128 = 500 * MICRO_USD;
pub const TOTAL_CAP_MICRO_USD: u128 = 25_000 * MICRO_USD;

/// The caps in force. `enforced` is lifted only by the operator's signed
/// config flag once trigger 2's report is published (ADR 0085 Values #10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepositCaps {
    pub enforced: bool,
    pub per_user_micro_usd: u128,
    pub total_micro_usd: u128,
}

impl Default for DepositCaps {
    fn default() -> Self {
        DepositCaps {
            enforced: true,
            per_user_micro_usd: PER_USER_CAP_MICRO_USD,
            total_micro_usd: TOTAL_CAP_MICRO_USD,
        }
    }
}

/// How a deposit splits under the caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapOutcome {
    /// Credited to the ledger.
    pub credited: Units,
    /// Over the cap: not credited, for the caller to return to the sender.
    pub refund: Units,
}

impl DepositCaps {
    /// Room left, in micro-USD, for a user already holding `user_held` when
    /// all users hold `total_held`. Holdings are valued rounded up, so the
    /// room is never overstated.
    pub fn room_micro_usd(&self, user_held: u128, total_held: u128) -> u128 {
        let user_room = self.per_user_micro_usd.saturating_sub(user_held);
        let total_room = self.total_micro_usd.saturating_sub(total_held);
        user_room.min(total_room)
    }

    /// Splits a deposit of `amount` into what fits and what is returned.
    /// The credited part is the most units whose rounded-up value fits the
    /// room, so a deposit exactly at the cap is credited in full and one
    /// unit more is not.
    pub fn apply(
        &self,
        prices: &UsdPrices,
        asset: Asset,
        amount: Units,
        user_held: u128,
        total_held: u128,
    ) -> Result<CapOutcome, MarketError> {
        if !self.enforced {
            return Ok(CapOutcome {
                credited: amount,
                refund: Units::ZERO,
            });
        }
        let room = self.room_micro_usd(user_held, total_held);
        let fit = prices.units_fitting(asset, room)?;
        let credited = amount.min(fit);
        Ok(CapOutcome {
            credited,
            refund: amount.checked_sub(credited)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::price::UsdPrice;

    fn usdc_prices() -> UsdPrices {
        // 1 USDC = $1 = 1,000,000 micro-USD per coin.
        UsdPrices::new()
            .with(Asset::Usdc, UsdPrice(MICRO_USD))
            .with(Asset::Kstd, UsdPrice(0))
    }

    #[test]
    fn per_user_cap_is_exact() {
        let caps = DepositCaps::default();
        let p = usdc_prices();
        let exactly = Units::new(500 * 1_000_000);
        assert_eq!(
            caps.apply(&p, Asset::Usdc, exactly, 0, 0).unwrap(),
            CapOutcome {
                credited: exactly,
                refund: Units::ZERO
            }
        );
        let over = Units::new(500 * 1_000_000 + 1);
        assert_eq!(
            caps.apply(&p, Asset::Usdc, over, 0, 0).unwrap(),
            CapOutcome {
                credited: exactly,
                refund: Units::new(1)
            }
        );
        // $499.99 already held: one cent of room.
        let out = caps
            .apply(&p, Asset::Usdc, Units::new(1_000_000), 499_990_000, 0)
            .unwrap();
        assert_eq!(out.credited, Units::new(10_000));
        assert_eq!(out.refund, Units::new(990_000));
    }

    #[test]
    fn total_cap_binds_across_users() {
        let caps = DepositCaps::default();
        let p = usdc_prices();
        let out = caps
            .apply(
                &p,
                Asset::Usdc,
                Units::new(100 * 1_000_000),
                0,
                TOTAL_CAP_MICRO_USD - 40 * MICRO_USD,
            )
            .unwrap();
        assert_eq!(out.credited, Units::new(40 * 1_000_000));
        let full = caps
            .apply(&p, Asset::Usdc, Units::new(1), 0, TOTAL_CAP_MICRO_USD)
            .unwrap();
        assert_eq!(full.credited, Units::ZERO);
    }

    #[test]
    fn kstd_before_opening_counts_at_zero() {
        let caps = DepositCaps::default();
        let p = usdc_prices();
        let big = Units::new(1_000_000 * 100_000_000);
        let out = caps
            .apply(&p, Asset::Kstd, big, PER_USER_CAP_MICRO_USD, 0)
            .unwrap();
        assert_eq!(out.credited, big);
    }

    #[test]
    fn lifted_caps_credit_everything() {
        let caps = DepositCaps {
            enforced: false,
            ..DepositCaps::default()
        };
        let out = caps
            .apply(&UsdPrices::new(), Asset::Btc, Units::new(u128::MAX), 0, 0)
            .unwrap();
        assert_eq!(out.refund, Units::ZERO);
    }
}
