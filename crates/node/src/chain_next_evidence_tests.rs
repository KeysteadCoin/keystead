//! `Chain::next_evidence`, the evidence a template carries (node policy,
//! not consensus): within the block's signature budget beside its
//! attestations, pieces without inline proofs first.
//!
//! The finality state after the tip is put straight into the chain's
//! cache, with stakes for the keys the pieces burn, as if finality had
//! switched on: the code under test is exactly what a template runs.

use super::*;
use crate::store::MemoryStore;
use keystead_consensus::bls::sign::{self, SecretKey};
use keystead_consensus::bls::FfgSig;
use keystead_consensus::ffg::{Evidence, IndexedVote, Pop};
use keystead_consensus::ffg_state::BodyEvent;
use keystead_consensus::Network;

struct Signer {
    key: FfgKey,
    secret: SecretKey,
}

/// A real finality key from a counter.
fn signer(n: u64) -> Signer {
    let mut ikm = [0xEEu8; 32];
    ikm[..8].copy_from_slice(&n.to_le_bytes());
    let secret = sign::key_from(&ikm).expect("32 bytes of key material");
    Signer {
        key: sign::public(&secret),
        secret,
    }
}

fn outpoint(n: u64) -> OutPoint {
    let mut txid = [0u8; 32];
    txid[..8].copy_from_slice(&n.to_le_bytes());
    txid[31] = 0x5A;
    OutPoint {
        txid: Hash256(txid),
        vout: 0,
    }
}

fn vote_data(piece: u64, side: u8) -> VoteData {
    let mut target = [side; 32];
    target[..8].copy_from_slice(&piece.to_le_bytes());
    VoteData {
        slot_height: 1,
        source_epoch: 0,
        source_hash: Hash256::ZERO,
        // Both votes target epoch 0: a double vote, at the floor (0).
        target_epoch: 0,
        target_hash: Hash256(target),
    }
}

fn indexed(params: &Params, signers: &[&Signer], data: VoteData) -> IndexedVote {
    let mut signers = signers.to_vec();
    signers.sort_by_key(|s| s.key);
    let root = params.ffg_root("vote", &data.to_bytes());
    let sigs: Vec<FfgSig> = signers
        .iter()
        .map(|s| sign::sign(&s.secret, &root))
        .collect();
    IndexedVote {
        keys: signers.iter().map(|s| s.key).collect(),
        data,
        sig: sign::aggregate(&sigs).expect("valid signatures"),
    }
}

/// A double vote by the staked key `shared`; with `extra`, it also names
/// 63 keys holding nothing on each side, each with an inline proof (126
/// proofs: 128 checks, the most a piece can cost).
fn piece(params: &Params, id: u64, shared: &Signer, extra: bool, next: &mut u64) -> Evidence {
    let mut more = |count: usize| -> Vec<Signer> {
        (0..count)
            .map(|_| {
                *next += 1;
                signer(*next)
            })
            .collect()
    };
    let (a, b) = if extra {
        (more(63), more(63))
    } else {
        (Vec::new(), Vec::new())
    };
    let first: Vec<&Signer> = std::iter::once(shared).chain(&a).collect();
    let second: Vec<&Signer> = std::iter::once(shared).chain(&b).collect();
    let mut pops: Vec<Pop> = a
        .iter()
        .chain(&b)
        .map(|s| Pop {
            key: s.key,
            pop: sign::pop(&s.secret),
        })
        .collect();
    pops.sort_by_key(|p| p.key);
    Evidence {
        first: indexed(params, &first, vote_data(id, 1)),
        second: indexed(params, &second, vote_data(id, 2)),
        pops,
    }
}

/// A chain whose next block's finality state has a 10 KSTD stake for each
/// of `staked`, finality having switched on (evidence counts from epoch 0).
fn chain_with(params: &'static Params, staked: &[FfgKey]) -> Chain {
    let chain = Chain::open(Box::new(MemoryStore::default()), params).expect("genesis");
    let mut state = FfgState::genesis();
    let events: Vec<BodyEvent> = staked
        .iter()
        .enumerate()
        .map(|(i, key)| BodyEvent::StakeCreated {
            outpoint: outpoint(i as u64),
            key: *key,
            amount: Amount::from_units(10 * keystead_common::COIN),
        })
        .collect();
    state
        .apply_body(params, 1, &events)
        .expect("fresh stakes with unburned keys");
    state.first_on = Some(1);
    chain.ffg_cache.borrow_mut().put_state(
        chain.tip_hash(),
        Arc::new(FfgAfter {
            state,
            body: Default::default(),
            burns: Vec::new(),
        }),
    );
    chain
}

/// Four pieces of 128 checks each burning one staked key apiece, then one
/// of 2 checks burning a fifth, and the chain they burn on.
fn heavy_and_light() -> (Chain, Vec<Evidence>) {
    let params = Network::Regtest.params();
    let mut next = 1_000;
    let stakers: Vec<Signer> = (0..5).map(signer).collect();
    let chain = chain_with(params, &stakers.iter().map(|s| s.key).collect::<Vec<_>>());
    let mut pieces: Vec<Evidence> = stakers[..4]
        .iter()
        .enumerate()
        .map(|(i, s)| piece(params, i as u64, s, true, &mut next))
        .collect();
    pieces.push(piece(params, 4, &stakers[4], false, &mut next));
    (chain, pieces)
}

fn checks(evidence: &[Evidence]) -> usize {
    evidence.iter().map(|e| 2 + e.pops.len()).sum()
}

#[test]
fn next_evidence_shares_the_budget_and_prefers_pieces_without_proofs() {
    let (chain, pieces) = heavy_and_light();
    let budget = chain.params.ffg.max_bls_per_block;
    assert_eq!(chain.params.ffg.max_evidence_per_block, 4);
    // Alone, the four heavy pieces fill the budget: with 10 attestations,
    // the light piece and three heavy ones fit, the fourth waits.
    assert_eq!(checks(&pieces[..4]), budget);
    let (taken, refused) = chain.next_evidence(&pieces, 10, &|_| None).unwrap();
    assert_eq!(
        taken,
        vec![
            pieces[4].clone(),
            pieces[0].clone(),
            pieces[1].clone(),
            pieces[2].clone()
        ]
    );
    assert!(refused.is_empty(), "left out for the budget, not refused");
    assert!(10 + checks(&taken) <= budget);
    // As the block checks it.
    let attestations = vec![
        Attestation {
            committee: 0,
            data: vote_data(99, 3),
            bits: vec![1],
            sig: [0u8; 96],
        };
        10
    ];
    // (The attestations aren't ordered or valid; only the count matters
    // for the budget, so the error, if any, must be about something else.)
    let over = keystead_consensus::ffg::check_data(&attestations, &taken, 0, chain.params);
    assert_ne!(
        over,
        Err(keystead_consensus::BlockError::BadFinalityData(
            "over the signature budget"
        ))
    );
    // With no attestations, all four heavy pieces would fit, but the
    // per-block limit of 4 pieces is reached first, light piece included.
    let (taken, _) = chain.next_evidence(&pieces, 0, &|_| None).unwrap();
    assert_eq!(taken.len(), 4);
    assert_eq!(taken[0], pieces[4]);
    // A budget already spent takes nothing and refuses nothing.
    let (taken, refused) = chain.next_evidence(&pieces, budget, &|_| None).unwrap();
    assert!(taken.is_empty() && refused.is_empty());
    // One check left: not even the light piece (2) fits.
    let (taken, refused) = chain.next_evidence(&pieces, budget - 1, &|_| None).unwrap();
    assert!(taken.is_empty() && refused.is_empty());
    let (taken, _) = chain.next_evidence(&pieces, budget - 2, &|_| None).unwrap();
    assert_eq!(taken, vec![pieces[4].clone()]);
}

/// Templates ask on every request (pools poll every few seconds): the
/// answer for a tip, budget and offer is worked out once, and again when
/// any of them changes.
#[test]
fn next_evidence_is_worked_out_once_per_tip_budget_and_offer() {
    let (mut chain, pieces) = heavy_and_light();
    let params = chain.params;
    let first = chain.next_evidence(&pieces, 10, &|_| None).unwrap();
    let checked = chain.evidence_checks();
    assert_eq!(checked, 4);
    assert_eq!(chain.next_evidence(&pieces, 10, &|_| None).unwrap(), first);
    assert_eq!(chain.evidence_checks(), checked, "no piece checked again");

    // Another budget.
    let (taken, _) = chain.next_evidence(&pieces, 200, &|_| None).unwrap();
    assert_eq!(taken.len(), 3, "the light piece and two heavy ones");
    assert!(chain.evidence_checks() > checked);
    let checked = chain.evidence_checks();
    assert_eq!(
        chain.next_evidence(&pieces, 200, &|_| None).unwrap().0,
        taken
    );
    assert_eq!(chain.evidence_checks(), checked);

    // Another offer (the store's pending pieces changed).
    let (taken, _) = chain.next_evidence(&pieces[1..], 200, &|_| None).unwrap();
    assert_eq!(taken[0], pieces[4]);
    assert!(chain.evidence_checks() > checked);
    let checked = chain.evidence_checks();

    // A new tip, with the same offer and budget.
    let mut block = crate::miner::build_template(
        &chain,
        &crate::mempool::Mempool::default(),
        LockHash([1; 32]),
        crate::node::unix_now(),
        &[],
    )
    .unwrap();
    keystead_consensus::pow::mine(&mut block.header, params).unwrap();
    chain.accept_block(&block, crate::node::unix_now()).unwrap();
    assert_eq!(chain.tip_hash(), block.id());
    let (again, _) = chain.next_evidence(&pieces[1..], 200, &|_| None).unwrap();
    assert!(
        chain.evidence_checks() > checked,
        "checked again on the new tip"
    );
    assert_eq!(again, taken);
}

/// What the check outside the lock said is used as it said: a piece it
/// refused is refused without a check; a piece it passed is applied
/// without its signatures, but the rest of the check still runs, so one
/// that burns nothing after an earlier piece is refused.
#[test]
fn next_evidence_uses_earlier_answers_and_still_checks_the_rest() {
    let params = Network::Regtest.params();
    let mut next = 1_000;
    let staker = signer(1);
    let chain = chain_with(params, &[staker.key]);
    // Two pieces burning the same key; the second also shares a key that
    // holds nothing, so it isn't skipped as all-burned once the first is
    // taken, and burns nothing then.
    let first = piece(params, 0, &staker, false, &mut next);
    let idle = signer(2);
    let second = {
        let shared: Vec<&Signer> = vec![&staker, &idle];
        let mut e = Evidence {
            first: indexed(params, &shared, vote_data(1, 1)),
            second: indexed(params, &shared, vote_data(1, 2)),
            pops: vec![Pop {
                key: idle.key,
                pop: sign::pop(&idle.secret),
            }],
        };
        e.pops.sort_by_key(|p| p.key);
        e
    };
    let pieces = vec![first.clone(), second.clone()];
    // Each passes on its own.
    for p in &pieces {
        let (taken, _) = chain
            .next_evidence(std::slice::from_ref(p), 0, &|_| None)
            .unwrap();
        assert_eq!(taken, vec![p.clone()]);
    }
    let checked = chain.evidence_checks();
    let (taken, refused) = chain.next_evidence(&pieces, 0, &|_| Some(true)).unwrap();
    assert_eq!(taken, vec![first.clone()]);
    assert_eq!(
        refused,
        vec![second.clone()],
        "burns nothing after the first"
    );
    assert_eq!(chain.evidence_checks(), checked, "no signature checked");
    // Refused outside the lock: refused here, unchecked.
    let (taken, refused) = chain.next_evidence(&pieces, 1, &|_| Some(false)).unwrap();
    assert!(taken.is_empty());
    assert_eq!(refused.len(), 2);
    assert_eq!(chain.evidence_checks(), checked);
}
