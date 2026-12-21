//! The launch dry run (ADR 0126): block 1 carries the launch beacon's
//! drand signature. On regtest's rules with a beacon set to a real, past
//! quicknet round (mainnet's round isn't published until the launch):
//!
//! - before the node has the signature, every miner's path waits: the
//!   wallet's in-process miner, `getblocktemplate` (the official pool's
//!   CPU and GPU lanes and `kstd-miner`) and `createauxblock` (the ASIC
//!   lanes);
//! - the node gets the signature, from the drand mirrors (the dry run, which
//!   needs the internet) or pasted in by hand (`setlaunchbeacon`);
//! - block 1 is mined with it, by the wallet's miner or over RPC;
//! - a second node that never fetches anything, offline, verifies block 1
//!   and accepts it, and refuses a block 1 without the beacon.

mod common;

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON, SIGNATURE_LEN};
use keystead_consensus::filter::filter_root;
use keystead_consensus::multi::SHA256D;
use keystead_consensus::pow::mine;
use keystead_consensus::{Block, LockHash, OutputKind, Params};
use keystead_miner::rpc::RpcWork;
use keystead_miner::{FixedEnvironment, Miner, MinerConfig, WorkSource};
use keystead_node::chain::{Accepted, Chain};
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_node::work::{self, NodeWork};
use serde_json::{json, Value};

/// drand quicknet's round 1000, as published.
const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
const TOKEN: &str = "token";

/// Regtest's rules with a launch beacon at quicknet round 1000.
fn beacon_params() -> &'static Params {
    Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }))
}

fn new_node(p: &'static Params) -> Arc<Node> {
    Node::new(Chain::open(Box::new(MemoryStore::default()), p).unwrap()).unwrap()
}

fn config(finder: LockHash) -> MinerConfig {
    MinerConfig {
        algo: SHA256D,
        randomx_fast: false,
        randomx_large_pages: false,
        threads: 2,
        finder,
        min_block_interval: Duration::ZERO,
        pause_on_battery: true,
        max_temperature: 85.0,
    }
}

fn wait_until(what: &str, secs: u64, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn call(addr: &std::net::SocketAddr, method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string();
    let reply = ureq::post(&format!("http://{addr}/"))
        .set("Authorization", &format!("Bearer {TOKEN}"))
        .set("Content-Type", "application/json")
        .send_string(&body);
    let text = match reply {
        Ok(r) => r.into_string().unwrap(),
        Err(ureq::Error::Status(_, r)) => r.into_string().unwrap(),
        Err(e) => panic!("{method}: {e}"),
    };
    serde_json::from_str(&text).unwrap()
}

/// Every miner's path refuses block 1's work while the node has no beacon,
/// saying what it waits for.
fn assert_all_paths_wait(node: &Arc<Node>, addr: &std::net::SocketAddr, finder: LockHash) {
    let waiting = |text: String| {
        assert!(text.contains("waiting for the launch beacon"), "{text}");
        assert!(text.contains("round 1000"), "{text}");
    };
    // The wallet's in-process miner.
    waiting(
        work::template_for(node, finder, SHA256D)
            .unwrap_err()
            .to_string(),
    );
    // getblocktemplate: the official pool's CPU and GPU lanes, kstd-miner.
    let rpc_work = RpcWork::new(format!("http://{addr}/"), TOKEN.into(), params().hrp);
    waiting(rpc_work.template(finder, SHA256D).unwrap_err().to_string());
    // createauxblock: the ASIC lanes.
    let address = keystead_common::address::encode(params().hrp, &finder.0).unwrap();
    let reply = call(addr, "createauxblock", json!([address]));
    waiting(
        reply["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    );
    let status = call(addr, "getlaunchbeacon", json!([]));
    assert_eq!(status["result"]["have_signature"], false, "{status}");
    assert_eq!(status["result"]["needed"], true, "{status}");
}

/// Block 1 carries the signature last, with no coin and no lock.
fn assert_block_one_carries(block: &Block, sig: &[u8]) {
    let last = block.txs[0].outputs.last().unwrap();
    assert!(last.amount.is_zero());
    assert_eq!(last.lock, LockHash([0; 32]));
    assert_eq!(last.kind.data_bytes(), Some(sig));
    assert!(matches!(last.kind, OutputKind::Data(_)));
}

/// A node that never fetches anything verifies block 1 offline and
/// accepts it; block 1 with its beacon taken out (re-mined, so only the
/// beacon is wrong) is refused.
fn assert_an_offline_node_verifies(p: &'static Params, block1: &Block) {
    let offline = new_node(p);
    let mut stripped = block1.clone();
    stripped.txs[0].outputs.pop();
    stripped.header.merkle_root = stripped.compute_merkle_root();
    stripped.header.filter_root = filter_root(&stripped, &p.genesis_block().header.filter_root);
    mine(&mut stripped.header, p).unwrap();
    let refused = offline.submit_block(&stripped, None).unwrap_err();
    assert!(refused.to_string().contains("launch beacon"), "{refused}");
    assert!(matches!(
        offline.submit_block(block1, None).unwrap(),
        Accepted::NewTip { .. }
    ));
    assert_eq!(lock(&offline.chain).height(), 1);
    offline.request_shutdown();
}

fn block_at(node: &Node, height: u64) -> Block {
    let chain = lock(&node.chain);
    let hash = chain.hash_at(height).unwrap();
    chain.block(&hash).unwrap().unwrap()
}

/// The hand-pasted fallback, offline: every path waits, `setlaunchbeacon`
/// refuses a wrong signature and takes the right one, then a miner over RPC
/// (the way the pool and kstd-miner take work) mines block 1, which an
/// offline node verifies.
#[test]
fn block_one_with_the_beacon_pasted_in_by_hand() {
    let p = beacon_params();
    let node = new_node(p);
    let addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), TOKEN.into()).unwrap();
    let finder = lock_of(&key(1));
    assert_all_paths_wait(&node, &addr, finder);

    // A wrong signature, a short one, garbage: refused, nothing kept.
    let mut wrong = hex::decode(ROUND_1000).unwrap();
    wrong[3] ^= 1;
    for bad in [
        hex::encode(&wrong),
        ROUND_1000[..90].to_string(),
        "xyz".into(),
    ] {
        let reply = call(&addr, "setlaunchbeacon", json!([bad]));
        assert!(reply["error"].is_object(), "{reply}");
    }
    assert!(lock(&node.chain).launch_beacon().is_none());
    let reply = call(&addr, "setlaunchbeacon", json!([ROUND_1000]));
    assert_eq!(reply["result"]["set"], true, "{reply}");

    // createauxblock now gives work too (the ASIC lanes).
    let address = keystead_common::address::encode(p.hrp, &finder.0).unwrap();
    let aux = call(&addr, "createauxblock", json!([address]));
    assert!(aux["result"].is_object(), "{aux}");

    // A miner over RPC mines block 1.
    let rpc_work = Arc::new(RpcWork::new(format!("http://{addr}/"), TOKEN.into(), p.hrp));
    let miner = Miner::start(
        rpc_work,
        Arc::new(FixedEnvironment::default()),
        config(finder),
    );
    wait_until("block 1 over RPC", 30, || lock(&node.chain).height() >= 1);
    miner.stop();
    let block1 = block_at(&node, 1);
    assert_block_one_carries(&block1, &hex::decode(ROUND_1000).unwrap());
    // Only block 1: block 2 carries none.
    let status = call(&addr, "getlaunchbeacon", json!([]));
    assert_eq!(status["result"]["needed"], false, "{status}");
    assert_an_offline_node_verifies(p, &block1);
    node.request_shutdown();
}

/// The launch dry run: the node fetches the round from the drand mirrors
/// itself (it is past, so due), and the wallet's in-process miner mines
/// block 1, which an offline node verifies. Needs the internet:
/// `cargo test -p keystead-node --test launch_beacon -- --ignored`.
#[test]
#[ignore = "needs the internet: fetches a past drand round from the mirrors"]
fn launch_dry_run_block_one_from_a_real_drand_round() {
    let p = beacon_params();
    let node = new_node(p);
    let addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), TOKEN.into()).unwrap();
    let finder = lock_of(&key(2));
    assert_all_paths_wait(&node, &addr, finder);

    node.start_launch_beacon();
    wait_until("the beacon from the mirrors", 120, || {
        lock(&node.chain).launch_beacon().is_some()
    });
    let fetched = lock(&node.chain).launch_beacon().unwrap();
    assert_eq!(fetched.len(), SIGNATURE_LEN);
    assert_eq!(hex::encode(fetched), ROUND_1000);

    let miner = Miner::start(
        Arc::new(NodeWork(node.clone())),
        Arc::new(FixedEnvironment::default()),
        config(finder),
    );
    wait_until("block 1 in process", 30, || lock(&node.chain).height() >= 1);
    miner.stop();
    let block1 = block_at(&node, 1);
    assert_block_one_carries(&block1, &fetched);
    assert_an_offline_node_verifies(p, &block1);
    node.request_shutdown();
}

/// Mainnet's beacon is set and due exactly at genesis; testnet's node has
/// none, so block 1 there is as it always was.
#[test]
fn only_mainnet_waits_for_a_beacon() {
    let main = keystead_consensus::Network::Mainnet.params();
    assert_eq!(
        main.launch_beacon.map(|b| (b.round, b.round_time())),
        Some((35_109_412, main.genesis_time))
    );
    let node = new_node(params());
    let finder = lock_of(&key(3));
    assert!(work::template_for(&node, finder, SHA256D).is_ok());
    node.request_shutdown();
}
