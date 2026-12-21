//! Staking: which coins are staked and when a stake counts.
//!
//! A stake is an unspent [`OutputKind::Stake`] output. It becomes eligible
//! `stake_age` blocks after the block that created it, and stops existing
//! when it is spent into unbonding outputs. Voting and rewards (which use
//! the eligible set) are specified separately.

use keystead_common::{Amount, Decode, DecodeError, Encode, Reader};

use crate::params::Params;
use crate::tx::{LockHash, OutPoint, OutputKind};
use crate::validate::UtxoEntry;

/// Most an unstaking transaction may pay in fees, in base units per byte of
/// its encoding. Without a cap, a staker who also mines could "unstake"
/// almost everything as a fee and collect it as an ordinary mining reward
/// after 100 blocks, skipping the unbonding delay. It is 500 times the
/// wallet's normal fee rate, so it never binds on honest use.
pub const MAX_UNSTAKE_FEE_PER_BYTE: u64 = 1_000;

/// And at most this much per Stake input (pentest F-31, ADR 0087): the
/// per-byte cap alone grows with padding, so an unstake padded to 100,000
/// bytes could pay 1 KSTD, a tenth of a minimum stake. With this cap the
/// most that can leak is 0.0025 KSTD per input (0.025% of a minimum
/// stake), however large the transaction. An unpadded unstake of one stake
/// is under 250 bytes, so the per-byte cap still binds first on it.
pub const MAX_UNSTAKE_FEE_PER_INPUT: u64 = 250_000;

/// The most a transaction spending `stake_inputs` Stake coins, `len` bytes
/// long, may pay in fees: the lower of the two caps.
pub fn max_unstake_fee(len: u64, stake_inputs: u64) -> u64 {
    len.saturating_mul(MAX_UNSTAKE_FEE_PER_BYTE)
        .min(stake_inputs.saturating_mul(MAX_UNSTAKE_FEE_PER_INPUT))
}

/// One stake, as the rest of consensus needs to see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stake {
    pub outpoint: OutPoint,
    pub amount: Amount,
    /// The output's owner lock: who can spend (unstake) it. Kept so the
    /// stake root commits to the whole output (header-v4 §3).
    pub lock: LockHash,
    pub vote_key: [u8; 33],
    pub reward_lock: LockHash,
    /// The finality key and its deposit signature (`finality.md` §2): kept
    /// so the stake root commits to the whole output (header-v4 §3).
    pub ffg_key: [u8; 48],
    pub deposit_sig: [u8; 96],
    /// Height of the block that created the stake.
    pub height: u64,
    /// Who signs this stake's votes in a snapshot: its node's key if it is
    /// delegated to an active node, else its own `vote_key`. Fixed with the
    /// snapshot (`docs/spec/delegation.md` §5).
    pub voter_key: [u8; 33],
    /// The node's commission on this stake's paid votes, in basis points
    /// (0 when not delegated, or the node is degraded).
    pub commission: u16,
    /// Where the commission goes; all zero when not delegated.
    pub node_reward_lock: LockHash,
}

impl Stake {
    /// The Stake output this stake is, whole: what a spend's signatures
    /// commit to.
    pub fn output(&self) -> crate::tx::TxOut {
        crate::tx::TxOut {
            amount: self.amount,
            lock: self.lock,
            kind: OutputKind::Stake {
                vote_key: self.vote_key,
                reward_lock: self.reward_lock,
                ffg_key: self.ffg_key,
                deposit_sig: self.deposit_sig,
            },
        }
    }

    /// Reads a stake out of a UTXO entry, if the entry is one.
    pub fn from_utxo(outpoint: OutPoint, entry: &UtxoEntry) -> Option<Stake> {
        match entry.output.kind {
            OutputKind::Stake {
                vote_key,
                reward_lock,
                ffg_key,
                deposit_sig,
            } => Some(Stake {
                outpoint,
                amount: entry.output.amount,
                lock: entry.output.lock,
                vote_key,
                reward_lock,
                ffg_key,
                deposit_sig,
                height: entry.height,
                voter_key: vote_key,
                commission: 0,
                node_reward_lock: LockHash([0; 32]),
            }),
            _ => None,
        }
    }

    /// True if this stake counts at `height`: it has waited out the stake
    /// age. A minimum age stops coins hopping in and out of staking to
    /// catch a favourable moment.
    pub fn is_eligible(&self, height: u64, params: &Params) -> bool {
        height >= self.height.saturating_add(params.stake_age)
    }

    /// First height at which this stake counts.
    pub fn eligible_from(&self, params: &Params) -> u64 {
        self.height.saturating_add(params.stake_age)
    }
}

impl Encode for Stake {
    fn encode(&self, out: &mut Vec<u8>) {
        self.outpoint.encode(out);
        self.amount.encode(out);
        self.lock.encode(out);
        self.vote_key.encode(out);
        self.reward_lock.encode(out);
        self.ffg_key.encode(out);
        self.deposit_sig.encode(out);
        self.height.encode(out);
        self.voter_key.encode(out);
        out.extend_from_slice(&self.commission.to_le_bytes());
        self.node_reward_lock.encode(out);
    }
}

impl Decode for Stake {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Stake {
            outpoint: OutPoint::decode(r)?,
            amount: Amount::decode(r)?,
            lock: LockHash::decode(r)?,
            vote_key: r.array()?,
            reward_lock: LockHash::decode(r)?,
            ffg_key: r.array()?,
            deposit_sig: r.array()?,
            height: r.u64()?,
            voter_key: r.array()?,
            commission: u16::from_le_bytes(r.array()?),
            node_reward_lock: LockHash::decode(r)?,
        })
    }
}

/// Which epoch a height belongs to. Epoch 0 starts at genesis.
pub fn epoch_of(height: u64, params: &Params) -> u64 {
    height / params.epoch_length
}

/// First height of the epoch containing `height`.
pub fn epoch_start(height: u64, params: &Params) -> u64 {
    epoch_of(height, params) * params.epoch_length
}

/// First height of the voter period containing `height`. Periods tile
/// epochs, so an epoch's first block also starts a period.
pub fn voter_period_start(height: u64, params: &Params) -> u64 {
    height / params.voter_period * params.voter_period
}

/// The height of the block that fixes the voter set governing votes on a
/// block at `height` (header-v4 §2): the first block of the period before
/// the block's own. `None` when the block's period can't have voters, or is
/// one of the first two (whose snapshot would be fixed at or before
/// genesis); such periods have an empty voter set.
pub fn snapshot_fixed_at(height: u64, params: &Params) -> Option<u64> {
    let period = voter_period_start(height, params);
    if !voting_possible(height, params) || period < 2 * params.voter_period {
        return None;
    }
    Some(period - params.voter_period)
}

/// Whether the voter period containing `height` can have voters: never in
/// epoch 0 (nothing can be eligible yet), and never before the network's
/// `voting_start_height` (ADR 0036). Such periods have an empty snapshot,
/// so the chain runs on mining alone through them.
pub fn voting_possible(height: u64, params: &Params) -> bool {
    epoch_start(height, params) != 0
        && voter_period_start(height, params) >= params.voting_start_height
}

/// The first height whose voter period can have voters: the first voter
/// period boundary that is past epoch 0 and at or after
/// `voting_start_height`.
pub fn first_voting_height(params: &Params) -> u64 {
    let period = params.voter_period;
    let rounded_up = params
        .voting_start_height
        .div_ceil(period)
        .saturating_mul(period);
    rounded_up.max(params.epoch_length)
}
/// Total of the stakes that count at `height`. `None` on overflow, which
/// cannot happen while the supply cap holds.
pub fn eligible_total<'a>(
    stakes: impl IntoIterator<Item = &'a Stake>,
    height: u64,
    params: &Params,
) -> Option<Amount> {
    Amount::checked_sum(
        stakes
            .into_iter()
            .filter(|s| s.is_eligible(height, params))
            .map(|s| s.amount),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;
    use keystead_common::Hash256;

    fn stake(height: u64, units: u64) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&height.to_le_bytes()),
                vout: 0,
            },
            amount: Amount::from_units(units),
            lock: LockHash([7; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([1; 32]),
            height,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: crate::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    #[test]
    fn a_stake_counts_only_after_its_age() {
        let p = Network::Mainnet.params();
        let s = stake(1_000, 5);
        assert_eq!(s.eligible_from(p), 2_440);
        assert!(!s.is_eligible(1_000, p));
        assert!(!s.is_eligible(2_439, p));
        assert!(s.is_eligible(2_440, p));
        assert!(s.is_eligible(u64::MAX, p));
        // A stake created impossibly late cannot overflow the sum.
        assert!(!stake(u64::MAX, 5).is_eligible(u64::MAX - 1, p));
    }

    #[test]
    fn epochs() {
        let p = Network::Mainnet.params();
        assert_eq!(
            (epoch_of(0, p), epoch_of(1_439, p), epoch_of(1_440, p)),
            (0, 0, 1)
        );
        assert_eq!(epoch_start(1_439, p), 0);
        assert_eq!(epoch_start(4_000, p), 2_880);
    }

    #[test]
    fn voting_starts_at_the_first_period_at_or_after_the_start_height() {
        let p = Network::Mainnet.params();
        // 20,160 is 14 epochs (ADR 0042), so a period boundary: voting is
        // possible from exactly it, and in the whole period it starts.
        assert_eq!(first_voting_height(p), 20_160);
        assert_eq!(20_160 % p.epoch_length, 0);
        // The voters of 20,160's period are fixed at 20,016 (header-v4 §2).
        assert_eq!(snapshot_fixed_at(20_159, p), None);
        assert_eq!(snapshot_fixed_at(20_160, p), Some(20_016));
        assert_eq!(snapshot_fixed_at(20_303, p), Some(20_016));
        assert_eq!(snapshot_fixed_at(20_304, p), Some(20_160));
        assert!(!voting_possible(20_159, p));
        assert!(voting_possible(20_160, p));
        assert!(voting_possible(20_161, p));
        assert!(voting_possible(20_160 + p.voter_period - 1, p));
        assert!(!voting_possible(1_440, p));
        assert!(!voting_possible(0, p));
        // Testnet: 2,016 is a boundary, past epoch 0.
        let t = Network::Testnet.params();
        assert_eq!(first_voting_height(t), 2_016);
        assert!(!voting_possible(2_015, t));
        assert!(voting_possible(2_016, t));
        // Regtest keeps today's rule: from the first period after epoch 0.
        let r = Network::Regtest.params();
        assert_eq!(first_voting_height(r), r.epoch_length);
        assert!(!voting_possible(r.epoch_length - 1, r));
        assert!(voting_possible(r.epoch_length, r));
    }
    proptest::proptest! {
        /// For any start, period and epoch (periods tiling epochs): the
        /// rule is constant within a voter period (so snapshot taking and
        /// reading agree), and `first_voting_height` is the first height
        /// it allows.
        #[test]
        fn the_start_rule_is_per_period_and_first_voting_height_is_its_first(
            period in 1u64..=200,
            periods_per_epoch in 1u64..=20,
            start in 0u64..=100_000,
            probe in 0u64..=120_000,
        ) {
            let mut p = Network::Regtest.params().clone();
            p.voter_period = period;
            p.epoch_length = period * periods_per_epoch;
            p.voting_start_height = start;
            let first = first_voting_height(&p);
            proptest::prop_assert!(voting_possible(first, &p));
            proptest::prop_assert!(first == 0 || !voting_possible(first - 1, &p));
            proptest::prop_assert_eq!(voting_possible(probe, &p), probe >= first);
            let period_start = voter_period_start(probe, &p);
            proptest::prop_assert_eq!(
                voting_possible(probe, &p),
                voting_possible(period_start, &p)
            );
        }
    }

    #[test]
    fn eligible_total_ignores_young_stakes() {
        let p = Network::Mainnet.params();
        let stakes = [stake(0, 10), stake(100, 20), stake(5_000, 40)];
        let total = |h| eligible_total(&stakes, h, p).unwrap().units();
        assert_eq!(total(0), 0);
        assert_eq!(total(1_440), 10);
        assert_eq!(total(1_540), 30);
        assert_eq!(total(6_440), 70);
    }

    #[test]
    fn round_trips() {
        let s = stake(7, 99);
        assert_eq!(Stake::from_bytes(&s.to_bytes()), Ok(s));
    }
}
