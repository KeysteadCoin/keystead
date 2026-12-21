//! The node's evidence stores (ADR 0109 C2), driven by a
//! hostile peer: votes from a few keys in any shape, pieces with any
//! verdict and worth, new tips, keys burning and coming back, template
//! refusals and floor moves, in any order. Hostile.
//!
//! The store's file is compiled in directly (`#[path]`), so the target
//! needs only the consensus crate, not the whole node (RocksDB). The check
//! itself ([`verdict`]) runs BLS pairings over a chain state; it is driven
//! by the node's own tests, and its parsers by `consensus_decode`.
//!
//! Property: never panics; the stores' bookkeeping holds after every step
//! (`check_invariants`: indexes match, caps hold, main and waiting
//! disjoint, each piece kept only for a key it burns); a tick hands
//! back at most `VERIFY_PER_TIP` pieces, all counting; templates are
//! offered only counting pieces, each once, at most the limit asked.
#![no_main]

#[path = "../../crates/node/src/evidence.rs"]
#[allow(dead_code)]
mod evidence;

use evidence::{counts, shared, Caps, EvidenceGatherer, Verdict, VERIFY_PER_TIP};
use keystead_common::Hash256;
use keystead_consensus::bls::FfgKey;
use keystead_consensus::ffg::{Evidence, IndexedVote, VoteData};
use keystead_consensus::Network;
use libfuzzer_sys::fuzz_target;

fn key(n: u8) -> FfgKey {
    let mut k = [0u8; 48];
    k[0] = n;
    k
}

fn vote(keys: &[u8], source: u64, target: u64, hash: u8) -> IndexedVote {
    let params = Network::Regtest.params();
    let mut keys: Vec<FfgKey> = keys.iter().map(|&n| key(n % 24)).collect();
    keys.sort_unstable();
    keys.dedup();
    IndexedVote {
        keys,
        data: VoteData {
            slot_height: target * params.ffg.checkpoint_interval + 2,
            source_epoch: source,
            source_hash: Hash256::ZERO,
            target_epoch: target,
            target_hash: Hash256([hash; 32]),
        },
        sig: [0; 96],
    }
}

fuzz_target!(|data: &[u8]| {
    let params = Network::Regtest.params();
    // Small caps, so every cap is reached.
    let mut g = EvidenceGatherer::with_caps(Caps {
        main: 6,
        waiting: 6,
        spare: 3,
    });
    let mut floor: Option<u64> = Some(0);
    let mut dead: u8 = u8::MAX;
    for op in data.chunks(6) {
        if op.len() < 6 {
            break;
        }
        let live = |k: &FfgKey| k[0] != dead;
        match op[0] % 6 {
            0 => {
                let n = usize::from(op[1] % 4) + 1;
                let keys: Vec<u8> = (0..n as u8).map(|i| op[2].wrapping_add(i * 7)).collect();
                let target = u64::from(op[3] % 16);
                let source = u64::from(op[4] % 16).min(target);
                g.gather(vote(&keys, source, target, op[5] % 3), params, floor, &live);
            }
            1 => {
                let target = u64::from(op[2] % 16);
                let piece = Evidence {
                    first: vote(&[op[1]], u64::from(op[4] % 16).min(target), target, 1),
                    second: vote(&[op[1], op[5]], 0, target, 2),
                    pops: Vec::new(),
                };
                let burn = u64::from(op[5]) << (op[4] % 64);
                let verdict = match op[3] % 4 {
                    3 => Verdict::NotLive,
                    0 => Verdict::Burns(shared(&piece).map(|k| (*k, burn)).collect()),
                    1 => Verdict::Refused,
                    _ => Verdict::Unknown,
                };
                g.admit(piece, verdict, floor, &live);
            }
            2 => {
                dead = op[1] % 32;
                let live = |k: &FfgKey| k[0] != dead;
                let picked = g.tick(&Hash256([op[2] % 4; 32]), floor, &live, op[5] % 4 == 0);
                assert!(picked.len() <= VERIFY_PER_TIP);
                for piece in picked {
                    assert!(counts(&piece, floor));
                    let verdict = if op[3] % 2 == 0 {
                        let burn = u64::from(op[4]);
                        Verdict::Burns(shared(&piece).map(|k| (*k, burn)).collect())
                    } else {
                        Verdict::Refused
                    };
                    g.admit(piece, verdict, floor, &live);
                }
            }
            3 => {
                let limit = usize::from(op[1] % 8);
                let offered = g.pending(&|k| k[0] == op[2] % 32, floor, limit);
                assert!(offered.len() <= limit);
                if op[3] % 2 == 0 {
                    g.refuse(Hash256([op[4] % 4; 32]), &offered);
                }
            }
            4 => floor = (op[1] % 3 != 0).then_some(u64::from(op[2] % 12)),
            _ => {
                let offered = g.pending(&|_| false, floor, usize::MAX);
                for (i, piece) in offered.iter().enumerate() {
                    assert!(counts(piece, floor));
                    assert!(!offered[..i].contains(piece));
                }
            }
        }
        if let Err(what) = g.check_invariants() {
            panic!("{what}");
        }
    }
});
