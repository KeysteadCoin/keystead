//! The merged-seed rule (multi-algo §8.2, ADR 0061) against vectors from a
//! separate implementation of the spec text (tests/vectors/merged_seeds.py):
//! each scenario's steps accepted or refused, uses and introductions, the
//! evicted seed, and the live set after each; and Monero's seed heights.

use keystead_common::{Decode, Hash256};
use keystead_consensus::multi::seed_height;
use keystead_consensus::seeds::{MergedSeeds, SeedUse};
use keystead_consensus::BlockError;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../tests/vectors/merged_seeds.json")).unwrap()
}

/// Seeds are short names standing for 32-byte values, ordered as the names
/// sort: zero padding keeps that order.
fn seed(name: &str) -> Hash256 {
    let mut b = [0u8; 32];
    b[..name.len()].copy_from_slice(name.as_bytes());
    Hash256(b)
}

#[test]
fn monero_seed_heights() {
    for row in vectors()["rx_seedheight"].as_array().unwrap() {
        let h = row["monero_height"].as_u64().unwrap();
        assert_eq!(seed_height(h), row["seed_height"].as_u64().unwrap(), "{h}");
    }
}

#[test]
fn the_scenarios() {
    let v = vectors();
    let p = &v["params"];
    assert_eq!(p["K"], 6_144);
    assert_eq!(p["U"], 360);
    assert_eq!(p["S"], 3);
    assert_eq!(p["G"], 128);
    let scenarios = v["scenarios"].as_array().unwrap();
    assert_eq!(scenarios.len(), 6);
    for sc in scenarios {
        let name = sc["name"].as_str().unwrap();
        let mut state = MergedSeeds::default();
        for step in sc["steps"].as_array().unwrap() {
            let h = step["height"].as_u64().unwrap();
            let s = seed(step["seed"].as_str().unwrap());
            let result = state.apply(&s, h);
            if !step["accept"].as_bool().unwrap() {
                assert_eq!(result, Err(BlockError::SeedNotAllowed), "{name} at {h}");
                // A refused block changes nothing: the state stays.
            } else {
                let (next, kind) = result.unwrap_or_else(|e| panic!("{name} at {h}: {e}"));
                match (step["kind"].as_str().unwrap(), kind) {
                    ("use", SeedUse::Use) => {}
                    ("intro", SeedUse::Introduce { evicts }) => {
                        let expected = step["evicted"].as_str().map(seed);
                        assert_eq!(evicts, expected, "{name} at {h}");
                    }
                    (k, got) => panic!("{name} at {h}: expected {k}, got {got:?}"),
                }
                // A round trip through storage changes nothing.
                state = MergedSeeds::from_bytes(&keystead_common::Encode::to_bytes(&next)).unwrap();
                assert_eq!(state, next);
            }
            let live: Vec<Hash256> = step["live_after"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| seed(x.as_str().unwrap()))
                .collect();
            assert_eq!(state.live_at(h), live, "{name} at {h}");
        }
    }
}

/// The full model, as the spec text reads (and as merged_seeds.py keeps
/// it): every seed's latest introduction and use, eviction flags, every
/// introduction. The kept state forgets seeds that aren't live; this
/// checks that forgetting them never changes a decision.
#[derive(Default)]
struct FullModel {
    intro: std::collections::BTreeMap<Hash256, u64>,
    last: std::collections::BTreeMap<Hash256, u64>,
    evicted: std::collections::BTreeSet<Hash256>,
    intros: Vec<(u64, Hash256)>,
}

impl FullModel {
    fn live(&self, s: &Hash256, h: u64) -> bool {
        self.intro.get(s).is_some_and(|&f| h - f < 6_144)
            && self.last.get(s).is_some_and(|&u| h - u < 360)
            && !self.evicted.contains(s)
    }

    /// `None` when refused; else whether it was an introduction and what it
    /// evicted.
    fn apply(&mut self, s: Hash256, h: u64) -> Option<(bool, Option<Hash256>)> {
        if self.live(&s, h) {
            self.last.insert(s, h);
            return Some((false, None));
        }
        if self
            .intros
            .iter()
            .any(|(i, x)| *x != s && h - i <= 128 && h - i <= 1_000)
        {
            return None;
        }
        let mut live: Vec<(u64, Hash256)> = self
            .intro
            .keys()
            .filter(|x| self.live(x, h))
            .map(|x| (self.last[x], *x))
            .collect();
        live.sort();
        let evicted = (live.len() >= 3).then(|| live[0].1);
        if let Some(e) = evicted {
            self.evicted.insert(e);
        }
        self.intro.insert(s, h);
        self.last.insert(s, h);
        self.evicted.remove(&s);
        self.intros.push((h, s));
        Some((true, evicted))
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(300))]
    #[test]
    fn forgetting_dead_seeds_never_changes_a_decision(
        steps in proptest::collection::vec((1u64..400, 0u8..6), 1..400)
    ) {
        let mut full = FullModel::default();
        let mut kept = MergedSeeds::default();
        let mut h = 10_000u64;
        for (gap, s) in steps {
            h += gap;
            let s = seed(&format!("S{s}"));
            let expected = full.apply(s, h);
            match (kept.apply(&s, h), expected) {
                (Err(BlockError::SeedNotAllowed), None) => {}
                (Ok((next, kind)), Some((intro, evicted))) => {
                    let got = match kind {
                        SeedUse::Use => (false, None),
                        SeedUse::Introduce { evicts } => (true, evicts),
                    };
                    proptest::prop_assert_eq!(got, (intro, evicted));
                    kept = next;
                }
                (got, want) => proptest::prop_assert!(false, "{:?} vs {:?}", got, want),
            }
            let mut live: Vec<Hash256> =
                full.intro.keys().filter(|x| full.live(x, h)).copied().collect();
            live.sort();
            proptest::prop_assert_eq!(kept.live_at(h), live);
        }
    }
}
