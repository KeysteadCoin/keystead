//! What a node stores to serve light clients (header-v4 §5): each block's
//! `Votes` reply, and each voter period's `StakeDiff` and `StakeSet` pages.
//! All of it is built once, when a block is connected, so serving is a
//! lookup; it lives in its own column and goes when the block is
//! disconnected.

use keystead_common::codec::write_vec;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
use keystead_consensus::block::TailProof;
use keystead_consensus::chunks::ChunkedList;
use keystead_consensus::delegation::{registry_lists, Keyed, MemoryDeleg, RegistryLists};
use keystead_consensus::ffg_state::{
    FfgChunks, FfgState, ProvenCodec, StakeCodec, UnbondingCodec, ValidatorCodec,
};
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::{chunk_tops, leaf_hash, StakeRoot, REST_TAGS};
use keystead_consensus::tx::OutputKind;
use keystead_consensus::vote::{Vote, MAX_VOTES};
use keystead_consensus::Tx;
use keystead_wire::{
    ChunkTop, FinalityPart, RegistryPart, SetIndex, StakeDiffEntry, MAX_STAKE_DIFF_ENTRIES,
    MAX_STAKE_PAGE_BYTES, MAX_STAKE_SET_ENTRIES,
};

/// A block's `Votes` reply, less the block hash it is stored under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VotesReply {
    pub votes: Vec<Vote>,
    pub tail: TailProof,
    /// Whether this block's votes cancelled its parent.
    pub parent_cancelled: bool,
}

impl Encode for VotesReply {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.votes);
        self.tail.encode(out);
        out.push(u8::from(self.parent_cancelled));
    }
}

impl Decode for VotesReply {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(VotesReply {
            votes: r.vec(MAX_VOTES)?,
            tail: TailProof::decode(r)?,
            parent_cancelled: r.u8()? != 0,
        })
    }
}

/// One stored `StakeDiff` page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffPage {
    pub last: bool,
    /// The period's stake root's finality-state field.
    pub ffg: Hash256,
    pub entries: Vec<StakeDiffEntry>,
}

impl Encode for DiffPage {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.last));
        self.ffg.encode(out);
        write_vec(out, &self.entries);
    }
}

impl Decode for DiffPage {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(DiffPage {
            last: r.u8()? != 0,
            ffg: Hash256::decode(r)?,
            entries: r.vec(MAX_STAKE_DIFF_ENTRIES)?,
        })
    }
}

/// One stored `StakeSet` page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetPage {
    pub last: bool,
    pub drawn: Vec<Stake>,
    pub rest: Vec<Stake>,
    pub registry: RegistryPart,
    /// The finality state at the period's snapshot point (`finality.md`
    /// §14), so a light client can start from an assumed checkpoint.
    pub finality: FinalityPart,
    /// The set's index (ADR 0082), on the first page only: stored with
    /// the pages, so it goes when they do.
    pub index: Option<SetIndex>,
}

impl Encode for SetPage {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.last));
        write_vec(out, &self.drawn);
        write_vec(out, &self.rest);
        self.registry.encode(out);
        self.finality.encode(out);
        match &self.index {
            Some(index) => {
                out.push(1);
                index.encode(out);
            }
            None => out.push(0),
        }
    }
}

impl Decode for SetPage {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SetPage {
            last: r.u8()? != 0,
            drawn: r.vec(MAX_STAKE_SET_ENTRIES)?,
            rest: r.vec(MAX_STAKE_SET_ENTRIES)?,
            registry: RegistryPart::decode(r)?,
            finality: FinalityPart::decode(r)?,
            index: match r.u8()? {
                0 => None,
                1 => Some(SetIndex::decode(r)?),
                _ => return Err(DecodeError::Invalid("index flag")),
            },
        })
    }
}

/// How many pages a period's first block stored: removed with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageCounts {
    pub diff: u32,
    pub set: u32,
}

impl Encode for PageCounts {
    fn encode(&self, out: &mut Vec<u8>) {
        self.diff.encode(out);
        self.set.encode(out);
    }
}

impl Decode for PageCounts {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(PageCounts {
            diff: r.u32()?,
            set: r.u32()?,
        })
    }
}

fn key(tag: u8, block: &Hash256) -> Vec<u8> {
    let mut key = vec![tag];
    key.extend_from_slice(&block.0);
    key
}

fn page_key(tag: u8, block: &Hash256, page: u32) -> Vec<u8> {
    let mut key = key(tag, block);
    // Big-endian, so a block's pages sort in order.
    key.extend_from_slice(&page.to_be_bytes());
    key
}

pub fn votes_key(block: &Hash256) -> Vec<u8> {
    key(b'v', block)
}

pub fn counts_key(period_start: &Hash256) -> Vec<u8> {
    key(b'n', period_start)
}

pub fn diff_key(period_start: &Hash256, page: u32) -> Vec<u8> {
    page_key(b'd', period_start, page)
}

pub fn set_key(period_start: &Hash256, page: u32) -> Vec<u8> {
    page_key(b's', period_start, page)
}

/// Whether `tx` spends or creates a stake: the transactions a block's
/// stake-change leaf points to (spec §4.1): it spends or creates stakes, or
/// carries a delegation or service-node record (`docs/spec/delegation.md`
/// §5).
pub fn is_stake_tx(tx: &Tx) -> bool {
    !tx.is_coinbase()
        && (tx
            .outputs
            .iter()
            .any(|o| o.kind == OutputKind::Unbonding || o.is_stake())
            || tx.extensions.iter().any(|e| {
                e.kind == keystead_consensus::delegation::NODE_RECORD
                    || e.kind == keystead_consensus::delegation::DELEGATION_RECORD
            }))
}

/// Splits `entries` into pages of at most [`MAX_STAKE_PAGE_BYTES`], in
/// order. Always at least one page, the last marked so.
pub fn diff_pages(entries: Vec<StakeDiffEntry>, ffg: Hash256) -> Vec<DiffPage> {
    let mut pages = vec![DiffPage {
        last: false,
        ffg,
        entries: Vec::new(),
    }];
    let mut size = 0usize;
    for entry in entries {
        let len = entry.to_bytes().len();
        // A transaction is at most 100,000 bytes, so an entry always fits
        // an empty page.
        if size + len > MAX_STAKE_PAGE_BYTES && size > 0 {
            pages.push(DiffPage {
                last: false,
                ffg,
                entries: Vec::new(),
            });
            size = 0;
        }
        size += len;
        if let Some(page) = pages.last_mut() {
            page.entries.push(entry);
        }
    }
    if let Some(page) = pages.last_mut() {
        page.last = true;
    }
    pages
}

/// One item of a stake set's stream, in the order it is paged.
enum SetItem {
    Drawn(Stake),
    Rest(Stake),
    Node(Keyed<keystead_consensus::delegation::NodeKey, keystead_consensus::delegation::NodeState>),
    Entry(Keyed<keystead_consensus::OutPoint, keystead_consensus::delegation::MapEntry>),
    Tomb(Keyed<keystead_consensus::delegation::NodeKey, u32>),
    Validator(ValidatorCodec),
    FfgStake(StakeCodec),
    Unbonding(UnbondingCodec),
    Proven(ProvenCodec),
    Banned(keystead_consensus::bls::FfgKey),
}

/// The index of the set behind `root` (ADR 0082): the drawn set's
/// tree nodes over each run of 1,024 leaves, and every other list as its
/// count and chunk hashes. `drawn` and `rest` are in outpoint order.
pub fn set_index(
    root: &StakeRoot,
    drawn: &[Stake],
    rest: &[Stake],
    ffg: &FfgState,
    lists: SetLists,
) -> SetIndex {
    let leaves: Vec<(Hash256, u64)> = drawn
        .iter()
        .map(|s| (leaf_hash(s), s.amount.units()))
        .collect();
    // The root was computed from these stakes, so their sums fit.
    let drawn = chunk_tops(&leaves)
        .unwrap_or_default()
        .into_iter()
        .map(|(hash, sum)| ChunkTop { hash, sum })
        .collect();
    SetIndex {
        preimage: *root,
        drawn,
        rest: ChunkedList::of(REST_TAGS, rest.iter().map(|s| leaf_hash(s).0)),
        registry: lists.registry,
        ffg_head: ffg.head(),
        ffg: lists.ffg,
    }
}

/// The registry's and finality state's lists as a stake root commits them
/// (ADR 0082): hashed once, for both the root and the served index.
#[derive(Clone, Debug)]
pub struct SetLists {
    pub registry: RegistryLists,
    pub ffg: FfgChunks,
}

impl SetLists {
    pub fn of(registry: &MemoryDeleg, ffg: &FfgState) -> SetLists {
        SetLists {
            registry: registry_lists(registry),
            ffg: ffg.chunk_lists(),
        }
    }
}

/// Splits the drawn set, then the rest, then the registry (nodes,
/// delegations, tombstones), then the finality state's five lists
/// (`finality.md` §14) into pages of at most [`MAX_STAKE_PAGE_BYTES`],
/// keeping every order. The first page carries the set's index. Always at
/// least one page.
pub fn set_pages(
    drawn: Vec<Stake>,
    rest: Vec<Stake>,
    registry: &MemoryDeleg,
    root: &StakeRoot,
    ffg: &FfgState,
    lists: SetLists,
) -> Vec<SetPage> {
    let index = set_index(root, &drawn, &rest, ffg, lists);
    let blank = || SetPage {
        last: false,
        drawn: Vec::new(),
        rest: Vec::new(),
        registry: RegistryPart::default(),
        finality: FinalityPart::default(),
        index: None,
    };
    let lists = ffg.lists();
    let mut pages = vec![SetPage {
        index: Some(index),
        ..blank()
    }];
    let mut size = 0usize;
    let items = drawn
        .into_iter()
        .map(SetItem::Drawn)
        .chain(rest.into_iter().map(SetItem::Rest))
        .chain(
            registry
                .nodes
                .iter()
                .map(|(k, v)| SetItem::Node(Keyed(*k, v.clone()))),
        )
        .chain(
            registry
                .entries
                .iter()
                .map(|(k, v)| SetItem::Entry(Keyed(*k, *v))),
        )
        .chain(
            registry
                .tombs
                .iter()
                .map(|(k, v)| SetItem::Tomb(Keyed(*k, *v))),
        )
        .chain(lists.validators.into_iter().map(SetItem::Validator))
        .chain(lists.stakes.into_iter().map(SetItem::FfgStake))
        .chain(lists.unbonding.into_iter().map(SetItem::Unbonding))
        .chain(lists.proven.into_iter().map(SetItem::Proven))
        .chain(lists.banned.into_iter().map(SetItem::Banned));
    for item in items {
        let len = match &item {
            SetItem::Drawn(s) | SetItem::Rest(s) => s.to_bytes().len(),
            SetItem::Node(n) => n.to_bytes().len(),
            SetItem::Entry(e) => e.to_bytes().len(),
            SetItem::Tomb(t) => t.to_bytes().len(),
            SetItem::Validator(v) => v.to_bytes().len(),
            SetItem::FfgStake(s) => s.to_bytes().len(),
            SetItem::Unbonding(u) => u.to_bytes().len(),
            SetItem::Proven(p) => p.to_bytes().len(),
            SetItem::Banned(k) => k.len(),
        };
        if size + len > MAX_STAKE_PAGE_BYTES {
            pages.push(blank());
            size = 0;
        }
        size += len;
        if let Some(page) = pages.last_mut() {
            match item {
                SetItem::Drawn(s) => page.drawn.push(s),
                SetItem::Rest(s) => page.rest.push(s),
                SetItem::Node(n) => page.registry.nodes.push(n),
                SetItem::Entry(e) => page.registry.entries.push(e),
                SetItem::Tomb(t) => page.registry.tombs.push(t),
                SetItem::Validator(v) => page.finality.lists.validators.push(v),
                SetItem::FfgStake(s) => page.finality.lists.stakes.push(s),
                SetItem::Unbonding(u) => page.finality.lists.unbonding.push(u),
                SetItem::Proven(p) => page.finality.lists.proven.push(p),
                SetItem::Banned(k) => page.finality.lists.banned.push(k),
            }
        }
    }
    if let Some(page) = pages.last_mut() {
        page.last = true;
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::{LockHash, OutPoint};

    fn stake(n: u32) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&n.to_le_bytes()),
                vout: 0,
            },
            amount: Amount::from_units(10),
            lock: LockHash([1; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([3; 32]),
            height: 1,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    #[test]
    fn stake_sets_page_within_the_limit_and_keep_their_order() {
        let mut drawn: Vec<Stake> = (0..10_000).map(stake).collect();
        drawn.sort_unstable_by_key(|s| s.outpoint);
        let mut rest: Vec<Stake> = (10_000..13_000).map(stake).collect();
        rest.sort_unstable_by_key(|s| s.outpoint);
        let extras = keystead_consensus::stake_root::RootExtras {
            minted: 5,
            ..keystead_consensus::stake_root::RootExtras::empty()
        };
        let root = StakeRoot::compute(&drawn, &rest, true, extras).unwrap();
        let pages = set_pages(
            drawn.clone(),
            rest.clone(),
            &MemoryDeleg::default(),
            &root,
            &FfgState::genesis(),
            SetLists::of(&MemoryDeleg::default(), &FfgState::genesis()),
        );
        assert!(pages.len() > 1);
        // The index rides on the first page alone.
        let index = pages[0].index.as_ref().unwrap();
        assert_eq!(index.preimage, root);
        assert_eq!(index.drawn.len(), 10);
        assert_eq!(index.rest.count, 3_000);
        assert_eq!(index.rest.hash(REST_TAGS), root.rest);
        assert!(pages[1..].iter().all(|p| p.index.is_none()));
        for page in &pages {
            let bytes = page.drawn.len() * 216 + page.rest.len() * 216;
            assert!(bytes <= MAX_STAKE_PAGE_BYTES);
            assert!(page.drawn.len() + page.rest.len() <= MAX_STAKE_SET_ENTRIES);
        }
        assert!(pages[..pages.len() - 1].iter().all(|p| !p.last));
        assert!(pages[pages.len() - 1].last);
        let back: Vec<Stake> = pages.iter().flat_map(|p| p.drawn.clone()).collect();
        assert_eq!(back, drawn);
        let back: Vec<Stake> = pages.iter().flat_map(|p| p.rest.clone()).collect();
        assert_eq!(back, rest);
        // Nothing at all is still one page, the last.
        let empty = set_pages(
            Vec::new(),
            Vec::new(),
            &MemoryDeleg::default(),
            &StakeRoot::empty(),
            &FfgState::genesis(),
            SetLists::of(&MemoryDeleg::default(), &FfgState::genesis()),
        );
        assert_eq!(empty.len(), 1);
        assert!(empty[0].last);
    }

    #[test]
    fn diff_pages_stay_within_the_limit() {
        let entry = |n: u32| StakeDiffEntry {
            height: 1,
            tx: Tx {
                version: 2,
                inputs: Vec::new(),
                outputs: Vec::new(),
                lock_time: n,
                extensions: Vec::new(),
            },
            index: n,
            branch: vec![Hash256::ZERO; 20],
        };
        let entries: Vec<StakeDiffEntry> = (0..3_000).map(entry).collect();
        let pages = diff_pages(entries.clone(), Hash256::ZERO);
        assert!(pages.len() > 1);
        for page in &pages {
            let bytes: usize = page.entries.iter().map(|e| e.to_bytes().len()).sum();
            assert!(bytes <= MAX_STAKE_PAGE_BYTES);
        }
        let back: Vec<StakeDiffEntry> = pages.iter().flat_map(|p| p.entries.clone()).collect();
        assert_eq!(back, entries);
        assert!(pages.last().is_some_and(|p| p.last));
        let empty = diff_pages(Vec::new(), Hash256::ZERO);
        assert_eq!(empty.len(), 1);
        assert!(empty[0].last && empty[0].entries.is_empty());
    }
}
