//! `kstd-payout` end to end on a regtest node (payout plan §2.13): the
//! service over a real node, called over HTTP as a NOMP-family payment
//! processor calls Bitcoin Core: `validateaddress` on the pool address and
//! a miner's, `getbalance`, `gettransaction` on found blocks' coinbases,
//! `sendmany` with and without `subtractfeefrom`, `gettransaction` on the
//! payout, Basic auth. Then a coin spent outside the service halts it.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use keystead_common::address;
use keystead_common::rpc_server::{self, Auth, Secret, ServerConfig};
use keystead_consensus::{LockHash, Network};
use keystead_node::chain::Chain;
use keystead_node::node::Node;
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_pool::payout::PayoutKey;
use keystead_pool::payout_service::journal::Journal;
use keystead_pool::payout_service::node::NodeClient;
use keystead_pool::payout_service::rpc::{Service, Settings};
use serde_json::{json, Value};

const PASSWORD: &str = "a fixed rpc password that is long enough";

struct Setup {
    service: Arc<Service>,
    node: NodeClient,
    url: String,
    _dir: tempfile::TempDir,
}

fn setup() -> Setup {
    let params = Network::Regtest.params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let node_addr = rpc::serve(node, "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let node_url = format!("http://{node_addr}");
    let key = PayoutKey::from_secret(
        keystead_wallet_core::SecretKey::from_bytes(&[0x42; 32]).unwrap(),
        Network::Regtest,
    );
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(
        &dir.path().join("journal.sqlite"),
        "regtest",
        &key.address(),
    )
    .unwrap();
    let service = Arc::new(Service {
        key,
        params,
        settings: Settings {
            fee_rate: 1,
            max_fee: 10_000_000,
            daily_limit: 1_000 * 100_000_000,
            repeat_window: 3_600,
        },
        node: NodeClient::new(node_url.clone(), zeroize::Zeroizing::new("t".into())),
        journal: Mutex::new(journal),
        sending: Mutex::new(()),
        stopping: AtomicBool::new(false),
        alerts: Mutex::new(Vec::new()),
        followed_at: Mutex::new(None),
    });
    let config = ServerConfig {
        auth: Auth::Secrets(vec![Secret {
            value: zeroize::Zeroizing::new(PASSWORD.into()),
            user: Some("pool".into()),
        }]),
        max_body: 256 * 1024,
        body_deadline: Duration::from_secs(30),
        max_connections: 4,
        max_pending: 16,
        reserved_pending: 4,
        allow: None,
        auth_failure_delay: Some(Duration::from_millis(250)),
        stopping_message: "stopping",
        thread_name: "payout-rpc",
    };
    let addr =
        rpc_server::serve(Arc::clone(&service), "127.0.0.1:0".parse().unwrap(), config).unwrap();
    Setup {
        service,
        node: NodeClient::new(node_url, zeroize::Zeroizing::new("t".into())),
        url: format!("http://{addr}"),
        _dir: dir,
    }
}

/// One call as stock software makes it: Basic auth, JSON-RPC 1.0.
fn call_as(url: &str, user: &str, password: &str, method: &str, params: Value) -> (u16, Value) {
    use base64::Engine as _;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    let body = json!({"jsonrpc": "1.0", "id": "nomp", "method": method, "params": params});
    let response = ureq::post(url)
        .set("Authorization", &format!("Basic {auth}"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    let (status, reader) = match response {
        Ok(r) => (r.status(), r.into_string().unwrap()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap()),
        Err(e) => panic!("{e}"),
    };
    (status, serde_json::from_str(&reader).unwrap_or(Value::Null))
}

fn call(s: &Setup, method: &str, params: Value) -> Value {
    let (status, reply) = call_as(&s.url, "pool", PASSWORD, method, params);
    assert_eq!(status, 200, "{method}: {reply}");
    assert_eq!(reply["id"], "nomp");
    reply["result"].clone()
}

fn mine(s: &Setup, count: u64, to: &str) {
    s.node
        .call("generatetoaddress", json!([count, to]))
        .unwrap();
}

fn other_address(n: u8) -> String {
    address::encode(Network::Regtest.params().hrp, &LockHash([n; 32]).0).unwrap()
}

fn follow(s: &Setup) {
    s.service.follow_once().unwrap();
}

#[test]
fn a_stock_payment_processor_pays_through_kstd_payout() {
    let s = setup();
    let me = s.service.address();
    follow(&s);
    // Blocks found by the pool: 110, so the first ten coinbases mature.
    mine(&s, 110, &me);
    follow(&s);

    // Start-up checks a NOMP processor makes.
    let v = call(&s, "validateaddress", json!([me]));
    assert_eq!(
        (v["isvalid"].clone(), v["ismine"].clone()),
        (json!(true), json!(true))
    );
    let miner = other_address(7);
    let v = call(&s, "validateaddress", json!([miner]));
    assert_eq!(
        (v["isvalid"].clone(), v["ismine"].clone()),
        (json!(true), json!(false))
    );
    let testnet = address::encode(Network::Testnet.params().hrp, &[7; 32]).unwrap();
    assert_eq!(
        call(&s, "validateaddress", json!([testnet]))["isvalid"],
        json!(false)
    );
    assert_eq!(
        call(&s, "validateaddress", json!(["nonsense"]))["isvalid"],
        json!(false)
    );

    // Found blocks' coinbases: matured ones "generate", recent ones
    // "immature".
    let coinbase_at = |h: u64| -> String {
        let hash = s.node.call("getblockhash", json!([h])).unwrap();
        s.node.call("getblock", json!([hash])).unwrap()["txids"][0]
            .as_str()
            .unwrap()
            .to_string()
    };
    let old = call(&s, "gettransaction", json!([coinbase_at(5)]));
    assert_eq!(old["details"][0]["category"], "generate", "{old}");
    let young = call(&s, "gettransaction", json!([coinbase_at(109)]));
    assert_eq!(young["details"][0]["category"], "immature", "{young}");

    let balance = call(&s, "getbalance", json!([]));
    let balance_text = balance.to_string();
    assert!(balance_text.contains('.') && balance_text.split('.').nth(1).unwrap().len() == 8);
    assert!(balance.as_f64().unwrap() > 0.0);

    // A payout round: two miners, the second paying the fee.
    let miner2 = other_address(8);
    let amounts = json!({ miner.clone(): 1.5, miner2.clone(): "0.25" });
    let txid = call(&s, "sendmany", json!(["", amounts, 1, "round 1", [miner2]]));
    let txid = txid.as_str().unwrap().to_string();
    // The same call again (a lost reply retried): the same payout, not a
    // second one.
    let again = call(&s, "sendmany", json!(["", amounts, 1, "round 1", [miner2]]));
    assert_eq!(again.as_str().unwrap(), txid);

    let t = call(&s, "gettransaction", json!([txid]));
    assert_eq!(t["confirmations"], 0);
    assert_eq!(t["details"][0]["category"], "send");
    // On the wire, amounts have exactly 8 decimals (Core's form).
    let wire = ureq::post(&s.url)
        .set("Authorization", &format!("Bearer {PASSWORD}"))
        .send_string(&json!({"id": 1, "method": "gettransaction", "params": [txid]}).to_string())
        .unwrap()
        .into_string()
        .unwrap();
    assert!(wire.contains(r#""amount":-1.50000000"#), "{wire}");
    // The second output gave up the fee.
    let paid2 = t["details"][1]["amount"].as_f64().unwrap();
    assert!(paid2 > -0.25 && paid2 < -0.2499, "{paid2}");

    mine(&s, 1, &other_address(9));
    follow(&s);
    let t = call(&s, "gettransaction", json!([txid]));
    assert_eq!(t["confirmations"], 1, "{t}");
    assert!(t["blockhash"].is_string());

    // sendtoaddress, Core's one-output form.
    let single = call(&s, "sendtoaddress", json!([other_address(10), 0.1]));
    assert_eq!(single.as_str().unwrap().len(), 64);

    // Refusals.
    let (status, reply) = call_as(&s.url, "pool", "wrong password", "getbalance", json!([]));
    assert_eq!(status, 401, "{reply}");
    let (status, _) = call_as(&s.url, "someone", PASSWORD, "getbalance", json!([]));
    assert_eq!(status, 401);
    let (status, reply) = call_as(&s.url, "pool", PASSWORD, "dumpprivkey", json!([me]));
    assert_eq!(
        (status, reply["error"]["code"].clone()),
        (404, json!(-32601))
    );
    let (status, _) = call_as(&s.url, "pool", PASSWORD, "stop", json!([]));
    assert_eq!(status, 404);
    let dup = r#"{"jsonrpc":"1.0","id":1,"method":"sendmany","params":["",{"X":1,"X":2}]}"#
        .replace('X', &miner);
    let response = ureq::post(&s.url)
        .set("Authorization", &format!("Bearer {PASSWORD}"))
        .send_string(&dup);
    let ureq::Error::Status(500, r) = response.unwrap_err() else {
        panic!("a duplicated address must be refused");
    };
    let reply: Value = serde_json::from_str(&r.into_string().unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -8);
    // More than 8 decimals is refused, written with an exponent too
    // (raw: `json!` would rewrite it).
    let exp = r#"{"id":1,"method":"sendmany","params":["",{"X":1e-9}]}"#.replace('X', &miner);
    let ureq::Error::Status(500, r) = ureq::post(&s.url)
        .set("Authorization", &format!("Bearer {PASSWORD}"))
        .send_string(&exp)
        .unwrap_err()
    else {
        panic!("a ninth decimal must be refused");
    };
    let reply: Value = serde_json::from_str(&r.into_string().unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -3);
    let (status, reply) = call_as(
        &s.url,
        "pool",
        PASSWORD,
        "walletpassphrase",
        json!(["x", 60]),
    );
    assert_eq!((status, reply["error"]["code"].clone()), (500, json!(-15)));
    // A forwarded node method.
    assert!(call(&s, "getblockcount", json!([])).as_u64().unwrap() >= 111);
}

/// §2.9 step 4: the key used elsewhere halts every send until `resume`.
#[test]
fn a_coin_spent_outside_the_service_halts_payouts() {
    use keystead_pool::payout_service::build::{build_payout, PayoutRequest, SpendableCoin};
    let s = setup();
    let me = s.service.address();
    mine(&s, 105, &me);
    follow(&s);
    // Another tool with the same key spends one matured coin.
    let coins = s.node.unspent(&me).unwrap();
    let coin = coins.iter().find(|c| c.spendable && c.height <= 3).unwrap();
    let request = PayoutRequest {
        outputs: vec![(LockHash([3; 32]), 100_000)],
        subtract_from: vec![],
        fee_rate: 1,
        max_fee: 10_000_000,
    };
    let rogue = build_payout(
        &request,
        &[SpendableCoin {
            outpoint: coin.outpoint,
            amount: coin.amount,
        }],
        &s.service.key,
        Network::Regtest.params(),
    )
    .unwrap();
    s.node.send(&rogue.tx).unwrap();
    mine(&s, 1, &other_address(9));
    follow(&s);
    let status = call(&s, "kstd_status", json!([]));
    assert!(
        status["halted"].as_str().unwrap().contains("spent outside"),
        "{status}"
    );
    let (code, reply) = call_as(
        &s.url,
        "pool",
        PASSWORD,
        "sendtoaddress",
        json!([other_address(4), 1]),
    );
    assert_eq!((code, reply["error"]["code"].clone()), (500, json!(-4)));
    // The operator checks, then resumes.
    s.service.journal.lock().unwrap().set_halted(None).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let txid = loop {
        let (code, reply) = call_as(
            &s.url,
            "pool",
            PASSWORD,
            "sendtoaddress",
            json!([other_address(4), 1]),
        );
        if code == 200 || Instant::now() > deadline {
            break reply["result"].clone();
        }
    };
    assert_eq!(txid.as_str().unwrap().len(), 64);
}
