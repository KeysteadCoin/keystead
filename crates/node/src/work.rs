//! Lets a miner running in the same process (the wallet's miner tab) take
//! its work straight from this node.

use std::collections::BTreeMap;
use std::sync::Arc;

use keystead_common::Hash256;
use keystead_consensus::auxpow::AuxPow;
use keystead_consensus::block::PowProof;
use keystead_consensus::multi::{SCRYPT, SHA256D};
use keystead_consensus::{Block, LockHash};
use keystead_miner::{WorkError, WorkSource};

use crate::chain::{Accepted, ChainError};
use crate::miner::{build_template_carrying, TemplateError};
use crate::node::{lock, unix_now, Node};

pub struct NodeWork(pub Arc<Node>);

/// Builds the next block on `node`'s tip paying `finder`.
pub fn template(node: &Node, finder: LockHash) -> Result<Block, WorkError> {
    // Fetched before the chain lock is taken (it takes that lock itself).
    // If the tip moves in between, the votes simply do not match and the
    // miner is told to wait.
    let votes = node.votes_for_tip();
    // The evidence's signatures, checked before the chain lock is taken.
    node.check_template_evidence();
    let chain = lock(&node.chain);
    let finality = node.finality_for(&chain);
    let mempool = lock(&node.mempool);
    build_template_carrying(&chain, &mempool, finder, unix_now(), &votes, 0, &finality)
        .map_err(work_error)
}

/// A template refusal for the miner: the cap keeps its type, so the wallet
/// can name the lane and suggest another rather than show the text.
fn work_error(e: TemplateError) -> WorkError {
    match e {
        TemplateError::Capped(algo) => WorkError::Capped(algo),
        other => WorkError::Other(other.to_string()),
    }
}

/// As [`template`], for the algorithm `algo` (multi-algo §1).
pub fn template_for(node: &Node, finder: LockHash, algo: u8) -> Result<Block, WorkError> {
    // Fetched before the chain lock is taken (it takes that lock itself).
    let votes = node.votes_for_tip();
    // The evidence's signatures, checked before the chain lock is taken.
    node.check_template_evidence();
    let chain = lock(&node.chain);
    let finality = node.finality_for(&chain);
    let mempool = lock(&node.mempool);
    build_template_carrying(
        &chain,
        &mempool,
        finder,
        unix_now(),
        &votes,
        algo,
        &finality,
    )
    .map_err(work_error)
}

/// Submits a mined block. A block that lost a race to another one at the
/// same height is reported as an error, since it earns nothing.
pub fn submit(node: &Node, block: &Block) -> Result<(), WorkError> {
    match node.submit_block(block, None) {
        Ok(Accepted::NewTip { .. }) => Ok(()),
        Ok(Accepted::AlreadyKnown) => Err(WorkError::Other("block was already submitted".into())),
        Ok(Accepted::SideChain) => Err(WorkError::Other(
            "another block got there first; this one is not on the main chain".into(),
        )),
        Err(e) => Err(WorkError::Other(e.to_string())),
    }
}

/// Blocks kept for merged-mining pool software (each up to about 1 MB): at
/// most [`MAX_AUX_PER_ADDRESS`] for one payout address and
/// [`MAX_AUX_BLOCKS`] in all, all of them dropped when the tip moves. Pools
/// ask for a new one every few seconds. Kept per address so that one
/// pool's asking can't push out the block another pool is still mining: a
/// proof for a dropped block finds nothing to attach to, and the block is
/// lost (docs/plans/asic-lanes.md, part 1).
pub const MAX_AUX_PER_ADDRESS: usize = 16;
pub const MAX_AUX_BLOCKS: usize = 48;

/// A block handed to merged-mining pool software, and who it pays.
pub struct AuxEntry {
    pub finder: LockHash,
    pub block: Block,
}

/// What `createauxblock` and `getauxblock` use when the caller doesn't say
/// (`--auxpow-algo`, `--aux-address`). Dogecoin's `createauxblock` takes
/// only an address, so a Scrypt pool calling it that way needs the node
/// to default to Scrypt; Namecoin's `getauxblock` takes no address at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuxDefaults {
    pub algo: u8,
    pub address: Option<LockHash>,
}

impl Default for AuxDefaults {
    fn default() -> Self {
        AuxDefaults {
            algo: SHA256D,
            address: None,
        }
    }
}

/// Which kept block makes room for one more paying `finder`, if any must:
/// `finder`'s own oldest when it has its fill, otherwise, when all places
/// are taken, the oldest of whichever address holds the most (the earliest
/// timestamp, then the lowest hash, so the choice is the same every time).
fn aux_victim(kept: &BTreeMap<Hash256, AuxEntry>, finder: LockHash) -> Option<Hash256> {
    let mut counts: BTreeMap<LockHash, usize> = BTreeMap::new();
    for e in kept.values() {
        *counts.entry(e.finder).or_default() += 1;
    }
    let from = if counts.get(&finder).copied().unwrap_or(0) >= MAX_AUX_PER_ADDRESS {
        finder
    } else if kept.len() >= MAX_AUX_BLOCKS {
        // The first of the busiest, in address order.
        let most = counts.values().copied().max()?;
        *counts.iter().find(|(_, n)| **n == most)?.0
    } else {
        return None;
    };
    kept.iter()
        .filter(|(_, e)| e.finder == from)
        .min_by_key(|(h, e)| (e.block.header.time, **h))
        .map(|(h, _)| *h)
}

/// Builds a block for merged mining (multi-algo §5): a SHA-256d or Scrypt
/// block with a zero nonce, kept until a proof for it comes back through
/// [`submit_aux_block`] or the tip moves on. Returns the block and its
/// height, read under the same lock.
pub fn create_aux_block(
    node: &Node,
    finder: LockHash,
    algo: u8,
) -> Result<(Block, u64), WorkError> {
    if algo != SHA256D && algo != SCRYPT {
        return Err(WorkError::Other(
            "merged mining is for SHA-256d and Scrypt blocks only".into(),
        ));
    }
    let votes = node.votes_for_tip();
    // The evidence's signatures, checked before the chain lock is taken.
    node.check_template_evidence();
    let chain = lock(&node.chain);
    let finality = node.finality_for(&chain);
    let mempool = lock(&node.mempool);
    let mut block = build_template_carrying(
        &chain,
        &mempool,
        finder,
        unix_now(),
        &votes,
        algo,
        &finality,
    )
    .map_err(|e| WorkError::Other(e.to_string()))?;
    // A merged block's nonce is zero (§4); the work is in the parent.
    block.header.nonce = 0;
    let tip = chain.tip_hash();
    let mut kept = lock(&node.aux_blocks);
    kept.retain(|_, e| e.block.header.prev_hash == tip);
    if let Some(victim) = aux_victim(&kept, finder) {
        kept.remove(&victim);
    }
    kept.insert(
        // Named by its commitment, as `submitauxblock` names it (ADR 0114).
        block.header.commitment(),
        AuxEntry {
            finder,
            block: block.clone(),
        },
    );
    Ok((block, chain.height() + 1))
}

/// What became of a merged-mining proof ([`submit_aux_block`]).
#[derive(Debug, PartialEq, Eq)]
pub enum AuxSubmitted {
    /// The block is the new tip.
    Accepted,
    /// The proof or the block was refused, or it lost a race (another
    /// block got there first, or it was already in): the pool's answer is
    /// `false`, with this reason for the node's log.
    Refused(String),
    /// No block kept under that hash: never handed out, or dropped when
    /// the tip moved.
    Unknown,
}

/// Attaches a merged-mining proof to a block from [`create_aux_block`] and
/// submits it. The block is kept until it's accepted, so another proof can
/// still be tried after a failed one. A fault of this node's own (its
/// store, corrupt data) is an error, not a refusal, so a pool operator
/// can tell it from a bad proof.
pub fn submit_aux_block(
    node: &Node,
    hash: &Hash256,
    proof: AuxPow,
) -> Result<AuxSubmitted, WorkError> {
    let Some(mut block) = lock(&node.aux_blocks).get(hash).map(|e| e.block.clone()) else {
        return Ok(AuxSubmitted::Unknown);
    };
    block.pow_proof = PowProof::AuxPow(Box::new(proof));
    let refused = match node.submit_block(&block, None) {
        Ok(Accepted::NewTip { .. }) => {
            lock(&node.aux_blocks).remove(hash);
            return Ok(AuxSubmitted::Accepted);
        }
        Ok(Accepted::AlreadyKnown) => "block was already submitted".to_string(),
        Ok(Accepted::SideChain) => {
            "another block got there first; this one is not on the main chain".to_string()
        }
        Err(
            e @ (ChainError::Invalid(_)
            | ChainError::KnownInvalid
            | ChainError::InvalidParent
            | ChainError::Orphan),
        ) => e.to_string(),
        Err(e) => return Err(WorkError::Other(e.to_string())),
    };
    Ok(AuxSubmitted::Refused(refused))
}

impl WorkSource for NodeWork {
    fn tip(&self) -> Result<Hash256, WorkError> {
        Ok(lock(&self.0.chain).tip_hash())
    }

    fn template(&self, finder: LockHash, algo: u8) -> Result<Block, WorkError> {
        template_for(&self.0, finder, algo)
    }

    fn submit(&self, block: &Block) -> Result<(), WorkError> {
        submit(&self.0, block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::Network;

    fn entry(finder: u8, time: u64) -> (Hash256, AuxEntry) {
        let mut block = Network::Regtest.params().genesis_block();
        block.header.time = time;
        block.header.nonce = u64::from(finder);
        (
            block.header.commitment(),
            AuxEntry {
                finder: LockHash([finder; 32]),
                block,
            },
        )
    }

    fn kept(entries: impl IntoIterator<Item = (u8, u64)>) -> BTreeMap<Hash256, AuxEntry> {
        entries.into_iter().map(|(f, t)| entry(f, t)).collect()
    }

    /// The cap reaches the miner typed, worded as the node words it (the
    /// pool server matches that text); every other refusal as words.
    #[test]
    fn the_cap_reaches_the_miner_typed() {
        let capped = work_error(TemplateError::Capped(2));
        assert!(matches!(capped, WorkError::Capped(2)));
        assert_eq!(capped.to_string(), TemplateError::Capped(2).to_string());
        let waiting = work_error(TemplateError::WaitingForVotes { have: 1, need: 3 });
        assert!(
            matches!(&waiting, WorkError::Other(text) if text.contains("waiting for stake votes")),
            "{waiting}"
        );
    }

    #[test]
    fn nothing_makes_room_while_there_is_room() {
        let k = kept((0..10).map(|t| (1, t)));
        assert_eq!(aux_victim(&k, LockHash([1; 32])), None);
        assert_eq!(aux_victim(&k, LockHash([2; 32])), None);
    }

    #[test]
    fn an_address_with_its_fill_makes_room_from_its_own_oldest() {
        // Another pool's block, older than all of these, stays.
        let mut k = kept((0..MAX_AUX_PER_ADDRESS as u64).map(|t| (1, 100 + t)));
        k.extend([entry(2, 5)]);
        let victim = aux_victim(&k, LockHash([1; 32])).unwrap();
        assert_eq!(victim, entry(1, 100).0);
        // A caller with room takes nothing from the full one.
        assert_eq!(aux_victim(&k, LockHash([2; 32])), None);
    }

    #[test]
    fn when_every_place_is_taken_the_busiest_address_gives_one_up() {
        // Address 1 holds 15; 33 others hold one each: 48 in all.
        let mut k = kept((0..15).map(|t| (1, 100 + t)));
        k.extend((2..35u8).map(|f| entry(f, 1)));
        assert_eq!(k.len(), MAX_AUX_BLOCKS);
        // A newcomer, and one of the small ones, take from the busiest.
        for asker in [200u8, 3] {
            let victim = aux_victim(&k, LockHash([asker; 32])).unwrap();
            assert_eq!(victim, entry(1, 100).0);
        }
    }

    #[test]
    fn ties_go_to_the_first_address_and_the_lowest_hash() {
        // 48 addresses with one each: the first address's block goes.
        let k = kept((1..=MAX_AUX_BLOCKS as u8).map(|f| (f, 7)));
        assert_eq!(aux_victim(&k, LockHash([250; 32])), Some(entry(1, 7).0));
    }
}
