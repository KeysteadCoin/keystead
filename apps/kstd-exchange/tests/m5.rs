//! M5: the adapter beside real regtest networks.
//! - Real finality (stakers voting and signing finality votes): a deposit
//!   is credited only once the node's own finality covers it and it has
//!   matured; a withdrawal relays to another node, is mined there, and
//!   becomes final, its change credited then.
//! - A real reorganisation over P2P: a longer branch from an isolated node
//!   replaces the deposit's block, and the deposit drops out until paid
//!   again.

mod finality;

use std::sync::Arc;

use finality::*;
use keystead_consensus::{LockHash, Network};
use keystead_node::node::{lock, Node};
use keystead_wallet_core::keystore::KdfParams;
use kstd_exchange::node::{NodeAuth, RpcNode};
use kstd_exchange::server::{Notify, Service};
use kstd_exchange::state::State;
use kstd_exchange::status::Policy;
use kstd_exchange::withdraw::Limits;
use serde_json::{json, Value};
use zeroize::Zeroizing;

const NET: Network = Network::Regtest;

/// The adapter, its own seed and data folder, reading `node` over its RPC.
struct Adapter {
    _tmp: tempfile::TempDir,
    service: Arc<Service<RpcNode>>,
}

impl Adapter {
    fn new(node: &Arc<Node>) -> Self {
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
        let token = "0123456789abcdef0123456789abcdef".to_string();
        let addr = keystead_node::rpc::serve(
            Arc::clone(node),
            "127.0.0.1:0".parse().unwrap(),
            token.clone(),
        )
        .unwrap();
        let cookie = dir.join("node.cookie");
        std::fs::write(&cookie, &token).unwrap();
        let client = RpcNode::new(&addr.to_string(), NodeAuth::Cookie(cookie)).unwrap();
        let service = Service::new(
            state,
            root,
            client,
            Policy::for_network(NET),
            Limits::default(),
            vec![Zeroizing::new("an rpc secret for the test".to_string())],
            Notify::default(),
            kstd_exchange::scanner::Gaps::default(),
        )
        .unwrap();
        Adapter { _tmp: tmp, service }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.service
            .call(method, &params)
            .unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }

    fn tick(&self) {
        // Until caught up (a pass reads at most 2,000 blocks).
        while !self.service.tick().unwrap() {}
    }

    fn deposit(&self, label: &str) -> LockHash {
        let a = self.call("getnewaddress", json!([label]));
        kstd_exchange::addresses::parse_any(a.as_str().unwrap())
            .unwrap()
            .lock
    }

    fn node_final(&self) -> u64 {
        self.call("getblockchaininfo", json!([]))["final_height"]
            .as_u64()
            .unwrap_or(0)
    }
}

fn units(v: &Value) -> u64 {
    (v.as_f64().unwrap() * COIN as f64).round() as u64
}

#[test]
fn real_finality_credits_a_deposit_and_finalises_a_withdrawal() {
    let (a, mut stakers) = staked_world(4);
    let b = copy_of(&a);
    b.connect(listen(&a)).unwrap();
    let nodes = vec![a.clone(), b.clone()];
    stakers[2].node = 1;
    stakers[3].node = 1;
    let ad = Adapter::new(&a);
    let ours = ad.deposit("user-1");

    // B mines the deposit (its block's coinbase pays us).
    round(&nodes, &mut stakers, 1, ours);
    let b_height = lock(&a.chain).height();
    ad.tick();
    let coin = &ad.call("listunspent", json!([0]))[0];
    assert_eq!(
        (coin["status"].as_str(), coin["confirmations"].as_u64()),
        (Some("pending"), Some(0))
    );
    assert_eq!(
        ad.call("listtransactions", json!(["*"]))[0]["blockheight"],
        b_height
    );

    // Rounds until credited; never before the node's finality covers it
    // and it has matured.
    let maturity = params().coinbase_maturity;
    let mut rounds = 0;
    loop {
        assert!(
            rounds < 400,
            "never credited (node final {})",
            ad.node_final()
        );
        round(&nodes, &mut stakers, rounds % 2, lock_of_seed(9));
        rounds += 1;
        ad.tick();
        let coin = ad.call("listunspent", json!([0]))[0].clone();
        let deep = lock(&a.chain).height() + 1 - b_height;
        if coin["status"] == "credited" {
            assert!(ad.node_final() > b_height, "credited before final");
            assert!(deep > maturity, "credited before maturity");
            assert_eq!(coin["confirmations"].as_u64(), Some(deep));
            break;
        }
        assert_eq!(coin["confirmations"], 0);
        assert_eq!(units(&ad.call("getbalance", json!([]))), 0);
    }
    let deposit_units = units(&ad.call("getbalance", json!([])));
    assert!(deposit_units > COIN);

    // A withdrawal: sent through A, relayed to B, mined, then final.
    let to = keystead_common::address::encode(params().hrp, &lock_of_seed(7).0).unwrap();
    let txid = ad.call("sendtoaddress", json!([to, 1]));
    let txid_hex = txid.as_str().unwrap().to_string();
    let id: keystead_common::Hash256 = txid_hex.parse().unwrap();
    wait_for("the withdrawal to reach B's mempool", || {
        lock(&b.mempool).contains(&id)
    });
    let mut seen_mined = false;
    let mut rounds = 0;
    loop {
        assert!(rounds < 200, "withdrawal never final");
        // B mines first, so the withdrawal goes into one of B's blocks.
        round(&nodes, &mut stakers, 1 - rounds % 2, lock_of_seed(9));
        rounds += 1;
        ad.tick();
        let t = ad.call("gettransaction", json!([txid_hex]));
        match t["status"].as_str().unwrap() {
            "sent" => assert!(!seen_mined, "went back to sent"),
            "mined" => {
                seen_mined = true;
                assert_eq!(t["confirmations"], 0);
            }
            "final" => {
                assert!(t["confirmations"].as_u64().unwrap() > 0);
                break;
            }
            other => panic!("status {other}"),
        }
    }
    assert!(seen_mined);
    // The change is credited now (no maturity for a payment): what is left
    // after 1 KSTD and the fee.
    let left = units(&ad.call("getbalance", json!([])));
    assert!(
        left < deposit_units - COIN && left > deposit_units - COIN - 10_000,
        "{left}"
    );
    // The payee was paid, as the node sees it.
    let paid = ad.service.call("listtransactions", &json!(["*"])).unwrap();
    assert!(paid
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["category"] == "send" && e["amount_units"] == -(COIN as i64)));
    shut(&nodes);
}

#[test]
fn a_reorganisation_over_p2p_drops_the_deposit_until_it_is_paid_again() {
    let (a, b) = (new_node(), new_node());
    let a_addr = listen(&a);
    b.connect(a_addr).unwrap();
    let ad = Adapter::new(&a);
    let ours = ad.deposit("user-1");
    mine_to(&a, ours);
    for _ in 0..2 {
        mine_to(&a, lock_of_seed(9));
    }
    wait_for("B to sync", || tip(&b) == tip(&a));
    ad.tick();
    let list = ad.call("listtransactions", json!(["*"]));
    assert_eq!(list.as_array().unwrap().len(), 1);
    let first = list[0]["txid"].clone();

    // C mined a longer chain alone; once it connects, A and B follow it.
    let c = new_node();
    for _ in 0..6 {
        mine_to(&c, lock_of_seed(3));
    }
    c.connect(a_addr).unwrap();
    wait_for("the network to reorganise", || {
        tip(&a) == tip(&c) && tip(&b) == tip(&c)
    });
    ad.tick();
    assert_eq!(ad.call("listtransactions", json!(["*"])), json!([]));
    assert_eq!(units(&ad.call("getunconfirmedbalance", json!([]))), 0);

    // Paid again on the new chain: found again (a new coinbase).
    mine_to(&b, ours);
    wait_for("A to get it", || tip(&a) == tip(&b));
    ad.tick();
    let list = ad.call("listtransactions", json!(["*"]));
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_ne!(list[0]["txid"], first);
    assert_eq!(list[0]["blockheight"], 7);
    shut(&[a, b, c]);
}
