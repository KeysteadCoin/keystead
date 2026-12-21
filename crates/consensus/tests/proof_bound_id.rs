//! ADR 0114: block ids cover their proof, and draws are seeded by the
//! proof-of-work output, so no knob that costs less than a block's work can
//! re-roll a committee.

use keystead_common::Encode;
use keystead_common::Hash256;
use keystead_consensus::auxpow::{mine_auxpow, AuxPow, AUXPOW_CHAIN_ID};
use keystead_consensus::block::{block_id, BlockHeader, PowProof, BLOCK_VERSION, ID_FORMAT};
use keystead_consensus::error::BlockError;
use keystead_consensus::multi::{check_proof, PowCache, SCRYPT, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::seeds::MergedSeeds;
use keystead_consensus::vote::draw_seed;
use keystead_consensus::{Network, Params};

fn params() -> &'static Params {
    Network::Regtest.params()
}

/// A merge-mined SHA-256d header of `format` (nonce zero, as merged blocks
/// must have), at the lane's easiest regtest target.
fn merged_header(format: u32, time: u64) -> BlockHeader {
    BlockHeader {
        version: format,
        prev_hash: Hash256([1; 32]),
        merkle_root: Hash256([2; 32]),
        filter_root: Hash256([3; 32]),
        stake_root: Hash256([4; 32]),
        reserved: Hash256::ZERO,
        time,
        bits: params().pow_limits[usize::from(SHA256D)],
        algo: SHA256D,
        nonce: 0,
        extra: Hash256::ZERO,
    }
}

fn target(header: &BlockHeader) -> primitive_types::U256 {
    compact_to_target(header.bits).unwrap()
}

/// The next valid proof for the same header after `proof`: the parent's
/// nonce moved on until its work meets the target again.
fn another_solution(proof: &AuxPow, header: &BlockHeader) -> AuxPow {
    let mut next = proof.clone();
    let mut nonce = u32::from_le_bytes(next.parent_header[76..80].try_into().unwrap());
    loop {
        nonce = nonce.wrapping_add(1);
        next.parent_header[76..80].copy_from_slice(&nonce.to_le_bytes());
        if next
            .check(
                &header.commitment(),
                AUXPOW_CHAIN_ID,
                SHA256D,
                target(header),
            )
            .is_ok()
        {
            return next;
        }
    }
}

/// The work output of `proof` for `header`, checked as consensus checks it.
fn work(header: &BlockHeader, proof: &PowProof) -> Result<Hash256, BlockError> {
    check_proof(
        header,
        proof,
        5,
        &Hash256::ZERO,
        &MergedSeeds::default(),
        &mut PowCache::default(),
        params(),
    )
    .map(|out| out.expect("SHA-256d is never deferred"))
}

#[test]
fn two_valid_proofs_of_one_header_are_two_blocks_with_two_seeds() {
    let header = merged_header(ID_FORMAT, 1_000);
    let first = mine_auxpow(
        &header.commitment(),
        AUXPOW_CHAIN_ID,
        SHA256D,
        target(&header),
    )
    .unwrap();
    let second = another_solution(&first, &header);
    let (a, b) = (
        PowProof::AuxPow(Box::new(first)),
        PowProof::AuxPow(Box::new(second)),
    );
    let (work_a, work_b) = (work(&header, &a).unwrap(), work(&header, &b).unwrap());
    // Both valid, each with its own work output.
    assert_ne!(work_a, work_b);
    // Two different blocks (review C1): every node agrees which is which.
    assert_ne!(
        block_id(&header, &a.digest()),
        block_id(&header, &b.digest())
    );
    // And two different committees: re-rolling took a second solution.
    assert_ne!(draw_seed(&header, &work_a), draw_seed(&header, &work_b));
}

#[test]
fn a_merged_blocks_knobs_cant_change_its_draw_without_new_work() {
    let header = merged_header(ID_FORMAT, 1_000);
    let proof = PowProof::AuxPow(Box::new(
        mine_auxpow(
            &header.commitment(),
            AUXPOW_CHAIN_ID,
            SHA256D,
            target(&header),
        )
        .unwrap(),
    ));
    assert!(work(&header, &proof).is_ok());
    // The timestamp, the transactions (the merkle root, which the payout
    // address and transaction order feed) and the stake root: each changes
    // the commitment, so the parent's work no longer proves the block.
    let mut later = header;
    later.time += 1;
    let mut other_txs = header;
    other_txs.merkle_root = Hash256([9; 32]);
    for changed in [later, other_txs] {
        assert!(
            matches!(work(&changed, &proof), Err(BlockError::BadAuxPow(_))),
            "{changed:?}"
        );
    }
}

#[test]
fn the_auxpow_parent_hash_is_fixed_from_format_5() {
    let header = merged_header(ID_FORMAT, 1_000);
    let mut proof = mine_auxpow(
        &header.commitment(),
        AUXPOW_CHAIN_ID,
        SHA256D,
        target(&header),
    )
    .unwrap();
    proof.parent_hash = Hash256([7; 32]);
    // Ignored by the work, so it would give a free new id for every value
    // (second review C1): refused.
    assert_eq!(
        work(&header, &PowProof::AuxPow(Box::new(proof.clone()))),
        Err(BlockError::BadAuxPow("parent_hash must be zero"))
    );
    // A format-4 block keeps the rule it was made under.
    let old = merged_header(BLOCK_VERSION, 1_000);
    let mut old_proof =
        mine_auxpow(&old.commitment(), AUXPOW_CHAIN_ID, SHA256D, target(&old)).unwrap();
    old_proof.parent_hash = Hash256([7; 32]);
    assert!(work(&old, &PowProof::AuxPow(Box::new(old_proof))).is_ok());
}

#[test]
fn ids_and_seeds_keep_format_4s_rule_and_follow_the_work_from_format_5() {
    let old = merged_header(BLOCK_VERSION, 1_000);
    let new = merged_header(ID_FORMAT, 1_000);
    let proof = PowProof::Native;
    // Format 4: the id is the commitment, whatever the proof; so is the seed.
    assert_eq!(block_id(&old, &proof.digest()), old.commitment());
    assert_eq!(
        *draw_seed(&old, &Hash256([5; 32])).as_hash(),
        old.commitment()
    );
    // Format 5: the id covers the proof, and the seed is the work's (not
    // the id, which covers proof bytes the work doesn't bind).
    assert_ne!(block_id(&new, &proof.digest()), new.commitment());
    let seed = draw_seed(&new, &Hash256([5; 32]));
    assert_ne!(*seed.as_hash(), block_id(&new, &proof.digest()));
    assert_ne!(seed, draw_seed(&new, &Hash256([6; 32])));
    // The same work output on another lane draws differently.
    let mut scrypt = new;
    scrypt.algo = SCRYPT;
    assert_ne!(draw_seed(&scrypt, &Hash256([5; 32])), seed);
}

#[test]
fn a_native_sha256d_blocks_work_is_its_commitment_and_scrypts_is_not() {
    let p = params();
    for algo in [SHA256D, SCRYPT] {
        let mut header = merged_header(ID_FORMAT, 1_000);
        header.algo = algo;
        header.bits = p.pow_limits[usize::from(algo)];
        keystead_consensus::multi::mine(
            &mut header,
            5,
            &Hash256::ZERO,
            &mut PowCache::default(),
            p,
        )
        .unwrap();
        let out = work(&header, &PowProof::Native).unwrap();
        if algo == SHA256D {
            // The header's own hash is the work: re-rolling always cost a
            // block's work here.
            assert_eq!(out, header.commitment());
        } else {
            // The cheap hash a miner could pre-filter on is not the seed's
            // input (ADR 0114): the scrypt output is.
            assert_ne!(out, header.commitment());
            assert_eq!(
                out.0,
                keystead_pow_algos::scrypt_1024_1_1(&header.to_bytes())
            );
        }
    }
}

/// A native header of `algo` at its easiest regtest target, mined.
fn native_mined(algo: u8, engines: &mut PowCache) -> BlockHeader {
    let p = params();
    let mut header = merged_header(ID_FORMAT, 1_000);
    header.algo = algo;
    header.bits = p.pow_limits[usize::from(algo)];
    keystead_consensus::multi::mine(&mut header, 5, &Hash256::ZERO, engines, p).unwrap();
    header
}

#[test]
fn randomx_and_kawpow_outputs_are_the_values_their_targets_judge() {
    use keystead_consensus::multi::{kawpow_header_hash, PowEngines, KAWPOW, RANDOMX};
    let mut engines = PowCache::default();
    // RandomX: the VM's hash of the header, not the header's SHA-256d.
    let rx = native_mined(RANDOMX, &mut engines);
    let out = work(&rx, &PowProof::Native).unwrap();
    let expected = engines.randomx(&rx.extra).unwrap().hash(&rx.to_bytes());
    assert_eq!(out.0, expected);
    assert_ne!(out, rx.commitment());
    // KawPow: the full verification's final hash (review L2), not the
    // cheap pre-check, and not the header's SHA-256d.
    let kp = native_mined(KAWPOW, &mut engines);
    let out = work(&kp, &PowProof::Native).unwrap();
    let full = engines
        .kawpow(keystead_pow_algos::kawpow_epoch(5))
        .unwrap()
        .hash(5, &kawpow_header_hash(&kp), kp.nonce)
        .unwrap();
    assert_eq!(out.0, full.final_hash);
    assert_ne!(out, kp.commitment());
}

#[test]
fn two_valid_monero_proofs_of_one_header_are_two_blocks_with_two_seeds() {
    use keystead_consensus::monero::{mine_monero, unique_id};
    use keystead_consensus::multi::{PowEngines, RANDOMX};
    let p = params();
    let mut engines = PowCache::default();
    let mut header = merged_header(ID_FORMAT, 1_000);
    header.algo = RANDOMX;
    header.bits = p.pow_limits[usize::from(RANDOMX)];
    let uid = unique_id(p.magic);
    let first = mine_monero(
        &header.commitment(),
        &uid,
        engines.randomx(&header.extra).unwrap(),
        target(&header),
    )
    .unwrap();
    // The next valid solution for the same header: the Monero header's
    // nonce (its last 4 bytes) moved on.
    let at = first.monero_header.len() - 4;
    let mut second = first.clone();
    let mut nonce = u32::from_le_bytes(first.monero_header[at..].try_into().unwrap());
    let second = loop {
        nonce = nonce.wrapping_add(1);
        second.monero_header[at..].copy_from_slice(&nonce.to_le_bytes());
        let proof = PowProof::Monero(Box::new(second.clone()));
        if work(&header, &proof).is_ok() {
            break proof;
        }
    };
    let first = PowProof::Monero(Box::new(first));
    let (wa, wb) = (
        work(&header, &first).unwrap(),
        work(&header, &second).unwrap(),
    );
    assert_ne!(wa, wb);
    assert_ne!(
        block_id(&header, &first.digest()),
        block_id(&header, &second.digest())
    );
    assert_ne!(draw_seed(&header, &wa), draw_seed(&header, &wb));
}

#[test]
fn format_5_is_refused_below_the_switch_and_format_4_from_it() {
    use keystead_consensus::multi::Ancestry;
    use keystead_consensus::pow::HeaderInfo;
    use keystead_consensus::validate::{check_header_rules, HeaderContext};
    // A testnet-like switch at height 100.
    let mut p = Network::Testnet.params().clone();
    p.proof_bound_id_height = 100;
    let p: &'static Params = Box::leak(Box::new(p));
    assert_eq!(p.header_format_at(99), BLOCK_VERSION);
    assert_eq!(p.header_format_at(100), ID_FORMAT);
    let recent: Vec<HeaderInfo> = (0..11)
        .map(|i| HeaderInfo {
            time: 1_000 + i * 60,
            bits: p.pow_limit_bits,
            algo: 0,
        })
        .collect();
    let check = |format: u32, height: u64| {
        let header = BlockHeader {
            version: format,
            prev_hash: Hash256([1; 32]),
            time: 2_000,
            bits: p.pow_limit_bits,
            ..merged_header(format, 2_000)
        };
        let ancestry = Ancestry {
            height,
            ..Default::default()
        };
        let context = HeaderContext {
            recent: &recent,
            ancestry: &ancestry,
            native_seed: Hash256::ZERO,
        };
        check_header_rules(&header, &Hash256([1; 32]), &context, 3_000, p)
    };
    for (format, height, refused) in [
        (ID_FORMAT, 99, true),
        (BLOCK_VERSION, 99, false),
        (ID_FORMAT, 100, false),
        (BLOCK_VERSION, 100, true),
    ] {
        let got = check(format, height);
        assert_eq!(
            matches!(got, Err(BlockError::BadVersion(_))),
            refused,
            "format {format} at {height}: {got:?}"
        );
    }
}

#[test]
fn the_finality_shuffle_follows_the_seed_not_the_id() {
    use keystead_consensus::ffg_state::{Ancestors, FfgState};
    use keystead_consensus::vote::DrawSeed;
    // Two chains whose checkpoint block has the same id but different
    // work: their shuffles differ, so only new work re-rolls one.
    struct Chain(u8);
    impl Ancestors for Chain {
        fn hash_at(&self, _: u64) -> Option<Hash256> {
            Some(Hash256([9; 32]))
        }
        fn seed_at(&self, _: u64) -> Option<DrawSeed> {
            Some(DrawSeed::from_stored(Hash256([self.0; 32])))
        }
    }
    let p = params();
    assert_ne!(
        FfgState::seed(p, 5, &Chain(1)),
        FfgState::seed(p, 5, &Chain(2))
    );
}

#[test]
fn a_proof_has_one_encoding() {
    use keystead_common::Decode;
    let header = merged_header(ID_FORMAT, 1_000);
    let proof = PowProof::AuxPow(Box::new(
        mine_auxpow(
            &header.commitment(),
            AUXPOW_CHAIN_ID,
            SHA256D,
            target(&header),
        )
        .unwrap(),
    ));
    let bytes = proof.to_bytes();
    // Decoded and encoded again: the same bytes, so the same id.
    let again = PowProof::from_bytes(&bytes).unwrap();
    assert_eq!(again.to_bytes(), bytes);
    assert_eq!(again.digest(), proof.digest());
    // Anything after the proof is refused, not ignored.
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(PowProof::from_bytes(&longer).is_err());
}

/// `tests/vectors/proof_bound_id.json`, from an independent Python
/// implementation of the spec (`proof_bound_id.py`): commitment, proof
/// digest, id and draw seed for format-4 and format-5 headers.
#[test]
fn the_vectors_match() {
    let v: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/vectors/proof_bound_id.json")).unwrap();
    let bytes32 = |s: &serde_json::Value| -> Hash256 {
        Hash256(
            hex::decode(s.as_str().unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
        )
    };
    let cases = v["cases"].as_array().unwrap();
    assert!(cases.len() >= 7);
    for case in cases {
        let h = &case["header"];
        let header = BlockHeader {
            version: h["version"].as_u64().unwrap() as u32,
            prev_hash: bytes32(&h["prev_hash"]),
            merkle_root: bytes32(&h["merkle_root"]),
            filter_root: bytes32(&h["filter_root"]),
            stake_root: bytes32(&h["stake_root"]),
            reserved: bytes32(&h["reserved"]),
            time: h["time"].as_u64().unwrap(),
            bits: h["bits"].as_u64().unwrap() as u32,
            algo: h["algo"].as_u64().unwrap() as u8,
            nonce: h["nonce"].as_u64().unwrap(),
            extra: bytes32(&h["extra"]),
        };
        let name = case["name"].as_str().unwrap();
        let proof = hex::decode(case["proof"].as_str().unwrap()).unwrap();
        let digest = Hash256::sha256(&proof);
        assert_eq!(header.commitment(), bytes32(&case["commitment"]), "{name}");
        assert_eq!(digest, bytes32(&case["proof_digest"]), "{name}");
        assert_eq!(block_id(&header, &digest), bytes32(&case["id"]), "{name}");
        assert_eq!(
            *draw_seed(&header, &bytes32(&case["work"])).as_hash(),
            bytes32(&case["seed"]),
            "{name}"
        );
    }
}
