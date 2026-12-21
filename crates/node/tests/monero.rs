//! Monero merge-mined RandomX blocks on regtest (multi-algo §8.3): accepted
//! like native ones; only for RandomX and with a zero nonce; a failed proof
//! never marks the header invalid; and one header proven two ways (natively
//! and merged, or by two merged proofs) leaves every node in the same state.

mod common;

use common::*;
use keystead_consensus::block::PowProof;
use keystead_consensus::monero::{mine_monero, unique_id, MoneroProof};
use keystead_consensus::multi::{
    check_pow, PowCache, PowEngines, KAWPOW, RANDOMX, SCRYPT, SHA256D,
};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{Block, BlockError};
use keystead_node::chain::{Accepted, Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template_for;

fn template(chain: &Chain, algo: u8) -> Block {
    let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
    build_template_for(
        chain,
        &Mempool::default(),
        lock_of(&key(9)),
        tip_time + 60,
        &[],
        algo,
    )
    .unwrap()
}

fn now(chain: &Chain) -> u64 {
    chain.entry(&chain.tip_hash()).unwrap().header.time + 3_600
}

/// A Monero proof for `block`'s header (nonce zero), keyed by the seed in
/// its header.
fn proof_for(block: &Block, engines: &mut PowCache) -> MoneroProof {
    let target = compact_to_target(block.header.bits).unwrap();
    let rx = engines.randomx(&block.header.extra).unwrap();
    mine_monero(
        &block.header.commitment(),
        &unique_id(params().magic),
        rx,
        target,
    )
    .unwrap()
}

fn merge_mine(block: &mut Block, engines: &mut PowCache) {
    block.header.nonce = 0;
    block.pow_proof = PowProof::Monero(Box::new(proof_for(block, engines)));
}

#[test]
fn merged_randomx_blocks_are_accepted_and_served_with_their_proofs() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    let mut hashes = Vec::new();
    for _ in 0..3 {
        let mut block = template(&chain, RANDOMX);
        merge_mine(&mut block, &mut engines);
        let t = now(&chain);
        assert!(matches!(
            chain.accept_block(&block, t),
            Ok(Accepted::NewTip { .. })
        ));
        assert_eq!(chain.proof(&block.id()).unwrap(), block.pow_proof);
        hashes.push(block.id());
    }
    let genesis = params().genesis_block().id();
    let served = chain
        .proven_headers_after(&[genesis], 2_000, usize::MAX)
        .unwrap();
    assert_eq!(served.len(), 3);
    assert!(served
        .iter()
        .all(|h| matches!(h.proof, PowProof::Monero(_))));
}

#[test]
fn only_randomx_may_merge_with_monero_and_only_with_a_zero_nonce() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    let t = now(&chain);
    for algo in [SHA256D, SCRYPT, KAWPOW] {
        let mut block = template(&chain, algo);
        block.header.nonce = 0;
        // Any well-formed proof: the algorithm is refused before it's read.
        let mut rx_block = template(&chain, RANDOMX);
        rx_block.header.nonce = 0;
        block.pow_proof = PowProof::Monero(Box::new(proof_for(&rx_block, &mut engines)));
        assert!(matches!(
            chain.accept_block(&block, t),
            Err(ChainError::Invalid(BlockError::ProofNotAllowed(a))) if a == algo
        ));
    }
    let mut block = template(&chain, RANDOMX);
    merge_mine(&mut block, &mut engines);
    block.header.nonce = 1;
    assert!(matches!(
        chain.accept_block(&block, t),
        Err(ChainError::Invalid(BlockError::MergedNonce))
    ));
}

#[test]
fn a_failed_monero_proof_doesnt_mark_the_header_invalid() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    let mut block = template(&chain, RANDOMX);
    merge_mine(&mut block, &mut engines);
    let t = now(&chain);
    let PowProof::Monero(mut bad) = block.pow_proof.clone() else {
        unreachable!()
    };
    bad.aux_count = 2;
    let mut broken = block.clone();
    broken.pow_proof = PowProof::Monero(bad);
    let refused = chain.accept_block(&broken, t).unwrap_err();
    assert!(matches!(
        refused,
        ChainError::Invalid(BlockError::BadMoneroProof(_))
    ));
    assert!(refused.is_invalid_block());
    assert!(chain.entry(&block.id()).is_none());
    assert!(matches!(
        chain.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));
}

/// §13 under ADR 0114: native and merged proofs for the same RandomX
/// header, and two merged proofs with different Monero blobs, are
/// different blocks: each has its own id and its own seed, each is valid,
/// they count the same work, and a node holding one stores the other as a
/// competing block instead of dropping it as "already known".
#[test]
fn one_header_two_proofs_are_two_blocks_with_their_own_ids_and_seeds() {
    let mut engines = PowCache::default();
    let mut native_node = new_chain();
    let mut merged_node = new_chain();
    let mut block = template(&native_node, RANDOMX);
    block.header.nonce = 0;
    // A header (nonce zero) whose own RandomX hash also meets the target:
    // move its time until it does (about one try in two on regtest).
    let height = native_node.height() + 1;
    let seed = block.header.extra;
    while check_pow(&block.header, height, &seed, &mut engines, params()).is_err() {
        block.header.time += 1;
    }
    let native = block.clone();
    let mut merged = block.clone();
    merged.pow_proof = PowProof::Monero(Box::new(proof_for(&block, &mut engines)));
    assert_eq!(native.header.commitment(), merged.header.commitment());
    assert_ne!(native.id(), merged.id());
    let t = now(&native_node);
    native_node.accept_block(&native, t).unwrap();
    merged_node.accept_block(&merged, t).unwrap();
    assert_eq!(native_node.tip_hash(), native.id());
    assert_eq!(merged_node.tip_hash(), merged.id());
    let tip = |c: &Chain| *c.entry(&c.tip_hash()).unwrap();
    assert_eq!(tip(&native_node).chain_work, tip(&merged_node).chain_work);
    assert_eq!(native_node.totals(), merged_node.totals());
    assert_ne!(
        native_node.seed_of(&native.id()).unwrap(),
        merged_node.seed_of(&merged.id()).unwrap()
    );

    // A second merged proof with another Monero blob: another block, kept
    // beside the first, which stays the tip with its proof.
    let PowProof::Monero(first) = merged.pow_proof.clone() else {
        unreachable!()
    };
    let mut second = (*first).clone();
    let target = compact_to_target(block.header.bits).unwrap();
    let rx = engines.randomx(&seed).unwrap();
    let id = unique_id(params().magic);
    loop {
        second.monero_header[0] = second.monero_header[0].wrapping_add(1);
        if second
            .check(&block.header.commitment(), &id, rx, target)
            .is_ok()
        {
            break;
        }
    }
    assert_ne!(second, *first);
    let mut again = merged.clone();
    again.pow_proof = PowProof::Monero(Box::new(second));
    assert_ne!(again.id(), merged.id());
    assert!(matches!(
        merged_node.accept_block(&again, t),
        Ok(Accepted::SideChain)
    ));
    assert_eq!(merged_node.tip_hash(), merged.id());
    assert_eq!(merged_node.proof(&merged.id()).unwrap(), merged.pow_proof);
    assert_eq!(merged_node.proof(&again.id()).unwrap(), again.pow_proof);
    assert_ne!(
        merged_node.seed_of(&merged.id()).unwrap(),
        merged_node.seed_of(&again.id()).unwrap()
    );
    // The native node stores the merged form as a competing block too.
    assert!(matches!(
        native_node.accept_block(&merged, t),
        Ok(Accepted::SideChain)
    ));
    assert_eq!(native_node.tip_hash(), native.id());
}

/// `n` SHA-256d blocks: cheap filler between merged ones.
fn filler(chain: &mut Chain, engines: &mut PowCache, n: usize) -> Vec<Block> {
    let mut out = Vec::new();
    for _ in 0..n {
        let mut block = template(chain, SHA256D);
        let height = chain.height() + 1;
        let seed = block.header.extra;
        keystead_consensus::multi::mine(&mut block.header, height, &seed, engines, params())
            .unwrap();
        let t = now(chain);
        chain.accept_block(&block, t).unwrap();
        out.push(block);
    }
    out
}

/// A merged RandomX block on the tip naming `seed`.
fn merged_with_seed(chain: &Chain, engines: &mut PowCache, seed: [u8; 32]) -> Block {
    let mut block = template(chain, RANDOMX);
    block.header.extra = keystead_common::Hash256(seed);
    merge_mine(&mut block, engines);
    block
}

/// §8.2 on a chain: an introduction, another seed refused within G and
/// accepted after, a fourth seed evicting the least recently used, and a
/// refused block never marked invalid. Then a fresh node with no RandomX
/// caches syncs the same blocks and accepts every one (a cache miss never
/// refuses, ADR 0061).
#[test]
fn merged_seeds_are_introduced_used_refused_and_evicted_as_the_rule_says() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    let mut blocks = filler(&mut chain, &mut engines, 5);
    let accept = |chain: &mut Chain, block: &Block, blocks: &mut Vec<Block>| {
        let t = now(chain);
        let r = chain.accept_block(block, t);
        if r.is_ok() {
            blocks.push(block.clone());
        }
        r
    };
    let refused = |r: Result<Accepted, ChainError>| {
        matches!(r, Err(ChainError::Invalid(BlockError::SeedNotAllowed)))
    };
    let (a, b, c, d) = ([0xaa; 32], [0xbb; 32], [0xcc; 32], [0xdd; 32]);

    let live = |chain: &Chain| {
        let ancestry = chain.ancestry(&chain.tip_hash()).unwrap();
        ancestry
            .seeds
            .live_at(ancestry.height)
            .iter()
            .map(|h| h.0)
            .collect::<Vec<_>>()
    };
    // Heights from A's introduction at t0: A used at t0+100, B introduced at
    // t0+129, C at t0+258, D at t0+387. When D comes, A, B and C are all
    // live (A last used 287 blocks ago, under U = 360) and A's last use is
    // the oldest, so D evicts A.
    let block = merged_with_seed(&chain, &mut engines, a);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());
    let t0 = chain.height();
    // B within G of A's introduction: refused, and not remembered.
    blocks.extend(filler(&mut chain, &mut engines, 9));
    let early = merged_with_seed(&chain, &mut engines, b);
    assert!(refused(accept(&mut chain, &early, &mut blocks)));
    assert!(chain.entry(&early.id()).is_none());
    let to = |chain: &mut Chain, engines: &mut PowCache, blocks: &mut Vec<Block>, h: u64| {
        let n = (h - 1 - chain.height()) as usize;
        blocks.extend(filler(chain, engines, n));
    };
    to(&mut chain, &mut engines, &mut blocks, t0 + 100);
    let block = merged_with_seed(&chain, &mut engines, a);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());
    to(&mut chain, &mut engines, &mut blocks, t0 + 129);
    let block = merged_with_seed(&chain, &mut engines, b);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());
    to(&mut chain, &mut engines, &mut blocks, t0 + 258);
    let block = merged_with_seed(&chain, &mut engines, c);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());
    assert_eq!(live(&chain), vec![a, b, c]);
    to(&mut chain, &mut engines, &mut blocks, t0 + 387);
    let block = merged_with_seed(&chain, &mut engines, d);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());
    assert_eq!(chain.height(), t0 + 387);
    assert_eq!(live(&chain), vec![b, c, d], "D evicted A");
    // A is gone: naming it now is an introduction, refused within G of D's.
    let back = merged_with_seed(&chain, &mut engines, a);
    assert!(refused(accept(&mut chain, &back, &mut blocks)));
    // B, still live, is fine.
    let block = merged_with_seed(&chain, &mut engines, b);
    assert!(accept(&mut chain, &block, &mut blocks).is_ok());

    // Another node, no caches, syncs every block: all accepted.
    let mut fresh = new_chain();
    for block in &blocks {
        let t = block.header.time + 3_600;
        assert!(fresh.accept_block(block, t).is_ok(), "{}", block.id());
    }
    assert_eq!(fresh.tip_hash(), chain.tip_hash());
}

/// A reorganisation across a seed's introduction: each branch's seed state
/// is its own. On the first branch A is introduced, so a later A block is a
/// use; on the second (more work) B is introduced there instead, so the
/// same A block would be an introduction within G of B's, and is refused.
#[test]
fn a_reorganisation_across_a_seed_introduction_follows_each_branch() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    filler(&mut chain, &mut engines, 5);
    let fork = chain.tip_hash();
    let (a, b) = ([0xaa; 32], [0xbb; 32]);

    // Branch 1: A introduced, then used.
    let intro_a = merged_with_seed(&chain, &mut engines, a);
    let t = now(&chain);
    chain.accept_block(&intro_a, t).unwrap();
    filler(&mut chain, &mut engines, 2);
    let use_a = merged_with_seed(&chain, &mut engines, a);
    let t = now(&chain);
    assert!(chain.accept_block(&use_a, t).is_ok());
    let branch1_tip = chain.tip_hash();

    // Branch 2 from the fork: B introduced, then longer.
    let mut other = new_chain();
    let mut src = Vec::new();
    let mut cursor = fork;
    while cursor != params().genesis_block().id() {
        let block = chain.block(&cursor).unwrap().unwrap();
        cursor = block.header.prev_hash;
        src.push(block);
    }
    for block in src.iter().rev() {
        other
            .accept_block(block, block.header.time + 3_600)
            .unwrap();
    }
    let mut branch2 = vec![merged_with_seed(&other, &mut engines, b)];
    let t = now(&other);
    other.accept_block(&branch2[0], t).unwrap();
    branch2.extend(filler(&mut other, &mut engines, 6));
    for block in &branch2 {
        chain
            .accept_block(block, block.header.time + 3_600)
            .unwrap();
    }
    assert_eq!(chain.tip_hash(), other.tip_hash());
    assert_ne!(chain.tip_hash(), branch1_tip);
    // On branch 2, naming A is an introduction within G of B's: refused.
    let a_here = merged_with_seed(&chain, &mut engines, a);
    let t = now(&chain);
    assert!(matches!(
        chain.accept_block(&a_here, t),
        Err(ChainError::Invalid(BlockError::SeedNotAllowed))
    ));
    // Branch 1's blocks stay valid where they are: its A use was accepted
    // under branch 1's own state.
    assert!(chain.entry(&use_a.id()).is_some());
}
