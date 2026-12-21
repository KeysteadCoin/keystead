//! The pool's fee and the miners' shares of a block
//! (`docs/design/merged-mining-pool.md` §3, ADR 0099). Not consensus.
//!
//! - The official pool ([`FeePolicy::Official`], [`split`]) keeps 1% of what
//!   each block pays it, 0.5% for the dev fund and 0.5% for the
//!   liquidity-pool fund, and splits the rest among the miners by the work
//!   their shares in the PPLNS window carry. Whatever rounding leaves goes
//!   to the LP fund (the dust rule).
//! - An independent pool ([`FeePolicy::Independent`],
//!   `docs/plans/kstd-payout-service.md` §4) keeps its operator's fee,
//!   `floor(reward × bp / 10,000)` with `bp` at most
//!   [`MAX_INDEPENDENT_FEE_BP`], and pays the funds nothing: their 0.5% /
//!   0.5% is already in every block's coinbase, which the node's template
//!   builds. Whatever rounding leaves goes to the operator's fee.
//!
//! Integer base units only, every amount rounded down, so the parts always
//! add up to the reward exactly.

use std::collections::BTreeMap;

/// Basis points of a block's reward kept by the pool, and its halves.
pub const POOL_FEE_BP: u64 = 100;
pub const DEV_FEE_BP: u64 = 50;
pub const LP_FEE_BP: u64 = 50;
const BP: u128 = 10_000;
/// The highest fee an independent pool may set, in basis points (10%; a
/// sanity cap, payout plan §6 Q11).
pub const MAX_INDEPENDENT_FEE_BP: u64 = 1_000;

/// Which pool this is, as its ledger files record it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PoolMode {
    /// Keystead's own pool: the 1% to the dev and LP funds.
    #[default]
    Official,
    /// Anyone else's: the operator's own fee, nothing to the funds.
    Independent,
}

impl PoolMode {
    pub fn name(self) -> &'static str {
        match self {
            PoolMode::Official => "official",
            PoolMode::Independent => "independent",
        }
    }
}

impl std::str::FromStr for PoolMode {
    type Err = String;
    fn from_str(s: &str) -> Result<PoolMode, String> {
        match s {
            "official" => Ok(PoolMode::Official),
            "independent" => Ok(PoolMode::Independent),
            _ => Err("the mode is official or independent".into()),
        }
    }
}

/// How a block's reward to the pool is shared out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeePolicy {
    /// [`split`]: 0.5% dev, 0.5% LP, dust to LP.
    Official,
    /// The operator's fee of `bp` basis points (at most
    /// [`MAX_INDEPENDENT_FEE_BP`]), dust to the operator's fee.
    Independent { bp: u64 },
}

impl FeePolicy {
    /// An independent pool's policy, refused over
    /// [`MAX_INDEPENDENT_FEE_BP`].
    pub fn independent(bp: u64) -> Result<FeePolicy, String> {
        if bp > MAX_INDEPENDENT_FEE_BP {
            return Err(format!(
                "the pool fee is at most {MAX_INDEPENDENT_FEE_BP} basis points (10%)"
            ));
        }
        Ok(FeePolicy::Independent { bp })
    }

    /// The policy's fee in basis points, as the pool's stats show it: what
    /// [`FeePolicy::split`] takes, so held at [`MAX_INDEPENDENT_FEE_BP`] as
    /// the split holds it (review of 445b87e, L3).
    pub fn fee_bp(self) -> u64 {
        match self {
            FeePolicy::Official => POOL_FEE_BP,
            FeePolicy::Independent { bp } => bp.min(MAX_INDEPENDENT_FEE_BP),
        }
    }

    pub fn mode(self) -> PoolMode {
        match self {
            FeePolicy::Official => PoolMode::Official,
            FeePolicy::Independent { .. } => PoolMode::Independent,
        }
    }

    /// Splits `reward` among `weights` under this policy.
    pub fn split<K: Ord + Clone>(self, reward: u64, weights: &[(K, u64)]) -> Split<K> {
        match self {
            FeePolicy::Official => split(reward, weights),
            FeePolicy::Independent { bp } => split_independent(reward, bp, weights),
        }
    }
}

/// How one block's reward to the pool is shared out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Split<K: Ord> {
    /// The dev fund's 0.5%, rounded down.
    pub dev: u64,
    /// The LP fund's 0.5%, rounded down, plus every unit rounding left.
    pub lp: u64,
    /// An independent pool's operator fee, plus every unit rounding left
    /// (0 for the official pool, whose `dev` and `lp` are then 0).
    pub operator: u64,
    /// Each miner's part, in the order of their keys.
    pub miners: BTreeMap<K, u64>,
}

/// Splits `reward` (base units the block paid the pool) among `weights`
/// (each miner's work in the window; a miner may appear more than once).
/// With no weight at all, the miners' part goes to the LP fund too.
pub fn split<K: Ord + Clone>(reward: u64, weights: &[(K, u64)]) -> Split<K> {
    let total = u128::from(reward);
    let dev = (total * u128::from(DEV_FEE_BP) / BP) as u64;
    let lp_fee = (total * u128::from(LP_FEE_BP) / BP) as u64;
    let for_miners = reward - dev - lp_fee;
    let (miners, paid) = by_weight(for_miners, weights);
    Split {
        dev,
        lp: lp_fee + (for_miners - paid),
        operator: 0,
        miners,
    }
}

/// An independent pool's split: the operator's fee `floor(reward × bp /
/// 10,000)` (`bp` capped at [`MAX_INDEPENDENT_FEE_BP`]), the rest by weight,
/// rounded down, and every unit rounding leaves to the operator's fee. With
/// no weight at all, the miners' part goes to the operator's fee too.
pub fn split_independent<K: Ord + Clone>(reward: u64, bp: u64, weights: &[(K, u64)]) -> Split<K> {
    let bp = bp.min(MAX_INDEPENDENT_FEE_BP);
    // ≤ reward, since bp ≤ 10,000: fits a u64.
    let fee = (u128::from(reward) * u128::from(bp) / BP) as u64;
    let for_miners = reward - fee;
    let (miners, paid) = by_weight(for_miners, weights);
    Split {
        dev: 0,
        lp: 0,
        operator: fee + (for_miners - paid),
        miners,
    }
}

/// `amount` shared by weight, each part rounded down; returns the parts and
/// what they add up to (at most `amount`).
fn by_weight<K: Ord + Clone>(amount: u64, weights: &[(K, u64)]) -> (BTreeMap<K, u64>, u64) {
    let for_miners = amount;
    let mut summed: BTreeMap<K, u128> = BTreeMap::new();
    for (k, w) in weights {
        *summed.entry(k.clone()).or_insert(0) += u128::from(*w);
    }
    let all: u128 = summed.values().sum();
    let mut miners = BTreeMap::new();
    let mut paid: u64 = 0;
    for (k, w) in summed {
        // No weight at all: nothing for anyone here (the dust taker gets it).
        // Otherwise ≤ for_miners, since w ≤ all: fits a u64.
        let Some(part) = (u128::from(for_miners) * w).checked_div(all) else {
            break;
        };
        let part = part as u64;
        if part > 0 {
            paid += part;
            miners.insert(k, part);
        }
    }
    (miners, paid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_whole_kstd_block_splits_as_the_rules_say() {
        // 4.94 KSTD to the pool, two miners at 3:1.
        let s = split(494_000_000, &[("a", 3), ("b", 1)]);
        assert_eq!(s.dev, 2_470_000);
        let for_miners = 494_000_000 - 2 * 2_470_000;
        assert_eq!(s.miners["a"], for_miners * 3 / 4);
        assert_eq!(s.miners["b"], for_miners / 4);
        assert_eq!(s.dev + s.lp + s.miners.values().sum::<u64>(), 494_000_000);
    }

    #[test]
    fn rounding_dust_goes_to_the_lp_fund() {
        // 199 units: 0.5% of it rounds to 0 for both funds; 3 miners.
        let s = split(199, &[("a", 1), ("b", 1), ("c", 1)]);
        assert_eq!(s.dev, 0);
        assert_eq!(s.miners.values().sum::<u64>(), 198);
        assert_eq!(s.lp, 1);
        // No shares: everything but the dev fund's part to the LP fund.
        let s = split(1_000, &[] as &[(&str, u64)]);
        assert_eq!((s.dev, s.lp, s.miners.len()), (5, 995, 0));
    }

    /// A fixed vector for the official split (payout plan §4.4): the policy
    /// gives exactly what `split` always gave, byte for byte.
    #[test]
    fn the_official_policy_is_todays_split() {
        let weights = [("a", 7u64), ("b", 5), ("c", 1), ("a", 2)];
        let s = FeePolicy::Official.split(499_400_017, &weights);
        assert_eq!(s, split(499_400_017, &weights));
        assert_eq!((s.dev, s.operator), (2_497_000, 0));
        // 494,406,017 for the miners: a 9/15, b 5/15 rounded down, c 1/15.
        assert_eq!(s.miners["a"], 296_643_610);
        assert_eq!(s.miners["b"], 164_802_005);
        assert_eq!(s.miners["c"], 32_960_401);
        assert_eq!(s.lp, 2_497_000 + 1);
        assert_eq!(FeePolicy::Official.fee_bp(), 100);
        assert_eq!(FeePolicy::Official.mode(), PoolMode::Official);
    }

    #[test]
    fn an_independent_pool_keeps_its_fee_and_the_dust_and_pays_no_fund() {
        // 1.5% of 1,000,003 is 15,000.045: 15,000; the rest 3 ways.
        let s =
            FeePolicy::Independent { bp: 150 }.split(1_000_003, &[("a", 1), ("b", 1), ("c", 1)]);
        assert_eq!((s.dev, s.lp), (0, 0));
        assert_eq!(s.miners.values().sum::<u64>(), 985_002);
        assert_eq!(s.operator, 15_000 + 1);
        // Fee 0: the operator gets only the dust.
        let s = split_independent(10, 0, &[("a", 1), ("b", 1), ("c", 1)]);
        assert_eq!((s.operator, s.miners["a"]), (1, 3));
        // No shares: everything to the operator.
        let s = split_independent(1_000, 50, &[] as &[(&str, u64)]);
        assert_eq!((s.dev, s.lp, s.operator, s.miners.len()), (0, 0, 1_000, 0));
        // Over the cap, held at 10%.
        let s = split_independent(1_000, 5_000, &[("a", 1)]);
        assert_eq!((s.operator, s.miners["a"]), (100, 900));
        assert_eq!(FeePolicy::Independent { bp: 37 }.fee_bp(), 37);
        // Review of 445b87e, L3: the fee shown is the fee taken, and a fee
        // over the cap is refused when the policy is made.
        let over = FeePolicy::Independent { bp: 5_000 };
        assert_eq!(over.fee_bp(), MAX_INDEPENDENT_FEE_BP);
        assert_eq!(over.split(1_000, &[("a", 1)]).operator, 100);
        assert!(FeePolicy::independent(MAX_INDEPENDENT_FEE_BP + 1).is_err());
        assert_eq!(
            FeePolicy::independent(MAX_INDEPENDENT_FEE_BP),
            Ok(FeePolicy::Independent { bp: 1_000 })
        );
        assert_eq!(
            FeePolicy::Independent { bp: 0 }.mode(),
            PoolMode::Independent
        );
    }

    #[test]
    fn modes_read_and_write_by_name() {
        assert_eq!("official".parse(), Ok(PoolMode::Official));
        assert_eq!("independent".parse(), Ok(PoolMode::Independent));
        assert!("Official".parse::<PoolMode>().is_err());
        assert_eq!(
            serde_json::to_string(&PoolMode::Independent).unwrap(),
            "\"independent\""
        );
        assert_eq!(PoolMode::default(), PoolMode::Official);
    }

    proptest! {
        /// Payout plan §4.4: the independent split adds up exactly for any
        /// reward, weights and fee in range; the operator gets exactly
        /// `floor(reward × bp / 10,000)` plus the dust; the funds nothing;
        /// no miner more than its proportion. Fee 0 included.
        #[test]
        fn the_independent_parts_add_up_exactly(
            reward in any::<u64>(),
            bp in prop_oneof![Just(0u64), Just(MAX_INDEPENDENT_FEE_BP), 0u64..=MAX_INDEPENDENT_FEE_BP],
            weights in proptest::collection::vec((0u8..20, 0u64..u64::MAX / 64), 0..40),
        ) {
            let s = FeePolicy::Independent { bp }.split(reward, &weights);
            let miners: u128 = s.miners.values().map(|v| u128::from(*v)).sum();
            prop_assert_eq!(miners + u128::from(s.operator), u128::from(reward));
            prop_assert_eq!((s.dev, s.lp), (0, 0));
            let fee = u128::from(reward) * u128::from(bp) / 10_000;
            let for_miners = u128::from(reward) - fee;
            prop_assert_eq!(u128::from(s.operator), fee + (for_miners - miners));
            let all: u128 = weights.iter().map(|(_, w)| u128::from(*w)).sum();
            if all == 0 {
                prop_assert_eq!(u128::from(s.operator), u128::from(reward));
            }
            for (k, part) in &s.miners {
                let w: u128 = weights.iter().filter(|(x, _)| x == k).map(|(_, w)| u128::from(*w)).sum();
                prop_assert!(u128::from(*part) <= for_miners * w / all.max(1));
            }
        }
    }

    proptest! {
        /// merged-mining-pool.md §6: the parts add up exactly to the reward for
        /// any amount; the dev fund gets exactly 0.5% rounded down, the LP
        /// fund at least that; no miner gets more than its proportion.
        #[test]
        fn the_parts_add_up_exactly(
            reward in any::<u64>(),
            weights in proptest::collection::vec((0u8..20, 0u64..u64::MAX / 64), 0..40),
        ) {
            let s = split(reward, &weights);
            let total: u128 = u128::from(s.dev)
                + u128::from(s.lp)
                + s.miners.values().map(|v| u128::from(*v)).sum::<u128>();
            prop_assert_eq!(total, u128::from(reward));
            let half = (u128::from(reward) * 50 / 10_000) as u64;
            prop_assert_eq!(s.dev, half);
            prop_assert!(s.lp >= half);
            prop_assert_eq!(s.operator, 0);
            let all: u128 = weights.iter().map(|(_, w)| u128::from(*w)).sum();
            let for_miners = u128::from(reward - 2 * half);
            for (k, part) in &s.miners {
                let w: u128 = weights.iter().filter(|(x, _)| x == k).map(|(_, w)| u128::from(*w)).sum();
                prop_assert!(u128::from(*part) <= for_miners * w / all.max(1));
            }
        }
    }
}
