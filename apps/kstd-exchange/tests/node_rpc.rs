//! The RPC client against a real `kstd-node` (in process, regtest) over its
//! real RPC: the cookie, `getblockchaininfo`, `getblockhash`, `getblock`'s
//! hex decoded and its id checked, and a deposit found.

use std::sync::Arc;

use keystead_consensus::pow::mine;
use keystead_consensus::Network;
use keystead_node::chain::Chain;
use keystead_node::node::Node;
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;
use kstd_exchange::methods::{dispatch, Ctx};
use kstd_exchange::node::{NodeApi, NodeAuth, RpcNode};
use kstd_exchange::scanner::scan;
use kstd_exchange::state::State;
use kstd_exchange::status::Policy;
use serde_json::json;

const NET: Network = Network::Regtest;

fn ctx<'a>(
    state: &'a State,
    root: &'a keystead_wallet_core::HdRoot,
    node: Option<&'a dyn NodeApi>,
) -> Ctx<'a> {
    Ctx {
        state,
        root: Some(root),
        network: NET,
        policy: Policy::for_network(NET),
        limits: kstd_exchange::withdraw::Limits::default(),
        node,
        now: 1,
    }
}

#[test]
fn the_scanner_reads_a_real_node_over_its_rpc() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let fast = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };
    let pass = "a long enough test password";
    kstd_exchange::seed::import(
        &dir,
        NET,
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
        pass,
        fast,
    )
    .unwrap();
    let root = kstd_exchange::seed::unlock(&dir, NET, pass).unwrap();
    let state = State::open(&dir, &root).unwrap();

    // The node, its RPC on a free port, and its token in a cookie file.
    let chain = Chain::open(Box::new(MemoryStore::default()), NET.params()).unwrap();
    let node: Arc<Node> = Node::new(chain).unwrap();
    let token = "0123456789abcdef0123456789abcdef".to_string();
    let addr = keystead_node::rpc::serve(
        Arc::clone(&node),
        "127.0.0.1:0".parse().unwrap(),
        token.clone(),
    )
    .unwrap();
    let cookie = dir.join("node.cookie");
    std::fs::write(&cookie, format!("{token}\n")).unwrap();
    let client = RpcNode::new(&addr.to_string(), NodeAuth::Cookie(cookie.clone())).unwrap();

    // A wrong token is refused by the node.
    std::fs::write(&cookie, "wrong-token-wrong-token-wrong-tok").unwrap();
    assert!(client.info().is_err());
    std::fs::write(&cookie, &token).unwrap();

    // Past the tip: none (the node refuses; that refusal is read as such).
    assert_eq!(client.block_hash(999).unwrap(), None);

    // A node anywhere but this machine is refused before any call.
    assert!(RpcNode::new("192.0.2.1:19332", NodeAuth::Cookie(cookie.clone())).is_err());

    let address = dispatch(
        &ctx(&state, &root, None),
        "getnewaddress",
        &json!(["miner"]),
    )
    .unwrap();
    let lock = kstd_exchange::addresses::parse_any(address.as_str().unwrap())
        .unwrap()
        .lock;
    scan(&state, &client, NET.name(), 1, None).unwrap();

    // Three blocks paying our deposit address (mined coins), one not.
    for finder in [lock, lock, keystead_consensus::LockHash([5; 32]), lock] {
        let mut block = keystead_node::work::template(&node, finder).unwrap();
        mine(&mut block.header, NET.params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
    let report = scan(&state, &client, NET.name(), 2, None).unwrap();
    assert!(report.caught_up);
    assert_eq!(report.tip, 4);
    assert_eq!(report.new_txids.len(), 3);

    // Seen with their real amounts and heights; mined coins, not final on
    // a fresh regtest chain: pending, 0 confirmations.
    let list = dispatch(
        &ctx(&state, &root, None),
        "listtransactions",
        &json!(["*", 10]),
    )
    .unwrap();
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 3);
    let heights: Vec<u64> = list
        .iter()
        .map(|e| e["blockheight"].as_u64().unwrap())
        .collect();
    assert_eq!(heights, vec![1, 2, 4]);
    for e in list {
        assert!(e["amount_units"].as_u64().unwrap() > 0);
        assert_eq!(e["generated"], true);
        assert_eq!(e["confirmations"], 0);
        assert_eq!(e["label"], "miner");
    }

    // getblockchaininfo is the node's own answer, with the adapter's view.
    let info = dispatch(
        &ctx(&state, &root, Some(&client)),
        "getblockchaininfo",
        &json!([]),
    )
    .unwrap();
    assert_eq!(info["height"], 4);
    assert_eq!(info["network"], "regtest");
    assert_eq!(info["adapter_scanned_height"], 4);
}

/// A withdrawal signed by the adapter is accepted by a real node and mined:
/// the signatures, the fee and the encoding are right. (Regtest has no
/// finality, so the test marks the scanned chain final itself, standing in
/// for the checkpoint a test network would give.)
#[test]
fn a_real_node_accepts_and_mines_a_withdrawal() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let fast = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };
    let pass = "a long enough test password";
    kstd_exchange::seed::import(
        &dir,
        NET,
        "legal winner thank year wave sausage worth useful legal winner thank yellow",
        pass,
        fast,
    )
    .unwrap();
    let root = kstd_exchange::seed::unlock(&dir, NET, pass).unwrap();
    let state = State::open(&dir, &root).unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), NET.params()).unwrap();
    let node: Arc<Node> = Node::new(chain).unwrap();
    let token = "0123456789abcdef0123456789abcdef".to_string();
    let addr = keystead_node::rpc::serve(
        Arc::clone(&node),
        "127.0.0.1:0".parse().unwrap(),
        token.clone(),
    )
    .unwrap();
    let cookie = dir.join("node.cookie");
    std::fs::write(&cookie, &token).unwrap();
    let client = RpcNode::new(&addr.to_string(), NodeAuth::Cookie(cookie)).unwrap();

    let address = dispatch(&ctx(&state, &root, None), "getnewaddress", &json!(["hot"])).unwrap();
    let lock = kstd_exchange::addresses::parse_any(address.as_str().unwrap())
        .unwrap()
        .lock;
    let mine_one = |finder| {
        let mut block = keystead_node::work::template(&node, finder).unwrap();
        mine(&mut block.header, NET.params()).unwrap();
        node.submit_block(&block, None).unwrap();
    };
    // One block to us, then enough for it to mature.
    mine_one(lock);
    let maturity = NET.params().coinbase_maturity;
    for _ in 0..maturity + 1 {
        mine_one(keystead_consensus::LockHash([5; 32]));
    }
    scan(&state, &client, NET.name(), 2, None).unwrap();
    // Stand-in for finality (see above).
    rusqlite::Connection::open(kstd_exchange::state::db_path(&dir, NET))
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('final_height', ?1)",
            [(maturity + 1).to_string()],
        )
        .unwrap();
    let balance = dispatch(&ctx(&state, &root, None), "getbalance", &json!([])).unwrap();
    assert!(balance.as_f64().unwrap() > 1.0, "{balance}");

    let to = keystead_common::address::encode(NET.params().hrp, &[7; 32]).unwrap();
    let txid = dispatch(
        &ctx(&state, &root, Some(&client)),
        "sendtoaddress",
        &json!([to, "1.25"]),
    )
    .unwrap();
    let txid = txid.as_str().unwrap().to_string();
    // Accepted into the node's mempool, then mined.
    let entry = client.call("getmempoolentry", json!([txid])).unwrap();
    assert!(!entry.is_null());
    mine_one(keystead_consensus::LockHash([5; 32]));
    let paid = client.call("gettxout", json!([txid, 0])).unwrap();
    assert_eq!(paid["amount_units"], 125_000_000u64);
    assert_eq!(paid["address"], to.as_str());
    // The stand-in removed again: the node itself has no final height.
    rusqlite::Connection::open(kstd_exchange::state::db_path(&dir, NET))
        .unwrap()
        .execute("UPDATE meta SET value = '' WHERE key = 'final_height'", [])
        .unwrap();
    scan(&state, &client, NET.name(), 3, None).unwrap();
    let t = dispatch(&ctx(&state, &root, None), "gettransaction", &json!([txid])).unwrap();
    assert_eq!(t["category"], "send");
    assert_eq!(t["status"], "mined");
}
