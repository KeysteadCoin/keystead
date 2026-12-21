//! A light client deriving a voter period's stake root from what nodes
//! sent (header-v4 §4.4): the stakes it tracked, a block's stake changes
//! and the stake transactions behind them, all chosen by the sender.
//!
//! Properties:
//! - never panics, whatever the stakes, changes or transactions;
//! - a block with no stake changes and no transactions leaves the stakes
//!   as they were.
#![no_main]

use std::collections::BTreeMap;

use keystead_common::{Amount, Decode, Hash256, Reader};
use keystead_consensus::block::StakeChanges;
use keystead_consensus::delegation::{with_voter, MemoryDeleg};
use keystead_consensus::ffg_state::{Ancestors, FfgState};
use keystead_consensus::stake::Stake;
use keystead_consensus::stake_root::StakeRoot;
use keystead_consensus::vote::Snapshot;
use keystead_consensus::{Network, Tx};
use keystead_light::derive::{derive_period, Derived, WindowBlock};
use keystead_light::stakes::PeriodState;
use libfuzzer_sys::fuzz_target;

/// The window's own blocks are the chain finality looks back over.
struct Window<'a>(&'a [WindowBlock]);

impl Ancestors for Window<'_> {
    fn hash_at(&self, height: u64) -> Option<Hash256> {
        self.0.iter().find(|b| b.height == height).map(|b| b.hash)
    }

    fn seed_at(&self, height: u64) -> Option<keystead_consensus::vote::DrawSeed> {
        self.0.iter().find(|b| b.height == height).map(|b| b.seed)
    }
}

fuzz_target!(|data: &[u8]| {
    let params = Network::Regtest.params();
    let mut r = Reader::new(data);
    let Ok(unspent) = r.vec::<Stake>(64) else {
        return;
    };
    let Ok(changes) = StakeChanges::decode(&mut r) else {
        return;
    };
    let Ok(txs) = r.vec::<Tx>(16) else {
        return;
    };
    let Ok(flags) = r.u8() else {
        return;
    };
    let e = 2 * params.voter_period;
    let at = e - 5;
    let window: Vec<WindowBlock> = (params.voter_period..e)
        .map(|height| WindowBlock {
            height,
            hash: Hash256::sha256(&height.to_le_bytes()),
            // Distinct from the hash, as a format-5 block's (ADR 0114).
            seed: keystead_consensus::vote::DrawSeed::from_stored(Hash256::tagged(
                "fuzz/seed",
                &height.to_le_bytes(),
            )),
            changes: if height == at {
                changes.clone()
            } else {
                StakeChanges::default()
            },
            cancelled: height == at && flags & 1 == 1,
            carried: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        })
        .collect();
    let mut transactions = BTreeMap::new();
    transactions.insert(at, txs.clone());
    let previous = PeriodState {
        root: StakeRoot::empty(),
        unspent: unspent.clone(),
        drawn: Vec::new(),
        absent: Vec::new(),
        deleg: MemoryDeleg::default(),
        issued: Amount::ZERO,
        ffg: Some(FfgState::genesis()),
    };
    // Hostile: anything goes, and nothing may panic.
    let derived = derive_period(
        &previous,
        &window,
        &transactions,
        &Snapshot::default(),
        e,
        &Hash256::ZERO,
        &Hash256::ZERO,
        &Window(&window),
        params,
    );
    // Nothing changed: rerun against the root it derived, and the stakes
    // carry over as they were.
    if changes == StakeChanges::default() && txs.is_empty() {
        if let Derived::Mismatch(root) = derived {
            let again = derive_period(
                &previous,
                &window,
                &transactions,
                &Snapshot::default(),
                e,
                &root.hash(),
                &Hash256::ZERO,
                &Window(&window),
                params,
            );
            let Derived::Matches(state) = again else {
                panic!("the same derivation gave another result");
            };
            // One per outpoint (a repeated one: the last given), in order,
            // with who votes for it read from the registry (delegation.md
            // §5), as every honest state has it.
            let expected: Vec<Stake> = unspent
                .iter()
                .map(|s| (s.outpoint, with_voter(&previous.deleg, *s)))
                .collect::<BTreeMap<_, _>>()
                .into_values()
                .collect();
            assert_eq!(state.unspent, expected, "stakes changed with no changes");
        }
    }
});
