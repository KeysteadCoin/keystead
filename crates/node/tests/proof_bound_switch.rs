//! ADR 0114 at the node, across the header-format switch
//! (`Params::proof_bound_id_height`, as the testnet will cross it): blocks
//! below it are format 4, named and seeded by their commitment; from it on
//! format 5, named by an id covering their proof and seeded by their work.
//! Each format is refused on the wrong side, every block links by id across
//! the switch, and a reopened store names and seeds every block as before.
//! Also the native RandomX key across the switch (review H2), and a
//! RandomX result taken from the node's proof cache seeding a block as a
//! fresh check would (review M1).

mod common;

use common::*;
use keystead_common::Hash256;
use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
use keystead_consensus::block::{block_id, header_format, PowProof, BLOCK_VERSION, ID_FORMAT};
use keystead_consensus::monero::{mine_monero, unique_id};
use keystead_consensus::multi::{
    check_proof, mine, PowCache, PowEngines, RANDOMX, SCRYPT, SHA256D,
};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::seeds::MergedSeeds;
use keystead_consensus::vote::draw_seed;
use keystead_consensus::{Block, BlockError, Params};
use keystead_node::chain::{Accepted, Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template_for;
use keystead_node::node::lock;
use keystead_node::store::{MemoryStore, RocksStore};

/// Regtest with the format switch at `height` (regtest itself switches at 1).
fn switch_at(height: u64) -> &'static Params {
    Box::leak(Box::new(Params {
        proof_bound_id_height: height,
        ..params().clone()
    }))
}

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

/// Mines `block`'s header natively at `height` with `chain`'s parameters.
fn mine_native(block: &mut Block, height: u64, engines: &mut PowCache, p: &Params) {
    let seed = block.header.extra;
    mine(&mut block.header, height, &seed, engines, p).unwrap();
}

/// Gives `block` a merged (AuxPoW) proof of its header.
fn merge_mine(block: &mut Block) {
    block.header.nonce = 0;
    let target = compact_to_target(block.header.bits).unwrap();
    let proof = mine_auxpow(
        &block.header.commitment(),
        AUXPOW_CHAIN_ID,
        block.header.algo,
        target,
    )
    .unwrap();
    block.pow_proof = PowProof::AuxPow(Box::new(proof));
}

/// `version` with its header format (the low 8 bits) set to `format`.
fn with_format(version: u32, format: u32) -> u32 {
    (version & !0xff) | format
}

const H: u64 = 10;

/// Test 1. A chain crossing the switch, native and merged, SHA-256d and
/// Scrypt: below it format 4, its id and seed its commitment; from it
/// format 5, its id covering the proof and its seed its work's, never the
/// id. Each format is refused on the wrong side, exactly at the edge.
/// Reopened from disk, every id and seed is the same.
#[test]
fn a_chain_crossing_the_switch_names_and_seeds_each_block_by_its_format() {
    let p = switch_at(H);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain");
    let mut engines = PowCache::default();
    let mut chain = Chain::open(Box::new(RocksStore::open(&path).unwrap()), p).unwrap();
    let mut merged_after = false;
    for height in 1..=2 * H {
        // At the last height before the switch, format 5 is refused; at the
        // switch, format 4. Natively mined, so only the format is wrong.
        if height == H - 1 || height == H {
            let wrong = if height < H { ID_FORMAT } else { BLOCK_VERSION };
            let mut bad = template(&chain, SHA256D);
            assert_eq!(
                header_format(bad.header.version),
                p.header_format_at(height)
            );
            bad.header.version = with_format(bad.header.version, wrong);
            mine_native(&mut bad, height, &mut engines, p);
            let t = now(&chain);
            assert!(
                matches!(
                    chain.accept_block(&bad, t),
                    Err(ChainError::Invalid(BlockError::BadVersion(_)))
                ),
                "format {wrong} at height {height}"
            );
            // A merged block too: the rule doesn't depend on the proof.
            let mut bad = template(&chain, SCRYPT);
            bad.header.version = with_format(bad.header.version, wrong);
            merge_mine(&mut bad);
            assert!(
                matches!(
                    chain.accept_block(&bad, t),
                    Err(ChainError::Invalid(BlockError::BadVersion(_)))
                ),
                "merged, format {wrong} at height {height}"
            );
            assert_eq!(chain.height(), height - 1);
        }
        let algo = if height % 2 == 0 { SHA256D } else { SCRYPT };
        let mut block = template(&chain, algo);
        if height % 3 == 0 {
            merge_mine(&mut block);
            merged_after |= height >= H;
        } else {
            mine_native(&mut block, height, &mut engines, p);
        }
        let t = now(&chain);
        assert!(
            matches!(chain.accept_block(&block, t), Ok(Accepted::NewTip { .. })),
            "height {height}"
        );
        assert_eq!(chain.tip_hash(), block.id());
    }
    assert!(merged_after);

    let mut named = Vec::new();
    for height in 0..=2 * H {
        let id = chain.hash_at(height).unwrap();
        let block = chain.block(&id).unwrap().unwrap();
        let header = &block.header;
        let commitment = header.commitment();
        let seed = chain.seed_of(&id).unwrap();
        assert_eq!(block.id(), id, "height {height}");
        assert_eq!(chain.entry(&id).unwrap().height, height);
        if height < H {
            assert_eq!(header_format(header.version), BLOCK_VERSION, "{height}");
            assert!(!header.has_proof_bound_id());
            assert_eq!(id, commitment, "height {height}");
            assert_eq!(seed.as_hash(), &commitment, "height {height}");
        } else {
            assert_eq!(header_format(header.version), ID_FORMAT, "{height}");
            assert_eq!(id, block_id(header, &block.pow_proof.digest()));
            assert_ne!(id, commitment, "height {height}");
            // The seed is the work's, worked out here from the proof alone.
            let native_seed = chain.native_seed(&header.prev_hash, height).unwrap();
            let work = check_proof(
                header,
                &block.pow_proof,
                height,
                &native_seed,
                &MergedSeeds::default(),
                &mut engines,
                p,
            )
            .unwrap()
            .expect("a work output");
            assert_eq!(seed, draw_seed(header, &work), "height {height}");
            assert_ne!(seed.as_hash(), &id, "height {height}");
            assert_ne!(seed.as_hash(), &commitment, "height {height}");
        }
        // Linked by id, across the switch too.
        if height > 0 {
            assert_eq!(header.prev_hash, chain.hash_at(height - 1).unwrap());
        }
        named.push((id, seed));
    }
    let tip = chain.tip_hash();
    drop(chain);

    let chain = Chain::open(Box::new(RocksStore::open(&path).unwrap()), p).unwrap();
    assert_eq!(chain.tip_hash(), tip);
    assert_eq!(chain.height(), 2 * H);
    for (height, (id, seed)) in named.iter().enumerate() {
        assert_eq!(chain.hash_at(height as u64), Some(*id), "height {height}");
        assert_eq!(chain.seed_of(id).unwrap(), *seed, "height {height}");
        assert_eq!(chain.block(id).unwrap().unwrap().id(), *id);
    }
}

/// Test 3 (review H2). The native RandomX key is the id of the block at
/// `seed_height`: with the switch between the first two seed blocks, block
/// 2,048 (format 4) keys by its commitment, block 4,096 (format 5) by its
/// id, not its commitment. A RandomX block naming the commitment is
/// refused; one mined with the id is taken.
#[test]
fn the_native_randomx_key_is_the_seed_blocks_id_in_its_own_format() {
    let p = switch_at(2_049);
    let mut chain = Chain::open(Box::new(MemoryStore::default()), p).unwrap();
    let mut engines = PowCache::default();
    for height in 1..=4_160u64 {
        let mut block = template(&chain, SHA256D);
        mine_native(&mut block, height, &mut engines, p);
        let t = now(&chain);
        chain.accept_block(&block, t).unwrap();
    }
    let key_for = |height: u64| {
        chain
            .native_seed(&chain.hash_at(height - 1).unwrap(), height)
            .unwrap()
    };
    let block_at = |height: u64| {
        chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap()
    };
    let genesis = p.genesis_block();
    assert_eq!(key_for(2_112), genesis.id());
    assert_eq!(key_for(2_112), genesis.header.commitment());

    let old = block_at(2_048);
    assert_eq!(header_format(old.header.version), BLOCK_VERSION);
    for height in [2_113, 3_000, 4_160] {
        assert_eq!(key_for(height), old.header.commitment(), "{height}");
        assert_eq!(key_for(height), old.id(), "{height}");
    }

    let new = block_at(4_096);
    assert_eq!(header_format(new.header.version), ID_FORMAT);
    let key = chain.native_seed(&chain.tip_hash(), 4_161).unwrap();
    assert_eq!(key, new.id());
    assert_ne!(key, new.header.commitment());

    // Naming the seed block's commitment: refused, before any RandomX work.
    let mut wrong = template(&chain, RANDOMX);
    wrong.header.extra = new.header.commitment();
    let t = now(&chain);
    assert!(matches!(
        chain.accept_block(&wrong, t),
        Err(ChainError::Invalid(BlockError::BadSeed))
    ));
    // The node's own template names the id, and mined with it, is taken.
    let mut block = template(&chain, RANDOMX);
    assert_eq!(block.header.extra, key);
    mine_native(&mut block, 4_161, &mut engines, p);
    drop(engines);
    assert!(matches!(
        chain.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));
}

/// Test 4 (review M1). A merged RandomX block whose output the chain takes
/// from its proof cache (`randomx_passed`, as the precheck of a block from
/// a peer leaves it) gets the seed a fresh check gives: the chain built no
/// RandomX cache for it, so the output came from the cache. A marker
/// output put in the cache instead shows the cached output is what seeds
/// the block (the cache is filled only from real checks).
#[test]
fn a_randomx_result_from_the_proof_cache_still_seeds_the_block() {
    let mut engines = PowCache::default();
    let mut fresh = new_chain();
    for height in 1..=3 {
        let mut block = template(&fresh, SHA256D);
        mine_native(&mut block, height, &mut engines, params());
        let t = now(&fresh);
        fresh.accept_block(&block, t).unwrap();
    }
    let copy = |from: &Chain| {
        let mut chain = new_chain();
        for h in 1..=from.height() {
            let block = from.block(&from.hash_at(h).unwrap()).unwrap().unwrap();
            let t = block.header.time + 3_600;
            chain.accept_block(&block, t).unwrap();
        }
        chain
    };
    let mut cached = copy(&fresh);
    let mut marked = copy(&fresh);

    // Merge-mined under the native seed (genesis), so one cache serves.
    let mut block = template(&fresh, RANDOMX);
    block.header.nonce = 0;
    let seed = block.header.extra;
    let target = compact_to_target(block.header.bits).unwrap();
    let rx = engines.randomx(&seed).unwrap();
    let proof = mine_monero(
        &block.header.commitment(),
        &unique_id(params().magic),
        rx,
        target,
    )
    .unwrap();
    let blob = proof
        .hashing_blob(&block.header.commitment(), &unique_id(params().magic))
        .unwrap();
    let output = engines
        .randomx_work(&seed, &blob, target)
        .unwrap()
        .expect("an output");
    block.pow_proof = PowProof::Monero(Box::new(proof));
    drop(engines);
    let expected = draw_seed(&block.header, &output);
    assert!(block.header.has_proof_bound_id());

    // Worked out fresh.
    let t = now(&fresh);
    assert!(matches!(
        fresh.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));
    assert_eq!(fresh.randomx_builds(), 1);
    let fresh_seed = fresh.seed_of(&block.id()).unwrap();
    assert_eq!(fresh_seed, expected);

    // Taken from the cache: no RandomX build, the same seed.
    lock(&cached.proof_checks()).remember_randomx_pass(
        seed,
        Hash256::sha256(&blob),
        target,
        output,
    );
    assert!(matches!(
        cached.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));
    assert_eq!(
        cached.randomx_builds(),
        0,
        "the output was worked out again"
    );
    assert_eq!(cached.seed_of(&block.id()).unwrap(), fresh_seed);
    assert_eq!(cached.tip_hash(), fresh.tip_hash());

    // A marker in the cache: the block is seeded by what the cache held.
    let marker = Hash256([0x42; 32]);
    lock(&marked.proof_checks()).remember_randomx_pass(
        seed,
        Hash256::sha256(&blob),
        target,
        marker,
    );
    marked.accept_block(&block, t).unwrap();
    assert_eq!(marked.randomx_builds(), 0);
    assert_eq!(
        marked.seed_of(&block.id()).unwrap(),
        draw_seed(&block.header, &marker)
    );
}
