//! The multi-algorithm rules (multi-algo.md revision 3) against vectors
//! computed by a separate implementation (tests/vectors/multi_algo.py).

use keystead_consensus::multi::{
    breaks_cap, cap_in_force, next_bits, relative_work, seed_height, AlgoHistory, Ancestry, ALGOS,
};
use keystead_consensus::pow::HeaderInfo;
use keystead_consensus::Network;
use primitive_types::U256;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/vectors/multi_algo.json")).unwrap()
}

fn ancestry(case: &Value) -> Ancestry {
    let mut algos: [AlgoHistory; ALGOS] = Default::default();
    for (a, history) in case["algos"].as_array().unwrap().iter().enumerate() {
        algos[a] = AlgoHistory {
            samples: history["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| HeaderInfo {
                    time: s[0].as_u64().unwrap(),
                    bits: s[1].as_u64().unwrap() as u32,
                    algo: a as u8,
                })
                .collect(),
            last_height: history["last_height"].as_u64(),
        };
    }
    Ancestry {
        height: case["height"].as_u64().unwrap(),
        window: case["window"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_u64().unwrap() as u8)
            .collect(),
        algos,
        seeds: Default::default(),
    }
}

#[test]
fn next_bits_cap_and_work_match_the_separate_implementation() {
    let p = Network::Mainnet.params();
    let cases = vectors()["cases"].as_array().unwrap().clone();
    assert!(cases.len() >= 30);
    for (i, case) in cases.iter().enumerate() {
        let anc = ancestry(case);
        assert_eq!(
            cap_in_force(&anc),
            case["cap_in_force"].as_bool().unwrap(),
            "case {i}"
        );
        for a in 0..ALGOS {
            let algo = a as u8;
            assert_eq!(
                u64::from(next_bits(algo, &anc, p).unwrap()),
                case["next_bits"][a].as_u64().unwrap(),
                "case {i} algo {a} bits"
            );
            assert_eq!(
                breaks_cap(algo, &anc),
                case["breaks_cap"][a].as_bool().unwrap(),
                "case {i} algo {a} cap"
            );
            let bits = case["block_bits"][a].as_u64().unwrap() as u32;
            let want = U256::from_str_radix(
                case["relative_work"][a]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("0x"),
                16,
            )
            .unwrap();
            assert_eq!(
                relative_work(algo, bits, &anc, p).unwrap(),
                want,
                "case {i} algo {a} work"
            );
        }
    }
}

#[test]
fn seed_heights_match() {
    for row in vectors()["seed_heights"].as_array().unwrap() {
        assert_eq!(
            seed_height(row[0].as_u64().unwrap()),
            row[1].as_u64().unwrap()
        );
    }
}

/// The running testnet's first 150 blocks: each one's bits are exactly what
/// `next_bits` requires under testnet's parameters, replayed from genesis.
/// The mainnet launch rules (a lane's starting bits held for 11 blocks,
/// the warm-up step limit) must never change a test network's history
/// (separate review of 9d99a64: a lane's blocks 3 to 11 use LWMA there).
#[test]
fn testnet_history_keeps_its_bits() {
    let v: Value = serde_json::from_str(include_str!(
        "../../../tests/vectors/testnet_early_lanes.json"
    ))
    .unwrap();
    let p = Network::Testnet.params();
    let mut anc = Ancestry::default();
    let mut header = p.genesis_block().header;
    // Lane blocks 3 to 11 whose bits differ from the limit: where an
    // 11-block hold (or a step limit) on testnet would refuse history.
    let mut telling = 0usize;
    for row in v["headers"].as_array().unwrap() {
        let height = row[0].as_u64().unwrap();
        let algo = row[1].as_u64().unwrap() as u8;
        let bits = u32::from_str_radix(row[3].as_str().unwrap(), 16).unwrap();
        assert_eq!(
            next_bits(algo, &anc, p).unwrap(),
            bits,
            "testnet block {height} (algorithm {algo})"
        );
        let a = usize::from(algo);
        if (2..11).contains(&anc.algos[a].samples.len()) && bits != p.pow_limits[a] {
            telling += 1;
        }
        header.algo = algo;
        header.time = row[2].as_u64().unwrap();
        header.bits = bits;
        anc.advance(&header, height, &header.extra).unwrap();
    }
    // The replay covers lane blocks 3 to 11 above the limit (KawPow's: its
    // 3rd is about 48x the limit), so a leaked hold would fail it.
    assert!(telling >= 5, "only {telling} telling blocks");
}
