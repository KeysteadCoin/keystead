//! A `Votes` reply's proof, as the light client checks it: votes, stake
//! changes, an extension leaf, a tail multiproof and a leaf count against a
//! header, all chosen by the sender (header-v4 §5).
//!
//! Properties:
//! - never panics, whatever the proof length or leaf count;
//! - an honest proof is accepted: the decoded votes, put in a block whose
//!   header commits to them, prove against that header, with and without
//!   an extension area;
//! - the same proof for other votes is refused.
#![no_main]

use keystead_common::{Decode, Reader};
use keystead_consensus::block::{tail_matches_header, BlockExtension, PowProof, TailProof};
use keystead_consensus::vote::Vote;
use keystead_consensus::{Block, BlockHeader, Tx};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut r = Reader::new(data);
    let Ok(header) = BlockHeader::decode(&mut r) else {
        return;
    };
    let Ok(votes) = r.vec::<Vote>(8) else {
        return;
    };
    let Ok(tail) = TailProof::decode(&mut r) else {
        return;
    };
    // Hostile: anything goes, and nothing may panic.
    let _ = tail_matches_header(&header, &votes, &tail);

    // Honest: the same votes in a block that commits to them. A block
    // always has a transaction before its tail.
    let tx = Tx {
        version: 2,
        inputs: Vec::new(),
        outputs: Vec::new(),
        lock_time: 0,
        extensions: Vec::new(),
    };
    for extensions in [
        Vec::new(),
        vec![BlockExtension {
            kind: 1,
            data: Vec::new(),
        }],
    ] {
        let mut block = Block {
            header,
            pow_proof: PowProof::Native,
            txs: vec![tx.clone()],
            votes: votes.clone(),
            extensions,
            attestations: Vec::new(),
            evidence: Vec::new(),
        };
        block.header.merkle_root = block.compute_merkle_root();
        let honest = block.tail_proof();
        assert!(
            tail_matches_header(&block.header, &block.votes, &honest),
            "an honest proof was refused"
        );
        // One vote fewer is other votes: the proof must not fit them.
        if let Some((_, fewer)) = block.votes.split_last() {
            assert!(
                !tail_matches_header(&block.header, fewer, &honest),
                "a proof fitted other votes"
            );
        }
    }
});
