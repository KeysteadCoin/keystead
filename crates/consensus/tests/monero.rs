//! Monero's hashing chain (multi-algo §8.3) against real Monero mainnet
//! blocks, through vectors from a separate implementation
//! (tests/vectors/monero.py): the miner transaction's hash, the transaction
//! tree root from the coinbase's branch, the hashing blob, the block ID,
//! and for RandomX-era blocks the RandomX result against the block's own
//! difficulty, as Monero's `check_hash` reads it.

use keystead_consensus::monero::{block_id, hashing_blob, keccak256, tx_root, MinerTx};
use keystead_pow_algos::RandomX;
use primitive_types::{U256, U512};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/vectors/monero.json")).unwrap()
}

fn bytes(v: &Value) -> Vec<u8> {
    hex::decode(v.as_str().unwrap()).unwrap()
}

fn hash(v: &Value) -> [u8; 32] {
    bytes(v).try_into().unwrap()
}

#[test]
fn keccak_is_monero_s() {
    for pair in vectors()["keccak"].as_array().unwrap() {
        assert_eq!(keccak256(&bytes(&pair[0])), hash(&pair[1]));
    }
}

#[test]
fn real_monero_blocks_rebuild_their_ids() {
    let v = vectors();
    let blocks = v["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 9);
    let mut counts = Vec::new();
    for b in blocks {
        let height = b["height"].as_u64().unwrap();
        let coinbase = bytes(&b["coinbase"]);
        let tx = MinerTx::parse(&coinbase).unwrap_or_else(|e| panic!("{height}: {e}"));
        let leaf = tx.hash(&coinbase);
        assert_eq!(leaf, hash(&b["coinbase_hash"]), "{height}");
        let branch: Vec<[u8; 32]> = b["tx_branch"]
            .as_array()
            .unwrap()
            .iter()
            .map(hash)
            .collect();
        let count = b["tx_count"].as_u64().unwrap();
        counts.push(count);
        let root = tx_root(leaf, &branch, count).unwrap();
        assert_eq!(root, hash(&b["tx_root"]), "{height}");
        let blob = hashing_blob(&bytes(&b["header"]), &root, count);
        assert_eq!(blob, bytes(&b["hashing_blob"]), "{height}");
        assert_eq!(block_id(&blob), hash(&b["block_id"]), "{height}");
        // Another count either doesn't fit the branch's length or, with
        // the same root, makes another hashing blob (the count is in it).
        if let Ok(r) = tx_root(leaf, &branch, count + 1) {
            assert_ne!(hashing_blob(&bytes(&b["header"]), &r, count + 1), blob);
        }
        if let Some(first) = branch.first() {
            let mut wrong = branch.clone();
            wrong[0] = keccak256(first);
            assert_ne!(tx_root(leaf, &wrong, count).unwrap(), root);
        }
    }
    // Every tree shape: one leaf, two, an odd count, powers of two.
    for c in [1, 2, 3, 4, 8, 10, 15, 38, 40] {
        assert!(counts.contains(&c), "{c}");
    }
}

/// RandomX on the real hashing blobs, keyed by each block's seed: the
/// result, read little-endian, times the block's difficulty fits in 256
/// bits (Monero's `check_hash`), and the same blob under another seed
/// doesn't (with near certainty).
#[test]
fn real_randomx_era_blocks_meet_their_difficulty() {
    let v = vectors();
    let mut checked = 0;
    let mut vm: Option<(Vec<u8>, RandomX)> = None;
    for b in v["blocks"].as_array().unwrap() {
        let Some(seed) = b["seed_hash"].as_str() else {
            continue;
        };
        let seed = hex::decode(seed).unwrap();
        if vm.as_ref().map(|(s, _)| s != &seed).unwrap_or(true) {
            vm = Some((seed.clone(), RandomX::new(&seed).unwrap()));
        }
        let (_, rx) = vm.as_mut().unwrap();
        let result = rx.hash(&bytes(&b["hashing_blob"]));
        let difficulty = U512::from(b["difficulty"].as_u64().unwrap());
        let meets = |r: &[u8; 32]| {
            U512::from(U256::from_little_endian(r)) * difficulty < (U512::one() << 256)
        };
        assert!(meets(&result), "block {}", b["height"]);
        checked += 1;
    }
    assert_eq!(checked, 4);
    // The same blob under a wrong seed fails.
    let last = v["blocks"].as_array().unwrap().last().unwrap().clone();
    let mut wrong = RandomX::new(&[0u8; 32]).unwrap();
    let result = wrong.hash(&bytes(&last["hashing_blob"]));
    let difficulty = U512::from(last["difficulty"].as_u64().unwrap());
    assert!(U512::from(U256::from_little_endian(&result)) * difficulty >= (U512::one() << 256));
}

#[test]
fn real_merge_mining_tags_parse_as_p2pool_wrote_them() {
    use keystead_consensus::monero::merge_mining_tag;
    let v = vectors();
    let tags = v["real_tags"].as_array().unwrap();
    let mut with_tag = 0;
    for t in tags {
        let extra = bytes(&t["extra"]);
        match t.get("refused") {
            Some(why) => assert_eq!(merge_mining_tag(&extra), Err(why.as_str().unwrap())),
            None => {
                let tag = merge_mining_tag(&extra).unwrap();
                assert_eq!(
                    u64::from(tag.n_aux_chains),
                    t["n_aux_chains"].as_u64().unwrap()
                );
                assert_eq!(u64::from(tag.aux_nonce), t["aux_nonce"].as_u64().unwrap());
                assert_eq!(tag.root, hash(&t["root"]));
                with_tag += 1;
            }
        }
    }
    // Three real P2Pool-era blocks, one with two aux chains.
    assert_eq!(with_tag, 3);
}

#[test]
fn unique_ids_and_slots() {
    use keystead_consensus::monero::{aux_slot, unique_id};
    let v = vectors();
    for (name, id) in v["unique_ids"].as_object().unwrap() {
        let magic: [u8; 4] = name.as_bytes().try_into().unwrap();
        assert_eq!(unique_id(magic).0, hash(id), "{name}");
    }
    for s in v["slots"].as_array().unwrap() {
        let magic: [u8; 4] = s[0].as_str().unwrap().as_bytes().try_into().unwrap();
        let (nonce, n, slot) = (
            s[1].as_u64().unwrap() as u32,
            s[2].as_u64().unwrap() as u32,
            s[3].as_u64().unwrap() as u32,
        );
        assert_eq!(aux_slot(&unique_id(magic), nonce, n), slot, "{s}");
    }
}

/// Synthetic merge-mining proofs from the separate implementation: valid
/// ones (1, 2, 5 and 16 aux chains; 1, 2, 8 and 15 Monero transactions)
/// give its hashing blob, and each crafted one is refused for its reason
/// (multi-algo §13's Monero list and the design doc's).
#[test]
fn merge_mining_proofs_match_the_separate_implementation() {
    use keystead_common::Hash256;
    use keystead_consensus::monero::{unique_id, MoneroProof};
    use keystead_consensus::BlockError;
    let v = vectors();
    let cases = v["merge_mining"].as_array().unwrap();
    assert!(cases.len() >= 25);
    let hashes = |x: &Value| x.as_array().unwrap().iter().map(hash).collect::<Vec<_>>();
    let mut blobs = std::collections::BTreeMap::new();
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let proof = MoneroProof {
            monero_header: bytes(&c["monero_header"]),
            coinbase: bytes(&c["coinbase"]),
            tx_count: c["tx_count"].as_u64().unwrap(),
            tx_branch: hashes(&c["tx_branch"]),
            aux_index: c["aux_index"].as_u64().unwrap() as u32,
            aux_count: c["aux_count"].as_u64().unwrap() as u32,
            aux_branch: hashes(&c["aux_branch"]),
        };
        let magic: [u8; 4] = bytes(&c["magic"]).try_into().unwrap();
        let result = proof.hashing_blob(&Hash256(hash(&c["leaf"])), &unique_id(magic));
        match (c["expect"].as_str().unwrap(), &result) {
            ("ok", Ok(blob)) => {
                assert_eq!(blob, &bytes(&c["hashing_blob"]), "{name}");
                blobs.insert(name.to_string(), blob.clone());
            }
            (why, Err(BlockError::BadMoneroProof(m))) if m.contains(why) => {}
            (why, other) => panic!("{name}: expected {why}, got {other:?}"),
        }
        // Another network's ID puts KSTD in another slot (or, with one
        // chain, still slot 0): a proof for regtest isn't one for mainnet
        // whenever there's more than one chain.
        if c["expect"] == "ok" && proof.aux_count > 1 {
            let other = unique_id(*b"KSTM");
            let mainnet = proof.hashing_blob(&Hash256(hash(&c["leaf"])), &other);
            if keystead_consensus::monero::aux_slot(&other, 0, proof.aux_count) != proof.aux_index {
                assert!(mainnet.is_err(), "{name}");
            }
        }
    }
    assert_ne!(
        blobs["a broken transaction branch"],
        blobs["its honest version"]
    );
}

/// Splitting real Monero block blobs as P2Pool submits them: the parts
/// match the vectors, the coinbase's branch is the one the separate
/// implementation built, and the coinbase's height is the block's.
#[test]
fn real_monero_block_blobs_split_into_proof_parts() {
    use keystead_consensus::monero::MoneroBlock;
    let data: Value =
        serde_json::from_str(include_str!("../../../tests/vectors/monero_blocks.json")).unwrap();
    let v = vectors();
    for b in v["blocks"].as_array().unwrap() {
        let height = b["height"].as_u64().unwrap();
        let blob = bytes(&data["blocks"][height.to_string()]["blob"]);
        let block = MoneroBlock::parse(&blob).unwrap();
        assert_eq!(block.header, bytes(&b["header"]), "{height}");
        assert_eq!(block.coinbase, bytes(&b["coinbase"]), "{height}");
        assert_eq!(block.tx_count(), b["tx_count"].as_u64().unwrap());
        let branch: Vec<[u8; 32]> = b["tx_branch"]
            .as_array()
            .unwrap()
            .iter()
            .map(hash)
            .collect();
        assert_eq!(block.tx_branch(), branch, "{height}");
        assert_eq!(block.coinbase_tx.height, height);
        // A byte more or less and it doesn't split.
        assert!(MoneroBlock::parse(&blob[..blob.len() - 1]).is_err());
        let mut longer = blob.clone();
        longer.push(0);
        assert!(MoneroBlock::parse(&longer).is_err());
    }
}
