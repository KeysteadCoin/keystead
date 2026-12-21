//! The light client's own record of stakes (header-v4 §4): what it has
//! proven about each block's stake changes and votes, and what it derives
//! for each voter period. Stored by [`crate::HeaderChain`]; filled in by
//! the source as proofs arrive.

use keystead_common::codec::write_vec;
use keystead_common::Amount;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
use keystead_consensus::block::TailProof;
use keystead_consensus::chunks::{ListChecker, ListError, CHUNK_ITEMS};
use keystead_consensus::delegation::{
    node_leaf, registry_root, DelegMeta, Keyed, MemoryDeleg, NODES_TAGS, PENDING_TAGS, TOMBS_TAGS,
};
use keystead_consensus::ffg_state::{
    FfgChunks, FfgHead, FfgLists, FfgState, BANNED_TAGS, PROVEN_TAGS, STAKES_TAGS, UNBONDING_TAGS,
    VALIDATORS_TAGS,
};
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::{
    chunk_tops, leaf_hash, top_of_chunks, RootExtras, StakeRoot, REST_TAGS,
};
use keystead_consensus::tx::OutPoint;
use keystead_consensus::vote::{Vote, MAX_VOTES};
use keystead_wire::{ChunkTop, FinalityPart, RegistryPart, SetIndex};

/// More stakes than can exist: 21,000,000 KSTD at the 10 KSTD minimum is
/// 2.1 million. Bounds what is read back from the store.
const MAX_STAKES: usize = 2_200_000;

/// A block's votes and stake changes, proven against its header with a
/// tail proof (header-v4 §5). The proof's leaf count is kept as given: it
/// isn't pinned, and nothing relies on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvenTail {
    pub votes: Vec<Vote>,
    pub tail: TailProof,
}

impl Encode for ProvenTail {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.votes);
        self.tail.encode(out);
    }
}

impl Decode for ProvenTail {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ProvenTail {
            votes: r.vec(MAX_VOTES)?,
            tail: TailProof::decode(r)?,
        })
    }
}

/// What the client holds for one voter period's first block `E` on a
/// branch (header-v4 §4.1, §4.4): the root it derived (or the checkpoint's),
/// every unspent stake fixed at `E`, the drawn set, and who sits out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeriodState {
    pub root: StakeRoot,
    /// Every unspent stake at `E`, in outpoint order.
    pub unspent: Vec<Stake>,
    /// The next period's drawn set, in outpoint order.
    pub drawn: Vec<Stake>,
    /// Eligible stakes left out for absence, in outpoint order.
    pub absent: Vec<OutPoint>,
    /// The delegation state at `E`'s snapshot point
    /// (`docs/spec/delegation.md` §3), which the next derivation starts
    /// from.
    pub deleg: MemoryDeleg,
    /// The new coins `E`'s own coinbase issued (unless its child cancels
    /// it): the next derivation adds it to `root.minted`.
    pub issued: Amount,
    /// The finality state at `E`'s snapshot point (`finality.md` §4 step
    /// 3, §14), derived by this client, or, at an assumed checkpoint,
    /// rebuilt from the `StakeSet` pages to the root's field. `None` only
    /// in a store written before the pages carried it: then the root's
    /// finality field is taken as served.
    pub ffg: Option<FfgState>,
}

impl PeriodState {
    /// The state at genesis, or at any checkpoint with the empty root.
    pub fn empty() -> Self {
        PeriodState {
            root: StakeRoot::empty(),
            unspent: Vec::new(),
            drawn: Vec::new(),
            absent: Vec::new(),
            deleg: MemoryDeleg::default(),
            issued: Amount::ZERO,
            ffg: Some(FfgState::genesis()),
        }
    }
}

impl Encode for PeriodState {
    fn encode(&self, out: &mut Vec<u8>) {
        self.root.encode(out);
        write_vec(out, &self.unspent);
        write_vec(out, &self.drawn);
        write_vec(out, &self.absent);
        self.deleg.encode(out);
        self.issued.encode(out);
        match &self.ffg {
            Some(state) => {
                1u8.encode(out);
                state.encode(out);
            }
            None => 0u8.encode(out),
        }
    }
}

impl Decode for PeriodState {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(PeriodState {
            root: StakeRoot::decode(r)?,
            unspent: r.vec(MAX_STAKES)?,
            drawn: r.vec(MAX_STAKES)?,
            absent: r.vec(MAX_STAKES)?,
            deleg: MemoryDeleg::decode(r)?,
            issued: Amount::decode(r)?,
            ffg: match r.u8()? {
                0 => None,
                1 => Some(FfgState::decode(r)?),
                _ => return Err(DecodeError::Invalid("finality state flag")),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::{Amount, Hash256};
    use keystead_consensus::block::StakeChanges;
    use keystead_consensus::stake_root::RootExtras;
    use keystead_consensus::LockHash;

    fn stake(n: u32) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&n.to_be_bytes()),
                vout: 0,
            },
            amount: Amount::from_units(10 + u64::from(n)),
            lock: LockHash([1; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([3; 32]),
            height: 7,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    /// The index a node serves for a set (`set_index` in the node), built
    /// here from the parts.
    fn index_of(
        drawn: &[Stake],
        rest: &[Stake],
        active: bool,
        ffg: &FfgState,
    ) -> (StakeRoot, SetIndex) {
        use keystead_consensus::chunks::ChunkedList;
        use keystead_consensus::delegation::registry_lists;
        let registry = registry_lists(&MemoryDeleg::default());
        let (registry_hash, registry_count) = registry.root();
        let extras = RootExtras {
            minted: 0,
            registry: registry_hash,
            registry_count,
            ffg: ffg.commitment(),
        };
        let root = StakeRoot::compute(drawn, rest, active, extras).unwrap();
        let leaves: Vec<(Hash256, u64)> = drawn
            .iter()
            .map(|s| (leaf_hash(s), s.amount.units()))
            .collect();
        let index = SetIndex {
            preimage: root,
            drawn: chunk_tops(&leaves)
                .unwrap()
                .into_iter()
                .map(|(hash, sum)| ChunkTop { hash, sum })
                .collect(),
            rest: ChunkedList::of(REST_TAGS, rest.iter().map(|s| leaf_hash(s).0)),
            registry,
            ffg_head: ffg.head(),
            ffg: ffg.chunk_lists(),
        };
        (root, index)
    }

    /// A finality state paged across several `StakeSet` pages (review
    /// L5): rebuilt whole and checked against the root; pages out of order,
    /// one banned key left out, or a changed validator, are each caught.
    #[test]
    fn a_finality_state_split_across_pages_rebuilds_to_its_root() {
        use keystead_consensus::ffg_state::{StakeCodec, ValidatorCodec};
        use keystead_consensus::ffg_state::{StakeEntry, Validator};
        let key = |n: u32| {
            let mut k = [0u8; 48];
            k[..4].copy_from_slice(&n.to_be_bytes());
            k
        };
        let lists = FfgLists {
            validators: (0..40)
                .map(|n| {
                    ValidatorCodec(Validator {
                        key: key(n),
                        score: u64::from(n),
                        flags: 0,
                        dormant_count: 0,
                        wait: 0,
                    })
                })
                .collect(),
            stakes: (0..40u32)
                .map(|n| {
                    StakeCodec(
                        OutPoint {
                            txid: Hash256::sha256(&n.to_be_bytes()),
                            vout: 0,
                        },
                        StakeEntry {
                            key: key(n),
                            amount: 10,
                            state: 2,
                            created: 1,
                            spent_at: u32::MAX,
                            spend_txid: Hash256::ZERO,
                            activation_epoch: 1,
                            exit_epoch: u64::MAX,
                            withdrawable_epoch: u64::MAX,
                        },
                    )
                })
                .collect::<Vec<StakeCodec>>(),
            banned: (100..110).map(key).collect(),
            ..FfgLists::default()
        };
        let mut lists = lists;
        lists.stakes.sort_by_key(|s| s.0);
        let head = FfgHead {
            burned: 7,
            ..FfgHead::default()
        };
        let state = FfgState::from_parts(head, lists.clone()).unwrap();
        let (root, index) = index_of(&[], &[], false, &state);
        let root = root.hash();
        // Validators alone, validators then stakes, the rest of the stakes
        // then the banned keys.
        let pages = vec![
            FfgLists {
                validators: lists.validators[..30].to_vec(),
                ..FfgLists::default()
            },
            FfgLists {
                validators: lists.validators[30..].to_vec(),
                stakes: lists.stakes[..10].to_vec(),
                ..FfgLists::default()
            },
            FfgLists {
                stakes: lists.stakes[10..].to_vec(),
                banned: lists.banned.clone(),
                ..FfgLists::default()
            },
        ];
        let assemble = |pages: Vec<FfgLists>| -> Result<FetchedSet, SetError> {
            let mut set = SetPages::new(index.clone(), &root, 1_000)?;
            for lists in pages {
                set.add(
                    Vec::new(),
                    Vec::new(),
                    RegistryPart::default(),
                    FinalityPart { lists },
                )?;
            }
            set.finish()
        };
        let fetched = assemble(pages.clone()).unwrap();
        assert_eq!(fetched.ffg, state);
        let mut swapped = pages.clone();
        swapped.swap(1, 2);
        assert_eq!(assemble(swapped).unwrap_err(), SetError::OutOfOrder);
        let mut short = pages.clone();
        short[2].banned.pop();
        assert_eq!(assemble(short).unwrap_err(), SetError::WrongRoot);
        // A changed validator is caught when its chunk is whole, on the
        // second page, not at the end.
        let mut changed = pages.clone();
        changed[0].validators[0].0.score += 1;
        let mut set = SetPages::new(index.clone(), &root, 1_000).unwrap();
        let mut results = changed.into_iter().map(|lists| {
            set.add(
                Vec::new(),
                Vec::new(),
                RegistryPart::default(),
                FinalityPart { lists },
            )
        });
        assert_eq!(results.next(), Some(Ok(())));
        assert_eq!(results.next(), Some(Err(SetError::WrongRoot)));
        // An index whose finality state isn't the root's: refused before
        // any page.
        let mut wrong = index.clone();
        wrong.ffg_head.burned += 1;
        assert_eq!(
            SetPages::new(wrong, &root, 1_000).unwrap_err(),
            SetError::WrongRoot
        );
        // And an index for another root.
        assert_eq!(
            SetPages::new(index, &Hash256::ZERO, 1_000).unwrap_err(),
            SetError::WrongRoot
        );
    }

    /// Stakes past one chunk (ADR 0082): the set rebuilds across pages
    /// that don't line up with chunks, and a changed stake is caught at
    /// the page that completes its chunk, long before the last page.
    #[test]
    fn a_wrong_stake_is_caught_at_its_chunk() {
        let mut drawn: Vec<Stake> = (0..1_500).map(stake).collect();
        drawn.sort_unstable_by_key(|s| s.outpoint);
        let mut rest: Vec<Stake> = (1_500..4_000).map(stake).collect();
        rest.sort_unstable_by_key(|s| s.outpoint);
        let (root, index) = index_of(&drawn, &rest, true, &FfgState::genesis());
        let root = root.hash();
        // Pages of 700 stakes: drawn, then rest.
        let mut pages: Vec<(Vec<Stake>, Vec<Stake>)> = Vec::new();
        for chunk in drawn.chunks(700) {
            pages.push((chunk.to_vec(), Vec::new()));
        }
        for chunk in rest.chunks(700) {
            pages.push((Vec::new(), chunk.to_vec()));
        }
        let run = |pages: &[(Vec<Stake>, Vec<Stake>)]| -> (usize, Result<FetchedSet, SetError>) {
            let mut set = match SetPages::new(index.clone(), &root, 10_000) {
                Ok(set) => set,
                Err(e) => return (0, Err(e)),
            };
            for (n, (d, r)) in pages.iter().enumerate() {
                if let Err(e) = set.add(
                    d.clone(),
                    r.clone(),
                    RegistryPart::default(),
                    FinalityPart::default(),
                ) {
                    return (n, Err(e));
                }
            }
            (pages.len(), set.finish())
        };
        let (_, fetched) = run(&pages);
        let fetched = fetched.unwrap();
        assert_eq!(fetched.drawn, drawn);
        assert_eq!(fetched.rest, rest);
        // The 10th drawn stake changed: its chunk ends on the second page.
        let mut lie = pages.clone();
        lie[0].0[9].amount = Amount::from_units(1);
        let (at, result) = run(&lie);
        assert_eq!((at, result.unwrap_err()), (1, SetError::WrongRoot));
        // The first rest stake changed: caught on the fifth page of seven,
        // at its chunk's 1,024th stake.
        let mut lie = pages.clone();
        lie[3].1[0].height += 1;
        let (at, result) = run(&lie);
        assert_eq!((at, result.unwrap_err()), (4, SetError::WrongRoot));
        assert!(at < pages.len() - 1);
        // One stake more than committed.
        let mut extra = pages.clone();
        let mut last = rest[rest.len() - 1];
        last.outpoint.vout = 9;
        extra.last_mut().unwrap().1.push(last);
        assert_eq!(run(&extra).1.unwrap_err(), SetError::TooMany);
        // Rest before the drawn set is whole.
        let mut early = pages.clone();
        early.swap(1, 3);
        assert_eq!(run(&early).1.unwrap_err(), SetError::OutOfOrder);
        // Over the client's limit: refused from the index.
        assert_eq!(
            SetPages::new(index.clone(), &root, 3_999).unwrap_err(),
            SetError::TooMany
        );
    }

    #[test]
    fn stored_records_round_trip() {
        let stake = Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(b"s"),
                vout: 2,
            },
            amount: Amount::from_units(10),
            lock: LockHash([1; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([3; 32]),
            height: 7,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        };
        let state = PeriodState {
            root: StakeRoot::compute(&[stake], &[], true, RootExtras::empty()).unwrap(),
            unspent: vec![stake],
            drawn: vec![stake],
            absent: vec![stake.outpoint],
            deleg: MemoryDeleg::default(),
            issued: Amount::from_units(5),
            ffg: Some(FfgState::genesis()),
        };
        assert_eq!(PeriodState::from_bytes(&state.to_bytes()).unwrap(), state);
        assert_eq!(
            PeriodState::from_bytes(&PeriodState::empty().to_bytes()).unwrap(),
            PeriodState::empty()
        );
        let tail = ProvenTail {
            votes: Vec::new(),
            tail: TailProof {
                changes: StakeChanges {
                    spent: vec![stake.outpoint],
                    created: Vec::new(),
                    records: Vec::new(),
                },
                extensions_leaf: None,
                attestations_leaf: keystead_consensus::ffg::attestations_leaf(&[]),
                evidence_leaf: keystead_consensus::ffg::evidence_leaf(&[]),
                proof: vec![Hash256::ZERO],
                leaves: 3,
            },
        };
        assert_eq!(ProvenTail::from_bytes(&tail.to_bytes()).unwrap(), tail);
    }
}

/// A stake set arriving page by page (header-v4 §5, `StakeSet`), checked
/// against its index, itself checked against the root before any page
/// (ADR 0082). The lists come in order: the drawn set, the rest, the
/// registry's nodes, delegations and tombstones, then the finality state's
/// five (`finality.md` §14); a list may begin only once the one before is
/// whole, and every run of [`CHUNK_ITEMS`] items is checked against its
/// committed hash as soon as it is whole, so a lie shows within a chunk of
/// where it is told. Finally the whole set is rebuilt to the root again.
#[derive(Debug)]
pub struct SetPages {
    preimage: StakeRoot,
    drawn_tops: Vec<ChunkTop>,
    meta: DelegMeta,
    ffg_head: FfgHead,
    drawn: Vec<Stake>,
    /// The drawn set's leaves since the last whole run.
    drawn_run: Vec<(Hash256, u64)>,
    rest: Vec<Stake>,
    registry: MemoryDeleg,
    ffg_lists: FfgLists,
    /// The lists after the drawn set, in the order pages carry them: the
    /// rest, nodes, delegations, tombstones, then the finality state's
    /// validators, stakes, Unbonding outputs, proven keys and banned keys.
    checks: [ListChecker; 9],
}

/// How a stake set's index or pages failed their checks: each is a lie,
/// except [`SetError::TooBig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetError {
    OutOfOrder,
    TooMany,
    WrongRoot,
    /// A finality state larger than this client holds: an honest one can
    /// grow this big, so it is not a lie; the client derives from genesis.
    TooBig,
}

impl From<ListError> for SetError {
    fn from(e: ListError) -> Self {
        match e {
            ListError::TooMany => SetError::TooMany,
            ListError::WrongChunk | ListError::Short => SetError::WrongRoot,
        }
    }
}

/// What this client holds of a checkpoint's finality state, list by list
/// (review M1, M2): about a mainnet-sized registry several times over,
/// some 640 MB at most. A state past it is fetched no further.
pub const MAX_FFG_VALIDATORS: usize = 1_000_000;
pub const MAX_FFG_STAKES: usize = 2_200_000;
pub const MAX_FFG_UNBONDING: usize = 1_000_000;
/// Proven keys, and banned keys, each.
pub const MAX_FFG_KEYS: usize = 1_000_000;

impl SetPages {
    /// Starts from `index`, if it is the index of `root`: its preimage
    /// hashes to `root`, and the drawn set's tree nodes and every list's
    /// chunks hash to the preimage's fields. At most `max` stakes, and three
    /// registry items a stake. A finality state past what this client holds
    /// is [`SetError::TooBig`], known before any page is fetched.
    pub fn new(index: SetIndex, root: &Hash256, max: usize) -> Result<SetPages, SetError> {
        let SetIndex {
            preimage,
            drawn,
            rest,
            registry,
            ffg_head,
            ffg,
        } = index;
        if preimage.hash() != *root {
            return Err(SetError::WrongRoot);
        }
        // In u64, so no sum overflows on any platform (review L3).
        let max = max as u64;
        let stakes = u64::from(preimage.count) + u64::from(preimage.rest_count);
        let registry_items = u64::from(registry.nodes.count)
            + u64::from(registry.pending.count)
            + u64::from(registry.tombs.count);
        // More stakes than can exist: a root no valid chain commits.
        if stakes > max {
            return Err(SetError::TooMany);
        }
        // Tombstones accumulate, so an honest registry could pass
        // what this client holds: too big, not a lie (review L2).
        if registry_items > 3 * max {
            return Err(SetError::TooBig);
        }
        // Validators and banned keys are never removed, so an honest state
        // can outgrow any fixed bound (review M1): past what this client
        // holds the set is too big to fetch, not a lie.
        if ffg.validators.count as usize > MAX_FFG_VALIDATORS
            || ffg.stakes.count as usize > MAX_FFG_STAKES
            || ffg.unbonding.count as usize > MAX_FFG_UNBONDING
            || ffg.proven.count as usize > MAX_FFG_KEYS
            || ffg.banned.count as usize > MAX_FFG_KEYS
        {
            return Err(SetError::TooBig);
        }
        let tops: Vec<(Hash256, u64)> = drawn.iter().map(|t| (t.hash, t.sum)).collect();
        if drawn.len() != (preimage.count as usize).div_ceil(CHUNK_ITEMS)
            || top_of_chunks(&tops) != Some((preimage.top, preimage.total))
            || rest.count != preimage.rest_count
            || rest.hash(REST_TAGS) != preimage.rest
            || registry.root() != (preimage.registry, preimage.registry_count)
            || FfgChunks::commitment(&ffg_head, &ffg) != preimage.ffg
        {
            return Err(SetError::WrongRoot);
        }
        let checks = [
            ListChecker::new(REST_TAGS, rest),
            ListChecker::new(NODES_TAGS, registry.nodes),
            ListChecker::new(PENDING_TAGS, registry.pending),
            ListChecker::new(TOMBS_TAGS, registry.tombs),
            ListChecker::new(VALIDATORS_TAGS, ffg.validators),
            ListChecker::new(STAKES_TAGS, ffg.stakes),
            ListChecker::new(UNBONDING_TAGS, ffg.unbonding),
            ListChecker::new(PROVEN_TAGS, ffg.proven),
            ListChecker::new(BANNED_TAGS, ffg.banned),
        ];
        Ok(SetPages {
            preimage,
            drawn_tops: drawn,
            meta: registry.meta,
            ffg_head,
            drawn: Vec::new(),
            drawn_run: Vec::new(),
            rest: Vec::new(),
            registry: MemoryDeleg::default(),
            ffg_lists: FfgLists::default(),
            checks,
        })
    }

    fn drawn_whole(&self) -> bool {
        self.drawn.len() >= self.preimage.count as usize
    }

    /// Ok if every list before list `list` (0 the drawn set, then the
    /// checkers' order plus one) is whole.
    fn may_begin(&self, list: usize) -> Result<(), SetError> {
        let before_whole = list == 0
            || (self.drawn_whole() && self.checks[..list - 1].iter().all(ListChecker::complete));
        if before_whole {
            Ok(())
        } else {
            Err(SetError::OutOfOrder)
        }
    }

    /// Adds one page's slices, checking each run as it completes.
    pub fn add(
        &mut self,
        drawn: Vec<Stake>,
        rest: Vec<Stake>,
        registry: RegistryPart,
        finality: FinalityPart,
    ) -> Result<(), SetError> {
        if !drawn.is_empty() {
            self.may_begin(0)?;
        }
        for stake in drawn {
            if self.drawn_whole() {
                return Err(SetError::TooMany);
            }
            if self
                .drawn
                .last()
                .is_some_and(|l| stake.outpoint <= l.outpoint)
            {
                return Err(SetError::OutOfOrder);
            }
            self.drawn_run
                .push((leaf_hash(&stake), stake.amount.units()));
            self.drawn.push(stake);
            if self.drawn_run.len() == CHUNK_ITEMS || self.drawn_whole() {
                let run = (self.drawn.len() - 1) / CHUNK_ITEMS;
                let top = chunk_tops(&self.drawn_run).and_then(|t| t.first().copied());
                let expected = self.drawn_tops.get(run).map(|t| (t.hash, t.sum));
                if top.is_none() || top != expected {
                    return Err(SetError::WrongRoot);
                }
                self.drawn_run.clear();
            }
        }
        if !rest.is_empty() {
            self.may_begin(1)?;
        }
        for stake in rest {
            if self
                .rest
                .last()
                .is_some_and(|l| stake.outpoint <= l.outpoint)
            {
                return Err(SetError::OutOfOrder);
            }
            self.checks[0].push(&leaf_hash(&stake).0)?;
            self.rest.push(stake);
        }
        let RegistryPart {
            nodes,
            entries,
            tombs,
        } = registry;
        if !nodes.is_empty() {
            self.may_begin(2)?;
        }
        for Keyed(key, node) in nodes {
            if self
                .registry
                .nodes
                .last_key_value()
                .is_some_and(|(k, _)| *k >= key)
            {
                return Err(SetError::OutOfOrder);
            }
            self.checks[1].push(&node_leaf(&key, &node).0)?;
            self.registry.nodes.insert(key, node);
        }
        if !entries.is_empty() {
            self.may_begin(3)?;
        }
        for item in entries {
            if self
                .registry
                .entries
                .last_key_value()
                .is_some_and(|(k, _)| *k >= item.0)
            {
                return Err(SetError::OutOfOrder);
            }
            self.checks[2].push(&item.to_bytes())?;
            self.registry.entries.insert(item.0, item.1);
        }
        if !tombs.is_empty() {
            self.may_begin(4)?;
        }
        for item in tombs {
            if self
                .registry
                .tombs
                .last_key_value()
                .is_some_and(|(k, _)| *k >= item.0)
            {
                return Err(SetError::OutOfOrder);
            }
            self.checks[3].push(&item.to_bytes())?;
            self.registry.tombs.insert(item.0, item.1);
        }
        // The finality state's lists: their order is checked when the
        // state is assembled (`FfgState::from_parts`); each item is already
        // the committed one by then.
        let FfgLists {
            validators,
            stakes,
            unbonding,
            proven,
            banned,
        } = finality.lists;
        if !validators.is_empty() {
            self.may_begin(5)?;
        }
        for v in validators {
            self.checks[4].push(&v.to_bytes())?;
            self.ffg_lists.validators.push(v);
        }
        if !stakes.is_empty() {
            self.may_begin(6)?;
        }
        for s in stakes {
            self.checks[5].push(&s.to_bytes())?;
            self.ffg_lists.stakes.push(s);
        }
        if !unbonding.is_empty() {
            self.may_begin(7)?;
        }
        for u in unbonding {
            self.checks[6].push(&u.to_bytes())?;
            self.ffg_lists.unbonding.push(u);
        }
        if !proven.is_empty() {
            self.may_begin(8)?;
        }
        for p in proven {
            self.checks[7].push(&p.to_bytes())?;
            self.ffg_lists.proven.push(p);
        }
        if !banned.is_empty() {
            self.may_begin(9)?;
        }
        for k in banned {
            self.checks[8].push(&k)?;
            self.ffg_lists.banned.push(k);
        }
        Ok(())
    }

    /// The set, the registry and the finality state, once every list is
    /// whole: rebuilt to the root once more.
    pub fn finish(mut self) -> Result<FetchedSet, SetError> {
        if !self.drawn_whole() {
            return Err(SetError::WrongRoot);
        }
        for check in &self.checks {
            check.finish()?;
        }
        self.registry.meta = self.meta;
        let ffg =
            FfgState::from_parts(self.ffg_head, self.ffg_lists).ok_or(SetError::OutOfOrder)?;
        let (registry, registry_count) = registry_root(&self.registry);
        let extras = RootExtras {
            minted: self.preimage.minted,
            ffg: ffg.commitment(),
            registry,
            registry_count,
        };
        match StakeRoot::compute(&self.drawn, &self.rest, self.preimage.active, extras) {
            Some(rebuilt) if rebuilt == self.preimage => Ok(FetchedSet {
                root: rebuilt,
                drawn: self.drawn,
                rest: self.rest,
                registry: self.registry,
                ffg,
            }),
            _ => Err(SetError::WrongRoot),
        }
    }
}

/// A stake set rebuilt to its root: the root, the drawn set and the rest
/// (each in outpoint order), the registry, and the finality state the
/// root commits.
#[derive(Debug)]
pub struct FetchedSet {
    pub root: StakeRoot,
    pub drawn: Vec<Stake>,
    pub rest: Vec<Stake>,
    pub registry: MemoryDeleg,
    pub ffg: FfgState,
}
