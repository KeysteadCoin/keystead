//! The swap fee: 0.40% of the input per pool hop (ADR 0065).
//!
//! - 0.30% to the pool's depositors;
//! - 0.10% protocol fee, 0.05% to the dev fund and 0.05% to the LP fund.
//!
//! The protocol fee may never pass 0.15%. A depositor trading through a
//! pool they hold warmed-up shares in pays a discounted depositors' part
//! (0.20%) on the part of the trade their shares cover; the protocol fee is
//! always paid in full.
//!
//! Rounding, in base units of the input asset:
//!
//! ```text
//! dep_num = discounted * discounted_bps + (amount - discounted) * depositor_bps
//! dev_num = amount * dev_bps
//! lp_num  = amount * lp_bps
//! total      = ceil((dep_num + dev_num + lp_num) / 10_000)   the trader pays this
//! depositors = floor(dep_num / 10_000)
//! dev        = floor(dev_num / 10_000)
//! lp         = total - depositors - dev                       remainder (dust) here
//! ```
//!
//! So the trader never pays less than the exact fee (`total` is rounded up),
//! depositors and the dev fund get exactly their rounded-down share, and the
//! LP fund gets its share plus every rounding unit: less than 3 units more
//! than its exact share `lp_num / 10_000` (one from rounding the total up,
//! and the fractions the two floors dropped).

use crate::asset::Units;
use crate::error::MarketError;
use crate::price::BPS;

/// Depositors' part of each hop: 0.30%.
pub const DEPOSITOR_FEE_BPS: u128 = 30;
/// Depositors' part for a depositor trading through their own pool: 0.20%
/// (ADR 0016 #18, ADR 0065 #3).
pub const DISCOUNTED_DEPOSITOR_FEE_BPS: u128 = 20;
/// Dev fund's part of each hop: 0.05%.
pub const DEV_FEE_BPS: u128 = 5;
/// LP fund's part of each hop: 0.05%.
pub const LP_FEE_BPS: u128 = 5;
/// The protocol fee (dev + LP) may never pass 0.15% (ADR 0065 #2).
pub const PROTOCOL_FEE_CAP_BPS: u128 = 15;

const _: () = assert!(DEV_FEE_BPS + LP_FEE_BPS <= PROTOCOL_FEE_CAP_BPS);
const _: () = assert!(DISCOUNTED_DEPOSITOR_FEE_BPS <= DEPOSITOR_FEE_BPS);

/// The fee rates in force. [`FeeSchedule::default`] is ADR 0065's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeSchedule {
    depositor_bps: u128,
    discounted_depositor_bps: u128,
    dev_bps: u128,
    lp_bps: u128,
}

impl Default for FeeSchedule {
    fn default() -> Self {
        FeeSchedule {
            depositor_bps: DEPOSITOR_FEE_BPS,
            discounted_depositor_bps: DISCOUNTED_DEPOSITOR_FEE_BPS,
            dev_bps: DEV_FEE_BPS,
            lp_bps: LP_FEE_BPS,
        }
    }
}

/// One hop's fee, all in the input asset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeeBreakdown {
    /// What the trader pays: the sum of the three parts below.
    pub total: Units,
    /// Paid to the pool's warmed-up depositors.
    pub depositors: Units,
    pub dev: Units,
    /// Includes the rounding remainder.
    pub lp: Units,
}

impl FeeSchedule {
    /// A schedule other than the default. Refused if the protocol fee would
    /// pass its cap, the discount would raise the fee, or the total would
    /// reach 100%.
    pub fn new(
        depositor_bps: u128,
        discounted_depositor_bps: u128,
        dev_bps: u128,
        lp_bps: u128,
    ) -> Result<FeeSchedule, MarketError> {
        let protocol = dev_bps
            .checked_add(lp_bps)
            .ok_or(MarketError::InvalidFeeSchedule)?;
        if protocol > PROTOCOL_FEE_CAP_BPS
            || discounted_depositor_bps > depositor_bps
            || depositor_bps + protocol >= BPS
        {
            return Err(MarketError::InvalidFeeSchedule);
        }
        Ok(FeeSchedule {
            depositor_bps,
            discounted_depositor_bps,
            dev_bps,
            lp_bps,
        })
    }

    /// The full rate in bps (no discount): 40 by default.
    pub fn max_rate_bps(&self) -> u128 {
        self.depositor_bps + self.dev_bps + self.lp_bps
    }

    pub fn depositor_bps(&self) -> u128 {
        self.depositor_bps
    }

    pub fn protocol_bps(&self) -> u128 {
        self.dev_bps + self.lp_bps
    }

    /// The fee on `amount` of input, of which `discounted` (clamped to
    /// `amount`) pays the discounted depositors' rate. See the module
    /// comment for the rounding.
    pub fn fee(&self, amount: Units, discounted: Units) -> Result<FeeBreakdown, MarketError> {
        let amount = amount.get();
        let discounted = discounted.get().min(amount);
        let mul = |a: u128, b: u128| a.checked_mul(b).ok_or(MarketError::Overflow);
        let dep_num = mul(discounted, self.discounted_depositor_bps)?
            .checked_add(mul(amount - discounted, self.depositor_bps)?)
            .ok_or(MarketError::Overflow)?;
        let dev_num = mul(amount, self.dev_bps)?;
        let lp_num = mul(amount, self.lp_bps)?;
        let all = dep_num
            .checked_add(dev_num)
            .and_then(|s| s.checked_add(lp_num))
            .ok_or(MarketError::Overflow)?;
        let total = all.div_ceil(BPS);
        let depositors = dep_num / BPS;
        let dev = dev_num / BPS;
        // total >= floor parts, so this can't underflow.
        let lp = total - depositors - dev;
        Ok(FeeBreakdown {
            total: Units::new(total),
            depositors: Units::new(depositors),
            dev: Units::new(dev),
            lp: Units::new(lp),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn fee(amount: u128, discounted: u128) -> FeeBreakdown {
        FeeSchedule::default()
            .fee(Units::new(amount), Units::new(discounted))
            .unwrap()
    }

    #[test]
    fn exact_amounts_split_exactly() {
        let f = fee(1_000_000, 0);
        assert_eq!(f.total, Units::new(4_000));
        assert_eq!(f.depositors, Units::new(3_000));
        assert_eq!(f.dev, Units::new(500));
        assert_eq!(f.lp, Units::new(500));
    }

    #[test]
    fn dust_goes_to_the_lp_fund() {
        // 1 unit: exact fee 0.004, rounded up to 1, all of it remainder.
        let f = fee(1, 0);
        assert_eq!(
            (f.total, f.depositors, f.dev, f.lp),
            (Units::new(1), Units::ZERO, Units::ZERO, Units::new(1))
        );
        // 1,999 units: exact 7.996 -> 8; depositors 5 (of 5.997), dev 0 (of
        // 0.9995), so the LP fund gets 3 against its exact 0.9995.
        let f = fee(1_999, 0);
        assert_eq!(f.total, Units::new(8));
        assert_eq!(f.depositors, Units::new(5));
        assert_eq!(f.dev, Units::ZERO);
        assert_eq!(f.lp, Units::new(3));
    }

    #[test]
    fn discount_touches_only_the_depositors_part() {
        let full = fee(1_000_000, 0);
        let disc = fee(1_000_000, 1_000_000);
        assert_eq!(disc.depositors, Units::new(2_000));
        assert_eq!(disc.dev, full.dev);
        assert_eq!(disc.lp, full.lp);
        assert_eq!(disc.total, Units::new(3_000), "0.30% in all (ADR 0065 #3)");
        // Half covered: 0.25% to depositors on average.
        let half = fee(1_000_000, 500_000);
        assert_eq!(half.depositors, Units::new(2_500));
        // A discount larger than the trade is clamped to it.
        assert_eq!(fee(1_000, 5_000), fee(1_000, 1_000));
    }

    #[test]
    fn schedules_respect_the_protocol_cap() {
        assert!(FeeSchedule::new(30, 20, 7, 8).is_ok());
        assert_eq!(
            FeeSchedule::new(30, 20, 8, 8),
            Err(MarketError::InvalidFeeSchedule)
        );
        assert_eq!(
            FeeSchedule::new(30, 31, 5, 5),
            Err(MarketError::InvalidFeeSchedule)
        );
        assert_eq!(FeeSchedule::default().max_rate_bps(), 40);
    }

    proptest! {
        #[test]
        fn fee_split_is_exact_to_the_documented_rounding(
            amount in 0u128..=u128::MAX / 100,
            discounted in 0u128..=u128::MAX / 100,
        ) {
            let f = fee(amount, discounted);
            let d = discounted.min(amount);
            let dep_num = d * 20 + (amount - d) * 30;
            let exact_num = dep_num + amount * 10;
            // The trader pays the exact fee rounded up: never less.
            prop_assert_eq!(f.total.get(), exact_num.div_ceil(10_000));
            prop_assert_eq!(f.depositors.get(), dep_num / 10_000);
            prop_assert_eq!(f.dev.get(), amount * 5 / 10_000);
            // LP gets at least its exact share and less than 3 units over it.
            prop_assert!(f.lp.get() * 10_000 >= amount * 5);
            prop_assert!(f.lp.get() * 10_000 < amount * 5 + 30_000);
            prop_assert_eq!(f.total.get(), f.depositors.get() + f.dev.get() + f.lp.get());
        }
    }
}
