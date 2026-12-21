//! ADR 0114's upgrade on a live network: 0.1.6 nodes (protocol 30) and
//! 0.1.5 nodes (protocol 29, emulated by [`Node::new_as_protocol_29`]) on
//! one regtest network, mining on all four lanes, native and merged, until
//! and past the header-format switch.
//!
//! Below the switch everyone connects and follows one chain, a long branch
//! presynced across versions both ways (30 serving 29 plain headers, 29
//! serving 30). Just before it, 30 nodes drop their 29 peers and refuse
//! new ones; the first format-5 block is taken by every 30 node and
//! refused by every 29 node; the 30 nodes go on agreeing on every lane,
//! while a 29 node that keeps mining makes a branch none of them follows.
//! A 30 node started fresh after the switch syncs the whole chain.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::Hash256;
use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
use keystead_consensus::block::{header_format, PowProof, BLOCK_VERSION, ID_FORMAT};
use keystead_consensus::monero::{mine_monero, unique_id};
use keystead_consensus::multi::{mine, PowCache, PowEngines, KAWPOW, RANDOMX, SCRYPT, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{Block, BlockError, Params};
use keystead_node::chain::{Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::message::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use keystead_node::miner::build_template_for;
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::store::MemoryStore;

/// The switch height: the first format-5 block.
const H: u64 = 50;

/// How a block is proven.
#[derive(Clone, Copy, Debug)]
enum Lane {
    Native(u8),
    /// AuxPoW, SHA-256d or Scrypt parent.
    Merged(u8),
    /// A Monero merge-mining proof (RandomX).
    Monero,
}

use Lane::*;

/// Every lane and proof: each pass through it mines one block of each.
const LANES: [Lane; 7] = [
    Native(SHA256D),
    Native(SCRYPT),
    Native(RANDOMX),
    Native(KAWPOW),
    Merged(SHA256D),
    Merged(SCRYPT),
    Monero,
];

fn switch_at(height: u64) -> &'static Params {
    Box::leak(Box::new(Params {
        proof_bound_id_height: height,
        ..params().clone()
    }))
}

/// A 0.1.6 node: switches at [`H`].
fn node_30() -> Arc<Node> {
    let chain = Chain::open(Box::new(MemoryStore::default()), switch_at(H)).unwrap();
    Node::new(chain).unwrap()
}

/// A 0.1.5 node: protocol 29, and no format 5 ever.
fn node_29() -> Arc<Node> {
    let chain = Chain::open(Box::new(MemoryStore::default()), switch_at(u64::MAX)).unwrap();
    Node::new_as_protocol_29(chain).unwrap()
}

fn localhost() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

/// Polls until `condition` holds, failing after a minute (RandomX caches
/// are built on several nodes at once).
fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn tip(node: &Node) -> Hash256 {
    lock(&node.chain).tip_hash()
}

fn height(node: &Node) -> u64 {
    lock(&node.chain).height()
}

fn block_at(node: &Node, height: u64) -> Block {
    let chain = lock(&node.chain);
    chain
        .block(&chain.hash_at(height).unwrap())
        .unwrap()
        .unwrap()
}

/// Peers' protocols, nodes only (no clients here).
fn protocols(node: &Node) -> Vec<u32> {
    node.peers().iter().map(|p| p.protocol).collect()
}

/// Builds the next block on `node`'s tip on `lane`, proven, not submitted.
fn mine_block(node: &Node, lane: Lane, engines: &mut PowCache) -> Block {
    let algo = match lane {
        Native(a) | Merged(a) => a,
        Monero => RANDOMX,
    };
    let (mut block, height, p) = {
        let chain = lock(&node.chain);
        let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
        let time = unix_now().max(tip_time + 1);
        let block = build_template_for(
            &chain,
            &Mempool::default(),
            lock_of(&key(9)),
            time,
            &[],
            algo,
        )
        .unwrap();
        (block, chain.height() + 1, chain.params())
    };
    let target = compact_to_target(block.header.bits).unwrap();
    match lane {
        Native(_) => {
            let seed = block.header.extra;
            mine(&mut block.header, height, &seed, engines, p).unwrap();
        }
        Merged(_) => {
            block.header.nonce = 0;
            let proof = mine_auxpow(
                &block.header.commitment(),
                AUXPOW_CHAIN_ID,
                block.header.algo,
                target,
            )
            .unwrap();
            block.pow_proof = PowProof::AuxPow(Box::new(proof));
        }
        Monero => {
            block.header.nonce = 0;
            let seed = block.header.extra;
            let rx = engines.randomx(&seed).unwrap();
            let proof =
                mine_monero(&block.header.commitment(), &unique_id(p.magic), rx, target).unwrap();
            block.pow_proof = PowProof::Monero(Box::new(proof));
        }
    }
    block
}

/// Mines one block on `node` on `lane` and submits it there.
fn mine_on(node: &Node, lane: Lane, engines: &mut PowCache) -> Block {
    let block = mine_block(node, lane, engines);
    node.submit_block(&block, None)
        .unwrap_or_else(|e| panic!("{lane:?} at {}: {e}", height(node) + 1));
    block
}

/// The lane for the `i`th block of a run: mostly native SHA-256d, every
/// third block the next of [`LANES`]. Fewer than 10 of any other lane in
/// any 100 blocks, so the multi-algorithm cap never comes into force.
fn lane_for(i: usize) -> Lane {
    if i % 3 == 2 {
        LANES[(i / 3) % LANES.len()]
    } else {
        Native(SHA256D)
    }
}

/// Gives `node` the blocks of `from`'s active chain up to `to` it lacks.
fn feed(node: &Node, from: &Node, to: u64) {
    for h in height(node) + 1..=to {
        node.submit_block(&block_at(from, h), None).unwrap();
    }
}

#[test]
fn protocol_29_and_30_nodes_share_one_chain_until_the_switch_then_part_cleanly() {
    let mut engines = PowCache::default();
    let (a, b) = (node_30(), node_30());
    let (c, d) = (node_29(), node_29());
    let a_addr = a.listen(localhost()).unwrap();
    let b_addr = b.listen(localhost()).unwrap();
    let c_addr = c.listen(localhost()).unwrap();
    d.listen(localhost()).unwrap();

    // (a) A mines 21 blocks alone, every lane among them (format 4).
    for i in 0..21 {
        mine_on(&a, lane_for(i), &mut engines);
    }
    assert_eq!(height(&a), 21);
    assert!(!block_at(&a, 21).header.has_proof_bound_id());

    // B (30) and C (29) join: both sync the 21 blocks from A by presync,
    // C's from plain headers A serves it as protocol 29.
    b.connect(a_addr).unwrap();
    c.connect(a_addr).unwrap();
    c.connect(b_addr).unwrap();
    wait_for("B and C to sync from A", || {
        tip(&b) == tip(&a) && tip(&c) == tip(&a)
    });
    wait_for("the connections to settle", || {
        a.peers().len() == 2 && b.peers().len() == 2 && c.peers().len() == 2
    });
    let mut ab = protocols(&a);
    ab.sort();
    assert_eq!(
        ab,
        vec![MIN_PROTOCOL_VERSION, PROTOCOL_VERSION],
        "A's peers: C, B"
    );
    assert_eq!(protocols(&c), vec![29, 29], "C speaks 29 to everyone");

    // Blocks mined on either version, every lane, reach everyone.
    for i in 0..14 {
        let miner = if i % 2 == 0 { &c } else { &b };
        mine_on(miner, lane_for(i + 1), &mut engines);
        wait_for("a block to reach every node", || {
            tip(&a) == tip(miner) && tip(&b) == tip(miner) && tip(&c) == tip(miner)
        });
    }
    let shared = height(&a);
    assert_eq!(shared, 35);

    // A long branch from a 29 node: D mined 40 blocks alone, from
    // genesis, every lane; once it connects, every node, 30 and 29, takes
    // it by presync (A and B from D's plain headers).
    for i in 0..40 {
        mine_on(&d, lane_for(i), &mut engines);
    }
    let d_tip = tip(&d);
    d.connect(a_addr).unwrap();
    d.connect(b_addr).unwrap();
    d.connect(c_addr).unwrap();
    wait_for("everyone to reorganise to D's branch", || {
        [&a, &b, &c].iter().all(|n| tip(n) == d_tip)
    });
    assert_eq!(height(&a), 40);
    for node in [&a, &b, &c, &d] {
        let chain = lock(&node.chain);
        assert_eq!(utxo_total(&chain), chain.totals().minted);
    }
    // Every lane and proof is on the chain everyone holds.
    let held: Vec<Block> = (1..=40).map(|h| block_at(&b, h)).collect();
    for algo in [SHA256D, SCRYPT, RANDOMX, KAWPOW] {
        assert!(held.iter().any(|b| b.header.algo == algo), "algo {algo}");
    }
    assert!(held
        .iter()
        .any(|b| matches!(b.pow_proof, PowProof::AuxPow(_))));
    assert!(held
        .iter()
        .any(|b| matches!(b.pow_proof, PowProof::Monero(_))));

    // Up to H - 2, mined on all four nodes in turn: everyone agrees.
    let nodes = [&a, &b, &c, &d];
    let mut i = 0;
    while height(&a) < H - 2 {
        let miner = nodes[i % 4];
        mine_on(miner, lane_for(i), &mut engines);
        wait_for("a block below the switch to reach every node", || {
            nodes.iter().all(|n| tip(n) == tip(miner))
        });
        i += 1;
    }
    let below = tip(&a);
    let mut protocols_a = protocols(&a);
    protocols_a.sort();
    assert_eq!(protocols_a, vec![29, 29, PROTOCOL_VERSION]);

    // (c) A mines H - 1: the next block is format 5, so A and B (once it
    // has the block) drop C and D.
    mine_on(&a, Native(SCRYPT), &mut engines);
    wait_for("B to take H - 1", || height(&b) == H - 1);
    wait_for("the 30 nodes to drop their 29 peers", || {
        protocols(&a) == vec![PROTOCOL_VERSION] && protocols(&b) == vec![PROTOCOL_VERSION]
    });
    wait_for("the 29 nodes to see it", || {
        protocols(&c) == vec![29] && protocols(&d) == vec![29]
    });
    // They may have missed H - 1 itself: given it by hand.
    feed(&c, &a, H - 1);
    feed(&d, &a, H - 1);
    assert_eq!(height(&c), H - 1);
    assert_eq!(lock(&c.chain).hash_at(H - 2), Some(below));
    // Coming back, they're refused at their version.
    c.connect(a_addr).unwrap();
    d.connect(b_addr).unwrap();
    thread::sleep(Duration::from_secs(1));
    assert_eq!(protocols(&a), vec![PROTOCOL_VERSION]);
    assert_eq!(protocols(&b), vec![PROTOCOL_VERSION]);

    // (b) The first format-5 block: taken by every 30 node, refused by
    // every 29 node.
    let first = mine_on(&b, Native(SHA256D), &mut engines);
    assert_eq!(header_format(first.header.version), ID_FORMAT);
    assert_ne!(first.id(), first.header.commitment());
    wait_for("A to take the first format-5 block", || {
        tip(&a) == first.id()
    });
    for node in [&c, &d] {
        assert!(
            matches!(
                node.submit_block(&first, None),
                Err(ChainError::Invalid(BlockError::BadVersion(_)))
            ),
            "a 29 node took format 5"
        );
        assert_eq!(height(node), H - 1);
    }

    // (d) The 30 nodes go on agreeing, every lane and proof in format 5.
    for (i, lane) in LANES.into_iter().enumerate() {
        let miner = if i % 2 == 0 { &a } else { &b };
        let block = mine_on(miner, lane, &mut engines);
        assert!(block.header.has_proof_bound_id(), "{lane:?}");
        wait_for("a format-5 block to reach the other 30 node", || {
            tip(&a) == block.id() && tip(&b) == block.id()
        });
    }
    let past = height(&a);
    assert_eq!(past, H + LANES.len() as u64);

    // (e) C keeps mining format 4: D follows it, no 30 node does, even
    // once it's longer and heavier than theirs.
    for i in 0..past - H + 6 {
        mine_on(&c, lane_for(i as usize), &mut engines);
    }
    wait_for("D to follow C", || tip(&d) == tip(&c));
    assert!(height(&c) > past);
    let theirs = block_at(&c, H);
    assert_eq!(header_format(theirs.header.version), BLOCK_VERSION);
    assert!(matches!(
        a.submit_block(&theirs, None),
        Err(ChainError::Invalid(BlockError::BadVersion(_)))
    ));
    c.connect(a_addr).unwrap();
    d.connect(b_addr).unwrap();
    thread::sleep(Duration::from_secs(1));
    for node in [&a, &b] {
        assert_eq!(height(node), past);
        assert_eq!(protocols(node), vec![PROTOCOL_VERSION]);
        assert!(lock(&node.chain).entry(&tip(&c)).is_none());
    }

    // (f) A 30 node started after the switch syncs the whole chain from
    // the 30 nodes; a 29 node offering its longer format-4 branch doesn't
    // lead it astray.
    let f = node_30();
    f.connect(c_addr).unwrap();
    f.connect(a_addr).unwrap();
    f.connect(b_addr).unwrap();
    wait_for("the new node to sync", || tip(&f) == tip(&a));
    assert_eq!(height(&f), past);
    for h in 0..=past {
        assert_eq!(
            lock(&f.chain).hash_at(h),
            lock(&a.chain).hash_at(h),
            "height {h}"
        );
    }
    wait_for("the new node to drop the 29 node", || {
        !protocols(&f).contains(&29)
    });
    {
        let chain = lock(&f.chain);
        assert_eq!(utxo_total(&chain), chain.totals().minted);
    }

    for node in [&a, &b, &c, &d, &f] {
        node.request_shutdown();
    }
}

/// The test hook can't be reached outside a regtest chain that never
/// switches.
#[test]
fn a_protocol_29_node_needs_a_regtest_chain_that_never_switches() {
    let switching = Chain::open(Box::new(MemoryStore::default()), switch_at(H)).unwrap();
    assert!(Node::new_as_protocol_29(switching).is_err());
    let testnet = Box::leak(Box::new(Params {
        proof_bound_id_height: u64::MAX,
        ..keystead_consensus::Network::Testnet.params().clone()
    }));
    if let Ok(chain) = Chain::open(Box::new(MemoryStore::default()), testnet) {
        assert!(Node::new_as_protocol_29(chain).is_err());
    }
}
