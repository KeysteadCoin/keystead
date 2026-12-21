//! Staking rewards. Integer math only.
//!
//! Each block has a staking budget (30% of the subsidy). How much of it is
//! paid depends on how much is staked, so the yield balances itself: few
//! stakers earn a high rate, many earn a low one.
//!
//! ```text
//! floor = staked * 1%  / blocks_per_year      (per block, rounded down)
//! cap   = staked * 35% / blocks_per_year
//! pool  = budget, kept between floor and cap
//! ```
//!
//! - Above the cap, the rest of the budget is not issued: it stays in the
//!   Staking Reserve.
//! - Below the floor, the pool is topped up from the Staking Reserve for as
//!   long as the reserve lasts.
//!
//! The pool is what a full committee of five earns. Each carried vote from
//! the committee earns a fifth of it, whoever else voted; backup votes count
//! toward the three a block needs but earn nothing, so a miner gains nothing
//! by carrying its own backups instead of the committee's votes. Shares for
//! votes not carried are not issued.
//!
//! The miner's own subsidy depends on the votes too: a block on a voted
//! parent issues `carried / possible` of its PoW share (Decred's rule), so
//! leaving out a vote it had costs the miner. What is not issued goes to the
//! Staking Reserve.
//!
//! From each share, 0.5% goes to the dev fund and 0.5% to the liquidity
//! pool. The 1%-35% range therefore applies to the gross reward; a staker
//! receives 99% of it. A delegated stake's service node takes its
//! commission from what is left (`docs/spec/delegation.md` §4), so the funds'
//! share is the same on every path.

use keystead_common::Amount;

use crate::delegation::MAX_COMMISSION;
use crate::params::Params;
use crate::stake::Stake;
use crate::subsidy::{DEV_FUND_PER_MILLE, LP_PER_MILLE};
use crate::tx::LockHash;
use crate::vote::{Snapshot, Vote, COMMITTEE_SIZE};

/// Lowest and highest yearly staking yield, in percent of the amount staked.
pub const MIN_APR_PERCENT: u64 = 1;
pub const MAX_APR_PERCENT: u64 = 35;
const SECONDS_PER_YEAR: u64 = 365 * 24 * 60 * 60;

pub fn blocks_per_year(params: &Params) -> u64 {
    SECONDS_PER_YEAR / params.target_spacing.max(1)
}

/// `floor(staked * percent / (100 * blocks_per_year))`: what one block pays
/// at a yearly rate of `percent`.
fn per_block_at(staked: Amount, percent: u64, params: &Params) -> Amount {
    let yearly = u128::from(staked.units()) * u128::from(percent);
    let per_block = yearly / (100 * u128::from(blocks_per_year(params)));
    // At most 35% of the supply cap: far inside u64.
    Amount::from_units(u64::try_from(per_block).unwrap_or(u64::MAX))
}

/// The gross staking reward for a full committee in one block.
///
/// - `budget`: the block's staking budget (30% of its subsidy).
/// - `staked`: total in the voter snapshot.
/// - `reserve`: the Staking Reserve before this block.
pub fn staking_pool(budget: Amount, staked: Amount, reserve: Amount, params: &Params) -> Amount {
    if staked.is_zero() {
        return Amount::ZERO;
    }
    let floor = per_block_at(staked, MIN_APR_PERCENT, params);
    let cap = per_block_at(staked, MAX_APR_PERCENT, params);
    if budget > cap {
        cap
    } else if budget < floor {
        // Topped up from the reserve, but never beyond what it holds.
        let available = budget.checked_add(reserve).unwrap_or(budget);
        floor.min(available)
    } else {
        budget
    }
}

/// The yearly yield a pool represents, in hundredths of a percent, for
/// display only. Rounded down.
pub fn apr_basis_points(pool: Amount, staked: Amount, params: &Params) -> u64 {
    if staked.is_zero() {
        return 0;
    }
    let yearly = u128::from(pool.units()) * u128::from(blocks_per_year(params)) * 10_000;
    u64::try_from(yearly / u128::from(staked.units())).unwrap_or(u64::MAX)
}

/// What one carried vote earns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VotePay {
    /// A fifth of the pool, rounded down.
    pub gross: Amount,
    /// What each of the dev fund and the liquidity pool takes from it:
    /// `floor(gross * 5 / 1000)`.
    pub fund_fee: Amount,
    /// What the staker receives: `gross - 2 * fund_fee`. Rounding dust
    /// from the two fees stays with the staker.
    pub net: Amount,
}

pub fn vote_pay(pool: Amount) -> VotePay {
    let gross = Amount::from_units(pool.units() / COMMITTEE_SIZE as u64);
    debug_assert_eq!(DEV_FUND_PER_MILLE, LP_PER_MILLE);
    let fund_fee = gross
        .mul_div_floor(DEV_FUND_PER_MILLE, 1000)
        .unwrap_or(Amount::ZERO);
    // Each fee is at most gross / 200, so this cannot underflow.
    let net = gross
        .checked_sub(fund_fee)
        .and_then(|rest| rest.checked_sub(fund_fee))
        .unwrap_or(Amount::ZERO);
    VotePay {
        gross,
        fund_fee,
        net,
    }
}

/// The commission a node takes from a vote's `net`: `floor(net ×
/// commission / 10,000)`, the commission in basis points. At most a tenth.
pub fn commission_of(net: Amount, commission: u16) -> Amount {
    net.mul_div_floor(u64::from(commission.min(MAX_COMMISSION)), 10_000)
        .unwrap_or(Amount::ZERO)
}

/// Where one paid vote's reward goes: its stake's `reward_lock`, less any
/// commission to its node's lock. From the stake's snapshot leaf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaidVote {
    pub reward_lock: LockHash,
    /// Basis points; 0 when the stake isn't delegated or its node is
    /// degraded.
    pub commission: u16,
    pub node_reward_lock: LockHash,
}

impl PaidVote {
    /// A vote paid in full to `reward_lock`.
    pub fn to(reward_lock: LockHash) -> Self {
        PaidVote {
            reward_lock,
            commission: 0,
            node_reward_lock: LockHash([0; 32]),
        }
    }
}

impl keystead_common::Encode for PaidVote {
    fn encode(&self, out: &mut Vec<u8>) {
        self.reward_lock.encode(out);
        out.extend_from_slice(&self.commission.to_le_bytes());
        self.node_reward_lock.encode(out);
    }
}

impl keystead_common::Decode for PaidVote {
    fn decode(r: &mut keystead_common::Reader<'_>) -> Result<Self, keystead_common::DecodeError> {
        Ok(PaidVote {
            reward_lock: LockHash::decode(r)?,
            commission: u16::from_le_bytes(r.array()?),
            node_reward_lock: LockHash::decode(r)?,
        })
    }
}

/// How many votes a block on a voted parent carried, out of how many it
/// could have. Scales the block's PoW subsidy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoteShare {
    pub carried: usize,
    /// `min(COMMITTEE_SIZE, snapshot size)`. Never zero while voting is in
    /// force: absence always leaves at least `min_voting_stakes` stakes
    /// (ADR 0054). [`StakingPayouts::pow_issued`] still treats zero as
    /// "nothing earned", not as "not voted on".
    pub possible: usize,
}

/// What one block's issuance depends on through the votes it carries: one
/// equal payment per carried committee vote, in vote order, and how much of
/// the PoW subsidy it may issue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StakingPayouts {
    pub per_vote: VotePay,
    /// Where each paid vote's reward goes. Votes are in ascending rank, so
    /// the committee's come first and these belong to the block's first
    /// `paid.len()` votes.
    pub paid: Vec<PaidVote>,
    /// `None` when the parent was not voted on: the full subsidy is issued.
    pub pow_share: Option<VoteShare>,
}

impl StakingPayouts {
    /// Nothing depends on votes, because the parent was not voted on: no
    /// staking rewards, and the full PoW subsidy.
    pub fn none() -> Self {
        Self::default()
    }

    /// The payouts for a block on a voted parent carrying `votes`, all
    /// already checked (valid, admissible, in ascending rank) against
    /// `voters`, the parent's voter-period snapshot. The rate is set by that
    /// same snapshot's total, so the 1%-35% clamp holds for the stake that
    /// is actually voting.
    ///
    /// `missed_finality(stake)` says whether the finality state at this
    /// block's snapshot point leaves that stake's vote unpaid
    /// (`finality.md` §7, [`crate::ffg_state::FfgState::vote_unpaid`]); it
    /// applies only to stakes under the rule, whose block votes aren't
    /// delegated (`voter_key == vote_key`). An unpaid vote still counts
    /// toward the votes a block needs and toward the PoW share; it gets no
    /// output and no fund fee, and its gross stays in the reserve. `seed`
    /// is the voted block's [`crate::vote::draw_seed`], which orders its
    /// committee (ADR 0114).
    pub fn compute(
        voters: &Snapshot,
        seed: &crate::vote::DrawSeed,
        votes: &[Vote],
        budget: Amount,
        reserve: Amount,
        params: &Params,
        missed_finality: &dyn Fn(&crate::tx::OutPoint) -> bool,
    ) -> Self {
        let pow_share = Some(VoteShare {
            carried: votes.len(),
            possible: COMMITTEE_SIZE.min(voters.len()),
        });
        let unpaid = StakingPayouts {
            pow_share,
            ..Self::default()
        };
        if votes.is_empty() {
            return unpaid;
        }
        let per_vote = vote_pay(staking_pool(budget, voters.total(), reserve, params));
        if per_vote.net.is_zero() {
            // Too little to pay anyone: zero-value outputs are not allowed.
            return unpaid;
        }
        // Every checked vote is on the same block, so there is one committee,
        // and its votes come before any backup's.
        let committee: Vec<Stake> = voters.ranking(seed.as_hash(), COMMITTEE_SIZE);
        let paid: Vec<PaidVote> = votes
            .iter()
            .map_while(|vote| {
                committee
                    .iter()
                    .find(|member| member.outpoint == vote.stake)
            })
            .filter(|member| {
                !(member.voter_key == member.vote_key && missed_finality(&member.outpoint))
            })
            .map(|member| PaidVote {
                reward_lock: member.reward_lock,
                commission: member.commission,
                node_reward_lock: member.node_reward_lock,
            })
            .collect();
        StakingPayouts {
            per_vote,
            paid,
            pow_share,
        }
    }

    /// The part of the PoW subsidy `pow` this block may issue:
    /// `floor(pow * min(carried, possible) / possible)` on a voted parent,
    /// all of it otherwise. A voted parent with no possible voters issues
    /// nothing (ADR 0054's guard; unreachable while absence keeps
    /// `min_voting_stakes`).
    pub fn pow_issued(&self, pow: Amount) -> Amount {
        match self.pow_share {
            Some(share) if share.possible == 0 => Amount::ZERO,
            Some(share) => {
                let carried = share.carried.min(share.possible) as u64;
                // Cannot fail: the divisor is non-zero (guarded above) and
                // carried <= possible, so the result is at most `pow`.
                pow.mul_div_floor(carried, share.possible as u64)
                    .unwrap_or(pow)
            }
            _ => pow,
        }
    }

    fn count(&self) -> u64 {
        self.paid.len() as u64
    }

    /// The staking outputs a coinbase must carry after the two fund
    /// outputs, in order: for each paid vote, its stake's `net − c`, then
    /// its node's commission `c` if non-zero (spec §7 rule 5,
    /// `docs/spec/delegation.md` §4). `net − c` is never zero: `c` is at
    /// most a tenth of a non-zero `net`.
    pub fn outputs(&self) -> Vec<(LockHash, Amount)> {
        let net = self.per_vote.net;
        let mut outputs = Vec::with_capacity(2 * self.paid.len());
        for vote in &self.paid {
            let c = commission_of(net, vote.commission);
            outputs.push((vote.reward_lock, net.checked_sub(c).unwrap_or(net)));
            if !c.is_zero() {
                outputs.push((vote.node_reward_lock, c));
            }
        }
        outputs
    }

    /// Everything issued for staking in this block: voters' shares
    /// including the fund fees taken from them. `None` on overflow.
    pub fn gross_total(&self) -> Option<Amount> {
        self.per_vote
            .gross
            .units()
            .checked_mul(self.count())
            .map(Amount::from_units)
    }

    /// What each of the dev fund and liquidity pool receives on top of its
    /// share of the mining reward. `None` on overflow.
    pub fn fund_fee_total(&self) -> Option<Amount> {
        self.per_vote
            .fund_fee
            .units()
            .checked_mul(self.count())
            .map(Amount::from_units)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;
    use proptest::prelude::*;

    const KSTD: u64 = 100_000_000;

    fn params() -> &'static Params {
        Network::Mainnet.params()
    }

    fn kstd(n: u64) -> Amount {
        Amount::from_units(n * KSTD)
    }

    #[test]
    fn a_voted_parent_with_no_possible_voters_issues_no_pow_subsidy() {
        // ADR 0054's guard: unreachable while absence keeps enough stakes,
        // but an in-force parent never issues the full subsidy for want of
        // voters.
        let share = |carried, possible| StakingPayouts {
            pow_share: Some(VoteShare { carried, possible }),
            ..StakingPayouts::default()
        };
        assert_eq!(share(0, 0).pow_issued(kstd(5)), Amount::ZERO);
        assert_eq!(share(3, 5).pow_issued(kstd(5)), kstd(3));
        assert_eq!(StakingPayouts::none().pow_issued(kstd(5)), kstd(5));
    }

    #[test]
    fn a_year_has_525_600_one_minute_blocks() {
        assert_eq!(blocks_per_year(params()), 525_600);
    }

    #[test]
    fn the_pool_is_the_budget_while_the_yield_is_in_range() {
        // Budget 1.49828767 KSTD per block is 787,500 KSTD a year.
        let budget = Amount::from_units(149_828_767);
        // 5,000,000 staked: 15.75% a year. In range: the whole budget.
        let staked = kstd(5_000_000);
        assert_eq!(staking_pool(budget, staked, Amount::ZERO, params()), budget);
        assert_eq!(apr_basis_points(budget, staked, params()), 1_574);
    }

    #[test]
    fn few_stakers_are_capped_at_35_percent() {
        let budget = Amount::from_units(149_828_767);
        // 1,000,000 staked would be 78.75%: capped.
        let staked = kstd(1_000_000);
        let pool = staking_pool(budget, staked, kstd(1_000), params());
        // floor(1e14 * 35 / (100 * 525,600)) base units.
        assert_eq!(pool.units(), 66_590_563);
        assert!(pool < budget);
        let apr = apr_basis_points(pool, staked, params());
        assert!((3_499..=3_500).contains(&apr), "{apr}");
        // The reserve makes no difference at the cap.
        assert_eq!(staking_pool(budget, staked, Amount::ZERO, params()), pool);
    }

    #[test]
    fn many_stakers_are_topped_up_to_1_percent_while_the_reserve_lasts() {
        // Late in the schedule: a budget of 0.01 KSTD, 15,000,000 staked.
        let budget = Amount::from_units(1_000_000);
        let staked = kstd(15_000_000);
        // floor(1.5e15 * 1 / (100 * 525,600)) = 28,538,812 base units.
        let floor = 28_538_812;
        assert_eq!(
            staking_pool(budget, staked, kstd(1_000), params()).units(),
            floor
        );
        // A nearly empty reserve tops up only as far as it can.
        assert_eq!(
            staking_pool(budget, staked, Amount::from_units(5), params()).units(),
            1_000_005
        );
        // An empty one: the bare budget. The 1% floor no longer holds.
        assert_eq!(staking_pool(budget, staked, Amount::ZERO, params()), budget);
        // After the subsidy has ended and the reserve is spent: nothing.
        assert_eq!(
            staking_pool(Amount::ZERO, staked, Amount::ZERO, params()),
            Amount::ZERO
        );
    }

    #[test]
    fn nothing_staked_pays_nothing() {
        let budget = Amount::from_units(149_828_767);
        assert_eq!(
            staking_pool(budget, Amount::ZERO, kstd(1), params()),
            Amount::ZERO
        );
        assert_eq!(apr_basis_points(budget, Amount::ZERO, params()), 0);
    }

    #[test]
    fn each_vote_earns_a_fifth_less_one_percent() {
        let pay = vote_pay(Amount::from_units(149_828_767));
        assert_eq!(pay.gross.units(), 29_965_753); // floor(pool / 5)
        assert_eq!(pay.fund_fee.units(), 149_828); // floor(gross * 5 / 1000)
        assert_eq!(pay.net.units(), 29_666_097);
        assert_eq!(vote_pay(Amount::ZERO), VotePay::default());
        // Too small to carry a fee: the staker keeps it all.
        let tiny = vote_pay(Amount::from_units(999));
        assert_eq!(
            (tiny.gross.units(), tiny.fund_fee.units(), tiny.net.units()),
            (199, 0, 199)
        );
    }

    #[test]
    fn commission_comes_out_of_net_and_adds_an_output_only_when_non_zero() {
        let lock = |n| LockHash([n; 32]);
        let payouts = StakingPayouts {
            per_vote: vote_pay(Amount::from_units(1_000_000)),
            paid: vec![
                PaidVote::to(lock(1)),
                PaidVote {
                    reward_lock: lock(2),
                    commission: 1_000,
                    node_reward_lock: lock(9),
                },
                PaidVote {
                    reward_lock: lock(3),
                    commission: 1,
                    node_reward_lock: lock(9),
                },
            ],
            pow_share: None,
        };
        // gross 200,000; fees 1,000 each; net 198,000. 10%: 19,800. 0.01%:
        // 19.8, rounded down to 19.
        assert_eq!(
            payouts.outputs(),
            vec![
                (lock(1), Amount::from_units(198_000)),
                (lock(2), Amount::from_units(178_200)),
                (lock(9), Amount::from_units(19_800)),
                (lock(3), Amount::from_units(197_981)),
                (lock(9), Amount::from_units(19)),
            ]
        );
        // A commission that rounds to nothing adds no output: net 9 at 10%.
        let tiny = StakingPayouts {
            per_vote: vote_pay(Amount::from_units(45)),
            paid: vec![PaidVote {
                reward_lock: lock(2),
                commission: 1_000,
                node_reward_lock: lock(9),
            }],
            pow_share: None,
        };
        assert_eq!(tiny.outputs(), vec![(lock(2), Amount::from_units(9))]);
        // Above the cap reads as the cap.
        assert_eq!(
            commission_of(Amount::from_units(1_000), u16::MAX),
            Amount::from_units(100)
        );
    }

    proptest! {
        /// Every path pays the funds exactly their 0.5% each of the gross,
        /// whatever the commission: the staker and the node split only
        /// `net`, and nothing is created or lost.
        #[test]
        fn commission_never_touches_the_funds_share(
            pool in 0u64..1_000_000_000_000,
            commissions in proptest::collection::vec(0u16..=1_000, 0..=5),
        ) {
            let pay = vote_pay(Amount::from_units(pool));
            let payouts = StakingPayouts {
                per_vote: pay,
                paid: commissions
                    .iter()
                    .enumerate()
                    .map(|(i, &commission)| PaidVote {
                        reward_lock: LockHash([i as u8; 32]),
                        commission,
                        node_reward_lock: LockHash([100 + i as u8; 32]),
                    })
                    .collect(),
                pow_share: None,
            };
            let n = commissions.len() as u64;
            if pay.net.is_zero() {
                return Ok(());
            }
            let outputs = payouts.outputs();
            let total: u64 = outputs.iter().map(|(_, a)| a.units()).sum();
            prop_assert_eq!(total, pay.net.units() * n);
            prop_assert_eq!(
                payouts.fund_fee_total().unwrap().units(),
                pay.gross.units() / 200 * n
            );
            prop_assert_eq!(
                total + 2 * payouts.fund_fee_total().unwrap().units(),
                payouts.gross_total().unwrap().units()
            );
            for (i, &c) in commissions.iter().enumerate() {
                let node: u64 = outputs
                    .iter()
                    .filter(|(l, _)| *l == LockHash([100 + i as u8; 32]))
                    .map(|(_, a)| a.units())
                    .sum();
                prop_assert_eq!(node, pay.net.units() * u64::from(c) / 10_000);
                prop_assert!(node * 10 <= pay.net.units());
            }
            prop_assert!(outputs.iter().all(|(_, a)| !a.is_zero()));
        }

        #[test]
        fn the_pool_respects_the_clamp_and_the_reserve(
            budget in 0u64..500_000_000,
            staked_kstd in 1u64..21_000_000,
            reserve in 0u64..10_000_000_000_000,
        ) {
            let p = params();
            let (budget, staked, reserve) =
                (Amount::from_units(budget), kstd(staked_kstd), Amount::from_units(reserve));
            let pool = staking_pool(budget, staked, reserve, p);
            let floor = per_block_at(staked, MIN_APR_PERCENT, p);
            let cap = per_block_at(staked, MAX_APR_PERCENT, p);
            // Never above 35% a year.
            prop_assert!(pool <= cap);
            // Never more than exists to pay it with.
            prop_assert!(pool.units() <= budget.units() + reserve.units());
            // At least 1% a year whenever budget and reserve can cover it.
            if budget.units() + reserve.units() >= floor.units() {
                prop_assert!(pool >= floor.min(cap));
            }
            // The reserve is only ever touched to reach the floor.
            if pool > budget {
                prop_assert_eq!(pool, floor.min(Amount::from_units(budget.units() + reserve.units())));
            }
        }

        #[test]
        fn a_vote_share_always_adds_up(pool: u64) {
            let pay = vote_pay(Amount::from_units(pool));
            prop_assert_eq!(pay.gross.units(), pool / 5);
            prop_assert_eq!(pay.fund_fee.units(), pay.gross.units() / 200);
            prop_assert_eq!(pay.net.units() + 2 * pay.fund_fee.units(), pay.gross.units());
            // The staker never gets less than 99% of the share.
            prop_assert!(u128::from(pay.net.units()) * 100 >= u128::from(pay.gross.units()) * 99);
            // Five votes never cost more than the pool.
            prop_assert!(pay.gross.units() * 5 <= pool);
        }
    }
}
