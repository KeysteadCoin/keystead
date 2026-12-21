//! Merged-mined (AuxPoW) blocks on regtest (multi-algo §2, §4, §5): a
//! SHA-256d or Scrypt block may prove its work under a Bitcoin- or
//! Litecoin-format parent; a failed proof never marks the header invalid,
//! so the same header with a valid proof is still accepted; and a node keeps
//! the first valid proof it accepts.

mod common;

use common::*;
use keystead_common::Encode;
use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
use keystead_consensus::block::PowProof;
use keystead_consensus::multi::{mine, PowCache, KAWPOW, RANDOMX, SCRYPT, SHA256D};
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

/// A merged proof for `block`'s header (nonce zero), at its target.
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

fn now(chain: &Chain) -> u64 {
    chain.entry(&chain.tip_hash()).unwrap().header.time + 3_600
}

#[test]
fn merged_sha256d_and_scrypt_blocks_are_accepted_and_count_like_native_ones() {
    let mut chain = new_chain();
    for algo in [SHA256D, SCRYPT, SHA256D, SCRYPT] {
        let mut block = template(&chain, algo);
        merge_mine(&mut block);
        let t = now(&chain);
        assert!(matches!(
            chain.accept_block(&block, t),
            Ok(Accepted::NewTip { .. })
        ));
        // The proof is stored with the block and comes back with it.
        let stored = chain.block(&block.id()).unwrap().unwrap();
        assert_eq!(stored.pow_proof, block.pow_proof);
    }
    assert_eq!(chain.height(), 4);

    // A native block on another node and a merged one here, for the same
    // template: both chains count the same work (work is from headers).
    let mut native = new_chain();
    let mut merged = new_chain();
    let mut engines = PowCache::default();
    for _ in 0..3 {
        let mut a = template(&native, SHA256D);
        let height = native.height() + 1;
        let seed = a.header.extra;
        mine(&mut a.header, height, &seed, &mut engines, params()).unwrap();
        let t = now(&native);
        native.accept_block(&a, t).unwrap();
        let mut b = template(&merged, SHA256D);
        merge_mine(&mut b);
        let t = now(&merged);
        merged.accept_block(&b, t).unwrap();
    }
    let work = |c: &Chain| c.entry(&c.tip_hash()).unwrap().chain_work;
    assert_eq!(work(&native), work(&merged));
}

#[test]
fn only_sha256d_and_scrypt_may_merge_mine_and_only_with_a_zero_nonce() {
    let mut chain = new_chain();
    for algo in [RANDOMX, KAWPOW] {
        let mut block = template(&chain, algo);
        // A proof built for an algorithm that can't use one.
        let target = compact_to_target(block.header.bits).unwrap();
        block.header.nonce = 0;
        let proof =
            mine_auxpow(&block.header.commitment(), AUXPOW_CHAIN_ID, SHA256D, target).unwrap();
        block.pow_proof = PowProof::AuxPow(Box::new(proof));
        let t = now(&chain);
        assert!(matches!(
            chain.accept_block(&block, t),
            Err(ChainError::Invalid(BlockError::ProofNotAllowed(a))) if a == algo
        ));
    }
    let mut block = template(&chain, SHA256D);
    merge_mine(&mut block);
    // The nonce changes after the proof was made: refused for the nonce
    // (checked before the proof).
    block.header.nonce = 1;
    let t = now(&chain);
    assert!(matches!(
        chain.accept_block(&block, t),
        Err(ChainError::Invalid(BlockError::MergedNonce))
    ));
}

#[test]
fn a_failed_proof_doesnt_mark_the_header_invalid_and_a_second_valid_proof_is_another_block() {
    let mut chain = new_chain();
    let mut block = template(&chain, SCRYPT);
    merge_mine(&mut block);
    let good = block.pow_proof.clone();
    let t = now(&chain);

    // The same header with a broken proof: refused, the peer's fault...
    let PowProof::AuxPow(mut bad) = good.clone() else {
        unreachable!()
    };
    bad.coinbase_index = 1;
    let mut broken = block.clone();
    broken.pow_proof = PowProof::AuxPow(bad);
    // The proof isn't in the commitment, but (ADR 0114, format 5) it is in
    // the id: a broken proof names another block.
    assert_eq!(broken.header.commitment(), block.header.commitment());
    assert_ne!(broken.id(), block.id());
    let refused = chain.accept_block(&broken, t).unwrap_err();
    assert!(matches!(
        refused,
        ChainError::Invalid(BlockError::BadAuxPow(_))
    ));
    assert!(refused.is_invalid_block());
    // But the header isn't remembered as invalid: with a valid proof it's
    // accepted.
    assert!(chain.entry(&block.id()).is_none());
    assert!(matches!(
        chain.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));

    // A second valid proof for the same header is another block (ADR 0114):
    // its own id, stored beside the first and not dropped as "already
    // known"; the first stays the tip, with its proof.
    let mut again = block.clone();
    again.header.nonce = 0;
    let target = compact_to_target(block.header.bits).unwrap();
    let PowProof::AuxPow(mut other) = good.clone() else {
        unreachable!()
    };
    // Another parent nonce that also meets the target.
    let first_nonce = u32::from_le_bytes(other.parent_header[76..80].try_into().unwrap());
    let mut n = first_nonce.wrapping_add(1);
    loop {
        other.parent_header[76..80].copy_from_slice(&n.to_le_bytes());
        if other
            .check(&block.header.commitment(), AUXPOW_CHAIN_ID, SCRYPT, target)
            .is_ok()
        {
            break;
        }
        n = n.wrapping_add(1);
    }
    again.pow_proof = PowProof::AuxPow(other);
    assert_ne!(again.pow_proof, good);
    assert_ne!(again.id(), block.id());
    assert!(matches!(
        chain.accept_block(&again, t),
        Ok(Accepted::SideChain)
    ));
    assert_eq!(chain.tip_hash(), block.id());
    assert_eq!(chain.block(&block.id()).unwrap().unwrap().pow_proof, good);
    assert_eq!(
        chain.block(&again.id()).unwrap().unwrap().pow_proof,
        again.pow_proof
    );
}

#[test]
fn headers_are_served_with_their_proofs_within_the_byte_cap() {
    let mut chain = new_chain();
    let mut engines = PowCache::default();
    let mut proofs = Vec::new();
    for i in 0..6u8 {
        let mut block = template(&chain, i % 2);
        if i % 2 == 0 {
            merge_mine(&mut block);
        } else {
            let height = chain.height() + 1;
            let seed = block.header.extra;
            mine(&mut block.header, height, &seed, &mut engines, params()).unwrap();
        }
        proofs.push(block.pow_proof.clone());
        let t = now(&chain);
        chain.accept_block(&block, t).unwrap();
    }
    let genesis = params().genesis_block().id();
    let all = chain
        .proven_headers_after(&[genesis], 2_000, usize::MAX)
        .unwrap();
    assert_eq!(all.len(), 6);
    for (proven, proof) in all.iter().zip(&proofs) {
        assert_eq!(&proven.proof, proof);
        assert_eq!(chain.proof(&proven.id()).unwrap(), *proof);
    }
    // The byte cap: a reply stops before the header that would pass it,
    // but always holds at least one.
    let sizes: Vec<usize> = all.iter().map(|h| h.to_bytes().len()).collect();
    let three = sizes[..3].iter().sum::<usize>();
    let capped = chain
        .proven_headers_after(&[genesis], 2_000, three)
        .unwrap();
    assert_eq!(capped.len(), 3);
    let capped = chain
        .proven_headers_after(&[genesis], 2_000, three - 1)
        .unwrap();
    assert_eq!(capped.len(), 2);
    assert_eq!(
        chain
            .proven_headers_after(&[genesis], 2_000, 1)
            .unwrap()
            .len(),
        1
    );
}

/// The proof cap is a validity rule, however the block arrived (review H1):
/// a block built in memory with a proof over 101,000 bytes is refused,
/// before the proof's contents are looked at.
#[test]
fn a_proof_over_the_cap_is_refused_however_the_block_was_built() {
    let mut chain = new_chain();
    let mut block = template(&chain, SHA256D);
    merge_mine(&mut block);
    let PowProof::AuxPow(mut big) = block.pow_proof.clone() else {
        unreachable!()
    };
    big.parent_coinbase.resize(100_000, 0);
    big.coinbase_branch = vec![keystead_common::Hash256::ZERO; 32];
    assert!(big.proof_len() > keystead_consensus::auxpow::MAX_POW_PROOF);
    block.pow_proof = PowProof::AuxPow(big);
    let t = now(&chain);
    match chain.accept_block(&block, t) {
        Err(ChainError::Invalid(BlockError::BadAuxPow(m))) => assert!(m.contains("101,000"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(chain.entry(&block.id()).is_none());
}

/// ADR 0114 (second review C1, L3): in a format-5 block the AuxPoW
/// `parent_hash`, which the proof check otherwise ignores, must be zero, or
/// one parent solution would give unlimited blocks, each with its own id.
/// A block whose proof is valid but for a nonzero `parent_hash`, decoded
/// from KSTD's own encoding (as a peer's block is), is refused, and the
/// header isn't marked invalid: with the field zero it's accepted. Format 4
/// keeps its old rule.
#[test]
fn a_nonzero_auxpow_parent_hash_is_refused_in_a_format_5_block() {
    use keystead_common::{Decode, Hash256};
    for algo in [SHA256D, SCRYPT] {
        let mut chain = new_chain();
        let mut good = template(&chain, algo);
        assert!(good.header.has_proof_bound_id());
        merge_mine(&mut good);
        let mut bad = good.clone();
        let PowProof::AuxPow(aux) = &mut bad.pow_proof else {
            unreachable!()
        };
        assert_eq!(aux.parent_hash, Hash256::ZERO);
        aux.parent_hash = Hash256([0x5a; 32]);
        // Still a valid proof of the work: the check ignores the field.
        let target = compact_to_target(bad.header.bits).unwrap();
        aux.check(&bad.header.commitment(), AUXPOW_CHAIN_ID, algo, target)
            .unwrap();
        // Through KSTD's encoding, as it arrives: the field survives, and
        // names another block.
        let bad = Block::from_bytes(&bad.to_bytes()).unwrap();
        let PowProof::AuxPow(aux) = &bad.pow_proof else {
            unreachable!()
        };
        assert_eq!(aux.parent_hash, Hash256([0x5a; 32]));
        assert_ne!(bad.id(), good.id());
        let t = now(&chain);
        assert!(matches!(
            chain.accept_block(&bad, t),
            Err(ChainError::Invalid(BlockError::BadAuxPow(_)))
        ));
        assert!(chain.entry(&bad.id()).is_none());
        assert_eq!(chain.height(), 0);
        assert!(matches!(
            chain.accept_block(&good, t),
            Ok(Accepted::NewTip { .. })
        ));
    }

    // Format 4 (a testnet block before the switch): the field was free.
    let p: &'static keystead_consensus::Params = Box::leak(Box::new(keystead_consensus::Params {
        proof_bound_id_height: u64::MAX,
        ..params().clone()
    }));
    let mut chain = Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap();
    let mut block = template(&chain, SHA256D);
    assert!(!block.header.has_proof_bound_id());
    merge_mine(&mut block);
    let PowProof::AuxPow(aux) = &mut block.pow_proof else {
        unreachable!()
    };
    aux.parent_hash = Hash256([0x5a; 32]);
    let t = now(&chain);
    assert!(matches!(
        chain.accept_block(&block, t),
        Ok(Accepted::NewTip { .. })
    ));
}
