//! Emission schedule and reward splits. Integer math only.
//!
//! Rounding rule, used everywhere in this file: shares are rounded **down**
//! and the remainder ("dust") goes to one named recipient, so the parts
//! always add up to exactly the whole.

use keystead_common::Amount;

use crate::params::Params;

/// PoW share of each block's subsidy, in percent. The rest is the staking
/// budget.
pub const POW_SUBSIDY_PERCENT: u64 = 70;
/// Dev-fund share of the coinbase total, in tenths of a percent (0.5%).
pub const DEV_FUND_PER_MILLE: u64 = 5;
/// Liquidity-pool share of the coinbase total, in tenths of a percent (0.5%).
pub const LP_PER_MILLE: u64 = 5;

/// Total new coins created at `height`, before the PoW/staking split.
/// Genesis (height 0) creates nothing: there is no premine.
pub fn block_subsidy(height: u64, params: &Params) -> Amount {
    if height == 0 {
        return Amount::ZERO;
    }
    let era = height / params.halving_interval;
    // After 64 halvings a u64 shifts to zero anyway; say so explicitly
    // because shifting by >= 64 is undefined for the type.
    if era >= 64 {
        return Amount::ZERO;
    }
    Amount::from_units(params.initial_subsidy.units() >> era)
}

/// Every subsidy from genesis through `height`, inclusive: what has been
/// minted plus what sits in the Staking Reserve once that block is connected
/// (spec §6). So a light client gets the reserve as this less the minted
/// total (`docs/spec/delegation.md` §5). Computed per halving era.
pub fn scheduled_supply(height: u64, params: &Params) -> Amount {
    let interval = params.halving_interval.max(1);
    let mut total: u128 = 0;
    let mut era: u64 = 0;
    while era < 64 {
        let first = era.saturating_mul(interval).max(1);
        let last = era.saturating_mul(interval).saturating_add(interval - 1);
        if first > height {
            break;
        }
        let blocks = u128::from(last.min(height) - first + 1);
        total += blocks * u128::from(params.initial_subsidy.units() >> era);
        era += 1;
    }
    // Under the 21M cap by the schedule's construction.
    Amount::from_units(u64::try_from(total).unwrap_or(u64::MAX))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsidyParts {
    /// Paid out through the coinbase.
    pub pow: Amount,
    /// Staking budget. Until PoS activates (roadmap phase 4) it is not
    /// issued: it accrues to the Staking Reserve and counts against the cap.
    pub staking: Amount,
}

/// Splits a block's subsidy 70/30. Dust goes to the staking budget.
pub fn subsidy_parts(height: u64, params: &Params) -> SubsidyParts {
    let total = block_subsidy(height, params);
    // floor(total * 70 / 100) <= total, so neither step can fail.
    let pow = total
        .mul_div_floor(POW_SUBSIDY_PERCENT, 100)
        .unwrap_or(Amount::ZERO);
    let staking = total.checked_sub(pow).unwrap_or(Amount::ZERO);
    SubsidyParts { pow, staking }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoinbaseSplit {
    pub finder: Amount,
    pub dev_fund: Amount,
    pub liquidity_pool: Amount,
}

/// Splits a coinbase total (PoW subsidy + fees) 99 / 0.5 / 0.5.
/// Dust goes to the block finder.
pub fn coinbase_split(total: Amount) -> CoinbaseSplit {
    // Each share is floor(total * 5 / 1000) <= total / 200, so the
    // subtractions below cannot underflow.
    let dev_fund = total
        .mul_div_floor(DEV_FUND_PER_MILLE, 1000)
        .unwrap_or(Amount::ZERO);
    let liquidity_pool = total
        .mul_div_floor(LP_PER_MILLE, 1000)
        .unwrap_or(Amount::ZERO);
    let finder = total
        .checked_sub(dev_fund)
        .and_then(|rest| rest.checked_sub(liquidity_pool))
        .unwrap_or(Amount::ZERO);
    CoinbaseSplit {
        finder,
        dev_fund,
        liquidity_pool,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scheduled_supply_is_the_sum_of_every_subsidy() {
        let mut p = crate::params::Network::Regtest.params().clone();
        p.halving_interval = 7;
        let mut sum = 0u64;
        for h in 0..=7 * 70 {
            sum += block_subsidy(h, &p).units();
            assert_eq!(scheduled_supply(h, &p).units(), sum, "at {h}");
        }
        let main = crate::params::Network::Mainnet.params();
        assert!(scheduled_supply(u64::MAX, main) <= keystead_common::MAX_SUPPLY);
        assert_eq!(scheduled_supply(0, main), Amount::ZERO);
    }

    use super::*;
    use crate::params::Network;
    use keystead_common::MAX_SUPPLY;
    use proptest::prelude::*;

    #[test]
    fn genesis_pays_nothing() {
        for net in Network::ALL {
            assert_eq!(block_subsidy(0, net.params()), Amount::ZERO);
        }
    }

    #[test]
    fn subsidy_halves_on_schedule() {
        let p = Network::Mainnet.params();
        let i = p.halving_interval;
        assert_eq!(block_subsidy(1, p).units(), 499_429_223);
        assert_eq!(block_subsidy(i - 1, p).units(), 499_429_223);
        assert_eq!(block_subsidy(i, p).units(), 249_714_611);
        assert_eq!(block_subsidy(2 * i, p).units(), 124_857_305);
        assert_eq!(block_subsidy(28 * i, p).units(), 1);
        assert_eq!(block_subsidy(29 * i, p).units(), 0);
        assert_eq!(block_subsidy(64 * i, p).units(), 0);
        assert_eq!(block_subsidy(u64::MAX, p).units(), 0);
    }

    #[test]
    fn total_emission_never_exceeds_the_cap() {
        let p = Network::Mainnet.params();
        let mut total: u128 = 0;
        for era in 0..64u64 {
            let per_block = (p.initial_subsidy.units() >> era) as u128;
            // Era 0 is one block short because genesis pays nothing.
            let blocks = p.halving_interval as u128 - u128::from(era == 0);
            total += per_block * blocks;
        }
        assert!(total <= MAX_SUPPLY.units() as u128);
        // The schedule should land close to the cap, not far under it.
        assert!(total > (MAX_SUPPLY.units() as u128) * 9999 / 10000);
    }

    #[test]
    fn split_examples() {
        let s = coinbase_split(Amount::from_units(349_600_456));
        assert_eq!(s.dev_fund.units(), 1_748_002);
        assert_eq!(s.liquidity_pool.units(), 1_748_002);
        assert_eq!(s.finder.units(), 346_104_452);

        // Below 200 units the funds round to zero and the finder keeps it all.
        let s = coinbase_split(Amount::from_units(199));
        assert_eq!((s.dev_fund.units(), s.finder.units()), (0, 199));
        let s = coinbase_split(Amount::from_units(200));
        assert_eq!((s.dev_fund.units(), s.finder.units()), (1, 198));
        assert_eq!(coinbase_split(Amount::ZERO).finder, Amount::ZERO);
    }

    proptest! {
        #[test]
        fn coinbase_split_is_exact(units: u64) {
            let total = Amount::from_units(units);
            let s = coinbase_split(total);
            let sum = Amount::checked_sum([s.finder, s.dev_fund, s.liquidity_pool]);
            prop_assert_eq!(sum, Some(total));
            prop_assert_eq!(s.dev_fund, s.liquidity_pool);
            prop_assert_eq!(s.dev_fund.units(), units / 200);
            // The finder never gets less than 99%.
            prop_assert!(s.finder.units() as u128 * 100 >= units as u128 * 99);
        }

        #[test]
        fn subsidy_parts_are_exact(height in 0u64..200_000_000) {
            let p = Network::Mainnet.params();
            let parts = subsidy_parts(height, p);
            let total = block_subsidy(height, p);
            prop_assert_eq!(parts.pow.checked_add(parts.staking), Some(total));
            prop_assert_eq!(parts.pow.units(), total.units() * 70 / 100);
        }
    }
}
