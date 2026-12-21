//! The finality state per block (`docs/spec/finality.md`): computed from
//! the parent's, kept in memory for recent blocks, and stored at each
//! epoch's first block, so any block's state replays from at most one
//! epoch of blocks. States are keyed by block hash, so a reorganisation
//! needs no undo: a branch's blocks find their own ancestors' states.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use keystead_common::codec::{DecodeError, Reader};
use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::ffg_state::{BodyEvent, BodyUndo, Burn, FfgState};
use keystead_consensus::tx::{OutPoint, OutputKind};
use keystead_consensus::Block;

/// The finality state after a block, what its body did and what it burned
/// (so its child can cancel it, §8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FfgAfter {
    pub state: FfgState,
    pub body: BodyUndo,
    /// The coins the block burned: by its evidence, and (if it cancelled
    /// its parent) restored stakes of burned keys.
    pub burns: Vec<Burn>,
}

impl FfgAfter {
    /// Genesis: its body does nothing.
    pub fn genesis() -> Self {
        FfgAfter {
            state: FfgState::genesis(),
            body: BodyUndo::default(),
            burns: Vec::new(),
        }
    }
}

impl Encode for FfgAfter {
    fn encode(&self, out: &mut Vec<u8>) {
        self.state.encode(out);
        self.body.encode(out);
        keystead_common::codec::write_vec(out, &self.burns);
    }
}

impl Decode for FfgAfter {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(FfgAfter {
            state: FfgState::decode(r)?,
            body: BodyUndo::decode(r)?,
            burns: r.vec(MAX_BURNS)?,
        })
    }
}

/// Coins one block can burn, as stored: every stake of up to 256 keys
/// (`max_evidence_per_block × max_evidence_signers`), far above any real
/// count but bounding a corrupt record.
pub const MAX_BURNS: usize = 10_000_000;

/// The store key of the state after `block` (epochs' first blocks only).
pub fn state_key(block: &Hash256) -> Vec<u8> {
    let mut key = b"ffg:".to_vec();
    key.extend_from_slice(&block.0);
    key
}

/// A block body's stake events, in block order (§4 step 5): per
/// transaction, the Unbonding outputs it spends, the stakes it unstakes
/// with the Unbonding outputs that makes, then the stakes it creates.
pub fn body_events(block: &Block) -> Vec<BodyEvent> {
    let mut events = Vec::new();
    for tx in block.txs.iter().filter(|tx| !tx.is_coinbase()) {
        // Any input may be an Unbonding output; the state ignores the rest.
        for input in &tx.inputs {
            events.push(BodyEvent::UnbondingSpent {
                outpoint: input.prevout,
            });
        }
        let txid = tx.txid();
        let outpoint = |vout: usize| OutPoint {
            txid,
            // At most 2,000 outputs (spec §3.2).
            vout: vout as u32,
        };
        let unbonding: Vec<(OutPoint, u64)> = tx
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.kind == OutputKind::Unbonding)
            .map(|(i, o)| (outpoint(i), o.amount.units()))
            .collect();
        // A transaction makes Unbonding outputs exactly when it unstakes,
        // and then spends only stakes (§3.4 rules 2 and 3).
        if !unbonding.is_empty() {
            events.push(BodyEvent::Unstaked {
                txid,
                stakes: tx.inputs.iter().map(|i| i.prevout).collect(),
                unbonding,
            });
        }
        for (i, output) in tx.outputs.iter().enumerate() {
            if let OutputKind::Stake { ffg_key, .. } = &output.kind {
                events.push(BodyEvent::StakeCreated {
                    outpoint: outpoint(i),
                    key: *ffg_key,
                    amount: output.amount,
                });
            }
        }
    }
    events
}

/// Recent states and committees, bounded by count and, for states, by
/// size (ADR 0109 #72).
pub struct FfgCache {
    states: BTreeMap<Hash256, Arc<FfgAfter>>,
    order: VecDeque<Hash256>,
    /// What the states kept weigh in all ([`weight`]).
    entries: usize,
    /// The most `entries` may reach, beyond the newest state.
    budget: usize,
    committees: BTreeMap<(u64, Hash256), Arc<Vec<Vec<u32>>>>,
    committee_order: VecDeque<(u64, Hash256)>,
}

impl Default for FfgCache {
    fn default() -> Self {
        FfgCache::with_budget(STATE_ENTRIES)
    }
}

/// States kept: a few epochs of mainnet's, enough for every block a
/// competing branch near the tip needs without a replay.
const STATES: usize = 128;
/// What the states kept may weigh in all, in entries: about 0.25 GB at the
/// measured density (26.8 MB per 200,000 entries encoded, more in memory;
/// `docs/plans/ffg-state-sharing.md`). The node keeps two caches, so about
/// 0.5 GB in all. A state left out is rebuilt from its epoch's stored state
/// by replaying at most an epoch of blocks. At 1,000 validators and stakes
/// all 128 states fit; at 100,000, about 5.
const STATE_ENTRIES: usize = 1_000_000;

/// A state's size for the budget: its validators, stakes, Unbonding
/// outputs, proven keys and burned keys, the lists a copy duplicates.
fn weight(after: &FfgAfter) -> usize {
    let s = &after.state;
    (s.validators.len() + s.stakes.len() + s.unbonding.len() + s.proven.len() + s.banned.len())
        .max(1)
}
/// Committees kept: the two epochs a block's attestations name, on a few
/// branches.
const COMMITTEES: usize = 16;

impl FfgCache {
    /// A cache whose states may weigh `budget` entries in all.
    pub fn with_budget(budget: usize) -> Self {
        FfgCache {
            states: BTreeMap::new(),
            order: VecDeque::new(),
            entries: 0,
            budget,
            committees: BTreeMap::new(),
            committee_order: VecDeque::new(),
        }
    }

    pub fn state(&self, block: &Hash256) -> Option<Arc<FfgAfter>> {
        self.states.get(block).cloned()
    }

    /// Keeps `state` as the newest, then lets the oldest go while more than
    /// [`STATES`] are kept or they weigh more than the budget. The newest
    /// always stays, however large.
    pub fn put_state(&mut self, block: Hash256, state: Arc<FfgAfter>) {
        self.entries += weight(&state);
        match self.states.insert(block, state) {
            Some(old) => self.entries -= weight(&old),
            None => self.order.push_back(block),
        }
        while self.order.len() > 1 && (self.order.len() > STATES || self.entries > self.budget) {
            if let Some(old) = self.order.pop_front() {
                if let Some(gone) = self.states.remove(&old) {
                    self.entries -= weight(&gone);
                }
            }
        }
    }

    /// How many states are kept, and what they weigh.
    pub fn held(&self) -> (usize, usize) {
        (self.states.len(), self.entries)
    }

    /// An epoch's committees under a seed: fixed once the epoch starts
    /// (§3), so the pair names them on any branch.
    pub fn committees(&self, epoch: u64, seed: &Hash256) -> Option<Arc<Vec<Vec<u32>>>> {
        self.committees.get(&(epoch, *seed)).cloned()
    }

    pub fn put_committees(&mut self, epoch: u64, seed: Hash256, committees: Arc<Vec<Vec<u32>>>) {
        if self.committees.insert((epoch, seed), committees).is_none() {
            self.committee_order.push_back((epoch, seed));
        }
        while self.committee_order.len() > COMMITTEES {
            if let Some(old) = self.committee_order.pop_front() {
                self.committees.remove(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::ffg_state::Validator;

    fn state_of(validators: usize) -> Arc<FfgAfter> {
        let mut after = FfgAfter::genesis();
        after.state.validators = (0..validators)
            .map(|i| Validator {
                key: [(i % 251) as u8; 48],
                score: 0,
                flags: 0,
                dormant_count: 0,
                wait: 0,
            })
            .collect();
        Arc::new(after)
    }

    fn block(n: u32) -> Hash256 {
        let mut b = [0u8; 32];
        b[..4].copy_from_slice(&n.to_le_bytes());
        Hash256(b)
    }

    /// Small states: the count bound holds, the oldest go first.
    #[test]
    fn small_states_are_bounded_by_count() {
        let mut cache = FfgCache::with_budget(STATE_ENTRIES);
        for n in 0..200 {
            cache.put_state(block(n), state_of(10));
        }
        assert_eq!(cache.held(), (STATES, STATES * 10));
        assert!(cache.state(&block(71)).is_none());
        assert!(cache.state(&block(72)).is_some());
        assert!(cache.state(&block(199)).is_some());
    }

    /// Large states: the size bound holds before the count one, and the
    /// newest stays even when it alone is over the budget.
    #[test]
    fn large_states_are_bounded_by_size_and_the_newest_always_stays() {
        let mut cache = FfgCache::with_budget(1_000);
        for n in 0..10 {
            cache.put_state(block(n), state_of(300));
        }
        assert_eq!(cache.held(), (3, 900));
        assert!(cache.state(&block(6)).is_none());
        assert!(cache.state(&block(7)).is_some());
        cache.put_state(block(10), state_of(5_000));
        assert_eq!(cache.held(), (1, 5_000));
        assert!(cache.state(&block(10)).is_some());
        // Replacing a state counts its new size, not both.
        cache.put_state(block(10), state_of(400));
        assert_eq!(cache.held(), (1, 400));
        cache.put_state(block(11), state_of(500));
        assert_eq!(cache.held(), (2, 900));
    }
}
