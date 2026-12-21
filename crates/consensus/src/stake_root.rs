//! The stake root (spec §4.10, header-v4 §3): a commitment to every unspent
//! stake at a snapshot point, so a light client can derive and check the
//! voter set itself.
//!
//! - The **drawn set** (the eligible stakes not left out for absence) is a
//!   Merkle sum tree in outpoint order, so a draw's weights are committed.
//! - The **rest** (stakes not yet eligible, and eligible ones sitting out) is
//!   a list of leaf hashes committed in chunks ([`crate::chunks`]), so a
//!   light client checks each page of it as it arrives (ADR 0082).
//! - Every leaf is the whole Stake output plus its creation height, and who
//!   votes for it on what terms (`docs/spec/delegation.md` §5).
//! - The root also commits the service-node registry and the minted total,
//!   so a light client starting from a checkpoint can check both.
//!
//! Pairing is as in the block merkle tree: adjacent pairs, and an unpaired
//! last node moves up unchanged. Sums are checked `u64`: totals are below
//! the 21M cap (`< 2^51`).

use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};

use crate::chunks::{ChunkedList, ListTags, CHUNK_ITEMS};
use crate::delegation::{registry_root, MemoryDeleg};
use crate::stake::Stake;

const TAG_LEAF: &str = "KSTD/stake-leaf/v3";
const TAG_NODE: &str = "KSTD/stake-node/v1";
const TAG_ROOT: &str = "KSTD/stake-root/v3";
/// The rest: `Tagged("KSTD/stake-rest/v2", rest_count:u32 | chunk …)`,
/// each chunk `Tagged("KSTD/stake-rest-chunk/v1", leaf hash …)` over up to
/// 1,024 leaves, in outpoint order.
pub const REST_TAGS: ListTags = ListTags {
    list: "KSTD/stake-rest/v2",
    chunk: "KSTD/stake-rest-chunk/v1",
};

/// A leaf: `Tagged("KSTD/stake-leaf/v3", outpoint:36 | height:u32 |
/// amount:u64 | lock:32 | vote_key:33 | reward_lock:32 | voter_key:33 |
/// commission:u16 | node_reward_lock:32 | ffg_key:48 | deposit_sig:96)`:
/// the whole Stake output (so a light client can check a spend's
/// signatures, which commit to it), and who votes for it.
pub fn leaf_hash(stake: &Stake) -> Hash256 {
    let mut buf = Vec::with_capacity(36 + 4 + 8 + 32 + 33 + 32 + 33 + 2 + 32 + 48 + 96);
    stake.outpoint.encode(&mut buf);
    // Heights fit in u32: a coinbase's `lock_time` (a u32) must equal its
    // block's height (spec §7 rule 1), so the chain can't pass 2^32 - 1.
    buf.extend_from_slice(&(stake.height as u32).to_le_bytes());
    stake.amount.encode(&mut buf);
    stake.lock.encode(&mut buf);
    buf.extend_from_slice(&stake.vote_key);
    stake.reward_lock.encode(&mut buf);
    buf.extend_from_slice(&stake.voter_key);
    buf.extend_from_slice(&stake.commission.to_le_bytes());
    stake.node_reward_lock.encode(&mut buf);
    buf.extend_from_slice(&stake.ffg_key);
    buf.extend_from_slice(&stake.deposit_sig);
    Hash256::tagged(TAG_LEAF, &buf)
}

fn node_hash(left: (Hash256, u64), right: (Hash256, u64)) -> Hash256 {
    let mut buf = Vec::with_capacity(80);
    buf.extend_from_slice(left.0.as_bytes());
    buf.extend_from_slice(&left.1.to_le_bytes());
    buf.extend_from_slice(right.0.as_bytes());
    buf.extend_from_slice(&right.1.to_le_bytes());
    Hash256::tagged(TAG_NODE, &buf)
}

/// The preimage of a stake root: everything a light client needs besides
/// the leaves themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StakeRoot {
    /// Top of the drawn set's sum tree; all zero when it is empty.
    pub top: Hash256,
    /// Total amount of the drawn set, in base units.
    pub total: u64,
    /// Stakes in the drawn set.
    pub count: u32,
    /// Whether voting is active for the period (decided before absence,
    /// ADR 0054); not derivable from `count`.
    pub active: bool,
    /// Hash of the rest: every other unspent stake.
    pub rest: Hash256,
    /// Stakes in the rest.
    pub rest_count: u32,
    /// The chain's minted total at the snapshot point.
    pub minted: u64,
    /// The service-node registry ([`registry_root`]).
    pub registry: Hash256,
    pub registry_count: u32,
    /// The finality state at the snapshot point (`finality.md` §14).
    pub ffg: Hash256,
}

/// What the root commits besides the stakes: the minted total, the
/// service-node registry and the finality state, at the snapshot point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RootExtras {
    pub minted: u64,
    pub registry: Hash256,
    pub registry_count: u32,
    pub ffg: Hash256,
}

impl RootExtras {
    /// Nothing minted, no node registered, finality's genesis state.
    pub fn empty() -> Self {
        let (registry, registry_count) = registry_root(&MemoryDeleg::default());
        RootExtras {
            minted: 0,
            registry,
            registry_count,
            ffg: crate::ffg_state::FfgState::genesis().commitment(),
        }
    }
}

impl StakeRoot {
    /// `Tagged("KSTD/stake-root/v3", top | total:u64 | count:u32 |
    /// active:u8 | rest:32 | rest_count:u32 | minted:u64 | registry:32 |
    /// registry_count:u32 | ffg:32)`.
    pub fn hash(&self) -> Hash256 {
        let mut buf = Vec::with_capacity(32 + 8 + 4 + 1 + 32 + 4 + 8 + 32 + 4 + 32);
        buf.extend_from_slice(self.top.as_bytes());
        buf.extend_from_slice(&self.total.to_le_bytes());
        buf.extend_from_slice(&self.count.to_le_bytes());
        buf.push(u8::from(self.active));
        buf.extend_from_slice(self.rest.as_bytes());
        buf.extend_from_slice(&self.rest_count.to_le_bytes());
        buf.extend_from_slice(&self.minted.to_le_bytes());
        buf.extend_from_slice(self.registry.as_bytes());
        buf.extend_from_slice(&self.registry_count.to_le_bytes());
        buf.extend_from_slice(self.ffg.as_bytes());
        Hash256::tagged(TAG_ROOT, &buf)
    }

    /// What this root commits besides the stakes.
    pub fn extras(&self) -> RootExtras {
        RootExtras {
            minted: self.minted,
            registry: self.registry,
            registry_count: self.registry_count,
            ffg: self.ffg,
        }
    }

    /// The root of no stakes at all, with voting not active: genesis's, and
    /// the first period's.
    pub fn empty() -> StakeRoot {
        let extras = RootExtras::empty();
        StakeRoot {
            top: Hash256::ZERO,
            total: 0,
            count: 0,
            active: false,
            rest: ChunkedList::default().hash(REST_TAGS),
            rest_count: 0,
            minted: extras.minted,
            registry: extras.registry,
            registry_count: extras.registry_count,
            ffg: extras.ffg,
        }
    }

    /// The root of `drawn` (the drawn set) and `rest`, both in any order;
    /// each is sorted by outpoint here. `None` if an outpoint appears twice
    /// (within a group or in both), which would make the order, and so the
    /// root, ambiguous; or if an amount sum overflows, which the supply cap
    /// rules out. A light client computes this from sets peers supply, so
    /// neither is assumed.
    pub fn compute(
        drawn: &[Stake],
        rest: &[Stake],
        active: bool,
        extras: RootExtras,
    ) -> Option<StakeRoot> {
        let mut drawn: Vec<&Stake> = drawn.iter().collect();
        drawn.sort_unstable_by_key(|s| s.outpoint);
        let mut rest: Vec<&Stake> = rest.iter().collect();
        rest.sort_unstable_by_key(|s| s.outpoint);
        let mut all: Vec<_> = drawn.iter().chain(&rest).map(|s| s.outpoint).collect();
        all.sort_unstable();
        if all.windows(2).any(|w| w[0] == w[1]) {
            return None;
        }
        let count = u32::try_from(drawn.len()).ok()?;
        let rest_count = u32::try_from(rest.len()).ok()?;
        let leaves: Vec<(Hash256, u64)> = drawn
            .iter()
            .map(|s| (leaf_hash(s), s.amount.units()))
            .collect();
        let (top, total) = tree_top(&leaves)?;
        let rest_list = ChunkedList::of(REST_TAGS, rest.iter().map(|s| leaf_hash(s).0));
        Some(StakeRoot {
            top,
            total,
            count,
            active,
            rest: rest_list.hash(REST_TAGS),
            rest_count,
            minted: extras.minted,
            registry: extras.registry,
            registry_count: extras.registry_count,
            ffg: extras.ffg,
        })
    }
}

impl Encode for StakeRoot {
    fn encode(&self, out: &mut Vec<u8>) {
        self.top.encode(out);
        out.extend_from_slice(&self.total.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.push(u8::from(self.active));
        self.rest.encode(out);
        out.extend_from_slice(&self.rest_count.to_le_bytes());
        out.extend_from_slice(&self.minted.to_le_bytes());
        self.registry.encode(out);
        out.extend_from_slice(&self.registry_count.to_le_bytes());
        self.ffg.encode(out);
    }
}

impl Decode for StakeRoot {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(StakeRoot {
            top: Hash256::decode(r)?,
            total: r.u64()?,
            count: r.u32()?,
            active: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::Invalid("active must be 0 or 1")),
            },
            rest: Hash256::decode(r)?,
            rest_count: r.u32()?,
            minted: r.u64()?,
            registry: Hash256::decode(r)?,
            registry_count: r.u32()?,
            ffg: Hash256::decode(r)?,
        })
    }
}

/// The level above `level`: adjacent pairs joined, an unpaired last node
/// carried up unchanged. `None` if a sum overflows.
fn parent_level(level: &[(Hash256, u64)]) -> Option<Vec<(Hash256, u64)>> {
    let mut next = Vec::with_capacity(level.len().div_ceil(2));
    for pair in level.chunks(2) {
        next.push(match *pair {
            [l, r] => (node_hash(l, r), l.1.checked_add(r.1)?),
            // chunks(2) never yields an empty slice.
            _ => pair[0],
        });
    }
    Some(next)
}

/// The top of a sum tree over `(hash, amount)` leaves, and its total.
fn tree_top(leaves: &[(Hash256, u64)]) -> Option<(Hash256, u64)> {
    if leaves.is_empty() {
        return Some((Hash256::ZERO, 0));
    }
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        level = parent_level(&level)?;
    }
    Some(level[0])
}

/// The drawn set's sum tree cut at the level where each node covers
/// [`CHUNK_ITEMS`] leaves (the last node fewer): with pairing as here, each
/// is the top of its run of leaves alone, and [`top_of_chunks`] of them is
/// the tree's top. A light client checks the drawn set page by page
/// against them (ADR 0082). `None` if a sum overflows.
pub fn chunk_tops(leaves: &[(Hash256, u64)]) -> Option<Vec<(Hash256, u64)>> {
    leaves.chunks(CHUNK_ITEMS).map(tree_top).collect()
}

/// The top and total of the tree whose [`chunk_tops`] are `tops`.
pub fn top_of_chunks(tops: &[(Hash256, u64)]) -> Option<(Hash256, u64)> {
    tree_top(tops)
}

/// One step of a branch: the sibling's hash and sum. Levels where the node
/// moves up unpaired have no step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchStep {
    pub hash: Hash256,
    pub sum: u64,
}

/// The branch for the leaf at `index` among `leaves` (in tree order).
pub fn branch(leaves: &[(Hash256, u64)], mut index: usize) -> Option<Vec<BranchStep>> {
    if index >= leaves.len() {
        return None;
    }
    let mut steps = Vec::new();
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        let sibling = index ^ 1;
        if sibling < level.len() {
            let (hash, sum) = level[sibling];
            steps.push(BranchStep { hash, sum });
        }
        level = parent_level(&level)?;
        index /= 2;
    }
    Some(steps)
}

/// Checks that `stake` sits at `index` in the drawn set that `root`
/// describes, and returns its offset: the sum of every stake before it,
/// which places it on the draw's number line. The leaf hash and amount are
/// both taken from `stake`, so they can't be supplied apart. The branch's
/// shape is derived from `(index, root.count)`; a branch of any other
/// length, or whose sums don't add up to `root.total`, is refused.
pub fn verify_branch(
    root: &StakeRoot,
    stake: &Stake,
    mut index: usize,
    steps: &[BranchStep],
) -> Option<u64> {
    let mut width = usize::try_from(root.count).ok()?;
    if index >= width {
        return None;
    }
    let (mut hash, mut sum, mut offset) = (leaf_hash(stake), stake.amount.units(), 0u64);
    let mut steps = steps.iter();
    while width > 1 {
        let sibling = index ^ 1;
        if sibling < width {
            let step = steps.next()?;
            if index.is_multiple_of(2) {
                hash = node_hash((hash, sum), (step.hash, step.sum));
            } else {
                hash = node_hash((step.hash, step.sum), (hash, sum));
                offset = offset.checked_add(step.sum)?;
            }
            sum = sum.checked_add(step.sum)?;
        }
        width = width.div_ceil(2);
        index /= 2;
    }
    if steps.next().is_some() || hash != root.top || sum != root.total {
        return None;
    }
    Some(offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tx::{LockHash, OutPoint};
    use keystead_common::Amount;
    use proptest::prelude::*;

    fn stake(n: u32, amount: u64) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&n.to_le_bytes()),
                vout: n,
            },
            amount: Amount::from_units(amount),
            lock: LockHash([1; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([3; 32]),
            height: u64::from(n),
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: crate::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    fn sorted(stakes: &[Stake]) -> Vec<Stake> {
        let mut sorted = stakes.to_vec();
        sorted.sort_unstable_by_key(|s| s.outpoint);
        sorted
    }

    fn leaves(stakes: &[Stake]) -> Vec<(Hash256, u64)> {
        sorted(stakes)
            .iter()
            .map(|s| (leaf_hash(s), s.amount.units()))
            .collect()
    }

    #[test]
    fn the_chunk_tops_rebuild_the_top() {
        for n in [0usize, 1, 2, 1023, 1024, 1025, 2047, 2048, 2049, 3073] {
            let leaves: Vec<(Hash256, u64)> = (0..n)
                .map(|i| {
                    (
                        Hash256::tagged("t", &(i as u64).to_le_bytes()),
                        i as u64 + 1,
                    )
                })
                .collect();
            let tops = chunk_tops(&leaves).unwrap();
            assert_eq!(tops.len(), n.div_ceil(CHUNK_ITEMS));
            assert_eq!(top_of_chunks(&tops), tree_top(&leaves), "{n}");
            // Each is the top of its own run.
            for (i, run) in leaves.chunks(CHUNK_ITEMS).enumerate() {
                assert_eq!(Some(tops[i]), tree_top(run));
            }
        }
    }

    #[test]
    fn an_empty_set_has_a_zero_top_and_a_fixed_rest() {
        let root = StakeRoot::compute(&[], &[], false, RootExtras::empty()).unwrap();
        assert_eq!(root, StakeRoot::empty());
        assert_eq!((root.top, root.total, root.count), (Hash256::ZERO, 0, 0));
        assert_eq!(
            root.rest,
            Hash256::tagged(REST_TAGS.list, &0u32.to_le_bytes())
        );
        assert_eq!(root.rest_count, 0);
    }

    #[test]
    fn the_order_stakes_arrive_in_doesnt_matter() {
        let set: Vec<Stake> = (1..=7).map(|n| stake(n, u64::from(n) * 1_000)).collect();
        let mut reversed = set.clone();
        reversed.reverse();
        assert_eq!(
            StakeRoot::compute(&set, &set[..2], true, RootExtras::empty()),
            StakeRoot::compute(&reversed, &[set[1], set[0]], true, RootExtras::empty())
        );
    }

    #[test]
    fn active_and_rest_change_the_root() {
        let set: Vec<Stake> = (1..=3).map(|n| stake(n, 10)).collect();
        let a = StakeRoot::compute(&set, &[], true, RootExtras::empty()).unwrap();
        let b = StakeRoot::compute(&set, &[], false, RootExtras::empty()).unwrap();
        let c = StakeRoot::compute(&set, &[stake(9, 10)], true, RootExtras::empty()).unwrap();
        assert_ne!(a.hash(), b.hash());
        assert_ne!(a.hash(), c.hash());
        assert_eq!(a.top, c.top, "the rest doesn't touch the drawn tree");
        assert_eq!(StakeRoot::from_bytes(&c.to_bytes()), Ok(c));
    }

    #[test]
    fn a_wrong_shape_or_sum_is_refused() {
        let set: Vec<Stake> = (1..=5).map(|n| stake(n, u64::from(n) * 100)).collect();
        let root = StakeRoot::compute(&set, &[], true, RootExtras::empty()).unwrap();
        let tree = leaves(&set);
        let ordered = sorted(&set);
        let s2 = &ordered[2];
        let steps = branch(&tree, 2).unwrap();
        assert!(verify_branch(&root, s2, 2, &steps).is_some());
        // A tampered sibling sum.
        let mut bad = steps.clone();
        bad[0].sum += 1;
        assert!(verify_branch(&root, s2, 2, &bad).is_none());
        // One step too many, or too few.
        let mut long = steps.clone();
        long.push(steps[0]);
        assert!(verify_branch(&root, s2, 2, &long).is_none());
        assert!(verify_branch(&root, s2, 2, &steps[1..]).is_none());
        // The right branch at the wrong index, or another stake's amount.
        assert!(verify_branch(&root, s2, 3, &steps).is_none());
        let mut richer = *s2;
        richer.amount = Amount::from_units(s2.amount.units() + 1);
        assert!(verify_branch(&root, &richer, 2, &steps).is_none());
        // Past the end, and an empty set.
        assert!(verify_branch(&root, s2, 5, &steps).is_none());
        let empty = StakeRoot::compute(&[], &[], true, RootExtras::empty()).unwrap();
        assert!(verify_branch(&empty, s2, 0, &[]).is_none());
        // One stake: the leaf is the top, with no steps, and its amount must
        // be the total.
        let one = StakeRoot::compute(&[*s2], &[], true, RootExtras::empty()).unwrap();
        assert_eq!(verify_branch(&one, s2, 0, &[]), Some(0));
        assert!(verify_branch(&one, &richer, 0, &[]).is_none());
    }

    #[test]
    fn a_repeated_outpoint_has_no_root() {
        let a = stake(1, 10);
        let mut twin = a;
        twin.amount = Amount::from_units(99);
        assert!(StakeRoot::compute(&[a, twin], &[], true, RootExtras::empty()).is_none());
        assert!(StakeRoot::compute(&[a], &[twin], true, RootExtras::empty()).is_none());
        assert!(StakeRoot::compute(&[], &[a, a], true, RootExtras::empty()).is_none());
    }

    #[test]
    fn a_malformed_root_doesnt_decode() {
        let root = StakeRoot::compute(&[stake(1, 10)], &[], true, RootExtras::empty()).unwrap();
        let bytes = root.to_bytes();
        let mut bad_flag = bytes.clone();
        bad_flag[32 + 8 + 4] = 2;
        assert!(StakeRoot::from_bytes(&bad_flag).is_err());
        assert!(StakeRoot::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        let mut long = bytes.clone();
        long.push(0);
        assert!(StakeRoot::from_bytes(&long).is_err());
    }

    proptest! {
        /// Every leaf's branch verifies against the root, and gives the sum
        /// of the stakes before it as its offset.
        #[test]
        fn every_branch_verifies_with_its_offset(
            amounts in proptest::collection::vec(1u64..1_000_000_000_000, 1..40),
        ) {
            let set: Vec<Stake> = amounts
                .iter()
                .enumerate()
                .map(|(i, &a)| stake(i as u32, a))
                .collect();
            let root = StakeRoot::compute(&set, &[], true, RootExtras::empty()).unwrap();
            let tree = leaves(&set);
            let mut before = 0u64;
            for (i, stake) in sorted(&set).iter().enumerate() {
                let steps = branch(&tree, i).unwrap();
                prop_assert_eq!(verify_branch(&root, stake, i, &steps), Some(before));
                before += stake.amount.units();
            }
            prop_assert_eq!(before, root.total);
        }
    }
}
