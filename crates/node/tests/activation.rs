//! Upgrade hooks against a real chain (spec §4.2 rule 7 and §4.9,
//! ADR 0053): blocks with an extension area, and a deployment going from
//! defined to active by signalling.

mod common;

use common::*;
use keystead_consensus::activation::{signals, with_signal, Deployment, DeploymentState};
use keystead_consensus::block::{BlockExtension, ID_FORMAT};
use keystead_consensus::pow::mine;
use keystead_consensus::{Block, Network, Params};
use keystead_node::chain::{Accepted, Chain};
use keystead_node::mempool::Mempool;
use keystead_node::node::unix_now;
use keystead_node::store::MemoryStore;

static TEST_DEPLOYMENT: [Deployment; 1] = [Deployment {
    name: "test",
    bit: 3,
    start: 144,
    timeout: 576,
    min_active: 288,
}];

/// Regtest with one deployment (windows of 144, threshold 101).
fn params_with_deployment() -> &'static Params {
    Box::leak(Box::new(Params {
        deployments: &TEST_DEPLOYMENT,
        ..Network::Regtest.params().clone()
    }))
}

fn chain_on(params: &'static Params) -> Chain {
    Chain::open(Box::new(MemoryStore::default()), params).unwrap()
}

/// Mines the next block after `change` has edited the template.
fn mine_with(chain: &mut Chain, change: impl Fn(&mut Block)) -> Result<Accepted, String> {
    let mut block = keystead_node::miner::build_template(
        chain,
        &Mempool::default(),
        lock_of(&key(1)),
        unix_now(),
        &[],
    )
    .unwrap();
    change(&mut block);
    block.header.merkle_root = block.compute_merkle_root();
    mine(&mut block.header, chain.params()).unwrap();
    chain
        .accept_block(&block, unix_now())
        .map_err(|e| e.to_string())
}

#[test]
fn a_deployment_locks_in_and_activates_by_signalling() {
    let params = params_with_deployment();
    let mut chain = chain_on(params);
    let d = &TEST_DEPLOYMENT[0];
    for _ in 0..143 {
        mine_with(&mut chain, |_| {}).unwrap();
    }
    // Before `start`, templates don't signal.
    assert_eq!(chain.deployment_state(d, 143), DeploymentState::Defined);
    assert_eq!(
        chain.height(),
        143,
        "the next block opens the window at `start`"
    );
    assert_eq!(chain.deployment_state(d, 144), DeploymentState::Started);
    assert!(signals(chain.template_version(144), d.bit));
    // The whole window signals (the node's own templates do).
    for _ in 0..144 {
        mine_with(&mut chain, |_| {}).unwrap();
    }
    assert_eq!(chain.height(), 287);
    // Its own deployment's bit is never "unknown".
    assert!(chain.unknown_signals().is_empty());
    assert_eq!(chain.deployment_state(d, 288), DeploymentState::LockedIn);
    // Once locked in, templates stop signalling (it changes nothing); the
    // deployment is active from `min_active`'s window on (the transition
    // is made at the next window boundary).
    assert!(!signals(chain.template_version(288), d.bit));
    for _ in 0..144 {
        mine_with(&mut chain, |_| {}).unwrap();
    }
    assert_eq!(chain.deployment_state(d, 431), DeploymentState::LockedIn);
    assert_eq!(chain.deployment_state(d, 432), DeploymentState::Active);
    // Once active, templates stop signalling.
    assert!(!signals(chain.template_version(432), d.bit));
}

#[test]
fn a_deployment_that_never_gets_the_threshold_fails() {
    let params = params_with_deployment();
    let mut chain = chain_on(params);
    let d = &TEST_DEPLOYMENT[0];
    // Every block refuses to signal: the deployment times out.
    for _ in 0..576 {
        mine_with(&mut chain, |b| b.header.version = ID_FORMAT).unwrap();
    }
    assert_eq!(chain.deployment_state(d, 575), DeploymentState::Started);
    assert_eq!(chain.deployment_state(d, 576), DeploymentState::Failed);
    assert!(!signals(chain.template_version(576), d.bit));
}

#[test]
fn most_of_a_window_signalling_an_unknown_bit_warns() {
    let mut chain = chain_on(params());
    // Bit 7 means nothing to this node. Genesis doesn't signal, so 143 of
    // the first window's 144 blocks do: over the threshold of 101.
    for _ in 0..142 {
        mine_with(&mut chain, |b| b.header.version = with_signal(ID_FORMAT, 7)).unwrap();
    }
    assert!(
        chain.unknown_signals().is_empty(),
        "the window isn't complete"
    );
    mine_with(&mut chain, |b| b.header.version = with_signal(ID_FORMAT, 7)).unwrap();
    assert_eq!(chain.unknown_signals(), vec![7]);
    // Signals are never a reason to refuse a block; another header format
    // is.
    mine_with(&mut chain, |b| b.header.version = ID_FORMAT | 0xffff_ff00).unwrap();
    let refused = mine_with(&mut chain, |b| b.header.version = ID_FORMAT + 1).unwrap_err();
    assert!(refused.contains("unsupported block version"), "{refused}");
}

/// The threshold is 70% of a window (ADR 0053): on regtest, 101 of 144
/// blocks signalling an unknown bit raise the warning, 100 don't.
#[test]
fn the_upgrade_warning_needs_seventy_percent_of_a_window() {
    for (signalling, warns) in [(101, true), (100, false)] {
        let mut chain = chain_on(params());
        // Genesis is the window's first block and doesn't signal.
        for i in 0..143 {
            let version = if i < signalling {
                with_signal(ID_FORMAT, 7)
            } else {
                ID_FORMAT
            };
            mine_with(&mut chain, |b| b.header.version = version).unwrap();
        }
        assert_eq!(
            chain.unknown_signals().is_empty(),
            !warns,
            "{signalling} of 144"
        );
    }
}

#[test]
fn blocks_with_an_extension_area_are_valid_within_its_limits() {
    let mut chain = new_chain();
    mine_blocks(&mut chain, 1, lock_of(&key(1)));
    let accepted = mine_with(&mut chain, |b| {
        b.extensions = vec![
            BlockExtension {
                kind: 1,
                data: vec![7; 100],
            },
            BlockExtension {
                kind: 9,
                data: Vec::new(),
            },
        ];
    })
    .unwrap();
    assert!(matches!(accepted, Accepted::NewTip { .. }));
    let tip = chain.tip_hash();
    let stored = chain.block(&tip).unwrap().unwrap();
    assert_eq!(stored.extensions.len(), 2);
    // Its served Votes reply proves three tail leaves, the extension leaf
    // among them (header-v4 §5).
    let reply = chain.votes_reply(&tip).unwrap().unwrap();
    assert_eq!(
        reply.tail.extensions_leaf,
        Some(keystead_consensus::block::extensions_leaf(
            &stored.extensions
        ))
    );
    assert!(keystead_consensus::block::tail_matches_header(
        &stored.header,
        &reply.votes,
        &reply.tail
    ));
    // Over the limits, or out of order: refused.
    let too_many = (0..9)
        .map(|kind| BlockExtension {
            kind,
            data: Vec::new(),
        })
        .collect::<Vec<_>>();
    let bad_area = |e: String| e.contains("extension area");
    assert!(bad_area(
        mine_with(&mut chain, |b| b.extensions = too_many.clone()).unwrap_err()
    ));
    // 65,536 bytes in all is the limit, through the whole check.
    let over = vec![BlockExtension {
        kind: 1,
        data: vec![0; 65_537],
    }];
    assert!(mine_with(&mut chain, |b| b.extensions = over.clone()).is_err());
    let repeated = vec![
        BlockExtension {
            kind: 2,
            data: Vec::new(),
        };
        2
    ];
    assert!(bad_area(
        mine_with(&mut chain, |b| b.extensions = repeated.clone()).unwrap_err()
    ));
    assert_eq!(chain.tip_hash(), tip);
    let full = vec![BlockExtension {
        kind: 1,
        data: vec![0; 65_536],
    }];
    mine_with(&mut chain, |b| b.extensions = full.clone()).unwrap();
}

/// Finality data (`finality.md` §3) in a block: attestations and evidence
/// are checked against the finality state (here, with nobody registered,
/// any is refused); shape errors are refused as such.
#[test]
fn finality_data_in_blocks_is_checked() {
    use keystead_consensus::ffg::{Attestation, Evidence, IndexedVote, VoteData};
    let mut chain = new_chain();
    mine_blocks(&mut chain, 1, lock_of(&key(1)));
    let tip = chain.tip_hash();
    let attestation = |committee| Attestation {
        committee,
        data: VoteData {
            slot_height: 1,
            source_epoch: 0,
            source_hash: tip,
            target_epoch: 0,
            target_hash: tip,
        },
        bits: vec![1],
        sig: [0; 96],
    };
    let one = vec![attestation(0)];
    let error = mine_with(&mut chain, |b| b.attestations = one.clone()).unwrap_err();
    assert!(error.contains("invalid finality data"), "{error}");
    let vote = |slot_height| IndexedVote {
        keys: vec![[1; 48]],
        data: VoteData {
            slot_height,
            ..attestation(0).data
        },
        sig: [0; 96],
    };
    let evidence = vec![Evidence {
        first: vote(1),
        second: vote(2),
        pops: Vec::new(),
    }];
    let error = mine_with(&mut chain, |b| b.evidence = evidence.clone()).unwrap_err();
    assert!(error.contains("invalid finality data"), "{error}");
    let disordered = vec![attestation(1), attestation(0)];
    let error = mine_with(&mut chain, |b| b.attestations = disordered.clone()).unwrap_err();
    assert!(error.contains("out of order"), "{error}");
    // Without any, blocks go on as before.
    assert!(mine_with(&mut chain, |_| {}).is_ok());
}
