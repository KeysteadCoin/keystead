//! The light client's derivation against vectors from a separate
//! implementation of the spec (`tests/vectors/`).

use std::collections::BTreeMap;

use keystead_common::{Amount, Hash256};
use keystead_consensus::block::StakeChanges;
use keystead_consensus::delegation::MemoryDeleg;
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::StakeRoot;
use keystead_consensus::tx::OutPoint;
use keystead_consensus::vote::Snapshot;
use keystead_consensus::{LockHash, Network};
use keystead_light::derive::{derive_period, Derived, WindowBlock};
use keystead_light::stakes::PeriodState;
use serde_json::Value;

fn bytes<const N: usize>(v: &Value) -> [u8; N] {
    hex::decode(v.as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

fn number(v: &Value) -> u64 {
    v.as_u64().unwrap()
}

fn stake(v: &Value) -> Stake {
    Stake {
        outpoint: OutPoint {
            txid: Hash256(bytes(&v["txid"])),
            vout: u32::try_from(number(&v["vout"])).unwrap(),
        },
        amount: Amount::from_units(number(&v["amount"])),
        lock: LockHash(bytes(&v["lock"])),
        vote_key: bytes(&v["vote_key"]),
        reward_lock: LockHash(bytes(&v["reward_lock"])),
        height: number(&v["height"]),
        voter_key: bytes(&v["vote_key"]),
        commission: 0,
        node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
        ffg_key: bytes(&v["ffg_key"]),
        deposit_sig: bytes(&v["deposit_sig"]),
    }
}

/// header-v4 §4.4 steps 4, 5 and 7 (and spec §4.6, §4.10): for each
/// period's first block, the light client's derivation from the unspent
/// stakes gives the separate implementation's drawn set, `active` and
/// root.
#[test]
fn period_derivation_vectors() {
    let params = Network::Regtest.params();
    let v: Value = serde_json::from_str(include_str!(
        "../../../tests/vectors/period_derivation.json"
    ))
    .unwrap();
    assert_eq!(v["params"]["network"], "regtest");
    assert_eq!(number(&v["params"]["voter_period"]), params.voter_period);
    assert_eq!(number(&v["params"]["epoch_length"]), params.epoch_length);
    assert_eq!(number(&v["params"]["stake_age"]), params.stake_age);
    assert_eq!(
        number(&v["params"]["min_voting_stakes"]),
        params.min_voting_stakes as u64
    );
    assert_eq!(
        number(&v["params"]["voting_start_height"]),
        params.voting_start_height
    );
    for case in v["cases"].as_array().unwrap() {
        let e = number(&case["e"]);
        let unspent: Vec<Stake> = case["unspent"]
            .as_array()
            .unwrap()
            .iter()
            .map(stake)
            .collect();
        let previous = PeriodState {
            root: StakeRoot::empty(),
            unspent,
            drawn: Vec::new(),
            absent: Vec::new(),
            deleg: MemoryDeleg::default(),
            issued: Amount::ZERO,
            ffg: None,
        };
        // A window with no stake changes: the derivation's own last steps.
        let window: Vec<WindowBlock> = (e - params.voter_period..e)
            .map(|height| WindowBlock {
                height,
                hash: Hash256::sha256(&height.to_le_bytes()),
                // No votes in the window, so no draw reads it.
                seed: keystead_consensus::vote::DrawSeed::from_stored(Hash256::tagged(
                    "test/seed",
                    &height.to_le_bytes(),
                )),
                changes: StakeChanges::default(),
                cancelled: false,
                carried: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            })
            .collect();
        let root = Hash256(bytes(&case["root"]));
        let derived = derive_period(
            &previous,
            &window,
            &BTreeMap::new(),
            &Snapshot::default(),
            e,
            &root,
            &Hash256(bytes(&case["ffg"])),
            &NoChain,
            params,
        );
        let Derived::Matches(state) = derived else {
            panic!("e = {e}: {derived:?}");
        };
        assert_eq!(
            state.root.active,
            case["active"].as_bool().unwrap(),
            "e = {e}"
        );
        let drawn: Vec<(String, u64)> = state
            .drawn
            .iter()
            .map(|s| (hex::encode(s.outpoint.txid.0), u64::from(s.outpoint.vout)))
            .collect();
        let expected: Vec<(String, u64)> = case["drawn"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d[0].as_str().unwrap().to_string(), number(&d[1])))
            .collect();
        assert_eq!(drawn, expected, "e = {e}");
        assert_eq!(
            u64::from(state.root.rest_count),
            number(&case["rest_count"]),
            "e = {e}"
        );
        assert_eq!(state.root.minted, number(&case["minted"]), "e = {e}");
    }
}

/// No block hashes: the tests derive from states without a finality state.
struct NoChain;
impl keystead_consensus::ffg_state::Ancestors for NoChain {
    fn hash_at(&self, _height: u64) -> Option<keystead_common::Hash256> {
        None
    }
    fn seed_at(&self, _height: u64) -> Option<keystead_consensus::vote::DrawSeed> {
        None
    }
}
