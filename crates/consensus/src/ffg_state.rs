//! The finality state (`docs/spec/finality.md` §2, §3, §4, §5, §6, §14):
//! the validator registry, the stakes and Unbonding outputs it tracks, the
//! activation and exit queues with their churn credits, dormancy, the
//! inactivity scores, justification and finalisation, committees, and the
//! commitment the stake root carries. Pure and deterministic: the node and
//! the light client drive it block by block, in §4's order.
//!
//! Where the spec leaves a detail open, the choice made here is noted with
//! "Precision:" and listed for the owner; each follows Ethereum where the
//! spec says it adapts Ethereum.

use std::collections::{BTreeMap, BTreeSet};

use imbl::{OrdMap, OrdSet, Vector};
use keystead_common::codec::{write_vec, DecodeError, Reader};
use keystead_common::{Amount, Decode, Encode, Hash256};

use crate::bls::FfgKey;
use crate::chunks::{ChunkedList, ListTags};
use crate::error::BlockError;
use crate::ffg::{Attestation, Evidence, VoteData};
use crate::tx::OutPoint;
use crate::Params;

const TAG_STATE: &str = "KSTD/ffg-state/v1";
/// The five lists, each committed in chunks so a light client checks each
/// `StakeSet` page as it arrives (§14, ADR 0082). Items are encoded as
/// the pages carry them.
pub const VALIDATORS_TAGS: ListTags = ListTags {
    list: "KSTD/ffg-validators/v2",
    chunk: "KSTD/ffg-validators-chunk/v1",
};
pub const STAKES_TAGS: ListTags = ListTags {
    list: "KSTD/ffg-stakes/v2",
    chunk: "KSTD/ffg-stakes-chunk/v1",
};
pub const UNBONDING_TAGS: ListTags = ListTags {
    list: "KSTD/ffg-unbonding/v2",
    chunk: "KSTD/ffg-unbonding-chunk/v1",
};
pub const PROVEN_TAGS: ListTags = ListTags {
    list: "KSTD/ffg-proven/v2",
    chunk: "KSTD/ffg-proven-chunk/v1",
};
pub const BANNED_TAGS: ListTags = ListTags {
    list: "KSTD/ffg-banned/v2",
    chunk: "KSTD/ffg-banned-chunk/v1",
};
const TAG_SEED: &str = "KSTD/ffg/seed";

/// Ethereum phase0's `SHUFFLE_ROUND_COUNT`.
const SHUFFLE_ROUNDS: u8 = 90;

/// An epoch not yet set.
pub const UNSET: u64 = u64::MAX;

/// Validator flags (§14).
pub mod flag {
    /// A vote counted for the previous epoch.
    pub const PREVIOUS: u8 = 1;
    /// A vote counted for the current epoch.
    pub const CURRENT: u8 = 2;
    /// A vote counted for the epoch before the previous one.
    pub const BEFORE_PREVIOUS: u8 = 4;
    pub const DORMANT: u8 = 8;
    pub const DUE_DORMANT: u8 = 16;
    pub const DUE_RETURN: u8 = 32;
    /// Dormant during the epoch before the previous one (the reward rule's
    /// `E − 2`, §7).
    pub const DORMANT_BEFORE_PREVIOUS: u8 = 64;
    /// Precision: dormant during the previous epoch. §14 lists no such bit,
    /// but `DORMANT_BEFORE_PREVIOUS` can't be known at `E` without it: it
    /// is this bit one transition later.
    pub const DORMANT_PREVIOUS: u8 = 128;
}

/// A stake's place in the registry (§14).
pub mod stake_state {
    /// Created; its block not yet in fixed history.
    pub const WAITING: u8 = 0;
    pub const QUEUED: u8 = 1;
    /// Dequeued: its activation epoch is set (it may still be ahead).
    pub const ACTIVE: u8 = 2;
    /// Spent; the spend not yet in fixed history.
    pub const SPENT: u8 = 3;
    pub const EXIT_QUEUED: u8 = 4;
    /// Its exit epoch is set.
    pub const EXITING: u8 = 5;
}

/// `epoch:u64 | hash:32 | frontier:u32` (§14): `frontier` is the epoch
/// frontier a justified checkpoint carries, 0 for the finalized one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub epoch: u64,
    pub hash: Hash256,
    pub frontier: u32,
}

impl Checkpoint {
    /// The same checkpoint as `other`, the frontier aside.
    pub fn same_as(&self, epoch: u64, hash: &Hash256) -> bool {
        self.epoch == epoch && &self.hash == hash
    }

    fn encode(&self, out: &mut Vec<u8>) {
        self.epoch.encode(out);
        self.hash.encode(out);
        self.frontier.encode(out);
    }

    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Checkpoint {
            epoch: r.u64()?,
            hash: Hash256::decode(r)?,
            frontier: r.u32()?,
        })
    }
}

/// A registered finality key (§2). Its index in [`FfgState::validators`]
/// never changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Validator {
    pub key: FfgKey,
    pub score: u64,
    pub flags: u8,
    pub dormant_count: u8,
    /// Epochs it has waited to go dormant or return (ADR 0078), saturating.
    pub wait: u8,
}

/// One finality key's part in the signing share
/// ([`FfgState::signing_by_key`]), for the previous and the current epoch
/// in that order. Monitoring only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySigning {
    pub key: FfgKey,
    /// Effective weight counted in each epoch's total: 0 when the key has
    /// no stake active there, or is dormant or banned.
    pub weight: [u64; 2],
    /// Whether its vote for each epoch is included and counted toward the
    /// share: included, and `weight` not 0 there. Summed over the keys, the
    /// counted weight is the epoch's attesting weight.
    pub counted: [bool; 2],
    /// Whether its vote for each epoch is included at all, counted or not.
    /// A dormant key's included vote counts for nothing yet, but it is how
    /// the key returns (§2): `voted` without `counted`.
    pub voted: [bool; 2],
    pub dormant: bool,
    pub banned: bool,
}

/// A stake carrying a finality key (§14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakeEntry {
    pub key: FfgKey,
    pub amount: u64,
    pub state: u8,
    /// Height of the creating block.
    pub created: u32,
    /// Height of the spending block; `u32::MAX` while unspent.
    pub spent_at: u32,
    /// Zero while unspent.
    pub spend_txid: Hash256,
    pub activation_epoch: u64,
    pub exit_epoch: u64,
    pub withdrawable_epoch: u64,
}

impl StakeEntry {
    /// Whether its weight counts in epoch `e` (§2).
    pub fn active_in(&self, e: u64) -> bool {
        self.activation_epoch <= e && e < self.exit_epoch
    }
}

/// An Unbonding output and the key of the stakes its spend unstaked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnbondingEntry {
    pub key: FfgKey,
    pub spend_txid: Hash256,
    /// The output's amount, for a burn's total (§8). Precision: §14's
    /// Unbonding list has no amount, but a burn must count what it destroys
    /// and the state is replayed without the coin set.
    pub amount: u64,
    /// [`UNSET`] until its spend's stakes have all exited.
    pub withdrawable_epoch: u64,
}

/// One coin a burn destroyed (§8): `own` when the burning block's own body
/// created it, so a cancellation of that body undoes the burn with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Burn {
    pub outpoint: OutPoint,
    pub amount: u64,
    pub own: bool,
}

impl Encode for Burn {
    fn encode(&self, out: &mut Vec<u8>) {
        self.outpoint.encode(out);
        self.amount.encode(out);
        u8::from(self.own).encode(out);
    }
}

impl Decode for Burn {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Burn {
            outpoint: OutPoint::decode(r)?,
            amount: r.u64()?,
            own: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::Invalid("burn flag")),
            },
        })
    }
}

/// What a block's body did to the finality state, so a cancellation or a
/// disconnection undoes exactly that (§8, §12a).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BodyUndo {
    created: Vec<OutPoint>,
    /// One per transaction and key whose `uses` it raised.
    proven: Vec<FfgKey>,
    spent: Vec<(OutPoint, StakeEntry)>,
    unbonding_added: Vec<OutPoint>,
    unbonding_spent: Vec<(OutPoint, UnbondingEntry)>,
}

impl Encode for BodyUndo {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.created);
        let proven: Vec<[u8; 48]> = self.proven.clone();
        write_vec(out, &proven);
        let spent: Vec<StakeCodec> = self.spent.iter().map(|(o, s)| StakeCodec(*o, *s)).collect();
        write_vec(out, &spent);
        write_vec(out, &self.unbonding_added);
        let unbonding: Vec<UnbondingCodec> = self
            .unbonding_spent
            .iter()
            .map(|(o, u)| UnbondingCodec(*o, *u))
            .collect();
        write_vec(out, &unbonding);
    }
}

impl Decode for BodyUndo {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(BodyUndo {
            created: r.vec(MAX_ENTRIES)?,
            proven: r.vec(MAX_ENTRIES)?,
            spent: r
                .vec::<StakeCodec>(MAX_ENTRIES)?
                .into_iter()
                .map(|s| (s.0, s.1))
                .collect(),
            unbonding_added: r.vec(MAX_ENTRIES)?,
            unbonding_spent: r
                .vec::<UnbondingCodec>(MAX_ENTRIES)?
                .into_iter()
                .map(|u| (u.0, u.1))
                .collect(),
        })
    }
}

/// One transaction's effect, as the body walk finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyEvent {
    /// A new Stake output.
    StakeCreated {
        outpoint: OutPoint,
        key: FfgKey,
        amount: Amount,
    },
    /// A transaction spending stakes (all of one key, §2) into Unbonding
    /// outputs, with their amounts.
    Unstaked {
        txid: Hash256,
        stakes: Vec<OutPoint>,
        unbonding: Vec<(OutPoint, u64)>,
    },
    /// An Unbonding output spent.
    UnbondingSpent { outpoint: OutPoint },
}

/// The blocks on the chain being processed.
pub trait Ancestors {
    /// The id of the block at `height` on this chain, if it has one.
    fn hash_at(&self, height: u64) -> Option<Hash256>;
    /// The draw seed of the block at `height` on this chain
    /// ([`crate::vote::draw_seed`], ADR 0114): derived from its work, or
    /// its commitment for a format-4 block.
    fn seed_at(&self, height: u64) -> Option<crate::vote::DrawSeed>;
}

/// The finality state of one chain (§14).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FfgState {
    pub on: bool,
    /// Consecutive epoch starts at which the bars were met (while off) or
    /// missed (while on).
    pub hysteresis: u8,
    /// The epoch at whose start finality first switched on, if it ever
    /// has (§2, ADR 0109). Evidence burns only votes finality could have
    /// counted, so nothing before it (§8).
    pub first_on: Option<u64>,
    pub previous_justified: Checkpoint,
    pub current_justified: Checkpoint,
    /// Bit 0 the current epoch, as phase0's.
    pub justification_bits: u8,
    pub finalized: Checkpoint,
    pub burned: u64,
    pub activation_credit: u64,
    pub exit_credit: u64,
    /// Credit only returns from dormancy may spend (ADR 0078).
    pub return_credit: u64,
    /// Credit only validators going dormant may spend (ADR 0078).
    pub dormancy_credit: u64,
    pub frontier: u32,
    pub previous_epoch_frontier: u32,
    pub current_epoch_frontier: u32,
    // Shared between clones (ADR 0109 #72 (2)): a clone copies a pointer,
    // and a change copies only the path it touches. Iteration is in key
    // order (and the list in index order), as before, so every encoding
    // is unchanged (`states_encode_as_they_always_have`).
    pub validators: Vector<Validator>,
    pub stakes: OrdMap<OutPoint, StakeEntry>,
    pub unbonding: OrdMap<OutPoint, UnbondingEntry>,
    pub proven: OrdMap<FfgKey, u32>,
    pub banned: OrdSet<FfgKey>,
    /// Derived: each key's index.
    index: OrdMap<FfgKey, u32>,
}

/// Ethereum phase0's `compute_shuffled_index`: the swap-or-not shuffle,
/// 90 rounds, with SHA-256.
pub fn shuffled_index(mut index: u64, count: u64, seed: &Hash256) -> u64 {
    debug_assert!(index < count);
    for round in 0..SHUFFLE_ROUNDS {
        let mut buf = Vec::with_capacity(32 + 1 + 4);
        buf.extend_from_slice(seed.as_bytes());
        buf.push(round);
        let pivot_hash = Hash256::sha256(&buf);
        let mut pivot_bytes = [0u8; 8];
        pivot_bytes.copy_from_slice(&pivot_hash.as_bytes()[..8]);
        let pivot = u64::from_le_bytes(pivot_bytes) % count;
        let flip = (pivot + count - index) % count;
        let position = index.max(flip);
        // position / 256 < 2^32 for any count a registry can reach.
        buf.extend_from_slice(&((position / 256) as u32).to_le_bytes());
        let source = Hash256::sha256(&buf);
        let byte = source.as_bytes()[((position % 256) / 8) as usize];
        if (byte >> (position % 8)) & 1 == 1 {
            index = flip;
        }
    }
    index
}

/// `max(churn_min, total × churn_bp / 10,000)` (§2).
fn churn(params: &Params, total: u64) -> u64 {
    let scaled = (u128::from(total) * u128::from(params.ffg.churn_bp) / 10_000) as u64;
    scaled.max(params.ffg.churn_min.units())
}

/// `amount × leak_base / (leak_base + score)`, rounded down (§6).
pub fn effective_weight(amount: u64, score: u64, leak_base: u64) -> u64 {
    let den = u128::from(leak_base) + u128::from(score);
    if den == 0 {
        return amount;
    }
    (u128::from(amount) * u128::from(leak_base) / den) as u64
}

/// The height as the commitment's `u32`. Heights stay far below 2^32
/// (8,000 years of minute blocks); saturate rather than wrap if ever not.
fn h32(height: u64) -> u32 {
    u32::try_from(height).unwrap_or(u32::MAX)
}

impl FfgState {
    /// Whether finality has ever switched on on this chain (§2).
    pub fn ever_on(&self) -> bool {
        self.first_on.is_some()
    }

    /// The lowest target epoch evidence may name on this chain (§8, ADR
    /// 0109): `None` while finality has never switched on (no evidence is
    /// valid), else `first_on - 1`, the earliest epoch finality can count.
    /// The first transition after the switch-on at `first_on` still
    /// justifies `first_on - 1` (§5 reads `on` before the switch and looks
    /// back two epochs).
    pub fn evidence_floor(&self) -> Option<u64> {
        self.first_on.map(|e| e.saturating_sub(1))
    }

    /// Genesis: justified and final (§3), nothing registered. Precision:
    /// the genesis checkpoint's hash is zero, as phase0's genesis
    /// checkpoints are: the genesis header commits to the stake root, which
    /// commits to this state, so it can't contain the genesis hash.
    pub fn genesis() -> Self {
        let genesis = Checkpoint {
            epoch: 0,
            hash: Hash256::ZERO,
            frontier: 0,
        };
        FfgState {
            on: false,
            hysteresis: 0,
            first_on: None,
            previous_justified: genesis,
            current_justified: genesis,
            justification_bits: 0,
            finalized: genesis,
            burned: 0,
            activation_credit: 0,
            exit_credit: 0,
            return_credit: 0,
            dormancy_credit: 0,
            frontier: 0,
            previous_epoch_frontier: 0,
            current_epoch_frontier: 0,
            validators: Vector::new(),
            stakes: OrdMap::new(),
            unbonding: OrdMap::new(),
            proven: OrdMap::new(),
            banned: OrdSet::new(),
            index: OrdMap::new(),
        }
    }

    /// The finality epoch of `height`.
    pub fn epoch_of(params: &Params, height: u64) -> u64 {
        height / params.ffg.checkpoint_interval
    }

    /// The validator index of `key`, if registered.
    pub fn index_of(&self, key: &FfgKey) -> Option<u32> {
        self.index.get(key).copied()
    }

    /// Whether a carried committee vote by `stake`, in a block at
    /// `height`, goes unpaid for missing finality (§7), read on the state
    /// at that block's snapshot point (§4 step 3), so `E` is the block's
    /// epoch and the flags are those of `E`'s transition: finality is on;
    /// the stake's validator was active throughout epoch `E − 2` and not
    /// dormant in it; and its vote for `E − 2`, whose inclusion window has
    /// closed, was not counted. Whether the stake is under the rule at all
    /// (its block votes not delegated to an active node) is the caller's:
    /// the voter snapshot records it.
    pub fn vote_unpaid(&self, params: &Params, height: u64, stake: &OutPoint) -> bool {
        if !self.on {
            return false;
        }
        let Some(before_previous) = Self::epoch_of(params, height).checked_sub(2) else {
            return false;
        };
        let Some(entry) = self.stakes.get(stake) else {
            return false;
        };
        if !entry.active_in(before_previous) {
            return false;
        }
        let Some(validator) = self
            .index_of(&entry.key)
            .and_then(|i| self.validators.get(i as usize))
        else {
            return false;
        };
        validator.flags & (flag::BEFORE_PREVIOUS | flag::DORMANT_BEFORE_PREVIOUS) == 0
    }

    /// The weak-subjectivity period at `height`, in blocks (§9 rule 2):
    /// `withdrawal_delay + ceil(T × D / 100 / (2 × churn))` epochs, with `T`
    /// the amount active in `height`'s epoch, `D` = 10, and `churn` the
    /// epoch's churn. Node policy reads it (F3's warning); no rule does.
    pub fn weak_subjectivity_blocks(&self, params: &Params, height: u64) -> u64 {
        let e = Self::epoch_of(params, height);
        let total: u64 = self
            .amounts_in(e)
            .iter()
            .fold(0u64, |sum, a| sum.saturating_add(*a));
        // 2 × churn × 100 / 10 = 20 × churn.
        let per = u128::from(churn(params, total).max(1)) * 20;
        let changing = u128::from(total).div_ceil(per);
        params
            .ffg
            .withdrawal_delay
            .saturating_add(u64::try_from(changing).unwrap_or(u64::MAX))
            .saturating_mul(params.ffg.checkpoint_interval)
    }

    /// Each validator's amount active in epoch `e`, by index.
    fn amounts_in(&self, e: u64) -> Vec<u64> {
        let mut amounts = vec![0u64; self.validators.len()];
        for stake in self.stakes.values() {
            if stake.active_in(e) {
                if let Some(&i) = self.index.get(&stake.key) {
                    let slot = &mut amounts[i as usize];
                    *slot = slot.saturating_add(stake.amount);
                }
            }
        }
        amounts
    }

    /// The validators active in epoch `e`, in index order (§3): those with
    /// weight in `e`, dormant ones included (they keep their seat).
    pub fn active_validators(&self, e: u64) -> Vec<u32> {
        // Banned keys keep their seat (as phase0 keeps slashed validators
        // seated until their exit): a burn mid-epoch must not move anyone
        // else's slot. They drop out by weight (§5's totals).
        self.amounts_in(e)
            .iter()
            .enumerate()
            .filter(|(_, amount)| **amount > 0)
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// The shuffling seed of epoch `e` (§3): fixed an epoch ahead, by the
    /// checkpoint block of `e − 1`. `None` before that block exists.
    /// Through the checkpoint block's draw seed (ADR 0114: its work, so
    /// re-rolling the shuffle costs a block's work).
    pub fn seed(params: &Params, e: u64, chain: &impl Ancestors) -> Option<Hash256> {
        let previous = e.checked_sub(1)?;
        let seed = chain.seed_at(previous * params.ffg.checkpoint_interval)?;
        let hash = seed.as_hash();
        let mut buf = Vec::with_capacity(40);
        buf.extend_from_slice(hash.as_bytes());
        buf.extend_from_slice(&e.to_le_bytes());
        Some(Hash256::tagged(TAG_SEED, &buf))
    }

    /// Epoch `e`'s committees (§3): the active validators shuffled, split
    /// into `L − vote_delay` committees by phase0's formula.
    pub fn committees(&self, params: &Params, e: u64, seed: &Hash256) -> Vec<Vec<u32>> {
        let active = self.active_validators(e);
        let n = active.len() as u64;
        let c = params.ffg.checkpoint_interval - params.ffg.vote_delay;
        (0..c)
            .map(|j| {
                let (start, end) = (n * j / c, n * (j + 1) / c);
                (start..end)
                    .map(|p| active[shuffled_index(p, n, seed) as usize])
                    .collect()
            })
            .collect()
    }

    /// The slot height of `committee` in epoch `e` (§3).
    pub fn slot_height(params: &Params, e: u64, committee: u32) -> u64 {
        e * params.ffg.checkpoint_interval + params.ffg.vote_delay + u64::from(committee)
    }

    // ---- The block body (§4 step 5). ----

    /// Applies a body's stake events in order; the returned record undoes
    /// them. An event the state can't take (an unknown stake, an Unbonding
    /// output not yet withdrawable, a banned key) is an error, and the state
    /// must then be dropped.
    pub fn apply_body(
        &mut self,
        params: &Params,
        height: u64,
        events: &[BodyEvent],
    ) -> Result<BodyUndo, BlockError> {
        let epoch = Self::epoch_of(params, height);
        let mut undo = BodyUndo::default();
        // `uses` counts transactions (§14), not outputs.
        let mut counted: BTreeSet<(Hash256, FfgKey)> = BTreeSet::new();
        for event in events {
            match event {
                BodyEvent::StakeCreated {
                    outpoint,
                    key,
                    amount,
                } => {
                    if self.banned.contains(key) {
                        return Err(BlockError::BadFinalityData("a stake with a burned key"));
                    }
                    self.stakes.insert(
                        *outpoint,
                        StakeEntry {
                            key: *key,
                            amount: amount.units(),
                            state: stake_state::WAITING,
                            created: h32(height),
                            spent_at: u32::MAX,
                            spend_txid: Hash256::ZERO,
                            activation_epoch: UNSET,
                            exit_epoch: UNSET,
                            withdrawable_epoch: UNSET,
                        },
                    );
                    if counted.insert((outpoint.txid, *key)) {
                        let uses = self.proven.entry(*key).or_insert(0);
                        // At most one per transaction in the chain.
                        *uses = uses.saturating_add(1);
                        undo.proven.push(*key);
                    }
                    undo.created.push(*outpoint);
                }
                BodyEvent::Unstaked {
                    txid,
                    stakes,
                    unbonding,
                } => {
                    let mut key = None;
                    for outpoint in stakes {
                        let entry = self
                            .stakes
                            .get_mut(outpoint)
                            .ok_or(BlockError::BadFinalityData("an unknown stake spent"))?;
                        if key.is_some_and(|k| k != entry.key) {
                            return Err(BlockError::BadFinalityData(
                                "an unstake spends stakes of several keys",
                            ));
                        }
                        undo.spent.push((*outpoint, *entry));
                        entry.state = stake_state::SPENT;
                        entry.spent_at = h32(height);
                        entry.spend_txid = *txid;
                        key = Some(entry.key);
                    }
                    let key = key.ok_or(BlockError::BadFinalityData("an unstake of nothing"))?;
                    for (outpoint, amount) in unbonding {
                        self.unbonding.insert(
                            *outpoint,
                            UnbondingEntry {
                                key,
                                spend_txid: *txid,
                                amount: *amount,
                                withdrawable_epoch: UNSET,
                            },
                        );
                        undo.unbonding_added.push(*outpoint);
                    }
                }
                BodyEvent::UnbondingSpent { outpoint } => {
                    // No entry: withdrawable already, and dropped (§2).
                    if let Some(entry) = self.unbonding.get(outpoint).copied() {
                        if entry.withdrawable_epoch > epoch {
                            return Err(BlockError::BadFinalityData(
                                "an Unbonding output spent before its withdrawable epoch",
                            ));
                        }
                        self.unbonding.remove(outpoint);
                        undo.unbonding_spent.push((*outpoint, entry));
                    }
                }
            }
        }
        Ok(undo)
    }

    /// Undoes [`FfgState::apply_body`], newest first.
    pub fn undo_body(&mut self, undo: BodyUndo) {
        for (outpoint, entry) in undo.unbonding_spent.into_iter().rev() {
            self.unbonding.insert(outpoint, entry);
        }
        for outpoint in undo.unbonding_added.iter().rev() {
            self.unbonding.remove(outpoint);
        }
        for (outpoint, entry) in undo.spent.into_iter().rev() {
            self.stakes.insert(outpoint, entry);
        }
        for outpoint in undo.created.iter().rev() {
            self.stakes.remove(outpoint);
        }
        for key in undo.proven.iter().rev() {
            if let Some(uses) = self.proven.get_mut(key) {
                *uses = uses.saturating_sub(1);
                if *uses == 0 {
                    self.proven.remove(key);
                }
            }
        }
    }

    /// Whether an Unbonding output may be spent in `epoch` (§2, D2): it has
    /// no entry, or its withdrawable epoch is reached.
    pub fn unbonding_spendable(&self, outpoint: &OutPoint, epoch: u64) -> bool {
        self.unbonding
            .get(outpoint)
            .is_none_or(|u| u.withdrawable_epoch <= epoch)
    }

    // ---- Evidence and burns (§4 step 6, §8). ----

    /// Checks one piece of evidence in the block at `height`, after its body
    /// (`body` is what that body did), and burns every common key not yet
    /// burned. Its shape was checked with the block (`ffg::check_block_data`).
    /// `verify` false skips the key and signature checks, for replaying a
    /// block this node already accepted.
    pub fn apply_evidence(
        &mut self,
        params: &Params,
        height: u64,
        evidence: &Evidence,
        body: &BodyUndo,
        verify: bool,
    ) -> Result<Vec<Burn>, BlockError> {
        let bad = |what| Err(BlockError::BadFinalityData(what));
        let (first, second) = (&evidence.first, &evidence.second);
        // Burns wait for finality (ADR 0109, §8): evidence counts only
        // against votes finality could have counted, so both votes must
        // target the floor or later.
        let Some(floor) = self.evidence_floor() else {
            return bad("evidence before finality has switched on");
        };
        if first.data.target_epoch.min(second.data.target_epoch) < floor {
            return bad("evidence for votes finality never counted");
        }
        if verify {
            let named: BTreeSet<&FfgKey> = first.keys.iter().chain(&second.keys).collect();
            // KeyValidate on every key before any signature (§8).
            if !named.iter().all(|k| crate::bls::key_validate(k)) {
                return bad("evidence names an invalid key");
            }
            let inline: BTreeSet<&FfgKey> = evidence.pops.iter().map(|p| &p.key).collect();
            if evidence
                .pops
                .iter()
                .any(|p| self.proven.contains_key(&p.key))
            {
                return bad("an inline proof for a proven key");
            }
            if named
                .iter()
                .any(|k| !self.proven.contains_key(*k) && !inline.contains(k))
            {
                return bad("evidence names a key with no proof of possession");
            }
            if !evidence
                .pops
                .iter()
                .all(|p| crate::bls::pop_verify(&p.key, &p.pop))
            {
                return bad("evidence inline proof");
            }
            for vote in [first, second] {
                let root = params.ffg_root("vote", &vote.data.to_bytes());
                if !crate::bls::fast_aggregate_verify(&vote.keys, &root, &vote.sig) {
                    return bad("evidence signature");
                }
            }
        }
        // Both lists ascend (checked with the block).
        let common: Vec<FfgKey> = first
            .keys
            .iter()
            .filter(|k| second.keys.binary_search(k).is_ok())
            .copied()
            .collect();
        let epoch = Self::epoch_of(params, height);
        if !common
            .iter()
            .any(|k| !self.banned.contains(k) && self.has_coins(k, epoch))
        {
            return bad("evidence burns nothing");
        }
        let mut burns = Vec::new();
        for key in common {
            // `OrdSet::insert` gives back what it replaced: `None` when new.
            if self.banned.insert(key).is_none() {
                burns.extend(self.burn_key(&key, epoch, body)?);
            }
        }
        Ok(burns)
    }

    /// The keys evidence in a block at `height` could burn (§8): not
    /// banned, with an unspent stake or an Unbonding output not yet
    /// withdrawable; none while finality has never switched on (ADR 0109).
    /// What `apply_evidence`'s "burns nothing" check reads, for every key
    /// at once (node policy drops relayed votes and evidence that could
    /// burn nothing before checking their signatures). Votes below
    /// [`Self::evidence_floor`] burn nothing either; callers check that.
    pub fn burnable_keys(&self, params: &Params, height: u64) -> BTreeSet<FfgKey> {
        if !self.ever_on() {
            return BTreeSet::new();
        }
        self.staked_keys(params, height)
    }

    /// The keys with something to burn at `height`, unbanned, whether or
    /// not finality has switched on: [`FfgState::burnable_keys`] once it
    /// has. Node policy ranks the evidence it keeps by them (ADR 0109).
    pub fn staked_keys(&self, params: &Params, height: u64) -> BTreeSet<FfgKey> {
        let epoch = Self::epoch_of(params, height);
        self.stakes
            .values()
            .filter(|s| s.state <= stake_state::ACTIVE)
            .map(|s| s.key)
            .chain(
                self.unbonding
                    .values()
                    .filter(|u| u.withdrawable_epoch > epoch)
                    .map(|u| u.key),
            )
            .filter(|key| !self.banned.contains(key))
            .collect()
    }

    /// Whether `key` has something to burn (§8): an unspent stake, or an
    /// Unbonding output not yet withdrawable.
    fn has_coins(&self, key: &FfgKey, epoch: u64) -> bool {
        self.stakes
            .values()
            .any(|s| s.key == *key && s.state <= stake_state::ACTIVE)
            || self
                .unbonding
                .values()
                .any(|u| u.key == *key && u.withdrawable_epoch > epoch)
    }

    /// Burns everything `key` has (§8) and exits it at once.
    fn burn_key(
        &mut self,
        key: &FfgKey,
        epoch: u64,
        body: &BodyUndo,
    ) -> Result<Vec<Burn>, BlockError> {
        let mut burns = Vec::new();
        let stakes: Vec<OutPoint> = self
            .stakes
            .iter()
            .filter(|(_, s)| s.key == *key)
            .map(|(o, _)| *o)
            .collect();
        for outpoint in stakes {
            let own = body.created.contains(&outpoint);
            if let Some(burn) = self.burn_stake(&outpoint, epoch, own) {
                burns.push(burn);
            }
        }
        let unbonding: Vec<OutPoint> = self
            .unbonding
            .iter()
            .filter(|(_, u)| u.key == *key && u.withdrawable_epoch > epoch)
            .map(|(o, _)| *o)
            .collect();
        for outpoint in unbonding {
            if let Some(u) = self.unbonding.remove(&outpoint) {
                burns.push(Burn {
                    outpoint,
                    amount: u.amount,
                    own: body.unbonding_added.contains(&outpoint),
                });
            }
        }
        for burn in &burns {
            self.burned = self
                .burned
                .checked_add(burn.amount)
                .ok_or(BlockError::BadFinalityData("burned total overflows"))?;
        }
        Ok(burns)
    }

    /// Exits one stake entry of a burned key at once, and returns its burn
    /// if its coin is unspent. Precision (phase0 keeps a slashed validator
    /// seated until `E + 2`, past the epoch whose seed is already fixed):
    /// the entry stays, its exit epoch at most `E + 2`, so committees
    /// already seeded never change (`active_in` for `E` and `E + 1` is
    /// untouched); it leaves two epochs after that, as any exit does.
    fn burn_stake(&mut self, outpoint: &OutPoint, epoch: u64, own: bool) -> Option<Burn> {
        let s = self.stakes.get_mut(outpoint)?;
        let unspent = s.state <= stake_state::ACTIVE;
        s.state = stake_state::EXITING;
        s.exit_epoch = s.exit_epoch.min(epoch.saturating_add(2));
        unspent.then_some(Burn {
            outpoint: *outpoint,
            amount: s.amount,
            own,
        })
    }

    /// Cancels a block's body (`consensus.md` §4.6) in the block at
    /// `height`, in §8's order: the body is undone, with the burns its
    /// evidence made of outputs the body itself created (`burns` are that
    /// block's); then every restored stake carrying a burned key is burned
    /// here. Returns those new burns. Precision: §8 also names restored
    /// Unbonding outputs, but a cancelled body could spend only withdrawable
    /// ones (D2), and those are never burned.
    pub fn cancel_body(
        &mut self,
        params: &Params,
        height: u64,
        body: BodyUndo,
        burns: &[Burn],
    ) -> Result<Vec<Burn>, BlockError> {
        let restored: Vec<OutPoint> = body.spent.iter().map(|(o, _)| *o).collect();
        self.undo_body(body);
        for burn in burns.iter().filter(|b| b.own) {
            self.burned = self
                .burned
                .checked_sub(burn.amount)
                .ok_or(BlockError::BadFinalityData("burned total underflows"))?;
        }
        let epoch = Self::epoch_of(params, height);
        let mut new = Vec::new();
        for outpoint in restored {
            let banned = self
                .stakes
                .get(&outpoint)
                .is_some_and(|s| self.banned.contains(&s.key));
            if banned {
                if let Some(burn) = self.burn_stake(&outpoint, epoch, false) {
                    self.burned = self
                        .burned
                        .checked_add(burn.amount)
                        .ok_or(BlockError::BadFinalityData("burned total overflows"))?;
                    new.push(burn);
                }
            }
        }
        Ok(new)
    }

    // ---- Attestations (§4 step 4). ----

    /// Checks and counts one attestation in the block at `height`, against
    /// the post-transition state (§4). `committee(epoch, j)` gives committee
    /// `j` of a target epoch (callers cache them: shuffling is the
    /// expensive part).
    /// `verify` false skips only the signature, for replaying a block this
    /// node already accepted.
    pub fn apply_attestation(
        &mut self,
        params: &Params,
        height: u64,
        attestation: &Attestation,
        chain: &impl Ancestors,
        committee: &dyn Fn(u64, u32) -> Option<Vec<u32>>,
        verify: bool,
    ) -> Result<(), BlockError> {
        let members =
            self.check_attestation(params, height, attestation, chain, committee, verify)?;
        let bit = Self::vote_flag(params, height, attestation.data.target_epoch);
        for i in members {
            // Every index was found by the check.
            if let Some(v) = self.validators.get_mut(i as usize) {
                v.flags |= bit;
            }
        }
        Ok(())
    }

    /// The flag a vote for `target` counted in the block at `height` sets:
    /// the current epoch's or the previous one's (§4 rule 1).
    pub fn vote_flag(params: &Params, height: u64, target: u64) -> u8 {
        if target == height / params.ffg.checkpoint_interval {
            flag::CURRENT
        } else {
            flag::PREVIOUS
        }
    }

    /// Checks one attestation as the block at `height` would (§4 rules 1 to
    /// 5), changing nothing, and returns the validators whose bits are set.
    pub fn check_attestation(
        &self,
        params: &Params,
        height: u64,
        attestation: &Attestation,
        chain: &impl Ancestors,
        committee: &dyn Fn(u64, u32) -> Option<Vec<u32>>,
        verify: bool,
    ) -> Result<Vec<u32>, BlockError> {
        let bad = |what| Err(BlockError::BadFinalityData(what));
        let l = params.ffg.checkpoint_interval;
        let epoch = height / l;
        let data = &attestation.data;
        let target = data.target_epoch;
        // Rule 1.
        if target != epoch && Some(target) != epoch.checked_sub(1) {
            return bad("attestation for another epoch");
        }
        if u64::from(attestation.committee) >= l - params.ffg.vote_delay
            || data.slot_height != Self::slot_height(params, target, attestation.committee)
        {
            return bad("attestation slot isn't its committee's");
        }
        // Rule 2: the inclusion window.
        if !(data.slot_height < height && height <= data.slot_height + l) {
            return bad("attestation outside its inclusion window");
        }
        // Rule 3.
        if chain.hash_at(target * l) != Some(data.target_hash) {
            return bad("attestation target isn't this chain's checkpoint");
        }
        // Rule 4: the source, matched by target epoch.
        let source = if target == epoch {
            &self.current_justified
        } else {
            &self.previous_justified
        };
        if !source.same_as(data.source_epoch, &data.source_hash) {
            return bad("attestation source isn't the justified checkpoint");
        }
        // Rule 5: exact bits, at least one set, then the aggregate.
        let committee = committee(target, attestation.committee)
            .ok_or(BlockError::BadFinalityData("no committees for the target"))?;
        let size = committee.len();
        if attestation.bits.len() != size.div_ceil(8) || size == 0 {
            return bad("attestation bits the wrong length");
        }
        let set = |i: usize| attestation.bits[i / 8] >> (i % 8) & 1 == 1;
        if size % 8 != 0 && attestation.bits[size / 8] >> (size % 8) != 0 {
            return bad("attestation bits padded with ones");
        }
        let members: Vec<u32> = (0..size)
            .filter(|&i| set(i))
            .map(|i| committee[i])
            .collect();
        if members.is_empty() {
            return bad("attestation with no bit set");
        }
        let keys: Vec<FfgKey> = members
            .iter()
            .map(|&i| self.validators.get(i as usize).map(|v| v.key))
            .collect::<Option<_>>()
            .ok_or(BlockError::BadFinalityData(
                "a committee names an unknown validator",
            ))?;
        let root = params.ffg_root("vote", &data.to_bytes());
        if verify && !crate::bls::fast_aggregate_verify(&keys, &root, &attestation.sig) {
            return bad("attestation signature");
        }
        Ok(members)
    }

    // ---- The epoch transition (§2, §5, §6). ----

    /// The transition at the first block of epoch `E` (height `E·L`),
    /// processing `E − 1`. Phase0 skips it before `E = 2`.
    pub fn transition(&mut self, params: &Params, epoch: u64, chain: &impl Ancestors) {
        if epoch < 2 {
            return;
        }
        let ffg = &params.ffg;
        let l = ffg.checkpoint_interval;
        let height = epoch * l;
        let (old_prev, old_cur) = (self.previous_justified, self.current_justified);
        // Dormant during `E − 1`, before this transition's moves.
        let dormant_before: Vec<bool> = self
            .validators
            .iter()
            .map(|v| v.flags & flag::DORMANT != 0)
            .collect();

        // §5 steps 1 and 2. Precision: justification runs when finality was
        // on for the epoch being processed (the votes were cast under it),
        // and from E = 3, as phase0's (it skips while the ending epoch,
        // E − 1, is at most 1); so the genesis checkpoint is never
        // re-justified under its block's real hash.
        let (justified, bits) = self.justification(params, epoch, chain);
        self.previous_justified = self.current_justified;
        self.current_justified = justified;
        self.justification_bits = bits;
        if self.on && epoch >= 3 {
            // §5 step 3, phase0's four rules in order.
            let bits = self.justification_bits;
            let all = |mask: u8| bits & mask == mask;
            let finalize = |c: Checkpoint| Checkpoint { frontier: 0, ..c };
            if all(0b1110) && old_prev.epoch + 4 == epoch {
                self.finalized = finalize(old_prev);
            }
            if all(0b0110) && old_prev.epoch + 3 == epoch {
                self.finalized = finalize(old_prev);
            }
            if all(0b0111) && old_cur.epoch + 3 == epoch {
                self.finalized = finalize(old_cur);
            }
            if all(0b0011) && old_cur.epoch + 2 == epoch {
                self.finalized = finalize(old_cur);
            }
        }

        // §5 step 4: §2's order. Precision: the epoch whose votes are
        // complete, `E − 2` (phase0's previous epoch), drives inactivity and
        // dormancy, as phase0's inactivity updates read it.
        let leaking = self.on
            && (epoch - 2).saturating_sub(self.finalized.epoch)
                > ffg.min_epochs_to_inactivity_penalty;
        let amounts_prev = self.amounts_in(epoch - 2);
        for (i, v) in self.validators.iter_mut().enumerate() {
            if amounts_prev[i] == 0 {
                continue;
            }
            let voted = v.flags & flag::PREVIOUS != 0;
            // 1. Inactivity scores, only while on (§2).
            if self.on {
                if voted {
                    v.score -= v.score.min(1);
                } else {
                    v.score = v.score.saturating_add(ffg.inactivity_score_bias);
                }
                if !leaking {
                    v.score -= v.score.min(ffg.inactivity_score_recovery_rate);
                }
            }
            // Dormancy counting, on or off (§2, F1).
            if voted {
                v.dormant_count = 0;
                v.flags &= !flag::DUE_DORMANT;
                if v.flags & flag::DORMANT != 0 {
                    v.flags |= flag::DUE_RETURN;
                }
            } else {
                v.flags &= !flag::DUE_RETURN;
                v.dormant_count = v.dormant_count.saturating_add(1);
                if u64::from(v.dormant_count) >= ffg.dormant_epochs && v.flags & flag::DORMANT == 0
                {
                    v.flags |= flag::DUE_DORMANT;
                }
            }
        }

        // Fixed history (§2): finality mode once a non-genesis checkpoint
        // is final and finality is on; bootstrap otherwise. Exits use
        // bootstrap history during a stall.
        let bootstrap = height.saturating_sub(ffg.bootstrap_depth);
        let finality_mode = self.on && self.finalized.epoch > 0;
        let b_act = if finality_mode {
            (self.finalized.epoch * l).saturating_sub(1)
        } else {
            bootstrap
        };
        let b_exit = if finality_mode && !leaking {
            b_act
        } else {
            bootstrap
        };

        let total_now: u64 = self.amounts_in(epoch).iter().sum();
        let budget = churn(params, total_now);
        self.activations_and_returns(params, epoch, b_act, budget);
        self.exits_and_dormancy(params, epoch, b_exit, budget);
        // Each validator still waiting to go dormant or return has waited
        // one more epoch (ADR 0078); the others none.
        for v in self.validators.iter_mut() {
            let due = v.flags & (flag::DUE_DORMANT | flag::DUE_RETURN) != 0;
            v.wait = if due && !self.banned.contains(&v.key) {
                v.wait.saturating_add(1)
            } else {
                0
            };
        }

        // Frontiers (§2): a high-water mark, recorded per epoch.
        self.previous_epoch_frontier = self.current_epoch_frontier;
        self.frontier = self.frontier.max(h32(b_act.max(b_exit)));
        self.current_epoch_frontier = self.frontier;

        // The on/off bars at this epoch's start (§2): amounts, dormant
        // validators included.
        let amounts = self.amounts_in(epoch);
        let count = amounts.iter().filter(|a| **a > 0).count();
        let amount: u64 = amounts.iter().sum();
        let met = count >= ffg.min_validators && amount >= ffg.min_weight.units();
        if met != self.on {
            self.hysteresis = self.hysteresis.saturating_add(1);
            if u64::from(self.hysteresis) >= ffg.hysteresis {
                self.on = met;
                if met && self.first_on.is_none() {
                    self.first_on = Some(epoch);
                }
                self.hysteresis = 0;
            }
        } else {
            self.hysteresis = 0;
        }

        // Shift the per-epoch flags into the new epoch.
        for (i, v) in self.validators.iter_mut().enumerate() {
            let f = v.flags;
            let mut next = f & (flag::DORMANT | flag::DUE_DORMANT | flag::DUE_RETURN);
            if f & flag::PREVIOUS != 0 {
                next |= flag::BEFORE_PREVIOUS;
            }
            if f & flag::CURRENT != 0 {
                next |= flag::PREVIOUS;
            }
            if f & flag::DORMANT_PREVIOUS != 0 {
                next |= flag::DORMANT_BEFORE_PREVIOUS;
            }
            // Dormant during the epoch just processed, as it stood then
            // (validators registered at this transition weren't).
            if dormant_before.get(i).copied().unwrap_or(false) {
                next |= flag::DORMANT_PREVIOUS;
            }
            v.flags = next;
        }

        // Entries leave once nothing reads them (precision: §14 says at the
        // boundary their exit epoch is reached, but justification and
        // committees read epochs `E − 2` and `E − 1`, so they stay two more
        // epochs, and until their spend's Unbonding outputs are set).
        let pending: BTreeSet<Hash256> = self
            .unbonding
            .values()
            .filter(|u| u.withdrawable_epoch == UNSET)
            .map(|u| u.spend_txid)
            .collect();
        // Removed one by one, so the entries that stay stay shared.
        let gone: Vec<OutPoint> = self
            .stakes
            .iter()
            .filter(|(_, s)| {
                s.state == stake_state::EXITING
                    && s.exit_epoch.saturating_add(2) <= epoch
                    && !pending.contains(&s.spend_txid)
            })
            .map(|(o, _)| *o)
            .collect();
        for outpoint in &gone {
            self.stakes.remove(outpoint);
        }
        let gone: Vec<OutPoint> = self
            .unbonding
            .iter()
            .filter(|(_, u)| u.withdrawable_epoch <= epoch)
            .map(|(o, _)| *o)
            .collect();
        for outpoint in &gone {
            self.unbonding.remove(outpoint);
        }
    }

    /// §5 steps 1 and 2 at the first block of `epoch`, without changing the
    /// state: the new `current_justified` and `justification_bits`.
    fn justification(
        &self,
        params: &Params,
        epoch: u64,
        chain: &impl Ancestors,
    ) -> (Checkpoint, u8) {
        let l = params.ffg.checkpoint_interval;
        let mut justified = self.current_justified;
        let mut bits = (self.justification_bits << 1) & 0x0f;
        if self.on && epoch >= 3 {
            for (back, bit, flag_bit, frontier) in [
                (2, 2u8, flag::PREVIOUS, self.previous_epoch_frontier),
                (1, 1u8, flag::CURRENT, self.current_epoch_frontier),
            ] {
                let e = epoch - back;
                let (attesting, total) = self.weights(params, e, flag_bit);
                if total > 0 && 3 * attesting >= 2 * total {
                    if let Some(hash) = chain.hash_at(e * l) {
                        justified = Checkpoint {
                            epoch: e,
                            hash,
                            frontier,
                        };
                        bits |= bit;
                    }
                }
            }
        }
        (justified, bits)
    }

    /// The unrealised justification of the chain whose tip is at
    /// `tip_height` with this state after it (§9): §5 steps 1 and 2 as if
    /// the next block opened epoch `E + 1`, counting the votes included so
    /// far for `E` and `E − 1`. Nothing else of §5 runs. `chain` gives the
    /// tip's branch.
    pub fn unrealised_justification(
        &self,
        params: &Params,
        tip_height: u64,
        chain: &impl Ancestors,
    ) -> Checkpoint {
        let next = tip_height / params.ffg.checkpoint_interval + 1;
        self.justification(params, next, chain).0
    }

    /// The votes included so far, as `(epoch, attesting, total)` effective
    /// weight for the previous epoch and the current one, the chain's tip
    /// being at `tip_height` with this state after it: what §5 steps 1 and
    /// 2 will weigh at the next transition (as
    /// [`Self::unrealised_justification`]). Read-only, for monitoring (seed
    /// alerts on the signing share); consensus never calls it.
    pub fn signing_weights(&self, params: &Params, tip_height: u64) -> [(u64, u128, u128); 2] {
        let e = tip_height / params.ffg.checkpoint_interval;
        let (pa, pt) = if e >= 1 {
            self.weights(params, e - 1, flag::PREVIOUS)
        } else {
            (0, 0)
        };
        let (ca, ct) = self.weights(params, e, flag::CURRENT);
        [(e.saturating_sub(1), pa, pt), (e, ca, ct)]
    }

    /// [`Self::signing_weights`] key by key: each validator with stake in
    /// the previous or the current epoch, its effective weight in each and
    /// whether its vote for each is included (and counted). The same rule
    /// as [`Self::weights`]: a dormant or banned key, or one with no stake
    /// active in an epoch, counts 0 there. Summed, the weights and the
    /// counted weights are `signing_weights`' totals exactly. Index order.
    /// Read-only, for monitoring; consensus never calls it.
    pub fn signing_by_key(&self, params: &Params, tip_height: u64) -> Vec<KeySigning> {
        let e = tip_height / params.ffg.checkpoint_interval;
        let previous = if e >= 1 {
            self.amounts_in(e - 1)
        } else {
            vec![0; self.validators.len()]
        };
        let current = self.amounts_in(e);
        self.validators
            .iter()
            .enumerate()
            .filter(|&(i, _)| previous[i] != 0 || current[i] != 0)
            .map(|(i, v)| {
                let dormant = v.flags & flag::DORMANT != 0;
                let banned = self.banned.contains(&v.key);
                let counted = |amount: u64| {
                    if amount == 0 || dormant || banned {
                        0
                    } else {
                        effective_weight(amount, v.score, params.ffg.leak_base)
                    }
                };
                let weight = [counted(previous[i]), counted(current[i])];
                // Epoch 0 has no previous epoch: no vote for it.
                let voted = [
                    e >= 1 && v.flags & flag::PREVIOUS != 0,
                    v.flags & flag::CURRENT != 0,
                ];
                KeySigning {
                    key: v.key,
                    weight,
                    counted: [voted[0] && weight[0] != 0, voted[1] && weight[1] != 0],
                    voted,
                    dormant,
                    banned,
                }
            })
            .collect()
    }

    /// `(attesting, total)` effective weight for epoch `e` (§5): active and
    /// not dormant, as of the transition.
    fn weights(&self, params: &Params, e: u64, flag_bit: u8) -> (u128, u128) {
        let amounts = self.amounts_in(e);
        let (mut attesting, mut total) = (0u128, 0u128);
        for (i, v) in self.validators.iter().enumerate() {
            if amounts[i] == 0 || v.flags & flag::DORMANT != 0 || self.banned.contains(&v.key) {
                continue;
            }
            let w = u128::from(effective_weight(amounts[i], v.score, params.ffg.leak_base));
            total += w;
            if v.flags & flag_bit != 0 {
                attesting += w;
            }
        }
        (attesting, total)
    }

    fn activations_and_returns(&mut self, params: &Params, epoch: u64, b: u64, budget: u64) {
        let ffg = &params.ffg;
        let l = ffg.checkpoint_interval;
        // Precision: the stake age is measured at the first block of the
        // epoch being processed, `(E − 1)·L` (§12a).
        let age_at = (epoch - 1) * l;
        // Only the entries that change are written, so the rest stay shared.
        let aged: Vec<OutPoint> = self
            .stakes
            .iter()
            .filter(|(_, s)| {
                s.state == stake_state::WAITING
                    && u64::from(s.created) <= b
                    && age_at >= u64::from(s.created).saturating_add(params.stake_age)
            })
            .map(|(o, _)| *o)
            .collect();
        for outpoint in &aged {
            if let Some(s) = self.stakes.get_mut(outpoint) {
                s.state = stake_state::QUEUED;
            }
        }
        let mut queue: Vec<(u32, OutPoint)> = self
            .stakes
            .iter()
            .filter(|(_, s)| s.state == stake_state::QUEUED)
            .map(|(o, s)| (s.created, *o))
            .collect();
        queue.sort_unstable();
        let unlimited = !self.ever_on();
        // ADR 0078: once a return has waited `move_wait_epochs`, returns get
        // half of this epoch's churn ahead of the queue.
        let amounts = self.amounts_in(epoch);
        if !unlimited {
            let to_returns = self.guard_share(
                params,
                flag::DUE_RETURN,
                budget,
                self.return_credit,
                &amounts,
            );
            self.return_credit = self.return_credit.saturating_add(to_returns);
            self.activation_credit = self.activation_credit.saturating_add(budget - to_returns);
        }
        let mut empty = true;
        for (_, outpoint) in queue {
            let amount = self.stakes[&outpoint].amount;
            if !unlimited {
                if amount > self.activation_credit {
                    empty = false;
                    break;
                }
                self.activation_credit -= amount;
            }
            let key = self.stakes[&outpoint].key;
            if let Some(s) = self.stakes.get_mut(&outpoint) {
                s.state = stake_state::ACTIVE;
                s.activation_epoch = epoch + ffg.activation_delay;
            }
            self.register(key);
        }
        // ADR 0078: what the queue leaves, once it is empty, is the
        // returns' credit; only returns spend it, so it never adds to a
        // burst of activations.
        if empty && !unlimited {
            self.return_credit = self.return_credit.saturating_add(self.activation_credit);
            self.activation_credit = 0;
        }
        // Returns from dormancy, from their own credit (§2), longest
        // waiting first, stopping at the first that doesn't fit.
        let mut waiting = false;
        for (i, amount) in self.move_order(flag::DUE_RETURN, &amounts) {
            if !unlimited {
                if amount > self.return_credit {
                    waiting = true;
                    break;
                }
                self.return_credit -= amount;
            }
            self.validators[i].flags &= !(flag::DORMANT | flag::DUE_RETURN);
        }
        // Capped at one epoch's churn only when nothing waits on it, so a
        // return larger than that still builds up enough (review H1).
        if !waiting && !unlimited {
            self.return_credit = self.return_credit.min(budget);
        }
    }

    /// The validators due for a move (`due`: going dormant or returning),
    /// burned ones left out (they are leaving, review L4), in the order the
    /// walk takes them: longest waiting first, then by index (ADR 0078), so
    /// validators that keep becoming due can't spend a long waiter's credit
    /// before it every epoch. With each one's amount in the epoch.
    fn move_order(&self, due: u8, amounts: &[u64]) -> Vec<(usize, u64)> {
        let mut order: Vec<(usize, u64)> = self
            .validators
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                v.flags & due != 0
                    && (due != flag::DUE_DORMANT || v.flags & flag::DORMANT == 0)
                    && !self.banned.contains(&v.key)
            })
            .map(|(i, _)| (i, amounts.get(i).copied().unwrap_or(0)))
            .collect();
        order.sort_by_key(|&(i, _)| (std::cmp::Reverse(self.validators[i].wait), i));
        order
    }

    /// The guard's share of this epoch's churn for a move (ADR 0078): once
    /// a validator due for it has waited `move_wait_epochs`, half the
    /// churn (rounded down), but no more than the validators due still need
    /// beyond the move's credit, so exits or activations slow only as much
    /// as the waiting moves need.
    fn guard_share(
        &self,
        params: &Params,
        due: u8,
        budget: u64,
        credit: u64,
        amounts: &[u64],
    ) -> u64 {
        if !self.waited_long(params, due) {
            return 0;
        }
        let need = self
            .move_order(due, amounts)
            .iter()
            .fold(0u64, |sum, (_, amount)| sum.saturating_add(*amount));
        (budget / 2).min(need.saturating_sub(credit))
    }

    /// Whether a validator not burned has waited `move_wait_epochs` with
    /// `due` (ADR 0078's guard).
    fn waited_long(&self, params: &Params, due: u8) -> bool {
        self.validators.iter().any(|v| {
            v.flags & due != 0
                && u64::from(v.wait) >= params.ffg.move_wait_epochs
                && !self.banned.contains(&v.key)
        })
    }

    fn exits_and_dormancy(&mut self, params: &Params, epoch: u64, b: u64, budget: u64) {
        let ffg = &params.ffg;
        let fixed: Vec<OutPoint> = self
            .stakes
            .iter()
            .filter(|(_, s)| s.state == stake_state::SPENT && u64::from(s.spent_at) <= b)
            .map(|(o, _)| *o)
            .collect();
        for outpoint in &fixed {
            let Some(s) = self.stakes.get_mut(outpoint) else {
                continue;
            };
            if s.activation_epoch == UNSET {
                // Never activated: withdrawable once its spend is fixed.
                s.state = stake_state::EXITING;
                s.exit_epoch = epoch;
                s.withdrawable_epoch = epoch;
            } else {
                s.state = stake_state::EXIT_QUEUED;
            }
        }
        let mut queue: Vec<(u32, OutPoint)> = self
            .stakes
            .iter()
            .filter(|(_, s)| s.state == stake_state::EXIT_QUEUED)
            .map(|(o, s)| (s.spent_at, *o))
            .collect();
        queue.sort_unstable();
        // ADR 0078: once a validator has waited `move_wait_epochs` to go
        // dormant, dormancy gets half of this epoch's churn ahead of the
        // queue.
        let amounts = self.amounts_in(epoch);
        let to_dormancy = self.guard_share(
            params,
            flag::DUE_DORMANT,
            budget,
            self.dormancy_credit,
            &amounts,
        );
        self.dormancy_credit = self.dormancy_credit.saturating_add(to_dormancy);
        self.exit_credit = self.exit_credit.saturating_add(budget - to_dormancy);
        let mut empty = true;
        for (_, outpoint) in queue {
            let amount = self.stakes[&outpoint].amount;
            if amount > self.exit_credit {
                empty = false;
                break;
            }
            self.exit_credit -= amount;
            if let Some(s) = self.stakes.get_mut(&outpoint) {
                s.state = stake_state::EXITING;
                s.exit_epoch = epoch + 1;
                s.withdrawable_epoch = s.exit_epoch + ffg.withdrawal_delay;
            }
        }
        // ADR 0078: what the queue leaves, once it is empty, is dormancy's
        // credit; only dormancy spends it, so it never adds to a burst of
        // exits.
        if empty {
            self.dormancy_credit = self.dormancy_credit.saturating_add(self.exit_credit);
            self.exit_credit = 0;
        }
        // Validators going dormant, from their own credit (§2), longest
        // waiting first, stopping at the first that doesn't fit.
        let mut waiting = false;
        for (i, amount) in self.move_order(flag::DUE_DORMANT, &amounts) {
            if amount > self.dormancy_credit {
                waiting = true;
                break;
            }
            self.dormancy_credit -= amount;
            let v = &mut self.validators[i];
            v.flags = (v.flags | flag::DORMANT) & !flag::DUE_DORMANT;
        }
        // Capped at one epoch's churn only when nothing waits on it (§2,
        // review H1).
        if !waiting {
            self.dormancy_credit = self.dormancy_credit.min(budget);
        }
        // Unbonding outputs whose spend's stakes have all exited: the
        // largest of their withdrawable epochs (§2, review M4).
        let mut by_spend: BTreeMap<Hash256, Option<u64>> = BTreeMap::new();
        for s in self.stakes.values() {
            if s.spend_txid == Hash256::ZERO {
                continue;
            }
            let slot = by_spend.entry(s.spend_txid).or_insert(Some(0));
            *slot = match (*slot, s.state == stake_state::EXITING) {
                (Some(max), true) => Some(max.max(s.withdrawable_epoch)),
                _ => None,
            };
        }
        let set: Vec<(OutPoint, u64)> = self
            .unbonding
            .iter()
            .filter(|(_, u)| u.withdrawable_epoch == UNSET)
            .filter_map(|(o, u)| match by_spend.get(&u.spend_txid) {
                Some(Some(max)) => Some((*o, *max)),
                _ => None,
            })
            .collect();
        for (outpoint, max) in set {
            if let Some(u) = self.unbonding.get_mut(&outpoint) {
                u.withdrawable_epoch = max;
            }
        }
    }

    /// Gives `key` an index if it has none (§2: assigned at first
    /// activation, never changed).
    fn register(&mut self, key: FfgKey) {
        if self.index.contains_key(&key) {
            return;
        }
        // Far fewer validators than 2^32: each needs at least min_stake.
        let i = self.validators.len() as u32;
        self.validators.push_back(Validator {
            key,
            score: 0,
            flags: 0,
            dormant_count: 0,
            wait: 0,
        });
        self.index.insert(key, i);
    }

    // ---- The commitment (§14). ----

    /// `Tagged("KSTD/ffg-state/v1", head | validators:32 | stakes:32 |
    /// unbonding:32 | proven:32 | banned:32)`: what the stake root's `ffg`
    /// field commits.
    pub fn commitment(&self) -> Hash256 {
        FfgChunks::commitment(&self.head(), &self.chunk_lists())
    }

    /// The five lists as the commitment commits them, each in chunks
    /// (ADR 0082).
    pub fn chunk_lists(&self) -> FfgChunks {
        FfgChunks {
            validators: ChunkedList::of(
                VALIDATORS_TAGS,
                self.validators
                    .iter()
                    .map(|v| ValidatorCodec(*v).to_bytes()),
            ),
            stakes: ChunkedList::of(
                STAKES_TAGS,
                self.stakes
                    .iter()
                    .map(|(o, s)| StakeCodec(*o, *s).to_bytes()),
            ),
            unbonding: ChunkedList::of(
                UNBONDING_TAGS,
                self.unbonding
                    .iter()
                    .map(|(o, u)| UnbondingCodec(*o, *u).to_bytes()),
            ),
            proven: ChunkedList::of(
                PROVEN_TAGS,
                self.proven
                    .iter()
                    .map(|(k, u)| ProvenCodec(*k, *u).to_bytes()),
            ),
            banned: ChunkedList::of(BANNED_TAGS, self.banned.iter()),
        }
    }
}

/// The finality state's five lists as its commitment commits them (§14):
/// each a count and chunk hashes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FfgChunks {
    pub validators: ChunkedList,
    pub stakes: ChunkedList,
    pub unbonding: ChunkedList,
    pub proven: ChunkedList,
    pub banned: ChunkedList,
}

impl FfgChunks {
    /// The commitment of a state with `head` and these lists.
    pub fn commitment(head: &FfgHead, lists: &FfgChunks) -> Hash256 {
        let mut buf = head.to_bytes();
        for part in [
            lists.validators.hash(VALIDATORS_TAGS),
            lists.stakes.hash(STAKES_TAGS),
            lists.unbonding.hash(UNBONDING_TAGS),
            lists.proven.hash(PROVEN_TAGS),
            lists.banned.hash(BANNED_TAGS),
        ] {
            part.encode(&mut buf);
        }
        Hash256::tagged(TAG_STATE, &buf)
    }
}

impl Encode for FfgChunks {
    fn encode(&self, out: &mut Vec<u8>) {
        self.validators.encode(out);
        self.stakes.encode(out);
        self.unbonding.encode(out);
        self.proven.encode(out);
        self.banned.encode(out);
    }
}

impl Decode for FfgChunks {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(FfgChunks {
            validators: ChunkedList::decode(r)?,
            stakes: ChunkedList::decode(r)?,
            unbonding: ChunkedList::decode(r)?,
            proven: ChunkedList::decode(r)?,
            banned: ChunkedList::decode(r)?,
        })
    }
}

// ---- The state in parts, for `StakeSet` pages (§14). ----

/// The state's fields other than its five lists: what every `StakeSet`
/// page carries alongside its slice of the lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FfgHead {
    pub on: bool,
    pub hysteresis: u8,
    pub first_on: Option<u64>,
    pub previous_justified: Checkpoint,
    pub current_justified: Checkpoint,
    pub justification_bits: u8,
    pub finalized: Checkpoint,
    pub burned: u64,
    pub activation_credit: u64,
    pub exit_credit: u64,
    pub return_credit: u64,
    pub dormancy_credit: u64,
    pub frontier: u32,
    pub previous_epoch_frontier: u32,
    pub current_epoch_frontier: u32,
}

impl Default for FfgHead {
    fn default() -> Self {
        FfgState::genesis().head()
    }
}

impl Encode for FfgHead {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.on));
        out.push(self.hysteresis);
        encode_first_on(self.first_on, out);
        self.previous_justified.encode(out);
        self.current_justified.encode(out);
        out.push(self.justification_bits);
        self.finalized.encode(out);
        self.burned.encode(out);
        self.activation_credit.encode(out);
        self.exit_credit.encode(out);
        self.return_credit.encode(out);
        self.dormancy_credit.encode(out);
        self.frontier.encode(out);
        self.previous_epoch_frontier.encode(out);
        self.current_epoch_frontier.encode(out);
    }
}

impl Decode for FfgHead {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let flag = |b: u8| match b {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("flag")),
        };
        Ok(FfgHead {
            on: flag(r.u8()?)?,
            hysteresis: r.u8()?,
            first_on: decode_first_on(r)?,
            previous_justified: Checkpoint::decode(r)?,
            current_justified: Checkpoint::decode(r)?,
            justification_bits: r.u8()?,
            finalized: Checkpoint::decode(r)?,
            burned: r.u64()?,
            activation_credit: r.u64()?,
            exit_credit: r.u64()?,
            return_credit: r.u64()?,
            dormancy_credit: r.u64()?,
            frontier: r.u32()?,
            previous_epoch_frontier: r.u32()?,
            current_epoch_frontier: r.u32()?,
        })
    }
}

/// The five lists of a state, in their committed order (§14).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FfgLists {
    pub validators: Vec<ValidatorCodec>,
    pub stakes: Vec<StakeCodec>,
    pub unbonding: Vec<UnbondingCodec>,
    pub proven: Vec<ProvenCodec>,
    pub banned: Vec<FfgKey>,
}

impl FfgState {
    /// The fields other than the lists.
    pub fn head(&self) -> FfgHead {
        FfgHead {
            on: self.on,
            hysteresis: self.hysteresis,
            first_on: self.first_on,
            previous_justified: self.previous_justified,
            current_justified: self.current_justified,
            justification_bits: self.justification_bits,
            finalized: self.finalized,
            burned: self.burned,
            activation_credit: self.activation_credit,
            exit_credit: self.exit_credit,
            return_credit: self.return_credit,
            dormancy_credit: self.dormancy_credit,
            frontier: self.frontier,
            previous_epoch_frontier: self.previous_epoch_frontier,
            current_epoch_frontier: self.current_epoch_frontier,
        }
    }

    /// The five lists, in their committed order.
    pub fn lists(&self) -> FfgLists {
        FfgLists {
            validators: self.validators.iter().map(|v| ValidatorCodec(*v)).collect(),
            stakes: self
                .stakes
                .iter()
                .map(|(o, s)| StakeCodec(*o, *s))
                .collect(),
            unbonding: self
                .unbonding
                .iter()
                .map(|(o, u)| UnbondingCodec(*o, *u))
                .collect(),
            proven: self
                .proven
                .iter()
                .map(|(k, u)| ProvenCodec(*k, *u))
                .collect(),
            banned: self.banned.iter().copied().collect(),
        }
    }

    /// A state from its parts, as a light client assembles it from
    /// `StakeSet` pages. `None` unless the keyed lists are strictly
    /// ascending and no validator key repeats. Nothing else is checked (a
    /// stake's key need not be a validator's, say): the result must not be
    /// used until its commitment matches a proven root (review L4).
    pub fn from_parts(head: FfgHead, lists: FfgLists) -> Option<FfgState> {
        fn ascending<T: Ord>(items: impl Iterator<Item = T>) -> bool {
            let mut last: Option<T> = None;
            for item in items {
                if last.as_ref().is_some_and(|l| *l >= item) {
                    return false;
                }
                last = Some(item);
            }
            true
        }
        if !ascending(lists.stakes.iter().map(|s| s.0))
            || !ascending(lists.unbonding.iter().map(|u| u.0))
            || !ascending(lists.proven.iter().map(|p| p.0))
            || !ascending(lists.banned.iter())
        {
            return None;
        }
        let mut index = OrdMap::new();
        for (i, v) in lists.validators.iter().enumerate() {
            if index.insert(v.0.key, u32::try_from(i).ok()?).is_some() {
                return None;
            }
        }
        Some(FfgState {
            on: head.on,
            hysteresis: head.hysteresis,
            first_on: head.first_on,
            previous_justified: head.previous_justified,
            current_justified: head.current_justified,
            justification_bits: head.justification_bits,
            finalized: head.finalized,
            burned: head.burned,
            activation_credit: head.activation_credit,
            exit_credit: head.exit_credit,
            return_credit: head.return_credit,
            dormancy_credit: head.dormancy_credit,
            frontier: head.frontier,
            previous_epoch_frontier: head.previous_epoch_frontier,
            current_epoch_frontier: head.current_epoch_frontier,
            validators: lists.validators.into_iter().map(|v| v.0).collect(),
            stakes: lists.stakes.into_iter().map(|s| (s.0, s.1)).collect(),
            unbonding: lists.unbonding.into_iter().map(|u| (u.0, u.1)).collect(),
            proven: lists.proven.into_iter().map(|p| (p.0, p.1)).collect(),
            banned: lists.banned.into_iter().collect(),
            index,
        })
    }
}

/// `first_on` as the commitment writes it (§14, ADR 0109): `0` while
/// finality has never switched on, else `1 | epoch:u64`. A state where it
/// never has encodes exactly as the old `ever_on:u8` false did, so
/// genesis, and every chain before finality's first switch-on, keeps its
/// roots.
fn encode_first_on(first_on: Option<u64>, out: &mut Vec<u8>) {
    match first_on {
        None => out.push(0),
        Some(epoch) => {
            out.push(1);
            epoch.encode(out);
        }
    }
}

fn decode_first_on(r: &mut Reader<'_>) -> Result<Option<u64>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(r.u64()?)),
        _ => Err(DecodeError::Invalid("flag")),
    }
}

// ---- Storage encoding (not consensus: the node's own record). ----

impl Encode for FfgState {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.on));
        out.push(self.hysteresis);
        encode_first_on(self.first_on, out);
        self.previous_justified.encode(out);
        self.current_justified.encode(out);
        out.push(self.justification_bits);
        self.finalized.encode(out);
        self.burned.encode(out);
        self.activation_credit.encode(out);
        self.exit_credit.encode(out);
        self.return_credit.encode(out);
        self.dormancy_credit.encode(out);
        self.frontier.encode(out);
        self.previous_epoch_frontier.encode(out);
        self.current_epoch_frontier.encode(out);
        let validators: Vec<ValidatorCodec> =
            self.validators.iter().map(|v| ValidatorCodec(*v)).collect();
        write_vec(out, &validators);
        let stakes: Vec<StakeCodec> = self
            .stakes
            .iter()
            .map(|(o, s)| StakeCodec(*o, *s))
            .collect();
        write_vec(out, &stakes);
        let unbonding: Vec<UnbondingCodec> = self
            .unbonding
            .iter()
            .map(|(o, u)| UnbondingCodec(*o, *u))
            .collect();
        write_vec(out, &unbonding);
        let proven: Vec<ProvenCodec> = self
            .proven
            .iter()
            .map(|(k, u)| ProvenCodec(*k, *u))
            .collect();
        write_vec(out, &proven);
        let banned: Vec<[u8; 48]> = self.banned.iter().copied().collect();
        write_vec(out, &banned);
    }
}

/// Far above any real registry; the node reads only what it wrote.
const MAX_ENTRIES: usize = 50_000_000;

impl Decode for FfgState {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let flag = |b: u8| match b {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("flag")),
        };
        let on = flag(r.u8()?)?;
        let hysteresis = r.u8()?;
        let first_on = decode_first_on(r)?;
        let previous_justified = Checkpoint::decode(r)?;
        let current_justified = Checkpoint::decode(r)?;
        let justification_bits = r.u8()?;
        let finalized = Checkpoint::decode(r)?;
        let burned = r.u64()?;
        let activation_credit = r.u64()?;
        let exit_credit = r.u64()?;
        let return_credit = r.u64()?;
        let dormancy_credit = r.u64()?;
        let frontier = r.u32()?;
        let previous_epoch_frontier = r.u32()?;
        let current_epoch_frontier = r.u32()?;
        let validators: Vector<Validator> = r
            .vec::<ValidatorCodec>(MAX_ENTRIES)?
            .into_iter()
            .map(|v| v.0)
            .collect();
        let stakes = r
            .vec::<StakeCodec>(MAX_ENTRIES)?
            .into_iter()
            .map(|s| (s.0, s.1))
            .collect();
        let unbonding = r
            .vec::<UnbondingCodec>(MAX_ENTRIES)?
            .into_iter()
            .map(|u| (u.0, u.1))
            .collect();
        let proven = r
            .vec::<ProvenCodec>(MAX_ENTRIES)?
            .into_iter()
            .map(|p| (p.0, p.1))
            .collect();
        let banned = r.vec::<[u8; 48]>(MAX_ENTRIES)?.into_iter().collect();
        let index = validators
            .iter()
            .enumerate()
            .map(|(i, v)| (v.key, i as u32))
            .collect();
        Ok(FfgState {
            on,
            hysteresis,
            first_on,
            previous_justified,
            current_justified,
            justification_bits,
            finalized,
            burned,
            activation_credit,
            exit_credit,
            return_credit,
            dormancy_credit,
            frontier,
            previous_epoch_frontier,
            current_epoch_frontier,
            validators,
            stakes,
            unbonding,
            proven,
            banned,
            index,
        })
    }
}

/// A validator as stored and as `StakeSet` pages carry it (§14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidatorCodec(pub Validator);
impl Encode for ValidatorCodec {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.key.encode(out);
        self.0.score.encode(out);
        out.push(self.0.flags);
        out.push(self.0.dormant_count);
        out.push(self.0.wait);
    }
}
impl Decode for ValidatorCodec {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ValidatorCodec(Validator {
            key: r.array()?,
            score: r.u64()?,
            flags: r.u8()?,
            dormant_count: r.u8()?,
            wait: r.u8()?,
        }))
    }
}

/// A stake entry and its outpoint, as stored and as `StakeSet` pages
/// carry it (§14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakeCodec(pub OutPoint, pub StakeEntry);
impl Encode for StakeCodec {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        let s = &self.1;
        s.key.encode(out);
        s.amount.encode(out);
        out.push(s.state);
        s.created.encode(out);
        s.spent_at.encode(out);
        s.spend_txid.encode(out);
        s.activation_epoch.encode(out);
        s.exit_epoch.encode(out);
        s.withdrawable_epoch.encode(out);
    }
}
impl Decode for StakeCodec {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(StakeCodec(
            OutPoint::decode(r)?,
            StakeEntry {
                key: r.array()?,
                amount: r.u64()?,
                state: r.u8()?,
                created: r.u32()?,
                spent_at: r.u32()?,
                spend_txid: Hash256::decode(r)?,
                activation_epoch: r.u64()?,
                exit_epoch: r.u64()?,
                withdrawable_epoch: r.u64()?,
            },
        ))
    }
}

/// An Unbonding entry and its outpoint, as stored and as `StakeSet` pages
/// carry it (§14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnbondingCodec(pub OutPoint, pub UnbondingEntry);
impl Encode for UnbondingCodec {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.key.encode(out);
        self.1.spend_txid.encode(out);
        self.1.amount.encode(out);
        self.1.withdrawable_epoch.encode(out);
    }
}
impl Decode for UnbondingCodec {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(UnbondingCodec(
            OutPoint::decode(r)?,
            UnbondingEntry {
                key: r.array()?,
                spend_txid: Hash256::decode(r)?,
                amount: r.u64()?,
                withdrawable_epoch: r.u64()?,
            },
        ))
    }
}

/// A proven key and its uses, as stored and as `StakeSet` pages carry it
/// (§14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvenCodec(pub FfgKey, pub u32);
impl Encode for ProvenCodec {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
    }
}
impl Decode for ProvenCodec {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ProvenCodec(r.array()?, r.u32()?))
    }
}

/// The VoteData an honest validator of `committee` signs at its slot
/// (§4): its chain's checkpoint as target and the justified checkpoint as
/// source.
pub fn honest_vote(
    params: &Params,
    state: &FfgState,
    epoch: u64,
    committee: u32,
    chain: &impl Ancestors,
) -> Option<VoteData> {
    Some(VoteData {
        slot_height: FfgState::slot_height(params, epoch, committee),
        source_epoch: state.current_justified.epoch,
        source_hash: state.current_justified.hash,
        target_epoch: epoch,
        target_hash: chain.hash_at(epoch * params.ffg.checkpoint_interval)?,
    })
}

/// Bits with exactly `members` set, for a committee of `size`.
pub fn bits_for(size: usize, members: &[usize]) -> Vec<u8> {
    let mut bits = vec![0u8; size.div_ceil(8)];
    for &i in members {
        bits[i / 8] |= 1 << (i % 8);
    }
    bits
}

#[cfg(test)]
mod tests {

    /// The per-block clone the node makes (`finality.md` f3 review,
    /// "revisit for mainnet"), at registry sizes a mainnet could reach.
    /// `cargo test --release -p keystead-consensus --lib -- --ignored
    /// --nocapture measure_state_clone`.
    #[test]
    #[ignore = "benchmark"]
    fn measure_state_clone() {
        for n in [1_000u32, 10_000, 100_000] {
            let mut state = FfgState::genesis();
            for i in 0..n {
                let mut key = [0u8; 48];
                key[..4].copy_from_slice(&i.to_le_bytes());
                state.register(key);
                state.proven.insert(key, 0);
                let mut txid = [0u8; 32];
                txid[..4].copy_from_slice(&i.to_le_bytes());
                state.stakes.insert(
                    OutPoint {
                        txid: Hash256(txid),
                        vout: 0,
                    },
                    StakeEntry {
                        key,
                        amount: 10 * 100_000_000,
                        state: 0,
                        created: 1,
                        spent_at: u32::MAX,
                        spend_txid: Hash256::ZERO,
                        activation_epoch: 1,
                        exit_epoch: u64::MAX,
                        withdrawable_epoch: u64::MAX,
                    },
                );
            }
            let rounds = 20u32;
            let start = std::time::Instant::now();
            for _ in 0..rounds {
                std::hint::black_box(state.clone());
            }
            println!(
                "{n} validators and stakes: clone {:?}, encoded {} bytes",
                start.elapsed() / rounds,
                state.to_bytes().len()
            );
        }
    }
    use super::*;
    use crate::bls::sign;
    use crate::Network;
    use blst::min_pk::SecretKey;

    /// A chain whose block at height `h` hashes to `H(h)`, and whose draw
    /// seeds are their own (ADR 0114: never the id).
    struct Line;
    impl Ancestors for Line {
        fn hash_at(&self, height: u64) -> Option<Hash256> {
            Some(Hash256::sha256(&height.to_le_bytes()))
        }
        fn seed_at(&self, height: u64) -> Option<crate::vote::DrawSeed> {
            Some(crate::vote::DrawSeed::from_stored(Hash256::tagged(
                "test/seed",
                &height.to_le_bytes(),
            )))
        }
    }

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn secret(n: u8) -> SecretKey {
        sign::key_from(&[n; 32]).unwrap()
    }

    fn outpoint(n: u8) -> OutPoint {
        OutPoint {
            txid: Hash256([n; 32]),
            vout: 0,
        }
    }

    fn create(state: &mut FfgState, height: u64, stakes: &[(u8, u64)]) -> BodyUndo {
        let events: Vec<BodyEvent> = stakes
            .iter()
            .map(|&(n, kstd)| BodyEvent::StakeCreated {
                outpoint: outpoint(n),
                key: sign::public(&secret(n)),
                amount: Amount::from_units(kstd * keystead_common::COIN),
            })
            .collect();
        state.apply_body(params(), height, &events).unwrap()
    }

    /// Every committee of `epoch` signs the honest vote (those of `signers`
    /// on it), included in the first block after the next transition.
    fn everyone_votes(state: &mut FfgState, epoch: u64, signers: &[u8]) {
        everyone_votes_with(params(), state, epoch, signers);
    }

    fn everyone_votes_with(p: &Params, state: &mut FfgState, epoch: u64, signers: &[u8]) {
        let Some(seed) = FfgState::seed(p, epoch, &Line) else {
            return;
        };
        let all = state.committees(p, epoch, &seed);
        let height = (epoch + 1) * p.ffg.checkpoint_interval + 1;
        for (j, committee) in all.iter().enumerate() {
            let mut data = honest_vote(p, state, epoch, j as u32, &Line).unwrap();
            // Signed during `epoch`: its source was then the current
            // justified checkpoint, which the transition moved to previous.
            data.source_epoch = state.previous_justified.epoch;
            data.source_hash = state.previous_justified.hash;
            let root = p.ffg_root("vote", &data.to_bytes());
            let mut members = Vec::new();
            let mut sigs = Vec::new();
            for (pos, &v) in committee.iter().enumerate() {
                let key = state.validators[v as usize].key;
                if let Some(&n) = signers.iter().find(|&&n| sign::public(&secret(n)) == key) {
                    members.push(pos);
                    sigs.push(sign::sign(&secret(n), &root));
                }
            }
            if members.is_empty() {
                continue;
            }
            let attestation = Attestation {
                committee: j as u32,
                data,
                bits: bits_for(committee.len(), &members),
                sig: sign::aggregate(&sigs).unwrap(),
            };
            let cached = all.clone();
            state
                .apply_attestation(
                    p,
                    height,
                    &attestation,
                    &Line,
                    &|e, j| (e == epoch).then(|| cached[j as usize].clone()),
                    true,
                )
                .unwrap();
        }
    }

    /// Runs transitions `from..=to`, everyone in `signers` voting each
    /// epoch.
    fn run(state: &mut FfgState, from: u64, to: u64, signers: &[u8]) -> Option<u64> {
        let mut first_on = None;
        for epoch in from..=to {
            state.transition(params(), epoch, &Line);
            if state.on && first_on.is_none() {
                first_on = Some(epoch);
            }
            everyone_votes(state, epoch - 1, signers);
        }
        first_on
    }

    /// §7: at a block's snapshot point in epoch `E`, a stake's vote is
    /// unpaid only when finality is on, its validator was active (and not
    /// dormant) in `E − 2`, and its vote for `E − 2` wasn't counted.
    #[test]
    fn a_vote_is_unpaid_only_for_a_missed_finality_vote() {
        let l = params().ffg.checkpoint_interval;
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        assert!(!state.vote_unpaid(params(), 3 * l + 1, &outpoint(4)), "off");
        run(&mut state, 1, 10, &[1, 2, 3, 4]);
        assert!(state.on);
        // Stake 4 misses its votes for epochs 10 and 11.
        run(&mut state, 11, 12, &[1, 2, 3]);
        let height = 12 * l + 1;
        assert!(state.vote_unpaid(params(), height, &outpoint(4)));
        assert!(!state.vote_unpaid(params(), height, &outpoint(1)));
        assert!(
            !state.vote_unpaid(params(), height, &outpoint(9)),
            "no stake"
        );
        // Epoch 11's blocks read epoch 9, which it voted for.
        let mut back = FfgState::genesis();
        create(&mut back, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        run(&mut back, 1, 10, &[1, 2, 3, 4]);
        run(&mut back, 11, 11, &[1, 2, 3]);
        assert!(!back.vote_unpaid(params(), 11 * l + 1, &outpoint(4)));
    }

    #[test]
    fn effective_weight_falls_with_the_score_and_never_sticks() {
        assert_eq!(effective_weight(1_000, 0, 16), 1_000);
        assert_eq!(effective_weight(1_000, 16, 16), 500);
        assert_eq!(effective_weight(1_000, 48, 16), 250);
        // No overflow at the extremes: u128 inside.
        assert_eq!(effective_weight(u64::MAX, u64::MAX, 4_096), 4_095);
    }

    #[test]
    fn the_shuffle_is_a_permutation() {
        for n in [1u64, 2, 3, 7, 100, 257] {
            let seed = Hash256::sha256(&n.to_le_bytes());
            let mut seen: Vec<u64> = (0..n).map(|i| shuffled_index(i, n, &seed)).collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..n).collect::<Vec<_>>());
        }
    }

    /// The whole life on regtest: stakes wait for fixed history and their
    /// age, activate all at once before finality first switches on, the
    /// bars hold for `hysteresis` epochs, finality switches on, every
    /// validator sits on exactly one committee, and with everyone voting
    /// checkpoints are justified and then finalised.
    #[test]
    fn stakes_activate_finality_switches_on_and_finalises() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        assert_eq!(state.proven.len(), 4);
        let mut first_on = None;
        for epoch in 1..=20u64 {
            state.transition(p, epoch, &Line);
            if state.on && first_on.is_none() {
                first_on = Some(epoch);
            }
            if state.on {
                // Everyone active is on exactly one committee.
                let e = epoch - 1;
                let seed = FfgState::seed(p, e, &Line).unwrap();
                let mut seated: Vec<u32> = state
                    .committees(p, e, &seed)
                    .into_iter()
                    .flatten()
                    .collect();
                seated.sort_unstable();
                assert_eq!(seated, state.active_validators(e));
            }
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3, 4]);
        }
        // Eligible at E = 6 ((E − 1)·L ≥ 1 + stake_age, and below the
        // bootstrap boundary), active from E + activation_delay = 7.
        assert!(state.stakes.values().all(|s| s.activation_epoch == 7));
        assert_eq!(state.validators.len(), 4);
        // Bars met from 7; on after `hysteresis` epoch starts.
        assert_eq!(first_on, Some(7 + p.ffg.hysteresis - 1));
        assert_eq!(state.first_on, first_on);
        assert!(state.finalized.epoch > 0, "{:?}", state.finalized);
        assert!(state.current_justified.epoch >= state.finalized.epoch);
        assert_eq!(state.finalized.frontier, 0);
        assert_eq!(
            state.finalized.hash,
            Line.hash_at(state.finalized.epoch * l).unwrap()
        );
        // Everyone voted: no score, nobody dormant.
        assert!(state
            .validators
            .iter()
            .all(|v| v.score == 0 && v.flags & flag::DORMANT == 0));
    }

    /// With one of four voting, nothing is justified while the silent
    /// ones still count; they go dormant from the exit credit (F1), then
    /// the one voter is all the weight that counts and finality resumes;
    /// voting again brings them back.
    #[test]
    fn silence_justifies_nothing_until_the_silent_go_dormant() {
        let p = params();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        let dormant = |s: &FfgState| {
            s.validators
                .iter()
                .filter(|v| v.flags & flag::DORMANT != 0)
                .count()
        };
        for epoch in 1..=30u64 {
            state.transition(p, epoch, &Line);
            if state.current_justified.epoch > 0 {
                // Justified only by a vote counted once the others were out.
                assert_eq!(dormant(&state), 3, "epoch {epoch}");
            }
            everyone_votes(&mut state, epoch - 1, &[1]);
        }
        assert!(state.on);
        assert_eq!(dormant(&state), 3);
        assert!(state.finalized.epoch > 0);
        // They come back by voting.
        run(&mut state, 31, 40, &[1, 2, 3, 4]);
        assert_eq!(dormant(&state), 0);
        assert!(state.finalized.epoch > 30);
    }

    /// The per-key breakdown (`getfinalityinfo`'s keys) adds up to the
    /// signing weights exactly, through silence, the leak, dormancy and
    /// return, at every point of an epoch; only the keys that voted show a
    /// vote; and a dormant key's vote shows as voted, not counted.
    #[test]
    fn the_per_key_breakdown_adds_up_to_the_signing_weights() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 20), (3, 30), (4, 40)]);
        // The tip anywhere in `epoch`, just transitioned to: the votes for
        // `epoch - 1` count as the previous epoch's.
        let check = |s: &FfgState, epoch: u64, voters: &[u8]| {
            for tip in [epoch * l, epoch * l + l / 2, epoch * l + l - 1] {
                let totals = s.signing_weights(p, tip);
                let keys = s.signing_by_key(p, tip);
                for (slot, &(_, attesting, total)) in totals.iter().enumerate() {
                    let sum: u128 = keys.iter().map(|k| u128::from(k.weight[slot])).sum();
                    let signed: u128 = keys
                        .iter()
                        .filter(|k| k.counted[slot])
                        .map(|k| u128::from(k.weight[slot]))
                        .sum();
                    assert_eq!((signed, sum), (attesting, total), "tip {tip} slot {slot}");
                }
                for k in &keys {
                    if k.voted[0] {
                        assert!(
                            voters.iter().any(|&n| sign::public(&secret(n)) == k.key),
                            "only voters sign"
                        );
                    }
                    assert!(!k.dormant || k.weight == [0, 0], "a dormant key counts 0");
                }
            }
        };
        // Epoch 0: no previous epoch, so nothing voted or counted there.
        check(&state, 0, &[]);
        assert!(state.signing_by_key(p, 0).iter().all(|k| !k.voted[0]));
        // Only key 1 votes until the others go dormant.
        let mut leaked = false;
        for epoch in 1..=30u64 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1]);
            check(&state, epoch, &[1]);
            leaked |= state.validators.iter().any(|v| v.score > 0);
        }
        assert!(leaked, "the silent keys' scores rose (the leak path)");
        let key = |n: u8| sign::public(&secret(n));
        let dormant_now = |s: &FfgState, n: u8| {
            s.validators
                .iter()
                .any(|v| v.key == key(n) && v.flags & flag::DORMANT != 0)
        };
        assert!(dormant_now(&state, 2) && dormant_now(&state, 4));
        // Keys 2 and 3 vote again; key 4 never does. While 2 is still
        // dormant its vote is included but not counted.
        let mut seen_voted_not_counted = false;
        for epoch in 31..=40u64 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3]);
            check(&state, epoch, &[1, 2, 3]);
            seen_voted_not_counted |= state
                .signing_by_key(p, epoch * l)
                .iter()
                .any(|k| k.key == key(2) && k.dormant && k.voted[0] && !k.counted[0]);
        }
        assert!(
            seen_voted_not_counted,
            "a dormant key's vote: voted, not counted"
        );
        let keys = state.signing_by_key(p, 40 * l);
        assert_eq!(keys.len(), 4);
        for k in &keys {
            if k.key == key(4) {
                assert!(k.dormant && !k.voted[0] && !k.counted[0]);
            } else {
                assert!(k.counted[0] && !k.dormant && !k.banned, "{k:?}");
            }
        }
    }

    /// The inactivity leak (§6), with dormancy out of the way: half the
    /// weight voting can't justify, the silent half's scores rise once
    /// finality has been delayed past `min_epochs_to_inactivity_penalty`,
    /// their effective weight falls until the voters hold two-thirds, and
    /// finality resumes; the scores then recover.
    #[test]
    fn the_inactivity_leak_restores_finality() {
        let p: &'static Params = Box::leak(Box::new(Params {
            ffg: crate::params::FfgParams {
                dormant_epochs: u64::MAX,
                ..params().ffg
            },
            ..params().clone()
        }));
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        let mut stalled_at = None;
        for epoch in 1..=200u64 {
            state.transition(p, epoch, &Line);
            if state.on && state.current_justified.epoch == 0 {
                stalled_at = Some(epoch);
            }
            everyone_votes_with(p, &mut state, epoch - 1, &[1, 2]);
            if state.finalized.epoch > 0 {
                break;
            }
        }
        assert!(
            state.finalized.epoch > 0,
            "the leak never let finality resume"
        );
        let stalled = stalled_at.unwrap();
        // On from epoch 8; regtest's leak_base of 16 halves the silent
        // weight within a few epochs.
        assert!(stalled >= 10, "it stalled a while first: {stalled}");
        let silent: Vec<&Validator> = state.validators.iter().filter(|v| v.score > 0).collect();
        assert_eq!(silent.len(), 2);
        assert!(state
            .validators
            .iter()
            .all(|v| v.flags & flag::DORMANT == 0));
    }

    /// Votes included inside their own epoch (target `E`, source the
    /// current justified checkpoint) justify `E − 1` at the next
    /// transition (bit 0), and finalisation takes phase0's faster rules.
    #[test]
    fn votes_in_their_own_epoch_justify_the_last_epoch() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut state = FfgState::genesis();
        // Three validators: regtest's three committees seat one each, and the
        // two whose slots are inside the epoch hold exactly two-thirds.
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10)]);
        let mut gap_two = false;
        for epoch in 1..=20u64 {
            state.transition(p, epoch, &Line);
            if !state.on {
                continue;
            }
            if state.justification_bits & 1 == 1 && state.current_justified.epoch == epoch - 1 {
                // Rule 4: `old_cur` two epochs back, bits 0 and 1.
                gap_two |= state.finalized.epoch + 2 == epoch;
            }
            let seed = FfgState::seed(p, epoch, &Line).unwrap();
            let all = state.committees(p, epoch, &seed);
            for (j, committee) in all.iter().enumerate() {
                let data = honest_vote(p, &state, epoch, j as u32, &Line).unwrap();
                // Only the slots whose next block is still in this epoch.
                if data.slot_height + 1 >= (epoch + 1) * l || committee.is_empty() {
                    continue;
                }
                let root = p.ffg_root("vote", &data.to_bytes());
                let sigs: Vec<_> = committee
                    .iter()
                    .map(|&v| {
                        let n = (1..=3u8)
                            .find(|&n| sign::public(&secret(n)) == state.validators[v as usize].key)
                            .unwrap();
                        sign::sign(&secret(n), &root)
                    })
                    .collect();
                let attestation = Attestation {
                    committee: j as u32,
                    data,
                    bits: bits_for(committee.len(), &(0..committee.len()).collect::<Vec<_>>()),
                    sig: sign::aggregate(&sigs).unwrap(),
                };
                let cached = all.clone();
                state
                    .apply_attestation(
                        p,
                        data.slot_height + 1,
                        &attestation,
                        &Line,
                        &|e, j| (e == epoch).then(|| cached[j as usize].clone()),
                        true,
                    )
                    .unwrap();
            }
        }
        assert!(gap_two, "never finalised by rule 4");
        assert!(state.finalized.epoch > 0);
    }

    /// Review H1: a validator larger than two epochs of churn still goes
    /// dormant; the exit credit is not capped while it waits.
    #[test]
    fn a_large_validator_still_goes_dormant() {
        let p: &'static Params = Box::leak(Box::new(Params {
            ffg: crate::params::FfgParams {
                churn_bp: 0,
                churn_min: Amount::from_units(10 * keystead_common::COIN),
                ..params().ffg
            },
            ..params().clone()
        }));
        let mut state = FfgState::genesis();
        // Validator 4 holds 100 KSTD, ten epochs of churn.
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 100)]);
        let mut dormant_at = None;
        for epoch in 1..=60u64 {
            state.transition(p, epoch, &Line);
            everyone_votes_with(p, &mut state, epoch - 1, &[1, 2, 3]);
            let big = state.index_of(&sign::public(&secret(4)));
            if dormant_at.is_none()
                && big.is_some_and(|i| state.validators[i as usize].flags & flag::DORMANT != 0)
            {
                dormant_at = Some(epoch);
            }
        }
        assert!(dormant_at.is_some(), "it never went dormant");
    }

    /// Regtest with one 10 KSTD stake of churn an epoch (ADR 0078's tests).
    fn one_stake_churn() -> &'static Params {
        Box::leak(Box::new(Params {
            ffg: crate::params::FfgParams {
                churn_bp: 0,
                churn_min: Amount::from_units(10 * keystead_common::COIN),
                ..params().ffg
            },
            ..params().clone()
        }))
    }

    /// Runs epochs `1..=to` on validators `1..=count` (10 KSTD each, unless
    /// `big` gives one a larger stake), with `offline` silent from epoch
    /// `silent_from`; `unstake(epoch)` names validators unstaking at that
    /// epoch. Returns each unstaked stake's exit epoch (when it left the
    /// queue) and the epoch each offline validator went dormant.
    #[allow(clippy::type_complexity)]
    fn queue_run(
        p: &'static Params,
        count: u8,
        big: Option<(u8, u64)>,
        offline: &[u8],
        silent_from: u64,
        to: u64,
        unstake: &dyn Fn(u64) -> Vec<u8>,
    ) -> (BTreeMap<u8, u64>, BTreeMap<u8, u64>) {
        let l = p.ffg.checkpoint_interval;
        let mut state = FfgState::genesis();
        let all: Vec<(u8, u64)> = (1..=count)
            .map(|n| match big {
                Some((b, kstd)) if b == n => (n, kstd),
                _ => (n, 10),
            })
            .collect();
        create(&mut state, 1, &all);
        let mut exits = BTreeMap::new();
        let mut dormant = BTreeMap::new();
        let mut unstaked = Vec::new();
        for epoch in 1..=to {
            state.transition(p, epoch, &Line);
            let leaving = unstake(epoch);
            if !leaving.is_empty() {
                let events: Vec<BodyEvent> = leaving
                    .iter()
                    .map(|&n| {
                        let unbonding = OutPoint {
                            txid: Hash256([0xb0u8.wrapping_add(n); 32]),
                            vout: 0,
                        };
                        unstake_event(outpoint(n), unbonding, 10)
                    })
                    .collect();
                state.apply_body(p, epoch * l + 1, &events).unwrap();
                unstaked.extend(leaving);
            }
            let signers: Vec<u8> = (1..=count)
                .filter(|n| epoch <= silent_from || !offline.contains(n))
                .collect();
            everyone_votes_with(p, &mut state, epoch - 1, &signers);
            for &n in &unstaked {
                let exiting = state
                    .stakes
                    .get(&outpoint(n))
                    .is_some_and(|s| s.state == stake_state::EXITING);
                if exiting {
                    exits.entry(n).or_insert(epoch);
                }
            }
            for &n in offline {
                let i = state.index_of(&sign::public(&secret(n)));
                if i.is_some_and(|i| state.validators[i as usize].flags & flag::DORMANT != 0) {
                    dormant.entry(n).or_insert(epoch);
                }
            }
        }
        (exits, dormant)
    }

    fn unstake_event(stake: OutPoint, unbonding: OutPoint, kstd: u64) -> BodyEvent {
        unstake(stake, unbonding, kstd)
    }

    /// ADR 0078 (#14): dormancy spends only its own credit. During a mass
    /// unstake an offline validator goes dormant when it would have alone,
    /// from the credit the idle queue left, and the exits still leave one
    /// stake's churn an epoch, never more.
    #[test]
    fn a_mass_unstake_neither_holds_dormancy_back_nor_speeds_up() {
        let p = one_stake_churn();
        // Validator 9 silent from epoch 15; six unstake at 12.
        let none = |_| Vec::new();
        let (_, alone) = queue_run(p, 9, None, &[9], 15, 40, &none);
        let wave = |e| {
            if e == 12 {
                vec![1, 2, 3, 4, 5, 6]
            } else {
                Vec::new()
            }
        };
        let (exits, during) = queue_run(p, 9, None, &[9], 15, 40, &wave);
        assert_eq!(during[&9], alone[&9], "{during:?} vs {alone:?}");
        let mut epochs: Vec<u64> = exits.values().copied().collect();
        epochs.sort_unstable();
        assert_eq!(epochs.len(), 6);
        for pair in epochs.windows(2) {
            assert_eq!(pair[1], pair[0] + 1, "one an epoch: {epochs:?}");
        }
    }

    /// ADR 0078 (#14, review H1): credit saved while a large validator
    /// waits to go dormant is never spent by exits, so a wave of exits
    /// arriving then still leaves one stake's churn an epoch.
    #[test]
    fn credit_saved_for_a_large_dormancy_never_bursts_exits() {
        let p = one_stake_churn();
        // Validator 12 holds 100 KSTD (ten epochs of churn) and goes
        // silent at 12; eight unstake at 20, while its credit builds.
        let wave = |e| {
            if e == 20 {
                (1..=8).collect()
            } else {
                Vec::new()
            }
        };
        let (exits, dormant) = queue_run(p, 12, Some((12, 100)), &[12], 12, 60, &wave);
        let mut per_epoch: BTreeMap<u64, u32> = BTreeMap::new();
        for e in exits.values() {
            *per_epoch.entry(*e).or_default() += 1;
        }
        assert_eq!(exits.len(), 8);
        assert!(per_epoch.values().all(|&n| n == 1), "{per_epoch:?}");
        assert!(dormant.contains_key(&12), "it still goes dormant");
    }

    /// ADR 0078 (#15): a steady flow of exits can't hold dormancy back for
    /// good. Two validators go silent; the idle queue's credit covers one,
    /// and once the other has waited `move_wait_epochs`, dormancy gets half
    /// the churn ahead of the queue.
    #[test]
    fn steady_exits_cant_hold_dormancy_back() {
        let p = one_stake_churn();
        let w = p.ffg.move_wait_epochs;
        // Two validators unstake every epoch from 12 to 21, twice the
        // churn, so the exit queue never empties until long after; 29 and
        // 30 go silent at 15.
        let flow = |e: u64| {
            if (12..22).contains(&e) {
                let first = ((e - 12) * 2 + 1) as u8;
                vec![first, first + 1]
            } else {
                Vec::new()
            }
        };
        let (exits, dormant) = queue_run(p, 30, None, &[29, 30], 15, 60, &flow);
        let last_exit = exits.values().copied().max().unwrap();
        let first = dormant[&29].min(dormant[&30]);
        let second = dormant[&29].max(dormant[&30]);
        // The idle queue's credit covers one at once; the other goes dormant
        // within the guard's wait and two epochs of half churn, long before
        // the queue clears.
        assert!(
            second <= first + w + 2,
            "{first}, {second}: held back too long"
        );
        assert!(
            second < last_exit,
            "{second} vs the queue clearing at {last_exit}"
        );
    }

    /// ADR 0078: moves are walked longest waiting first (so validators that
    /// keep becoming due can't spend a long waiter's credit before it), and
    /// the guard gives a move no more than those due still need.
    #[test]
    fn moves_go_longest_waiting_first_and_the_guard_takes_only_what_they_need() {
        let p = params();
        let mut state = FfgState::genesis();
        for n in 1..=4u8 {
            state.register(sign::public(&secret(n)));
        }
        let due = |state: &mut FfgState, i: usize, wait: u8| {
            state.validators[i].flags |= flag::DUE_DORMANT;
            state.validators[i].wait = wait;
        };
        due(&mut state, 0, 1);
        due(&mut state, 2, 6);
        due(&mut state, 3, 6);
        // Validator 1 (index 1) is burned-free but not due; index 3 burned.
        state.banned.insert(state.validators[3].key);
        let amounts = [10, 10, 40, 10];
        let order: Vec<usize> = state
            .move_order(flag::DUE_DORMANT, &amounts)
            .iter()
            .map(|(i, _)| *i)
            .collect();
        assert_eq!(order, vec![2, 0], "longest waiting first; burned left out");
        // Due: 40 + 10 = 50; with 45 of credit only 5 more is needed.
        let budget = 30;
        assert_eq!(
            state.guard_share(p, flag::DUE_DORMANT, budget, 45, &amounts),
            5
        );
        assert_eq!(
            state.guard_share(p, flag::DUE_DORMANT, budget, 0, &amounts),
            15
        );
        // Nobody has waited long enough: nothing.
        state.validators[2].wait = 1;
        assert_eq!(
            state.guard_share(p, flag::DUE_DORMANT, budget, 0, &amounts),
            0
        );
    }

    /// Review M2: `uses` counts transactions, not outputs (§14).
    #[test]
    fn uses_count_transactions() {
        let p = params();
        let mut state = FfgState::genesis();
        let key = sign::public(&secret(1));
        let output = |vout| BodyEvent::StakeCreated {
            outpoint: OutPoint {
                txid: Hash256([5; 32]),
                vout,
            },
            key,
            amount: Amount::from_units(10 * keystead_common::COIN),
        };
        let undo = state.apply_body(p, 3, &[output(0), output(1)]).unwrap();
        assert_eq!(state.proven[&key], 1);
        state.undo_body(undo);
        assert!(state.proven.is_empty());
        assert!(state.stakes.is_empty());
    }

    /// The parameter relations the state relies on, on every network.
    #[test]
    fn parameters_fit_the_state() {
        for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
            let f = &network.params().ffg;
            assert!(f.vote_delay < f.checkpoint_interval);
            // The hysteresis counter is a u8.
            assert!(f.hysteresis <= 255);
            assert!(
                f.activation_delay >= 1,
                "committees fixed a whole epoch ahead"
            );
            // Nothing can register before the first transition runs (E = 2).
            assert!(f.bootstrap_depth >= 2 * f.checkpoint_interval);
        }
    }

    /// An unstake: queued for exit once its spend is fixed, the Unbonding
    /// output withdrawable after `withdrawal_delay` and spendable only
    /// then; the body undoes exactly.
    #[test]
    fn exits_and_withdrawals() {
        let p = params();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10)]);
        run(&mut state, 1, 8, &[]);
        let before = state.clone();
        let unbonding = OutPoint {
            txid: Hash256([0xee; 32]),
            vout: 0,
        };
        let spend = [BodyEvent::Unstaked {
            txid: unbonding.txid,
            stakes: vec![outpoint(1)],
            unbonding: vec![(unbonding, 30 * keystead_common::COIN)],
        }];
        let undo = state.apply_body(p, 41, &spend).unwrap();
        let mut undone = state.clone();
        undone.undo_body(undo);
        assert_eq!(undone, before);
        assert!(!state.unbonding_spendable(&unbonding, 100));
        let mut epoch = 8;
        while state.stakes[&outpoint(1)].state != stake_state::EXITING {
            epoch += 1;
            state.transition(p, epoch, &Line);
        }
        let stake = state.stakes[&outpoint(1)];
        assert_eq!(stake.exit_epoch, epoch + 1);
        assert_eq!(stake.withdrawable_epoch, epoch + 1 + p.ffg.withdrawal_delay);
        assert_eq!(
            state.unbonding[&unbonding].withdrawable_epoch,
            stake.withdrawable_epoch
        );
        let at = stake.withdrawable_epoch;
        assert!(!state.unbonding_spendable(&unbonding, at - 1));
        assert!(state.unbonding_spendable(&unbonding, at));
        let early = [BodyEvent::UnbondingSpent {
            outpoint: unbonding,
        }];
        let l = p.ffg.checkpoint_interval;
        assert!(state.clone().apply_body(p, (at - 1) * l, &early).is_err());
        assert!(state.clone().apply_body(p, at * l, &early).is_ok());
        // Both entries leave once nothing reads them.
        for e in epoch + 1..=at + 1 {
            state.transition(p, e, &Line);
        }
        assert!(!state.stakes.contains_key(&outpoint(1)));
        assert!(!state.unbonding.contains_key(&unbonding));
    }

    /// A stake spent before it ever activated is withdrawable as soon as
    /// its spend is fixed, with no churn.
    #[test]
    fn a_stake_spent_before_activation_needs_no_churn() {
        let p = params();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10)]);
        let unbonding = OutPoint {
            txid: Hash256([0xee; 32]),
            vout: 1,
        };
        state
            .apply_body(
                p,
                2,
                &[BodyEvent::Unstaked {
                    txid: unbonding.txid,
                    stakes: vec![outpoint(1)],
                    unbonding: vec![(unbonding, 30 * keystead_common::COIN)],
                }],
            )
            .unwrap();
        let mut epoch = 1;
        while state
            .unbonding
            .get(&unbonding)
            .map(|u| u.withdrawable_epoch)
            == Some(UNSET)
        {
            epoch += 1;
            state.transition(p, epoch, &Line);
        }
        assert!(state.unbonding_spendable(&unbonding, epoch));
        // Fixed at 2 + bootstrap_depth = 12: the boundary at 15.
        assert_eq!(epoch, 3);
    }

    /// Attestations are refused for each broken rule of §4.
    #[test]
    fn attestation_rules() {
        let p = params();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        run(&mut state, 1, 9, &[]);
        let epoch = 9;
        let seed = FfgState::seed(p, epoch, &Line).unwrap();
        let all = state.committees(p, epoch, &seed);
        let (j, committee) = all
            .iter()
            .enumerate()
            .find(|(_, c)| !c.is_empty())
            .map(|(j, c)| (j, c.clone()))
            .unwrap();
        let signer = |v: u32| {
            (1..=4u8)
                .find(|&n| sign::public(&secret(n)) == state.validators[v as usize].key)
                .unwrap()
        };
        let signed = |data: VoteData| {
            let root = p.ffg_root("vote", &data.to_bytes());
            let sigs: Vec<_> = committee
                .iter()
                .map(|&v| sign::sign(&secret(signer(v)), &root))
                .collect();
            Attestation {
                committee: j as u32,
                data,
                bits: bits_for(committee.len(), &(0..committee.len()).collect::<Vec<_>>()),
                sig: sign::aggregate(&sigs).unwrap(),
            }
        };
        let data = honest_vote(p, &state, epoch, j as u32, &Line).unwrap();
        let height = data.slot_height + 1;
        let committees = |e: u64, j: u32| (e == epoch).then(|| all[j as usize].clone());
        let check = |a: &Attestation, at: u64| {
            state
                .clone()
                .apply_attestation(p, at, a, &Line, &committees, true)
        };
        assert_eq!(check(&signed(data), height), Ok(()));
        assert!(check(&signed(data), data.slot_height).is_err(), "too early");
        let wrong = [
            VoteData {
                target_hash: Hash256([7; 32]),
                ..data
            },
            VoteData {
                source_epoch: 1,
                ..data
            },
            VoteData {
                slot_height: data.slot_height + 1,
                ..data
            },
        ];
        for data in wrong {
            assert!(check(&signed(data), height).is_err(), "{data:?}");
        }
        let mut a = signed(data);
        a.bits.iter_mut().for_each(|b| *b = 0);
        assert!(check(&a, height).is_err(), "no bit set");
        let mut a = signed(data);
        a.bits.push(0);
        assert!(check(&a, height).is_err(), "bits too long");
        if committee.len() % 8 != 0 {
            let mut a = signed(data);
            *a.bits.last_mut().unwrap() |= 0x80;
            assert!(check(&a, height).is_err(), "padded with ones");
        }
        let mut a = signed(data);
        a.sig = signed(VoteData {
            source_epoch: 1,
            ..data
        })
        .sig;
        assert!(check(&a, height).is_err(), "signature over other data");
    }

    #[test]
    fn storage_round_trips_and_the_commitment_moves_with_the_state() {
        let mut state = FfgState::genesis();
        let empty = state.commitment();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10)]);
        run(&mut state, 1, 8, &[]);
        assert_ne!(state.commitment(), empty);
        let back = FfgState::from_bytes(&state.to_bytes()).unwrap();
        assert_eq!(back, state);
        assert_eq!(back.commitment(), state.commitment());
        assert_eq!(back.index_of(&state.validators[2].key), Some(2));
    }

    /// §14: a state split into its head and lists, as `StakeSet` pages
    /// carry it, rebuilds to the same state and commitment; lists out of
    /// their order, or a validator key twice, rebuild nothing.
    #[test]
    fn a_state_rebuilds_from_its_parts() {
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10)]);
        run(&mut state, 1, 8, &[]);
        let back = FfgState::from_parts(state.head(), state.lists()).unwrap();
        assert_eq!(back, state);
        assert_eq!(back.commitment(), state.commitment());
        assert_eq!(back.index_of(&state.validators[1].key), Some(1));
        let mut swapped = state.lists();
        swapped.stakes.swap(0, 1);
        assert!(FfgState::from_parts(state.head(), swapped).is_none());
        let mut twice = state.lists();
        twice.validators[1] = twice.validators[0];
        assert!(FfgState::from_parts(state.head(), twice).is_none());
        // Another head, the same lists: another commitment.
        let mut head = state.head();
        head.burned += 1;
        let other = FfgState::from_parts(head, state.lists()).unwrap();
        assert_ne!(other.commitment(), state.commitment());
        assert_eq!(
            FfgState::from_parts(FfgHead::default(), FfgLists::default())
                .unwrap()
                .commitment(),
            FfgState::genesis().commitment()
        );
    }

    /// A double vote by `n`'s key for `epoch`'s checkpoint: two targets.
    fn double_vote(n: u8, epoch: u64) -> crate::ffg::Evidence {
        let vote = |target: u8| {
            let data = VoteData {
                slot_height: epoch * params().ffg.checkpoint_interval + 1,
                source_epoch: 0,
                source_hash: Hash256::ZERO,
                target_epoch: epoch,
                target_hash: Hash256([target; 32]),
            };
            crate::ffg::IndexedVote {
                keys: vec![sign::public(&secret(n))],
                data,
                sig: sign::sign(&secret(n), &params().ffg_root("vote", &data.to_bytes())),
            }
        };
        crate::ffg::Evidence {
            first: vote(1),
            second: vote(2),
            pops: Vec::new(),
        }
    }

    fn stake_of(n: u8, at: OutPoint, kstd: u64) -> BodyEvent {
        BodyEvent::StakeCreated {
            outpoint: at,
            key: sign::public(&secret(n)),
            amount: Amount::from_units(kstd * keystead_common::COIN),
        }
    }

    fn unstake(stake: OutPoint, unbonding: OutPoint, kstd: u64) -> BodyEvent {
        BodyEvent::Unstaked {
            txid: unbonding.txid,
            stakes: vec![stake],
            unbonding: vec![(unbonding, kstd * keystead_common::COIN)],
        }
    }

    const COIN: u64 = keystead_common::COIN;

    /// Four active validators at epoch 8 on regtest.
    fn four_active() -> FfgState {
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        run(&mut state, 1, 8, &[1, 2, 3, 4]);
        assert!(state.on);
        state
    }

    /// ADR 0109 #72 (2): the states one long scenario passes through, each
    /// as `SHA-256(to_bytes) commitment`, in order. The scenario touches
    /// every list the state keeps: stakes created (validators, the key
    /// index), unstakes (Unbonding outputs), finality switching on, exits
    /// and withdrawals, evidence (proven and banned keys, burns), and a
    /// cancelled body. Recorded from the `BTreeMap` and `Vec` code before
    /// the state moved to shared structures; it must never change.
    /// `KEYSTEAD_WRITE_GOLDEN=1` writes the file afresh (only ever on the
    /// code it was first recorded on).
    fn golden_states() -> Vec<String> {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut out = Vec::new();
        let mut record = |state: &FfgState| {
            let back = FfgState::from_bytes(&state.to_bytes()).unwrap();
            assert_eq!(&back, state);
            let parts = FfgState::from_parts(state.head(), state.lists()).unwrap();
            assert_eq!(parts.commitment(), state.commitment());
            out.push(format!(
                "{} {}",
                Hash256::sha256(&state.to_bytes()),
                state.commitment()
            ));
        };
        let mut state = FfgState::genesis();
        record(&state);
        // Eight stakes, two of them a second stake of one key.
        create(
            &mut state,
            1,
            &[(1, 10), (2, 25), (3, 10), (4, 40), (5, 10), (6, 15)],
        );
        state
            .apply_body(
                p,
                2,
                &[
                    stake_of(
                        1,
                        OutPoint {
                            txid: Hash256([0x91; 32]),
                            vout: 1,
                        },
                        12,
                    ),
                    stake_of(
                        4,
                        OutPoint {
                            txid: Hash256([0x94; 32]),
                            vout: 0,
                        },
                        11,
                    ),
                ],
            )
            .unwrap();
        record(&state);
        for epoch in 1..=10 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3, 4, 5, 6]);
            record(&state);
        }
        assert!(state.on);
        // Two unstake; one silent validator.
        state
            .apply_body(
                p,
                10 * l + 1,
                &[
                    unstake(
                        outpoint(2),
                        OutPoint {
                            txid: Hash256([0xb2; 32]),
                            vout: 0,
                        },
                        25,
                    ),
                    unstake(
                        outpoint(5),
                        OutPoint {
                            txid: Hash256([0xb5; 32]),
                            vout: 1,
                        },
                        10,
                    ),
                ],
            )
            .unwrap();
        record(&state);
        for epoch in 11..=16 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3, 4, 5]);
            record(&state);
        }
        // A body, then its cancellation.
        let height = 16 * l + 2;
        let body = state
            .apply_body(p, height, &[stake_of(7, outpoint(7), 30)])
            .unwrap();
        record(&state);
        state.cancel_body(p, height, body, &[]).unwrap();
        record(&state);
        // Evidence against key 4: its stakes burn and it is banned.
        let height = 16 * l + 3;
        let body = state.apply_body(p, height, &[]).unwrap();
        let burns = state
            .apply_evidence(p, height, &double_vote(4, 15), &body, true)
            .unwrap();
        assert!(!burns.is_empty());
        record(&state);
        for epoch in 17..=40 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 3, 6]);
            record(&state);
        }
        // A withdrawable Unbonding output spent.
        for (outpoint, _) in state.unbonding.clone() {
            if state.unbonding_spendable(&outpoint, 40) {
                state
                    .apply_body(p, 40 * l + 1, &[BodyEvent::UnbondingSpent { outpoint }])
                    .unwrap();
                record(&state);
            }
        }
        out
    }

    /// A second scenario for the paths the first misses (review of ADR
    /// 0109 #72 (2)), on one stake's churn an epoch so exits queue: a
    /// stake unstaked before it activates; one unstake spending two stakes
    /// of one key, exiting in different epochs; an Unbonding output spent
    /// once withdrawable, before it is dropped; and evidence against a key
    /// with an Unbonding output outstanding. Each is checked to happen.
    fn golden_states_more() -> Vec<String> {
        let p = one_stake_churn();
        let l = p.ffg.checkpoint_interval;
        let mut out = Vec::new();
        let mut record = |state: &FfgState| {
            let back = FfgState::from_bytes(&state.to_bytes()).unwrap();
            assert_eq!(&back, state);
            let parts = FfgState::from_parts(state.head(), state.lists()).unwrap();
            assert_eq!(parts.commitment(), state.commitment());
            out.push(format!(
                "{} {}",
                Hash256::sha256(&state.to_bytes()),
                state.commitment()
            ));
        };
        let second = OutPoint {
            txid: Hash256([0x91; 32]),
            vout: 2,
        };
        let mut state = FfgState::genesis();
        state
            .apply_body(
                p,
                1,
                &[
                    stake_of(1, outpoint(1), 10),
                    stake_of(1, second, 10),
                    stake_of(2, outpoint(2), 10),
                    stake_of(3, outpoint(3), 10),
                    stake_of(4, outpoint(4), 10),
                    stake_of(5, outpoint(5), 10),
                    stake_of(6, outpoint(6), 10),
                ],
            )
            .unwrap();
        record(&state);
        // (a) Stake 6 unstaked before it activates.
        let u6 = OutPoint {
            txid: Hash256([0xc6; 32]),
            vout: 0,
        };
        state
            .apply_body(p, 2, &[unstake(outpoint(6), u6, 10)])
            .unwrap();
        record(&state);
        let (mut never_activated, mut exits, mut spent_unbonding, mut burned_unbonding) =
            (false, BTreeMap::new(), false, false);
        let u1 = OutPoint {
            txid: Hash256([0xc1; 32]),
            vout: 0,
        };
        let u3 = OutPoint {
            txid: Hash256([0xc3; 32]),
            vout: 1,
        };
        for epoch in 1..=60 {
            state.transition(p, epoch, &Line);
            everyone_votes_with(p, &mut state, epoch - 1, &[1, 2, 3, 4, 5]);
            record(&state);
            if let Some(s) = state.stakes.get(&outpoint(6)) {
                never_activated |= s.state == stake_state::EXITING && s.activation_epoch == UNSET;
            }
            for o in [outpoint(1), second] {
                if let Some(s) = state.stakes.get(&o) {
                    if s.state == stake_state::EXITING {
                        exits.entry(o).or_insert(s.exit_epoch);
                    }
                }
            }
            // (b) Both of key 1's stakes in one unstake.
            if epoch == 24 {
                assert!(state.on);
                state
                    .apply_body(
                        p,
                        epoch * l + 1,
                        &[BodyEvent::Unstaked {
                            txid: u1.txid,
                            stakes: vec![outpoint(1), second],
                            unbonding: vec![(u1, 20 * COIN)],
                        }],
                    )
                    .unwrap();
                record(&state);
            }
            // (d) Key 3 unstakes, then is caught double-voting.
            if epoch == 26 {
                state
                    .apply_body(p, epoch * l + 1, &[unstake(outpoint(3), u3, 10)])
                    .unwrap();
                record(&state);
                let body = state.apply_body(p, epoch * l + 2, &[]).unwrap();
                let burns = state
                    .apply_evidence(p, epoch * l + 2, &double_vote(3, epoch - 1), &body, true)
                    .unwrap();
                burned_unbonding = burns.iter().any(|b| b.outpoint == u3);
                record(&state);
            }
            // (c) An Unbonding output spent as soon as a block may spend
            // it, while it is still held: up to the first block of the
            // next epoch, before that epoch's transition drops it.
            let held: Vec<OutPoint> = state.unbonding.keys().copied().collect();
            for o in held {
                for height in epoch * l + 1..=(epoch + 1) * l {
                    let event = [BodyEvent::UnbondingSpent { outpoint: o }];
                    if state.clone().apply_body(p, height, &event).is_ok() {
                        state.apply_body(p, height, &event).unwrap();
                        spent_unbonding |= !state.unbonding.contains_key(&o);
                        record(&state);
                        break;
                    }
                }
            }
        }
        assert!(never_activated, "a stake exited without activating");
        assert_eq!(exits.len(), 2);
        assert_ne!(exits[&outpoint(1)], exits[&second], "{exits:?}");
        assert!(spent_unbonding, "an Unbonding output was spent while held");
        assert!(burned_unbonding, "evidence burned an Unbonding output");
        out
    }

    /// `got` against the states recorded in `tests/vectors/<file>`.
    fn check_golden(file: &str, got: Vec<String>) {
        let path = format!("{}/../../tests/vectors/{file}", env!("CARGO_MANIFEST_DIR"));
        if std::env::var_os("KEYSTEAD_WRITE_GOLDEN").is_some() {
            let mut text = serde_json::to_string_pretty(&got).unwrap();
            text.push('\n');
            std::fs::write(&path, text).unwrap();
        }
        let want: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(got.len(), want.len(), "{file}");
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            assert_eq!(got, want, "{file}, state {i}");
        }
    }

    #[test]
    fn states_encode_as_they_always_have() {
        check_golden("ffg_state_sharing.json", golden_states());
        check_golden("ffg_state_sharing_2.json", golden_states_more());
    }

    /// Evidence burns every coin of the key (§8): its unspent stakes, its
    /// Unbonding outputs not yet withdrawable, its stake created in the
    /// same block (an own burn); bans it; and moves no committee seat
    /// already seeded.
    #[test]
    fn evidence_burns_everything_a_double_voter_has() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut state = four_active();
        let height = 8 * l + 2;
        // Earlier in the epoch: stake 1 unstaked into an Unbonding output.
        let unbonding = OutPoint {
            txid: Hash256([0xe1; 32]),
            vout: 0,
        };
        state
            .apply_body(p, height - 1, &[unstake(outpoint(1), unbonding, 10)])
            .unwrap();
        // The evidence's own block creates one more stake with the key.
        let fresh = OutPoint {
            txid: Hash256([0x51; 32]),
            vout: 3,
        };
        let body = state
            .apply_body(p, height, &[stake_of(1, fresh, 20)])
            .unwrap();
        let seats = |s: &FfgState| (s.active_validators(8), s.active_validators(9));
        let before = seats(&state);
        let burns = state
            .apply_evidence(p, height, &double_vote(1, 7), &body, true)
            .unwrap();
        assert_eq!(
            burns,
            vec![
                Burn {
                    outpoint: fresh,
                    amount: 20 * COIN,
                    own: true
                },
                Burn {
                    outpoint: unbonding,
                    amount: 10 * COIN,
                    own: false
                },
            ]
        );
        assert_eq!(state.burned, 30 * COIN);
        let key = sign::public(&secret(1));
        assert!(state.banned.contains(&key));
        assert!(!state.unbonding.contains_key(&unbonding));
        assert_eq!(seats(&state), before, "seeded committees never move");
        assert!(state
            .stakes
            .values()
            .filter(|s| s.key == key)
            .all(|s| { s.state == stake_state::EXITING && s.exit_epoch <= 10 }));
        // Its weight is gone from the totals at once.
        let (_, total) = state.weights(p, 8, flag::CURRENT);
        assert_eq!(total, 30 * u128::from(COIN));
        // The same evidence again burns nothing, so it is invalid; a burned
        // key can't stake again.
        assert!(state
            .clone()
            .apply_evidence(p, height, &double_vote(1, 7), &body, true)
            .is_err());
        assert!(state
            .clone()
            .apply_body(p, height + 1, &[stake_of(1, outpoint(0x77), 10)])
            .is_err());
        // The entries leave as any exit does.
        for e in 9..=12 {
            state.transition(p, e, &Line);
        }
        assert!(state.stakes.values().all(|s| s.key != key));
    }

    /// Evidence is refused when its keys aren't proven or its signatures
    /// don't hold; an inline proof stands in for a key that never staked.
    #[test]
    fn evidence_needs_proven_keys_and_good_signatures() {
        let p = params();
        let height = 8 * p.ffg.checkpoint_interval + 2;
        let state = four_active();
        let none = BodyUndo::default();
        let check =
            |e: &crate::ffg::Evidence| state.clone().apply_evidence(p, height, e, &none, true);
        assert!(check(&double_vote(2, 7)).is_ok());
        let mut forged = double_vote(2, 7);
        forged.second.sig = double_vote(3, 7).second.sig;
        assert_eq!(
            check(&forged),
            Err(BlockError::BadFinalityData("evidence signature"))
        );
        // Key 9 never staked: without a proof it is refused; with one it is
        // checked, and burns nothing on this chain.
        let unproven = double_vote(9, 7);
        assert_eq!(
            check(&unproven),
            Err(BlockError::BadFinalityData(
                "evidence names a key with no proof of possession"
            ))
        );
        let mut proven = unproven.clone();
        proven.pops = vec![crate::ffg::Pop {
            key: sign::public(&secret(9)),
            pop: sign::pop(&secret(9)),
        }];
        assert_eq!(
            check(&proven),
            Err(BlockError::BadFinalityData("evidence burns nothing"))
        );
        let mut bad_pop = proven.clone();
        bad_pop.pops[0].pop = sign::pop(&secret(8));
        assert_eq!(
            check(&bad_pop),
            Err(BlockError::BadFinalityData("evidence inline proof"))
        );
        // A proof for a key already proven is refused.
        let mut extra = double_vote(2, 7);
        extra.pops = vec![crate::ffg::Pop {
            key: sign::public(&secret(2)),
            pop: sign::pop(&secret(2)),
        }];
        assert!(check(&extra).is_err());
    }

    /// §8's two cancellation vectors. A spend and its Unbonding burned in
    /// one block, then cancelled: the Unbonding burn is undone with the
    /// output, and the restored stake is burned in the cancelling block. A
    /// stake created and burned in one block, then cancelled: nothing stays
    /// burned, and the key stays banned.
    #[test]
    fn a_cancellation_undoes_burns_of_its_own_outputs_and_burns_what_it_restores() {
        let p = params();
        let height = 8 * p.ffg.checkpoint_interval + 2;
        let key = sign::public(&secret(1));

        let mut state = four_active();
        let before = state.clone();
        let unbonding = OutPoint {
            txid: Hash256([0xe2; 32]),
            vout: 0,
        };
        let body = state
            .apply_body(p, height, &[unstake(outpoint(1), unbonding, 10)])
            .unwrap();
        let burns = state
            .apply_evidence(p, height, &double_vote(1, 7), &body, true)
            .unwrap();
        assert_eq!(
            burns,
            vec![Burn {
                outpoint: unbonding,
                amount: 10 * COIN,
                own: true
            }]
        );
        let restored = state.cancel_body(p, height + 1, body, &burns).unwrap();
        assert_eq!(
            restored,
            vec![Burn {
                outpoint: outpoint(1),
                amount: 10 * COIN,
                own: false
            }]
        );
        assert_eq!(state.burned, 10 * COIN);
        assert!(state.banned.contains(&key));
        assert!(state.unbonding.is_empty());
        assert_eq!(state.stakes[&outpoint(1)].state, stake_state::EXITING);
        assert_eq!(
            state.active_validators(9),
            before.active_validators(9),
            "the restored stake keeps its seat while its seed is fixed"
        );

        let mut state = four_active();
        let fresh = OutPoint {
            txid: Hash256([0x52; 32]),
            vout: 0,
        };
        let body = state
            .apply_body(p, height, &[stake_of(6, fresh, 10)])
            .unwrap();
        let burns = state
            .apply_evidence(p, height, &double_vote(6, 7), &body, true)
            .unwrap();
        assert_eq!(state.burned, 10 * COIN);
        let restored = state.cancel_body(p, height + 1, body, &burns).unwrap();
        assert!(restored.is_empty());
        assert_eq!(state.burned, 0);
        assert!(!state.stakes.contains_key(&fresh));
        assert!(!state.proven.contains_key(&sign::public(&secret(6))));
        assert!(state.banned.contains(&sign::public(&secret(6))));
    }

    // ---- Burns wait for finality (ADR 0109). ----

    /// Evidence for one key's two votes, each `(source, target)`: the
    /// first surrounding or doubling the second.
    fn conflicting(n: u8, a: (u64, u64), b: (u64, u64)) -> crate::ffg::Evidence {
        let vote = |(source, target): (u64, u64), tag: u8| {
            let data = VoteData {
                slot_height: target * params().ffg.checkpoint_interval + 1,
                source_epoch: source,
                source_hash: Hash256([source as u8; 32]),
                target_epoch: target,
                target_hash: Hash256([tag; 32]),
            };
            crate::ffg::IndexedVote {
                keys: vec![sign::public(&secret(n))],
                data,
                sig: sign::sign(&secret(n), &params().ffg_root("vote", &data.to_bytes())),
            }
        };
        crate::ffg::Evidence {
            first: vote(a, 1),
            second: vote(b, 2),
            pops: Vec::new(),
        }
    }

    const BEFORE_ON: BlockError =
        BlockError::BadFinalityData("evidence before finality has switched on");
    const NEVER_COUNTED: BlockError =
        BlockError::BadFinalityData("evidence for votes finality never counted");

    /// While finality has never switched on, evidence burns nothing and is
    /// invalid, whatever epoch its votes name. Once it has, at `E`, votes
    /// for `E - 1` and later burn; earlier ones never do.
    #[test]
    fn burns_wait_for_finality_to_switch_on() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let none = BodyUndo::default();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        let mut first_on = None;
        for epoch in 1..=12u64 {
            state.transition(p, epoch, &Line);
            if state.on && first_on.is_none() {
                first_on = Some(epoch);
            }
            if state.first_on.is_none() {
                for e in 0..=epoch {
                    let trial = state.clone().apply_evidence(
                        p,
                        epoch * l + 2,
                        &double_vote(1, e),
                        &none,
                        true,
                    );
                    assert_eq!(trial, Err(BEFORE_ON), "epoch {epoch}, votes for {e}");
                }
            }
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3, 4]);
        }
        let e_on = first_on.expect("finality switched on");
        assert_eq!(state.first_on, Some(e_on));
        assert!(e_on >= 3, "the test needs epochs before E - 1");
        let at =
            |e: &crate::ffg::Evidence| state.clone().apply_evidence(p, 12 * l + 2, e, &none, true);
        for e in 0..e_on - 1 {
            assert_eq!(at(&double_vote(1, e)), Err(NEVER_COUNTED), "votes for {e}");
        }
        for e in [e_on - 1, e_on, 11] {
            assert!(at(&double_vote(1, e)).is_ok(), "votes for {e}");
        }
        // A surround vote counts by its earlier target: one reaching back
        // before `E - 1` burns nothing, even though the other is later.
        assert_eq!(
            at(&conflicting(1, (0, e_on + 2), (1, e_on - 2))),
            Err(NEVER_COUNTED)
        );
        assert!(at(&conflicting(1, (0, e_on + 2), (e_on - 1, e_on))).is_ok());
    }

    /// Why `E - 1` counts: the transition after the switch-on at `E`
    /// justifies `E - 1` from votes cast while finality was still off.
    #[test]
    fn the_transition_after_switching_on_justifies_the_epoch_before() {
        let p = params();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        let mut epoch = 1;
        let e_on = loop {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 2, 3, 4]);
            if state.on {
                break epoch;
            }
            epoch += 1;
        };
        assert_eq!(state.first_on, Some(e_on));
        state.transition(p, e_on + 1, &Line);
        assert_eq!(state.current_justified.epoch, e_on - 1);
    }

    /// After finality has switched on once, evidence burns in every later
    /// off period too (owner, 2026-11-05): votes cast while it is off
    /// again still burn.
    #[test]
    fn evidence_still_burns_when_finality_is_off_again() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let mut state = four_active();
        let e_on = state.first_on.expect("on");
        // Two of four leave: below `min_validators` once their exits are
        // done, and finality switches off after `hysteresis` epochs.
        let unbond = |n: u8| OutPoint {
            txid: Hash256([0xe0 + n; 32]),
            vout: 0,
        };
        state
            .apply_body(
                p,
                8 * l + 1,
                &[
                    unstake(outpoint(3), unbond(3), 10),
                    unstake(outpoint(4), unbond(4), 10),
                ],
            )
            .unwrap();
        let mut off = None;
        for epoch in 9..=80u64 {
            state.transition(p, epoch, &Line);
            everyone_votes(&mut state, epoch - 1, &[1, 2]);
            if !state.on {
                off = Some(epoch);
                break;
            }
        }
        let off = off.expect("finality switched off");
        assert!(state.ever_on() && !state.on);
        assert_eq!(state.first_on, Some(e_on), "the first switch-on stays");
        let burns = state
            .apply_evidence(
                p,
                off * l + 2,
                &double_vote(1, off),
                &BodyUndo::default(),
                true,
            )
            .unwrap();
        assert_eq!(burns.iter().map(|b| b.amount).sum::<u64>(), 10 * COIN);
    }

    /// §9's launch window: a private branch whose finality switched on
    /// before the honest chain's. Votes for its checkpoints are evidence
    /// on any branch (by key), but they burn nothing on the honest chain
    /// while its finality has never switched on, nor later when they are
    /// older than its own `E - 1`.
    #[test]
    fn a_private_branch_switched_on_first_burns_nothing_on_the_honest_chain() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let none = BodyUndo::default();
        let private = four_active();
        let private_on = private.first_on.expect("on");
        let evidence = double_vote(1, private_on);
        let height = (private_on + 1) * l + 2;
        assert!(private
            .clone()
            .apply_evidence(p, height, &evidence, &none, true)
            .is_ok());

        // The honest chain: the same keys stake later, so it switches on
        // later.
        let mut honest = FfgState::genesis();
        create(&mut honest, 6 * l, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        let mut epoch = 1;
        while honest.first_on.is_none() {
            honest.transition(p, epoch, &Line);
            everyone_votes(&mut honest, epoch - 1, &[1, 2, 3, 4]);
            if epoch == private_on + 1 {
                assert_eq!(
                    honest
                        .clone()
                        .apply_evidence(p, height, &evidence, &none, true),
                    Err(BEFORE_ON)
                );
            }
            epoch += 1;
            assert!(epoch < 60, "honest finality never switched on");
        }
        let honest_on = honest.first_on.unwrap_or_default();
        assert!(honest_on > private_on + 1, "{honest_on} {private_on}");
        let later = honest_on * l + 2;
        assert_eq!(
            honest
                .clone()
                .apply_evidence(p, later, &evidence, &none, true),
            Err(NEVER_COUNTED)
        );
        assert!(honest
            .clone()
            .apply_evidence(p, later, &double_vote(1, honest_on - 1), &none, true)
            .is_ok());
    }

    /// `first_on` in both encodings (§14, ADR 0109): never on is one zero
    /// byte, as `ever_on` false was; on since `E` is `1 | E`; any other
    /// flag is refused.
    #[test]
    fn first_on_round_trips_and_a_bad_flag_is_refused() {
        let mut state = four_active();
        let e = state.first_on.expect("on");
        let head = state.head();
        assert_eq!(FfgHead::from_bytes(&head.to_bytes()).unwrap(), head);
        let stored = FfgState::from_bytes(&state.to_bytes()).unwrap();
        assert_eq!(stored.first_on, Some(e));
        assert_eq!(stored, state);
        // Byte 2 of the head is the flag, after `on` and `hysteresis`.
        let bytes = head.to_bytes();
        assert_eq!(bytes[2], 1);
        assert_eq!(bytes[3..11], e.to_le_bytes());
        state.first_on = None;
        let never = state.head().to_bytes();
        assert_eq!(never[2], 0);
        assert_eq!(never.len(), bytes.len() - 8);
        let mut bad = never.clone();
        bad[2] = 2;
        assert!(FfgHead::from_bytes(&bad).is_err());
        let mut bad = state.to_bytes();
        bad[2] = 2;
        assert!(FfgState::from_bytes(&bad).is_err());
    }

    /// Node policy reads these (ADR 0109): nothing is burnable and there
    /// is no floor before the switch-on; after it, the floor is `E - 1`.
    /// And the evidence refused before the switch-on is otherwise valid:
    /// with `first_on` set it burns.
    #[test]
    fn nothing_is_burnable_before_the_switch_on() {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let none = BodyUndo::default();
        let mut state = FfgState::genesis();
        create(&mut state, 1, &[(1, 10), (2, 10), (3, 10), (4, 10)]);
        run(&mut state, 1, 4, &[1, 2, 3, 4]);
        assert_eq!(state.first_on, None);
        assert!(state.burnable_keys(p, 4 * l + 2).is_empty());
        assert_eq!(state.evidence_floor(), None);
        let evidence = double_vote(1, 3);
        assert_eq!(
            state
                .clone()
                .apply_evidence(p, 4 * l + 2, &evidence, &none, true),
            Err(BEFORE_ON)
        );
        let mut forced = state.clone();
        forced.first_on = Some(2);
        assert_eq!(forced.evidence_floor(), Some(1));
        assert_eq!(forced.burnable_keys(p, 4 * l + 2).len(), 4);
        assert!(forced
            .apply_evidence(p, 4 * l + 2, &evidence, &none, true)
            .is_ok());
        let on = four_active();
        let e = on.first_on.expect("on");
        assert_eq!(on.evidence_floor(), Some(e - 1));
        assert_eq!(on.burnable_keys(p, 8 * l + 2).len(), 4);
    }
}
