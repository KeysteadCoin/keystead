//! Finality votes waiting for a block (`docs/spec/finality.md` §3, §4): the
//! wallets' single-signer attestations, as this node received them, merged
//! into one aggregate per committee and vote when a template is built.
//! Also what each finality key has been seen voting lately, so a wallet can
//! tell its key is signing on another computer (§12, one signer per key).

use std::collections::{BTreeMap, BTreeSet};

use keystead_consensus::bls::{FfgKey, FfgSig};
use keystead_consensus::ffg::{Attestation, VoteData};

/// Single-signer votes held, at most: a few epochs of a large registry.
pub const MAX_HELD: usize = 50_000;
/// Epochs of votes remembered per key for the doppelganger check.
pub const SEEN_EPOCHS: u64 = 4;
/// Votes remembered per key.
const SEEN_PER_KEY: usize = 16;

/// One committee's votes on one `VoteData`, by position, with each
/// signer's key.
#[derive(Default)]
struct Group {
    size: usize,
    sigs: BTreeMap<usize, (FfgKey, FfgSig)>,
}

#[derive(Default)]
pub struct AttestationPool {
    /// By (target epoch, committee, vote): the order a block carries them.
    groups: BTreeMap<(u64, u32, VoteData), Group>,
    held: usize,
    /// What each key was seen voting (in the pool or in a block), recent
    /// epochs only.
    seen: BTreeMap<FfgKey, BTreeSet<VoteData>>,
}

impl AttestationPool {
    /// Takes a single-signer attestation already checked against the tip:
    /// `position` is its one bit, `size` its committee's. Whether it was
    /// new.
    pub fn insert(
        &mut self,
        attestation: &Attestation,
        key: FfgKey,
        position: usize,
        size: usize,
    ) -> bool {
        if self.held >= MAX_HELD {
            return false;
        }
        let slot = (
            attestation.data.target_epoch,
            attestation.committee,
            attestation.data,
        );
        let group = self.groups.entry(slot).or_default();
        group.size = size;
        if group.sigs.contains_key(&position) {
            return false;
        }
        group.sigs.insert(position, (key, attestation.sig));
        self.held += 1;
        true
    }

    /// Whether this exact vote (by committee position) is held already:
    /// checked before its signature is, so a repeat costs nothing.
    pub fn contains(&self, attestation: &Attestation, position: usize) -> bool {
        self.groups
            .get(&(
                attestation.data.target_epoch,
                attestation.committee,
                attestation.data,
            ))
            .is_some_and(|g| g.sigs.contains_key(&position))
    }

    /// Drops `key`'s vote on `data`: a block counted it.
    pub fn counted(&mut self, key: &FfgKey, data: &VoteData) {
        for ((_, _, held), group) in self.groups.iter_mut() {
            if held == data {
                let before = group.sigs.len();
                group.sigs.retain(|_, (k, _)| k != key);
                self.held -= before - group.sigs.len();
            }
        }
        self.groups.retain(|_, g| !g.sigs.is_empty());
    }

    /// Remembers that `key` voted `data`.
    pub fn saw(&mut self, key: FfgKey, data: VoteData) {
        let votes = self.seen.entry(key).or_default();
        votes.insert(data);
        while votes.len() > SEEN_PER_KEY {
            // The oldest target goes first: VoteData orders by slot height.
            let Some(first) = votes.iter().next().copied() else {
                break;
            };
            votes.remove(&first);
        }
    }

    /// What `key` was seen voting lately.
    pub fn seen(&self, key: &FfgKey) -> Vec<VoteData> {
        self.seen
            .get(key)
            .map(|v| v.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Drops votes no block from epoch `epoch` on can carry (§4 rule 1:
    /// targets `epoch − 1` and `epoch`), and seen votes older than
    /// [`SEEN_EPOCHS`].
    pub fn prune(&mut self, epoch: u64) {
        let keep_from = epoch.saturating_sub(1);
        self.groups.retain(|(target, _, _), _| *target >= keep_from);
        self.held = self.groups.values().map(|g| g.sigs.len()).sum();
        let seen_from = epoch.saturating_sub(SEEN_EPOCHS);
        for votes in self.seen.values_mut() {
            votes.retain(|d| d.target_epoch >= seen_from);
        }
        self.seen.retain(|_, votes| !votes.is_empty());
    }

    /// Every held vote, one single-signer attestation each with its
    /// signer's key (to relay again).
    pub fn singles(&self) -> Vec<(Attestation, FfgKey)> {
        let mut out = Vec::new();
        for ((_, committee, data), group) in &self.groups {
            for (&position, (key, sig)) in &group.sigs {
                out.push((
                    Attestation {
                        committee: *committee,
                        data: *data,
                        bits: bits_for(group.size, &[position]),
                        sig: *sig,
                    },
                    *key,
                ));
            }
        }
        out
    }

    /// One aggregate per committee and vote, of the positions `wanted` keeps
    /// (those whose vote a block would still count), in the order a block
    /// carries them (§4). An aggregate that fails to form is left out.
    /// With each aggregate, its signers' keys in position order, as they
    /// were when each vote came in.
    pub fn aggregates(
        &self,
        wanted: &dyn Fn(u64, u32, &VoteData, usize) -> bool,
    ) -> Vec<(Attestation, Vec<FfgKey>)> {
        let mut out = Vec::new();
        for ((target, committee, data), group) in &self.groups {
            let chosen: Vec<(usize, FfgKey, FfgSig)> = group
                .sigs
                .iter()
                .filter(|(&p, _)| wanted(*target, *committee, data, p))
                .map(|(&p, (k, s))| (p, *k, *s))
                .collect();
            let positions: Vec<usize> = chosen.iter().map(|c| c.0).collect();
            let keys: Vec<FfgKey> = chosen.iter().map(|c| c.1).collect();
            let sigs: Vec<FfgSig> = chosen.iter().map(|c| c.2).collect();
            if positions.is_empty() {
                continue;
            }
            let Some(sig) = keystead_consensus::bls::sign::aggregate(&sigs) else {
                continue;
            };
            out.push((
                Attestation {
                    committee: *committee,
                    data: *data,
                    bits: bits_for(group.size, &positions),
                    sig,
                },
                keys,
            ));
        }
        out
    }
}

/// Bits with exactly `positions` set, for a committee of `size`.
pub fn bits_for(size: usize, positions: &[usize]) -> Vec<u8> {
    keystead_consensus::ffg_state::bits_for(size, positions)
}

/// The one position an attestation's bits set, if exactly one is.
pub fn single_position(attestation: &Attestation) -> Option<usize> {
    let mut found = None;
    for (byte_index, byte) in attestation.bits.iter().enumerate() {
        for bit in 0..8 {
            if byte >> bit & 1 == 1 {
                if found.is_some() {
                    return None;
                }
                found = Some(byte_index * 8 + bit);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Hash256;

    fn data(target: u64) -> VoteData {
        VoteData {
            slot_height: target * 5 + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: target,
            target_hash: Hash256([target as u8; 32]),
        }
    }

    fn single(target: u64, position: usize) -> Attestation {
        Attestation {
            committee: 0,
            data: data(target),
            bits: bits_for(10, &[position]),
            sig: [position as u8; 96],
        }
    }

    #[test]
    fn single_positions() {
        assert_eq!(single_position(&single(1, 9)), Some(9));
        let mut two = single(1, 2);
        two.bits[0] |= 1;
        assert_eq!(single_position(&two), None);
        two.bits = vec![0, 0];
        assert_eq!(single_position(&two), None);
    }

    #[test]
    fn held_votes_are_kept_once_and_pruned_by_epoch() {
        let mut pool = AttestationPool::default();
        assert!(pool.insert(&single(3, 1), [1; 48], 1, 10));
        assert!(!pool.insert(&single(3, 1), [1; 48], 1, 10), "once");
        assert!(pool.contains(&single(3, 1), 1));
        assert!(pool.insert(&single(3, 2), [2; 48], 2, 10));
        assert!(pool.insert(&single(5, 2), [2; 48], 2, 10));
        assert!(pool.insert(&single(5, 3), [3; 48], 3, 10));
        // A block counted key 3's vote: it goes.
        pool.counted(&[3; 48], &data(5));
        assert!(!pool.contains(&single(5, 3), 3));
        assert_eq!(pool.singles().len(), 3);
        pool.prune(5);
        assert_eq!(pool.singles().len(), 1, "only targets 4 and 5 stay");
        pool.saw([1; 48], data(1));
        pool.saw([1; 48], data(5));
        pool.prune(6);
        assert_eq!(pool.seen(&[1; 48]), vec![data(5)]);
    }
}
