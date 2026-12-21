//! Monero merge-mining proofs (multi-algo §8.3): hostile input from peers
//! and from P2Pool through the merge-mining RPC. The first byte picks what
//! is fed: a whole proof in KSTD's encoding, a miner transaction, a
//! tx_extra, or a whole Monero block as P2Pool submits it.
//!
//! Properties: nothing panics or allocates past the caps; a decoded proof
//! re-encodes to exactly its bytes and stays within 101,000 bytes; checking
//! one never panics (RandomX isn't run here: everything before it is).
#![no_main]

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::monero::{
    merge_mining_tag, tree_root, tx_root, unique_id, MinerTx, MoneroBlock, MoneroProof,
    MAX_MONERO_PROOF,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&kind, bytes)) = data.split_first() else {
        return;
    };
    match kind % 4 {
        0 => {
            if let Ok(proof) = MoneroProof::from_bytes(bytes) {
                assert_eq!(proof.to_bytes(), bytes, "a second encoding decodes");
                assert!(proof.proof_len() <= MAX_MONERO_PROOF);
                let leaf = Hash256::sha256d(bytes);
                let _ = proof.hashing_blob(&leaf, &unique_id(*b"KSTR"));
            }
        }
        1 => {
            if let Ok(tx) = MinerTx::parse(bytes) {
                assert!(tx.extra.end <= tx.prefix.end && tx.prefix.end < bytes.len());
                let leaf = tx.hash(bytes);
                let _ = merge_mining_tag(&bytes[tx.extra.clone()]);
                let _ = tx_root(leaf, &[], 1);
            }
        }
        2 => {
            let _ = merge_mining_tag(bytes);
        }
        _ => {
            // P2Pool's submission: the parts and the coinbase's branch,
            // which must lead to the same root as the whole tree.
            if let Ok(block) = MoneroBlock::parse(bytes) {
                let branch = block.tx_branch();
                let leaf = block.coinbase_tx.hash(&block.coinbase);
                let root = tree_root(leaf, &branch, 0, block.tx_count());
                assert!(root.is_some(), "a built branch has the wrong shape");
                assert_eq!(tx_root(leaf, &branch, block.tx_count()).ok(), root);
            }
        }
    }
});
