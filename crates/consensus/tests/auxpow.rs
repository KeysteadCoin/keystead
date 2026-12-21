//! AuxPoW (multi-algo.md §5) against vectors from a separate implementation
//! (tests/vectors/auxpow.py): Namecoin's slot function, and real
//! merge-mined Namecoin and Dogecoin blocks checked with their own chain IDs
//! and with KSTD's.

use keystead_common::{Hash256, Reader};
use keystead_consensus::auxpow::{expected_slot, AuxPow};
use keystead_consensus::BlockError;
use primitive_types::U256;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/vectors/auxpow.json")).unwrap()
}

#[test]
fn the_slot_function_matches_the_table() {
    let v = vectors();
    let slots = v["slots"].as_array().unwrap();
    assert!(slots.len() > 300);
    for s in slots {
        let (chain_id, nonce, height, slot) = (
            s[0].as_u64().unwrap() as u32,
            s[1].as_u64().unwrap() as u32,
            s[2].as_u64().unwrap() as usize,
            s[3].as_u64().unwrap() as u32,
        );
        assert_eq!(expected_slot(nonce, chain_id, height), slot, "{s}");
    }
}

#[test]
fn real_merge_mined_blocks() {
    let v = vectors();
    let cases = v["real"].as_array().unwrap();
    assert_eq!(cases.len(), 6);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let header = hex::decode(case["header"].as_str().unwrap()).unwrap();
        let bytes = hex::decode(case["auxpow"].as_str().unwrap()).unwrap();
        let target = U256::from_str_radix(
            case["target"].as_str().unwrap().trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let chain_id = case["chain_id"].as_u64().unwrap() as u32;
        let algo = case["algo"].as_u64().unwrap() as u8;
        let expect = case["expect"].as_str().unwrap();

        // The proof parses in Namecoin's serialization, exactly, and
        // round-trips through it and through KSTD's own encoding, except
        // `hashBlock` (right after the coinbase), which the check never
        // uses and which is dropped, as zero, on the way in (ADR 0114).
        let mut r = Reader::new(&bytes);
        let proof = AuxPow::from_namecoin(&mut r).unwrap();
        assert_eq!(r.remaining(), 0, "{name}");
        assert_eq!(proof.parent_hash, Hash256::ZERO, "{name}");
        let mut expected = bytes.clone();
        let at = proof.parent_coinbase.len();
        expected[at..at + 32].fill(0);
        assert_eq!(proof.to_namecoin(), expected, "{name}");
        assert_eq!(
            <AuxPow as keystead_common::Decode>::from_bytes(&keystead_common::Encode::to_bytes(
                &proof
            ))
            .unwrap(),
            proof
        );

        let leaf = Hash256::sha256d(&header);
        let result = proof.check(&leaf, chain_id, algo, target);
        match (expect, &result) {
            ("ok", Ok(_)) => {}
            ("InsufficientWork", Err(BlockError::InsufficientWork)) => {}
            (why, Err(BlockError::BadAuxPow(m))) if m.contains(why) => {}
            _ => panic!("{name}: expected {expect}, got {result:?}"),
        }
        if expect == "ok" {
            // A harder target than the parent's work fails.
            let work = proof_work(&proof, algo);
            assert_eq!(
                proof.check(&leaf, chain_id, algo, work - 1),
                Err(BlockError::InsufficientWork),
                "{name}"
            );
            // Any change to the merged block's header breaks it.
            let mut other = header.clone();
            other[0] ^= 1;
            assert!(proof
                .check(&Hash256::sha256d(&other), chain_id, algo, target)
                .is_err());
        }
    }
}

/// The parent's work read little-endian, as §5 rule 5 reads it.
fn proof_work(proof: &AuxPow, algo: u8) -> U256 {
    let hash = match algo {
        0 => Hash256::sha256d(&proof.parent_header).0,
        _ => keystead_pow_algos::scrypt_1024_1_1(&proof.parent_header),
    };
    U256::from_little_endian(&hash)
}

/// Proofs crafted by the separate implementation to break one rule each
/// (multi-algo §13's negative list and more): the Rust checker refuses
/// each for the same reason, and accepts the valid ones (review M2).
#[test]
fn crafted_proofs_break_one_rule_each() {
    let v = vectors();
    let cases = v["crafted"].as_array().unwrap();
    assert!(cases.len() >= 20);
    let hash = |s: &Value| {
        let mut out = [0u8; 32];
        out.copy_from_slice(&hex::decode(s.as_str().unwrap()).unwrap());
        Hash256(out)
    };
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut parent_header = [0u8; 80];
        parent_header
            .copy_from_slice(&hex::decode(case["parent_header"].as_str().unwrap()).unwrap());
        let proof = AuxPow {
            parent_coinbase: hex::decode(case["coinbase"].as_str().unwrap()).unwrap(),
            parent_hash: Hash256::ZERO,
            coinbase_branch: case["coinbase_branch"]
                .as_array()
                .unwrap()
                .iter()
                .map(hash)
                .collect(),
            coinbase_index: case["coinbase_index"].as_u64().unwrap() as u32,
            chain_branch: case["chain_branch"]
                .as_array()
                .unwrap()
                .iter()
                .map(hash)
                .collect(),
            chain_index: case["chain_index"].as_u64().unwrap() as u32,
            parent_header,
        };
        let target = U256::from_str_radix(
            case["target"].as_str().unwrap().trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let result = proof.check(
            &hash(&case["leaf"]),
            case["chain_id"].as_u64().unwrap() as u32,
            case["algo"].as_u64().unwrap() as u8,
            target,
        );
        let expect = case["expect"].as_str().unwrap();
        match (expect, &result) {
            ("ok", Ok(_)) => {}
            ("InsufficientWork", Err(BlockError::InsufficientWork)) => {}
            (why, Err(BlockError::BadAuxPow(m))) if m.contains(why) => {}
            _ => panic!("{name}: expected {expect}, got {result:?}"),
        }
    }
}
