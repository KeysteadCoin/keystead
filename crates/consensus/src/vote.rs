//! Stake voting on blocks.
//!
//! Every block is voted on by a small committee of stakes. The votes on
//! block `N` are carried in block `N+1`; a block that does not carry enough
//! of them is invalid. To rewrite history an attacker therefore needs the
//! hashrate to mine blocks *and* the stake to get them voted through.
//!
//! - **Who votes:** the stakes in the voter period's snapshot are put in a random
//!   order, weighted by amount, seeded by the hash of the block being voted
//!   on. The first five are the committee; the rest are backups.
//! - **Backups:** one more rank becomes admissible for each `vote_step_secs`
//!   between the two blocks' timestamps. Header timestamps, never a node's
//!   own clock, so every node agrees.
//! - **Liveness:** once the gap reaches `vote_timeout_secs` (an hour), the
//!   next block may carry fewer than three votes, so the chain cannot be
//!   stopped for good by voters going offline. The gap is far longer than
//!   the slack a miner has in choosing timestamps (about eleven minutes),
//!   so skipping the vote costs an attacker a sixtyfold slowdown.
//! - **Cancelling:** only the committee can cancel a block, and it takes
//!   three of the five. The next miner chooses which votes to carry, so the
//!   verdict must not depend on that choice: a miner can leave rejects out,
//!   but cannot manufacture a cancellation.

use std::collections::{BTreeMap, BTreeSet};

use keystead_common::codec::write_vec;
use keystead_common::{Amount, Decode, DecodeError, Encode, Hash256, Reader};
use secp256k1::ecdsa::Signature;
use secp256k1::{Message, PublicKey, SECP256K1};

use crate::error::BlockError;
use crate::params::Params;
use crate::stake::Stake;
use crate::tx::OutPoint;

/// Voters drawn for each block before any backups.
pub const COMMITTEE_SIZE: usize = 5;
/// Votes a block must carry for its parent (unless the timeout has passed).
pub const VOTES_REQUIRED: usize = 3;
/// Most votes a block may carry.
pub const MAX_VOTES: usize = COMMITTEE_SIZE;
/// Committee members (ranks 0 to 4) that must reject for a block to be
/// cancelled: a majority of the committee itself, not of whichever votes
/// the next miner chose to carry.
pub const REJECTS_TO_CANCEL: usize = 3;

const TAG_VOTE: &str = "KSTD/vote/v2";
const TAG_DRAW: &str = "KSTD/vote-draw/v1";
const TAG_WORK: &str = "KSTD/work/v1";

/// The seed of a block's draws (ADR 0114): its committee, and, for an
/// epoch's checkpoint block, the next epoch's finality shuffle. For a
/// format-5 block, `Tagged("KSTD/work/v1", commitment || algo || work)`,
/// with `work` its proof's work output (the value compared against the
/// target): nobody knows it before doing the work, so re-rolling the draw
/// costs a block's work on every lane. Not the block's id, which covers
/// proof bytes the work doesn't bind. For a format-4 block, its commitment,
/// the rule it was made under.
pub fn draw_seed(header: &crate::block::BlockHeader, work: &Hash256) -> DrawSeed {
    if !header.has_proof_bound_id() {
        return DrawSeed(header.commitment());
    }
    let mut buf = [0u8; 65];
    buf[..32].copy_from_slice(header.commitment().as_bytes());
    buf[32] = header.algo;
    buf[33..].copy_from_slice(work.as_bytes());
    DrawSeed(Hash256::tagged(TAG_WORK, &buf))
}

/// A block's draw seed ([`draw_seed`]): a type of its own, so it can never
/// be passed where the block's id belongs, or the reverse. Both are 32
/// bytes, and on a format-4 block they are even equal (ADR 0114, stage 1
/// review).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DrawSeed(Hash256);

impl DrawSeed {
    /// A seed computed by [`draw_seed`] earlier and stored (a block index
    /// entry): the only other way to make one.
    pub fn from_stored(seed: Hash256) -> Self {
        DrawSeed(seed)
    }

    pub fn as_hash(&self) -> &Hash256 {
        &self.0
    }
}
/// Upper bound on stakes in a stored snapshot, to bound decoding.
const MAX_SNAPSHOT_STAKES: usize = 10_000_000;

/// One stake's verdict on one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vote {
    /// The stake casting the vote. Votes name their stake, so a signature
    /// cannot be reused for another stake that shares the same voting key.
    pub stake: OutPoint,
    /// The block being voted on.
    pub block: Hash256,
    pub approve: bool,
    /// The staker's upgrade signals: bit `i` for the deployment using bit
    /// `i` (header bit `8 + i`, spec §4.9); bits 21 to 31 are reserved.
    /// Never enforced: any value is valid. Signed, so the miner carrying
    /// the vote can't change it (ADR 0053).
    pub signals: u32,
    /// Compact ECDSA signature by the stake's `vote_key`.
    pub sig: [u8; 64],
}

impl Vote {
    /// What a vote's signature covers: the network (so a testnet vote is
    /// useless on mainnet), the block, the stake, the verdict and the
    /// staker's signals.
    pub fn digest(
        magic: [u8; 4],
        stake: &OutPoint,
        block: &Hash256,
        approve: bool,
        signals: u32,
    ) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 36 + 32 + 1 + 4);
        buf.extend_from_slice(&magic);
        stake.encode(&mut buf);
        block.encode(&mut buf);
        buf.push(u8::from(approve));
        buf.extend_from_slice(&signals.to_le_bytes());
        Hash256::tagged(TAG_VOTE, &buf)
    }

    /// True if `vote_key` signed this vote for this network.
    pub fn verify(&self, vote_key: &[u8; 33], magic: [u8; 4]) -> bool {
        let digest = Self::digest(magic, &self.stake, &self.block, self.approve, self.signals);
        let (Ok(key), Ok(sig)) = (
            PublicKey::from_slice(vote_key),
            Signature::from_compact(&self.sig),
        ) else {
            return false;
        };
        SECP256K1
            .verify_ecdsa(&Message::from_digest(digest.0), &sig, &key)
            .is_ok()
    }
}

impl Encode for Vote {
    fn encode(&self, out: &mut Vec<u8>) {
        self.stake.encode(out);
        self.block.encode(out);
        u8::from(self.approve).encode(out);
        self.signals.encode(out);
        self.sig.encode(out);
    }
}

impl Decode for Vote {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Vote {
            stake: OutPoint::decode(r)?,
            block: Hash256::decode(r)?,
            approve: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::Invalid("vote must be 0 or 1")),
            },
            signals: r.u32()?,
            sig: r.array()?,
        })
    }
}

/// The stakes that vote during one voter period: every stake that was
/// eligible at the period's first block (less absent ones), fixed for the
/// whole period. Sorted by outpoint.
///
/// Fixing the set for a period keeps the draw cheap and stable. A stake
/// unstaked mid-period still votes until the period ends; its coins are
/// still locked for at least that long, because the unbonding delay is no
/// shorter than an epoch, which is longer than a period.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    stakes: Vec<Stake>,
    /// Total of the eligible stakes before absent ones were left out: the
    /// concentration cap's base (`docs/spec/delegation.md` §2.2).
    eligible_total: Amount,
    /// Whether voting is active for the period. Decided from the eligible
    /// stakes before absent ones are left out (ADR 0054), so absence can
    /// never switch voting off; kept here because the stakes left are no
    /// longer enough to tell.
    active: bool,
}

impl Snapshot {
    /// Builds the snapshot for the voter period whose first block is at
    /// `height`, from `all_stakes`: every stake in the UTXO set at the block
    /// that fixes it, a period earlier (header-v4 §2). Stakes are eligible
    /// by their age at `height`. Voting is active when the period can have
    /// voters and enough stakes are eligible.
    pub fn at_period_start(
        all_stakes: impl IntoIterator<Item = Stake>,
        height: u64,
        params: &Params,
    ) -> Self {
        let mut stakes: Vec<Stake> = all_stakes
            .into_iter()
            .filter(|s| s.is_eligible(height, params))
            .collect();
        stakes.sort_unstable_by_key(|s| s.outpoint);
        let active = crate::stake::voting_possible(height, params)
            && stakes.len() >= params.min_voting_stakes;
        let eligible_total =
            Amount::checked_sum(stakes.iter().map(|s| s.amount)).unwrap_or(Amount::ZERO);
        Snapshot {
            stakes,
            eligible_total,
            active,
        }
    }

    pub fn stakes(&self) -> &[Stake] {
        &self.stakes
    }

    /// The stake with this outpoint, if it is in the snapshot.
    pub fn stake(&self, outpoint: &OutPoint) -> Option<&Stake> {
        self.stakes
            .binary_search_by_key(outpoint, |s| s.outpoint)
            .ok()
            .map(|i| &self.stakes[i])
    }

    /// The same snapshot with `absent` stakes left out.
    pub fn without(mut self, absent: &BTreeSet<OutPoint>) -> Self {
        self.stakes.retain(|s| !absent.contains(&s.outpoint));
        self
    }

    pub fn len(&self) -> usize {
        self.stakes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stakes.is_empty()
    }

    /// Total of the stakes eligible for the period, before absence.
    pub fn eligible_total(&self) -> Amount {
        self.eligible_total
    }

    /// Total staked in the snapshot. Cannot overflow under the supply cap.
    pub fn total(&self) -> Amount {
        Amount::checked_sum(self.stakes.iter().map(|s| s.amount)).unwrap_or(Amount::ZERO)
    }

    /// Whether blocks voted on under this snapshot need votes at all. With
    /// too few eligible stakes the chain runs on mining alone, so it can
    /// never halt for lack of voters. Absence doesn't change it (ADR 0054):
    /// otherwise hashrate alone could time out a period on a private
    /// branch, sit out every honest stake and switch voting off.
    pub fn voting_active(&self) -> bool {
        self.active
    }

    /// The first `count` stakes in voting order for the block `seed`.
    ///
    /// Each rank is drawn from the stakes not yet picked, with probability
    /// proportional to amount: the i-th draw hashes the seed with `i`, reads
    /// the first 16 bytes as a number, and reduces it modulo the remaining
    /// total. (The bias from the modulo is below 2^-70.) The stake picked is
    /// the first, in outpoint order among those not yet picked, whose running
    /// total passes that number.
    ///
    /// A prefix-sum tree finds it in O(log n) per rank (pentest F-31): a
    /// linear walk cost O(ranks × stakes), up to 125 × ~2 million for a
    /// late block on a large chain. A picked stake's weight is set to zero,
    /// which leaves every other running total exactly as removing it would,
    /// so the order is the same as the walk's ([`tests`] compares them).
    pub fn ranking(&self, seed: &Hash256, count: usize) -> Vec<Stake> {
        let mut tree = PrefixSums::new(self.stakes.iter().map(|s| u128::from(s.amount.units())));
        let mut remaining = tree.total();
        let mut ranked = Vec::with_capacity(count.min(self.stakes.len()));
        for i in 0..count.min(self.stakes.len()) {
            if remaining == 0 {
                break;
            }
            let mut buf = [0u8; 36];
            buf[..32].copy_from_slice(seed.as_bytes());
            // Snapshots hold far fewer than 2^32 stakes.
            buf[32..].copy_from_slice(&(i as u32).to_le_bytes());
            let draw = Hash256::tagged(TAG_DRAW, &buf);
            let mut first = [0u8; 16];
            first.copy_from_slice(&draw.0[..16]);
            let point = u128::from_be_bytes(first) % remaining;

            let pick = tree.first_past(point);
            let stake = &self.stakes[pick];
            let weight = u128::from(stake.amount.units());
            tree.subtract(pick, weight);
            remaining -= weight;
            ranked.push(*stake);
        }
        ranked
    }
}

/// A Fenwick tree of weights: running totals and their search in O(log n).
/// Integer only; the totals fit in u128 (all stake is under the supply cap).
struct PrefixSums {
    /// 1-based: `tree[k]` holds the sum of the `lowest_bit(k)` weights
    /// ending at position `k`.
    tree: Vec<u128>,
    total: u128,
}

/// `k`'s lowest set bit (`k > 0`).
fn lowest_bit(k: usize) -> usize {
    1 << k.trailing_zeros()
}

impl PrefixSums {
    fn new(weights: impl Iterator<Item = u128>) -> Self {
        let mut tree = vec![0u128];
        tree.extend(weights);
        let total = tree.iter().sum();
        // Linear build: each node passes its sum to its parent.
        for k in 1..tree.len() {
            let parent = k + lowest_bit(k);
            if parent < tree.len() {
                tree[parent] += tree[k];
            }
        }
        PrefixSums { tree, total }
    }

    fn total(&self) -> u128 {
        self.total
    }

    fn subtract(&mut self, index: usize, weight: u128) {
        let mut k = index + 1;
        while k < self.tree.len() {
            self.tree[k] -= weight;
            k += lowest_bit(k);
        }
        self.total -= weight;
    }

    /// The first index whose running total (its weight included) is above
    /// `point`. `point` is below the total, so there is one; a zero weight
    /// never is (its running total equals the one before it).
    fn first_past(&self, point: u128) -> usize {
        let n = self.tree.len() - 1;
        let mut pos = 0usize;
        let mut below = 0u128;
        let mut step = if n == 0 {
            0
        } else {
            1usize << (usize::BITS - 1 - n.leading_zeros())
        };
        while step > 0 {
            let next = pos + step;
            if next <= n && below + self.tree[next] <= point {
                pos = next;
                below += self.tree[next];
            }
            step >>= 1;
        }
        // `pos` weights sum to at most `point`; the next one passes it.
        pos.min(n.saturating_sub(1))
    }
}

impl Encode for Snapshot {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.stakes);
        self.eligible_total.encode(out);
        out.push(u8::from(self.active));
    }
}

impl Decode for Snapshot {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Snapshot {
            stakes: r.vec(MAX_SNAPSHOT_STAKES)?,
            eligible_total: Amount::decode(r)?,
            active: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::Invalid("snapshot flag must be 0 or 1")),
            },
        })
    }
}

/// A record of committee seats and carried votes over a voter period, used
/// to sit out stakes that never vote.
///
/// A stake is **absent** if not one of its votes was carried in the period
/// (as a committee member or as a backup) and either it was on the committee
/// at least `absence_min_slots` times, or at least
/// `absence_min_slots_after_timeout` of its seats were on blocks whose child
/// waited out the vote timeout. It is left out of the next period's
/// snapshot, so it cannot hold up that period, and comes back the period
/// after.
///
/// "Carried" is what the next miner chose to include, so one miner can make
/// a stake miss one seat, which is why the ordinary bar is several seats
/// with none carried at all. A seat on a timed-out block is different: no
/// three votes could be found for a whole timeout, which a miner cannot fake
/// on the honest chain without giving up its subsidy and its block's work.
#[derive(Clone, Debug, Default)]
pub struct Attendance {
    seats: BTreeMap<OutPoint, Seats>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Seats {
    /// Times on the committee.
    held: u32,
    /// Of those, times on a block whose child timed out.
    timed_out: u32,
    /// Times one of its votes was carried, at any rank.
    carried: u32,
}

impl Attendance {
    /// Records one voted block: its committee under `snapshot`, and the
    /// votes its child carried. A backup's carried vote counts as
    /// attendance too: the stake was online and voting. Voting must be
    /// active for the block, so a child carrying fewer than
    /// [`VOTES_REQUIRED`] votes waited out the timeout. `seed` is the voted
    /// block's [`draw_seed`] (ADR 0114).
    pub fn record(&mut self, snapshot: &Snapshot, seed: &DrawSeed, carried: &[Vote]) {
        let timed_out = carried.len() < VOTES_REQUIRED;
        for member in snapshot.ranking(seed.as_hash(), COMMITTEE_SIZE) {
            let seats = self.seats.entry(member.outpoint).or_default();
            seats.held += 1;
            seats.timed_out += u32::from(timed_out);
        }
        for vote in carried {
            self.seats.entry(vote.stake).or_default().carried += 1;
        }
    }

    /// The absent stakes, with the two bars from [`Params`].
    pub fn absent(&self, params: &Params) -> BTreeSet<OutPoint> {
        self.seats
            .iter()
            .filter(|(_, s)| is_absent(s, params))
            .map(|(outpoint, _)| *outpoint)
            .collect()
    }

    /// The absent stakes actually left out of the next period's snapshot
    /// `eligible` (ADR 0054). Nothing is left out unless voting is active
    /// for that period. Otherwise absent stakes are walked by most seats on
    /// timed-out blocks, then most seats, then outpoint, and each is left
    /// out only if the weight left out stays at most a third of the
    /// eligible weight and at least `min_voting_stakes` stay in. One that
    /// doesn't fit the weight stays, and the walk goes on, so a large
    /// silent stake can't shield the smaller ones after it.
    ///
    /// The third bounds what absence can do on a private branch: a staker
    /// holding a share `s` of a snapshot holds at most `1.5 s` of the next.
    /// The count keeps an active period able to produce three votes.
    pub fn left_out(&self, eligible: &Snapshot, params: &Params) -> BTreeSet<OutPoint> {
        if !eligible.voting_active() {
            return BTreeSet::new();
        }
        let absent: Vec<AbsentStake> = self
            .seats
            .iter()
            .filter(|(_, s)| is_absent(s, params))
            // Only stakes still in the snapshot have weight to leave out.
            .filter_map(|(outpoint, s)| {
                eligible.stake(outpoint).map(|stake| AbsentStake {
                    outpoint: *outpoint,
                    timed_out_seats: s.timed_out,
                    seats: s.held,
                    amount: stake.amount,
                })
            })
            .collect();
        capped_absence(
            &absent,
            eligible.total(),
            eligible.len(),
            params.min_voting_stakes,
        )
    }
}

/// An absent stake as the capped walk sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbsentStake {
    pub outpoint: OutPoint,
    /// Committee seats on blocks whose child carried fewer than three votes.
    pub timed_out_seats: u32,
    pub seats: u32,
    pub amount: Amount,
}

/// ADR 0054's walk over absent stakes of a snapshot holding
/// `eligible_count` stakes worth `eligible_total`: by most timed-out
/// seats, then most seats, then outpoint; each is left out only if the
/// weight left out stays at most a third of `eligible_total` and at least
/// `min_voting_stakes` stakes stay. One that doesn't fit the weight stays,
/// and the walk goes on.
pub fn capped_absence(
    absent: &[AbsentStake],
    eligible_total: Amount,
    eligible_count: usize,
    min_voting_stakes: usize,
) -> BTreeSet<OutPoint> {
    let mut walk: Vec<&AbsentStake> = absent.iter().collect();
    walk.sort_unstable_by(|a, b| {
        b.timed_out_seats
            .cmp(&a.timed_out_seats)
            .then(b.seats.cmp(&a.seats))
            .then(a.outpoint.cmp(&b.outpoint))
    });
    let total = u128::from(eligible_total.units());
    let mut left = 0u128;
    let mut out = BTreeSet::new();
    for stake in walk {
        if eligible_count.saturating_sub(out.len()) <= min_voting_stakes {
            break;
        }
        let after = left + u128::from(stake.amount.units());
        if after * 3 > total {
            continue;
        }
        left = after;
        out.insert(stake.outpoint);
    }
    out
}

fn is_absent(s: &Seats, params: &Params) -> bool {
    s.carried == 0
        && (s.held >= params.absence_min_slots
            || s.timed_out >= params.absence_min_slots_after_timeout)
}

/// How many ranks may vote on a block, given its timestamp and that of the
/// block carrying the votes. The gap counts only up to the vote timeout
/// (ADR 0054): beyond it the ranks would grow without bound, and with them
/// the cost of checking a block.
pub fn admissible_ranks(
    voted_time: u64,
    carrier_time: u64,
    snapshot_len: usize,
    params: &Params,
) -> usize {
    let gap = carrier_time
        .saturating_sub(voted_time)
        .min(params.vote_timeout_secs);
    let steps = gap / params.vote_step_secs.max(1);
    let extra = usize::try_from(steps).unwrap_or(usize::MAX);
    COMMITTEE_SIZE.saturating_add(extra).min(snapshot_len)
}

/// True once the carrier block is late enough that votes are optional.
pub fn timed_out(voted_time: u64, carrier_time: u64, params: &Params) -> bool {
    carrier_time.saturating_sub(voted_time) >= params.vote_timeout_secs
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// No votes were carried (voting inactive, or timed out).
    NotVoted,
    Approved,
    /// At least three of the five committee members reject: the voted
    /// block's transactions are cancelled.
    Rejected,
}

/// Checks the votes a block carries about its parent and returns the result.
///
/// `snapshot` is the snapshot of the voter period the parent (the voted
/// block) belongs to. `voted_block` is the parent's id, which every vote
/// must name; `seed` is its [`draw_seed`], which orders the draw (ADR
/// 0114). `voted_time` and `carrier_time` are the two header timestamps.
/// `in_force` says whether the parent is subject to voting at all: its
/// snapshot must be large enough ([`Snapshot::voting_active`]).
#[allow(clippy::too_many_arguments)]
pub fn check_votes(
    votes: &[Vote],
    voted_block: &Hash256,
    seed: &DrawSeed,
    voted_time: u64,
    carrier_time: u64,
    snapshot: &Snapshot,
    in_force: bool,
    params: &Params,
) -> Result<Verdict, BlockError> {
    if !in_force {
        return if votes.is_empty() {
            Ok(Verdict::NotVoted)
        } else {
            Err(BlockError::VotesNotAllowed)
        };
    }
    if votes.len() > MAX_VOTES {
        return Err(BlockError::TooManyVotes);
    }
    if votes.len() < VOTES_REQUIRED && !timed_out(voted_time, carrier_time, params) {
        return Err(BlockError::NotEnoughVotes);
    }

    if votes.is_empty() {
        // Allowed only past the timeout (checked above); nothing to rank.
        return Ok(Verdict::NotVoted);
    }
    let allowed = admissible_ranks(voted_time, carrier_time, snapshot.len(), params);
    let ranking = snapshot.ranking(seed.as_hash(), allowed);
    let mut last_rank = None;
    let mut committee_rejects = 0;
    for vote in votes {
        if vote.block != *voted_block {
            return Err(BlockError::VoteForWrongBlock);
        }
        let rank = ranking
            .iter()
            .position(|s| s.outpoint == vote.stake)
            .ok_or(BlockError::VoteNotAdmissible)?;
        // Strictly ascending rank: no stake votes twice, and each set of
        // voters has exactly one valid ordering.
        if last_rank.is_some_and(|last| rank <= last) {
            return Err(BlockError::VotesOutOfOrder);
        }
        last_rank = Some(rank);
        // The voter key: the stake's own, or its node's while it delegates
        // to an active node (`docs/spec/delegation.md` §4).
        if !vote.verify(&ranking[rank].voter_key, params.magic) {
            return Err(BlockError::BadVoteSignature);
        }
        // Only the committee itself can cancel a block. A backup's reject
        // is carried and counts toward the three-vote minimum, but not
        // toward cancelling.
        if !vote.approve && rank < COMMITTEE_SIZE {
            committee_rejects += 1;
        }
    }
    Ok(if votes.is_empty() {
        Verdict::NotVoted
    } else if committee_rejects >= REJECTS_TO_CANCEL {
        Verdict::Rejected
    } else {
        Verdict::Approved
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::Network;
    use crate::tx::LockHash;
    use proptest::prelude::*;
    use secp256k1::SecretKey;

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn secret(n: u8) -> SecretKey {
        SecretKey::from_slice(&[n; 32]).unwrap()
    }

    fn stake(n: u8, kstd: u64) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&[n]),
                vout: 0,
            },
            amount: Amount::from_units(kstd * 100_000_000),
            lock: LockHash([7; 32]),
            vote_key: PublicKey::from_secret_key(SECP256K1, &secret(n)).serialize(),
            reward_lock: LockHash([n; 32]),
            height: 0,
            voter_key: PublicKey::from_secret_key(SECP256K1, &secret(n)).serialize(),
            commission: 0,
            node_reward_lock: crate::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    fn snapshot(n: u8) -> Snapshot {
        Snapshot::at_period_start((1..=n).map(|i| stake(i, 10)), 1_000, params())
    }

    /// A correctly signed vote by stake `n` (whose key is `secret(n)`).
    fn vote(n: u8, block: &Hash256, approve: bool) -> Vote {
        let outpoint = stake(n, 10).outpoint;
        let digest = Vote::digest(params().magic, &outpoint, block, approve, 0);
        let sig = SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &secret(n))
            .serialize_compact();
        Vote {
            stake: outpoint,
            block: *block,
            approve,
            signals: 0,
            sig,
        }
    }

    /// ADR 0114 (stage 1 review): votes name the voted block's id, and the
    /// committee is drawn from its seed. With a seed that differs from the
    /// id, the seed's committee is accepted, the id's is not, and votes
    /// naming the seed instead of the id are refused.
    #[test]
    fn the_committee_is_drawn_from_the_seed_and_votes_name_the_id() {
        let snap = snapshot(20);
        let block = Hash256([3; 32]);
        let seed = DrawSeed::from_stored(Hash256([4; 32]));
        let by_seed = snap.ranking(seed.as_hash(), COMMITTEE_SIZE);
        let by_id = snap.ranking(&block, COMMITTEE_SIZE);
        assert_ne!(by_seed, by_id);
        let n_of = |s: &Stake| {
            (1..=20u8)
                .find(|n| stake(*n, 10).outpoint == s.outpoint)
                .unwrap()
        };
        let votes = |members: &[Stake], named: &Hash256| -> Vec<Vote> {
            members[..3]
                .iter()
                .map(|s| vote(n_of(s), named, true))
                .collect()
        };
        let check =
            |votes: &[Vote]| check_votes(votes, &block, &seed, 1_000, 1_010, &snap, true, params());
        assert_eq!(check(&votes(&by_seed, &block)), Ok(Verdict::Approved));
        if by_id[..3] != by_seed[..3] {
            assert!(check(&votes(&by_id, &block)).is_err());
        }
        assert_eq!(
            check(&votes(&by_seed, seed.as_hash())),
            Err(BlockError::VoteForWrongBlock)
        );
    }

    /// The draw as it was first written (a linear walk with removal), kept
    /// as the reference the prefix-sum tree must match exactly.
    fn linear_ranking(snap: &Snapshot, seed: &Hash256, count: usize) -> Vec<Stake> {
        let mut pool: Vec<&Stake> = snap.stakes.iter().collect();
        let mut remaining: u128 = pool.iter().map(|s| u128::from(s.amount.units())).sum();
        let mut ranked = Vec::new();
        for i in 0..count.min(snap.stakes.len()) {
            if remaining == 0 {
                break;
            }
            let mut buf = [0u8; 36];
            buf[..32].copy_from_slice(seed.as_bytes());
            buf[32..].copy_from_slice(&(i as u32).to_le_bytes());
            let draw = Hash256::tagged(TAG_DRAW, &buf);
            let mut first = [0u8; 16];
            first.copy_from_slice(&draw.0[..16]);
            let point = u128::from_be_bytes(first) % remaining;
            let mut running = 0u128;
            let mut pick = pool.len() - 1;
            for (j, stake) in pool.iter().enumerate() {
                running += u128::from(stake.amount.units());
                if point < running {
                    pick = j;
                    break;
                }
            }
            let stake = pool.remove(pick);
            remaining -= u128::from(stake.amount.units());
            ranked.push(*stake);
        }
        ranked
    }

    proptest! {
        /// Pentest F-31: the prefix-sum draw gives exactly the linear
        /// walk's order, for any amounts, any snapshot size and any count.
        #[test]
        fn the_tree_draw_matches_the_linear_walk(
            amounts in proptest::collection::vec(1u64..=2_100_000_000_000_000, 1..300),
            seed in any::<[u8; 32]>(),
            count in 0usize..400,
        ) {
            let stakes = amounts.iter().enumerate().map(|(i, a)| {
                let mut s = stake((i % 250) as u8 + 1, 10);
                s.outpoint = OutPoint { txid: Hash256::sha256(&(i as u32).to_le_bytes()), vout: 0 };
                s.amount = Amount::from_units(*a);
                s
            });
            let snap = Snapshot::at_period_start(stakes, 1_000, params());
            let seed = Hash256(seed);
            prop_assert_eq!(snap.ranking(&seed, count), linear_ranking(&snap, &seed, count));
        }
    }

    #[test]
    fn the_tree_draw_handles_one_stake_and_none() {
        let one = snapshot(1);
        let block = Hash256([3; 32]);
        assert_eq!(one.ranking(&block, 5), linear_ranking(&one, &block, 5));
        let none = Snapshot::at_period_start(std::iter::empty(), 1_000, params());
        assert!(none.ranking(&block, 5).is_empty());
    }

    /// Which stake number sits at each rank for `block`.
    fn order(snap: &Snapshot, block: &Hash256) -> Vec<u8> {
        snap.ranking(block, snap.len())
            .iter()
            .map(|s| s.reward_lock.0[0])
            .collect()
    }

    fn votes_from(ranks: &[usize], order: &[u8], block: &Hash256, approve: bool) -> Vec<Vote> {
        ranks
            .iter()
            .map(|r| vote(order[*r], block, approve))
            .collect()
    }

    #[test]
    fn snapshot_holds_only_eligible_stakes_in_outpoint_order() {
        let mut young = stake(9, 10);
        young.height = 995; // eligible from 1,015 on regtest
        let snap = Snapshot::at_period_start([stake(3, 10), young, stake(1, 10)], 1_000, params());
        assert_eq!(snap.len(), 2);
        assert!(snap
            .stakes()
            .windows(2)
            .all(|w| w[0].outpoint < w[1].outpoint));
        assert_eq!(snap.total().units(), 20 * 100_000_000);
        assert_eq!(Snapshot::from_bytes(&snap.to_bytes()), Ok(snap));
    }

    #[test]
    fn ranking_is_a_deterministic_shuffle_that_depends_on_the_block() {
        let snap = snapshot(12);
        let (a, b) = (Hash256::sha256(b"block a"), Hash256::sha256(b"block b"));
        let full = order(&snap, &a);
        assert_eq!(full.len(), 12);
        let mut sorted = full.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            (1..=12).collect::<Vec<u8>>(),
            "every stake exactly once"
        );
        assert_eq!(order(&snap, &a), full, "same block, same order");
        assert_ne!(order(&snap, &b), full, "another block, another order");
        // Asking for fewer ranks gives a prefix of the same order.
        let top5: Vec<u8> = snap
            .ranking(&a, 5)
            .iter()
            .map(|s| s.reward_lock.0[0])
            .collect();
        assert_eq!(top5, full[..5]);
        assert!(Snapshot::default().ranking(&a, 5).is_empty());
    }

    #[test]
    fn bigger_stakes_are_drawn_first_more_often() {
        // One stake of 900 among nine of 10: it should lead about 91% of draws.
        let snap = Snapshot::at_period_start(
            (1..=9).map(|i| stake(i, 10)).chain([stake(50, 900)]),
            1_000,
            params(),
        );
        let wins = (0u32..2_000)
            .filter(|i| {
                let seed = Hash256::sha256(&i.to_le_bytes());
                snap.ranking(&seed, 1)[0].reward_lock.0[0] == 50
            })
            .count();
        assert!((1_740..=1_900).contains(&wins), "{wins} of 2000");
    }

    #[test]
    fn suspended_voting_forbids_votes_even_with_enough_stakes() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let order = order(&snap, &block);
        let votes = votes_from(&[0, 1, 2], &order, &block, true);
        assert_eq!(
            check_votes(
                &votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_010,
                &snap,
                false,
                params()
            ),
            Err(BlockError::VotesNotAllowed)
        );
        assert_eq!(
            check_votes(
                &[],
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_010,
                &snap,
                false,
                params()
            ),
            Ok(Verdict::NotVoted)
        );
    }

    #[test]
    fn stakes_that_never_vote_are_found_absent() {
        let snap = snapshot(8);
        let mut attendance = Attendance::default();
        // Twelve voted blocks. Stake 3 never has a vote carried; everyone
        // else on each committee does.
        let mut seats_of_3 = 0;
        for i in 0u8..12 {
            let block = Hash256::sha256(&[b'b', i]);
            let committee = order(&snap, &block);
            let carried: Vec<Vote> = committee[..5]
                .iter()
                .filter(|n| **n != 3)
                .map(|n| vote(*n, &block, true))
                .collect();
            seats_of_3 += committee[..5].iter().filter(|n| **n == 3).count();
            attendance.record(&snap, &DrawSeed::from_stored(block), &carried);
        }
        assert!(
            seats_of_3 >= 2,
            "the test needs stake 3 on a committee twice"
        );
        let absent = attendance.absent(&bars(2, 1));
        assert_eq!(absent, BTreeSet::from([stake(3, 10).outpoint]));
        // A bar it did not reach leaves it in (no block here timed out).
        assert!(attendance
            .absent(&bars(seats_of_3 as u32 + 1, 1))
            .is_empty());

        let next = snap.clone().without(&absent);
        assert_eq!(next.len(), 7);
        assert!(next.stake(&stake(3, 10).outpoint).is_none());
        assert_eq!(next.stake(&stake(4, 10).outpoint), Some(&stake(4, 10)));
        assert!(snap.stake(&stake(99, 10).outpoint).is_none());
    }

    #[test]
    fn a_backup_vote_counts_as_attendance() {
        let snap = snapshot(8);
        let mut attendance = Attendance::default();
        // Stake 3's committee votes are never carried, but once it fills
        // in as a backup on a block where it was not on the committee.
        let mut backed_up = false;
        for i in 0u8..12 {
            let block = Hash256::sha256(&[b'b', i]);
            let ranked = order(&snap, &block);
            let mut carried: Vec<Vote> = ranked[..5]
                .iter()
                .filter(|n| **n != 3)
                .map(|n| vote(*n, &block, true))
                .collect();
            if !backed_up && !ranked[..5].contains(&3) {
                carried.push(vote(3, &block, true));
                backed_up = true;
            }
            attendance.record(&snap, &DrawSeed::from_stored(block), &carried);
        }
        assert!(
            backed_up,
            "the test needs a block where stake 3 is a backup"
        );
        assert!(attendance.absent(&bars(2, 1)).is_empty());
    }

    /// Mainnet-like absence bars with chosen values.
    fn bars(min_slots: u32, after_timeout: u32) -> Params {
        let mut p = params().clone();
        p.absence_min_slots = min_slots;
        p.absence_min_slots_after_timeout = after_timeout;
        p
    }

    #[test]
    fn a_silent_seat_on_a_timed_out_block_is_enough_to_sit_out() {
        // Eleven large stakes and one small one, which rarely makes the
        // committee. Take voted blocks until it has had exactly one seat.
        let snap = Snapshot::at_period_start(
            (1..=11).map(|i| stake(i, 100)).chain([stake(12, 10)]),
            1_000,
            params(),
        );
        let quiet = 12u8;
        let mut blocks = Vec::new();
        for i in 0u16..1_000 {
            let block = Hash256::sha256(&i.to_le_bytes());
            blocks.push(block);
            if order(&snap, &block)[..5].contains(&quiet) {
                break;
            }
        }
        assert!(
            order(&snap, blocks.last().unwrap())[..5].contains(&quiet),
            "the small stake never made a committee"
        );
        // `timeouts` lists the blocks whose child carries only two votes
        // (it waited out the timeout).
        let record = |timeouts: &[usize]| {
            let mut attendance = Attendance::default();
            for (i, block) in blocks.iter().enumerate() {
                let mut carried: Vec<Vote> = order(&snap, block)[..5]
                    .iter()
                    .filter(|n| **n != quiet)
                    .map(|n| vote(*n, block, true))
                    .collect();
                if timeouts.contains(&i) {
                    carried.truncate(2);
                }
                attendance.record(&snap, &DrawSeed::from_stored(*block), &carried);
            }
            attendance
        };
        let quiet_seat = blocks.len() - 1;
        let quiet = stake(quiet, 10).outpoint;
        // No timeout: one silent seat is too few to judge.
        assert!(!record(&[]).absent(params()).contains(&quiet));
        // A timeout on some other block does not count against it.
        if quiet_seat > 0 {
            assert!(!record(&[0]).absent(params()).contains(&quiet));
        }
        // Its own seat was on a block that timed out: that is enough.
        assert!(record(&[quiet_seat]).absent(params()).contains(&quiet));
    }

    /// Attendance with chosen seats: `(stake, timed-out seats, seats)`, none
    /// carried.
    fn silent(seats: &[(u8, u32, u32)]) -> Attendance {
        Attendance {
            seats: seats
                .iter()
                .map(|&(n, timed_out, held)| {
                    (
                        stake(n, 10).outpoint,
                        Seats {
                            held,
                            timed_out,
                            carried: 0,
                        },
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn absence_never_switches_voting_off() {
        // Regtest needs 3 eligible stakes; leaving some out afterwards
        // doesn't change that voting is active (ADR 0054, 1A).
        let snap = snapshot(3);
        assert!(snap.voting_active());
        let fewer = snap.without(&BTreeSet::from([
            stake(1, 10).outpoint,
            stake(2, 10).outpoint,
        ]));
        assert_eq!(fewer.len(), 1);
        assert!(fewer.voting_active());
        assert_eq!(Snapshot::from_bytes(&fewer.to_bytes()), Ok(fewer));
        // Too few eligible stakes: inactive, and nothing is left out.
        let small = snapshot(2);
        assert!(!small.voting_active());
        assert!(silent(&[(1, 1, 1)]).left_out(&small, params()).is_empty());
    }

    #[test]
    fn a_stake_too_heavy_to_leave_out_stays_and_the_walk_goes_on() {
        // Stake 1 holds 400 of 590 KSTD and is walked first (most timed-out
        // seats); leaving it out would pass a third, so it stays. The small
        // silent stakes after it still go (ADR 0054: the walk continues).
        let snap = Snapshot::at_period_start(
            [stake(1, 400)]
                .into_iter()
                .chain((2..=20).map(|i| stake(i, 10))),
            1_000,
            params(),
        );
        let attendance = silent(&[
            (1, 5, 5),
            (2, 1, 1),
            (3, 1, 1),
            (4, 1, 1),
            (5, 1, 1),
            (6, 1, 1),
        ]);
        let out = attendance.left_out(&snap, params());
        assert_eq!(
            out,
            (2..=6)
                .map(|i| stake(i, 10).outpoint)
                .collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn a_third_of_the_weight_at_most_is_left_out() {
        // Ten equal stakes, all silent: three of them are a third or less
        // (30 of 100 KSTD), a fourth would pass it. Equal seats, so
        // outpoint order decides which.
        let snap = snapshot(10);
        let attendance = silent(&(1..=10).map(|i| (i, 1, 1)).collect::<Vec<_>>());
        let out = attendance.left_out(&snap, params());
        assert_eq!(out.len(), 3);
        let mut by_outpoint: Vec<OutPoint> = (1..=10).map(|i| stake(i, 10).outpoint).collect();
        by_outpoint.sort_unstable();
        assert_eq!(
            out,
            by_outpoint[..3].iter().copied().collect::<BTreeSet<_>>()
        );
        // More timed-out seats go first, whatever the outpoint.
        let mut seats: Vec<(u8, u32, u32)> = (1..=10).map(|i| (i, 1, 1)).collect();
        seats[9] = (10, 2, 2);
        assert!(silent(&seats)
            .left_out(&snap, params())
            .contains(&stake(10, 10).outpoint));
    }

    #[test]
    fn absence_always_leaves_enough_stakes_to_vote() {
        // One large stake that votes and three small silent ones: the
        // weight would let all three go, but regtest keeps 3 stakes.
        let snap = Snapshot::at_period_start(
            [stake(1, 1_000), stake(2, 10), stake(3, 10), stake(4, 10)],
            1_000,
            params(),
        );
        let out = silent(&[(2, 1, 1), (3, 1, 1), (4, 1, 1)]).left_out(&snap, params());
        assert_eq!(out.len(), 1);
        assert_eq!(snap.clone().without(&out).len(), params().min_voting_stakes);
    }

    #[test]
    fn backup_ranks_stop_growing_at_the_timeout() {
        let p = params();
        let t = p.vote_timeout_secs;
        let big = 10_000;
        assert_eq!(
            admissible_ranks(0, t - 1, big, p),
            5 + (t as usize - 1) / 30
        );
        assert_eq!(admissible_ranks(0, t, big, p), 125);
        assert_eq!(admissible_ranks(0, 10 * t, big, p), 125);
        assert_eq!(admissible_ranks(0, u64::MAX, big, p), 125);
        assert_eq!(admissible_ranks(0, 10 * t, 40, p), 40);
    }

    proptest! {
        /// Whatever the amounts and seats: at most a third of the eligible
        /// weight is left out, at least `min_voting_stakes` stay, and only
        /// absent stakes in the snapshot go.
        #[test]
        fn absence_is_capped(
            amounts in proptest::collection::vec(10u64..2_000, 3..40),
            seats in proptest::collection::vec((0u32..4, 0u32..6, 0u32..2), 40),
        ) {
            let stakes: Vec<Stake> = amounts
                .iter()
                .enumerate()
                .map(|(i, &a)| stake(i as u8 + 1, a))
                .collect();
            let snap = Snapshot::at_period_start(stakes, 1_000, params());
            let attendance = Attendance {
                seats: seats
                    .iter()
                    .enumerate()
                    .map(|(i, &(timed_out, held, carried))| {
                        (
                            stake(i as u8 + 1, 10).outpoint,
                            Seats { held: held.max(timed_out), timed_out, carried },
                        )
                    })
                    .collect(),
            };
            let out = attendance.left_out(&snap, params());
            let left: u128 = out
                .iter()
                .map(|o| u128::from(snap.stake(o).unwrap().amount.units()))
                .sum();
            prop_assert!(left * 3 <= u128::from(snap.total().units()));
            prop_assert!(snap.len() - out.len() >= params().min_voting_stakes);
            let absent = attendance.absent(params());
            prop_assert!(out.iter().all(|o| absent.contains(o)));
            prop_assert_eq!(attendance.left_out(&snap, params()), out.clone());
            // Nothing is kept that could have gone: an absent stake in the
            // snapshot that stayed would pass the third if added, or the
            // count limit was reached.
            let at_count_limit = snap.len() - out.len() <= params().min_voting_stakes;
            for stayed in absent.iter().filter(|o| !out.contains(o)) {
                if let Some(stake) = snap.stake(stayed) {
                    let with = left + u128::from(stake.amount.units());
                    prop_assert!(
                        at_count_limit || with * 3 > u128::from(snap.total().units()),
                        "{stayed:?} could have been left out"
                    );
                }
            }
        }
    }

    #[test]
    fn a_rank_past_the_cap_is_refused_however_late_the_block() {
        // 130 stakes, so rank 125 exists; ten hours late, only ranks 0 to
        // 124 may vote (ADR 0054).
        let snap = snapshot(130);
        let block = Hash256::sha256(b"late");
        let order = order(&snap, &block);
        let late = 1_000 + 10 * params().vote_timeout_secs;
        let ok = votes_from(&[0, 1, 124], &order, &block, true);
        assert!(check_votes(
            &ok,
            &block,
            &DrawSeed::from_stored(block),
            1_000,
            late,
            &snap,
            true,
            params()
        )
        .is_ok());
        let past = votes_from(&[0, 1, 125], &order, &block, true);
        assert_eq!(
            check_votes(
                &past,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                late,
                &snap,
                true,
                params()
            ),
            Err(BlockError::VoteNotAdmissible)
        );
    }

    #[test]
    fn inactive_voting_forbids_votes() {
        let snap = snapshot(2); // regtest needs 3
        assert!(!snap.voting_active());
        let block = Hash256::sha256(b"n");
        assert_eq!(
            check_votes(
                &[],
                &block,
                &DrawSeed::from_stored(block),
                100,
                160,
                &snap,
                snap.voting_active(),
                params()
            ),
            Ok(Verdict::NotVoted)
        );
        assert_eq!(
            check_votes(
                &[vote(1, &block, true)],
                &block,
                &DrawSeed::from_stored(block),
                100,
                160,
                &snap,
                snap.voting_active(),
                params()
            ),
            Err(BlockError::VotesNotAllowed)
        );
    }

    #[test]
    fn three_of_five_committee_votes_are_required() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let order = order(&snap, &block);
        let check = |votes: &[Vote], carrier_time: u64| {
            check_votes(
                votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                carrier_time,
                &snap,
                snap.voting_active(),
                params(),
            )
        };

        assert_eq!(
            check(&votes_from(&[0, 1, 2], &order, &block, true), 1_010),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&votes_from(&[0, 2, 4], &order, &block, true), 1_010),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&votes_from(&[0, 1, 2, 3, 4], &order, &block, true), 1_010),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&votes_from(&[0, 1], &order, &block, true), 1_010),
            Err(BlockError::NotEnoughVotes)
        );
        assert_eq!(check(&[], 1_010), Err(BlockError::NotEnoughVotes));
        // The sixth stake is a backup: not admissible without a time gap.
        assert_eq!(
            check(&votes_from(&[0, 1, 5], &order, &block, true), 1_010),
            Err(BlockError::VoteNotAdmissible)
        );
    }

    #[test]
    fn backups_fill_in_as_block_timestamps_move_apart() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let order = order(&snap, &block);
        let with_backup = votes_from(&[0, 1, 5], &order, &block, true);
        let check = |votes: &[Vote], gap: u64| {
            check_votes(
                votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_000 + gap,
                &snap,
                snap.voting_active(),
                params(),
            )
        };

        assert_eq!(check(&with_backup, 29), Err(BlockError::VoteNotAdmissible));
        assert_eq!(check(&with_backup, 30), Ok(Verdict::Approved));
        // Rank 7 needs two more steps.
        let deeper = votes_from(&[0, 1, 7], &order, &block, true);
        assert_eq!(check(&deeper, 60), Err(BlockError::VoteNotAdmissible));
        assert_eq!(check(&deeper, 90), Ok(Verdict::Approved));
        assert_eq!(admissible_ranks(1_000, 1_000, 10, params()), 5);
        assert_eq!(admissible_ranks(1_000, 1_090, 10, params()), 8);
        // Never more ranks than stakes, and a carrier "before" its parent
        // (timestamps may go backwards) earns no backups.
        assert_eq!(admissible_ranks(1_000, 99_999, 10, params()), 10);
        assert_eq!(admissible_ranks(1_000, 900, 10, params()), 5);
        assert_eq!(admissible_ranks(1_000, 1_000, 3, params()), 3);
    }

    #[test]
    fn after_the_timeout_a_block_may_proceed_with_fewer_votes() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let order = order(&snap, &block);
        let timeout = params().vote_timeout_secs;
        let check = |votes: &[Vote], gap: u64| {
            check_votes(
                votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_000 + gap,
                &snap,
                snap.voting_active(),
                params(),
            )
        };

        assert_eq!(check(&[], timeout - 1), Err(BlockError::NotEnoughVotes));
        assert_eq!(check(&[], timeout), Ok(Verdict::NotVoted));
        assert_eq!(
            check(&votes_from(&[1], &order, &block, true), timeout),
            Ok(Verdict::Approved)
        );
        // Votes that are carried must still be valid ones.
        let mut forged = vote(order[0], &block, true);
        forged.sig[10] ^= 1;
        assert_eq!(check(&[forged], timeout), Err(BlockError::BadVoteSignature));
    }

    #[test]
    fn only_three_committee_rejects_cancel_a_block() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let order = order(&snap, &block);
        // (rank, approve) pairs, in rank order.
        let cast = |votes: &[(usize, bool)]| -> Vec<Vote> {
            votes
                .iter()
                .map(|(rank, ok)| vote(order[*rank], &block, *ok))
                .collect()
        };
        let check = |votes: &[Vote], gap: u64| {
            check_votes(
                votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_000 + gap,
                &snap,
                snap.voting_active(),
                params(),
            )
        };
        let (y, n) = (true, false);

        assert_eq!(
            check(&cast(&[(0, n), (1, n), (2, n)]), 5),
            Ok(Verdict::Rejected)
        );
        assert_eq!(
            check(&cast(&[(0, n), (2, n), (4, n)]), 5),
            Ok(Verdict::Rejected)
        );
        assert_eq!(
            check(&cast(&[(0, n), (1, n), (2, n), (3, y), (4, y)]), 5),
            Ok(Verdict::Rejected)
        );
        // Two rejects are never enough, however few votes are carried: the
        // next miner cannot cancel a block by picking a convenient subset.
        assert_eq!(
            check(&cast(&[(0, n), (1, n), (2, y)]), 5),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&cast(&[(0, n), (1, n), (2, y), (3, y), (4, y)]), 5),
            Ok(Verdict::Approved)
        );
        // Backups can make up the numbers but cannot cancel, even all
        // together and even after the timeout.
        assert_eq!(
            check(&cast(&[(0, n), (1, n), (5, n), (6, n), (7, n)]), 90),
            Ok(Verdict::Approved)
        );
        let timeout = params().vote_timeout_secs;
        assert_eq!(check(&cast(&[(0, n)]), timeout), Ok(Verdict::Approved));
        assert_eq!(
            check(&cast(&[(0, n), (1, n)]), timeout),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&cast(&[(5, n), (6, n), (7, n), (8, n), (9, n)]), timeout),
            Ok(Verdict::Approved)
        );
        assert_eq!(
            check(&cast(&[(0, n), (1, n), (3, n)]), timeout),
            Ok(Verdict::Rejected)
        );
    }
    #[test]
    fn invalid_votes_invalidate_the_block() {
        let snap = snapshot(10);
        let block = Hash256::sha256(b"n");
        let other = Hash256::sha256(b"other");
        let order = order(&snap, &block);
        let good = votes_from(&[0, 1, 2], &order, &block, true);
        let check = |votes: &[Vote]| {
            check_votes(
                votes,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_010,
                &snap,
                snap.voting_active(),
                params(),
            )
        };

        // A vote for a different block (even a correctly signed one).
        let mut wrong_block = good.clone();
        wrong_block[1] = vote(order[1], &other, true);
        assert_eq!(check(&wrong_block), Err(BlockError::VoteForWrongBlock));
        // The same stake twice, or votes not in rank order.
        assert_eq!(
            check(&[good[0], good[0], good[1]]),
            Err(BlockError::VotesOutOfOrder)
        );
        assert_eq!(
            check(&[good[1], good[0], good[2]]),
            Err(BlockError::VotesOutOfOrder)
        );
        // Signed by someone who is not that stake's voter.
        let mut imposter = good.clone();
        imposter[2].sig = vote(order[0], &block, true).sig;
        assert_eq!(check(&imposter), Err(BlockError::BadVoteSignature));
        // An approve signature presented as a reject.
        let mut flipped = good.clone();
        flipped[0].approve = false;
        assert_eq!(check(&flipped), Err(BlockError::BadVoteSignature));
        // Signals changed by whoever carries the vote (ADR 0053).
        let mut resignalled = good.clone();
        resignalled[0].signals = 1 << 3;
        assert_eq!(check(&resignalled), Err(BlockError::BadVoteSignature));
        // A stake that is not in the snapshot at all.
        let stranger = Vote {
            stake: stake(99, 10).outpoint,
            ..good[0]
        };
        assert_eq!(
            check(&[stranger, good[1], good[2]]),
            Err(BlockError::VoteNotAdmissible)
        );
        // Six votes.
        let six = votes_from(&[0, 1, 2, 3, 4, 5], &order, &block, true);
        assert_eq!(
            check_votes(
                &six,
                &block,
                &DrawSeed::from_stored(block),
                1_000,
                1_100,
                &snap,
                snap.voting_active(),
                params()
            ),
            Err(BlockError::TooManyVotes)
        );
    }

    #[test]
    fn votes_do_not_transfer_between_networks_or_stakes() {
        let block = Hash256::sha256(b"n");
        let v = vote(1, &block, true);
        let key = stake(1, 10).vote_key;
        assert!(v.verify(&key, params().magic));
        assert!(!v.verify(&key, Network::Mainnet.params().magic));
        assert!(!v.verify(&stake(2, 10).vote_key, params().magic));
        // Same key, different stake: the signature names its stake.
        let mut moved = v;
        moved.stake = stake(2, 10).outpoint;
        assert!(!moved.verify(&key, params().magic));
        assert_eq!(Vote::from_bytes(&v.to_bytes()), Ok(v));
        let mut bytes = v.to_bytes();
        bytes[68] = 2; // the approve byte
        assert!(Vote::from_bytes(&bytes).is_err());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// However the next miner picks and orders valid votes, the block is
        /// cancelled exactly when three committee members rejected it.
        #[test]
        fn the_verdict_depends_only_on_committee_rejects(
            seed: [u8; 32],
            picks in proptest::collection::btree_map(0usize..12, any::<bool>(), 3..=5),
        ) {
            let snap = snapshot(12);
            let block = Hash256(seed);
            let order = order(&snap, &block);
            let votes: Vec<Vote> = picks
                .iter()
                .map(|(rank, approve)| vote(order[*rank], &block, *approve))
                .collect();
            // A gap wide enough that every rank is admissible, short of the timeout.
            let result = check_votes(&votes, &block, &DrawSeed::from_stored(block), 1_000, 1_000 + 300, &snap, snap.voting_active(), params());
            let committee_rejects = picks.iter().filter(|(r, ok)| **r < 5 && !**ok).count();
            let expected = if committee_rejects >= 3 { Verdict::Rejected } else { Verdict::Approved };
            prop_assert_eq!(result, Ok(expected));
        }

        /// For any block and any gap, exactly the admissible ranks may vote,
        /// and any three of them in order are accepted.
        #[test]
        fn any_three_admissible_voters_are_accepted(
            seed: [u8; 32],
            gap in 0u64..400,
            picks in proptest::collection::btree_set(0usize..12, 3),
        ) {
            let snap = snapshot(12);
            let block = Hash256(seed);
            let order = order(&snap, &block);
            let ranks: Vec<usize> = picks.into_iter().collect();
            let votes = votes_from(&ranks, &order, &block, true);
            let allowed = admissible_ranks(1_000, 1_000 + gap, 12, params());
            let result = check_votes(&votes, &block, &DrawSeed::from_stored(block), 1_000, 1_000 + gap, &snap, snap.voting_active(), params());
            if ranks.iter().all(|r| *r < allowed) {
                prop_assert_eq!(result, Ok(Verdict::Approved));
            } else {
                prop_assert_eq!(result, Err(BlockError::VoteNotAdmissible));
            }
        }
    }
}
