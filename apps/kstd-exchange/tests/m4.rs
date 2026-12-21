//! M4: the JSON-RPC server over real HTTP, beside a real in-process node:
//! the secret, bitcoind's reply shapes (1.0, 2.0, batches), the HTTP
//! limits, the loop's scan and notify commands, and a withdrawal sent
//! through the RPC with an idempotency key.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network};
use keystead_node::chain::Chain;
use keystead_node::node::Node;
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;
use kstd_exchange::node::{NodeAuth, RpcNode};
use kstd_exchange::server::{write_cookie, Notify, Service, MAX_BATCH};
use kstd_exchange::state::State;
use kstd_exchange::status::Policy;
use kstd_exchange::withdraw::Limits;
use serde_json::{json, Value};
use zeroize::Zeroizing;

const NET: Network = Network::Regtest;
const PASSWORD: &str = "a fixed rpc password, long";

struct World {
    _tmp: tempfile::TempDir,
    dir: std::path::PathBuf,
    node: Arc<Node>,
    service: Arc<Service<RpcNode>>,
    rpc: SocketAddr,
    token: String,
    notes: std::path::PathBuf,
    /// The node, as the test asks it.
    node_rpc: RpcNode,
}

fn world() -> World {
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
    let node_token = "0123456789abcdef0123456789abcdef".to_string();
    let node_addr = keystead_node::rpc::serve(
        Arc::clone(&node),
        "127.0.0.1:0".parse().unwrap(),
        node_token.clone(),
    )
    .unwrap();
    let node_cookie = dir.join("node.cookie");
    std::fs::write(&node_cookie, &node_token).unwrap();
    let client = RpcNode::new(
        &node_addr.to_string(),
        NodeAuth::Cookie(node_cookie.clone()),
    )
    .unwrap();
    let node_rpc = RpcNode::new(&node_addr.to_string(), NodeAuth::Cookie(node_cookie)).unwrap();

    let token = write_cookie(&dir, NET).unwrap();
    let notes = dir.join("notes.txt");
    let append = format!("echo %s >> \"{}\"", notes.display());
    let service = Service::new(
        state,
        root,
        client,
        Policy::for_network(NET),
        Limits::default(),
        vec![token.clone(), Zeroizing::new(PASSWORD.to_string())],
        Notify {
            walletnotify: Some(append.clone()),
            blocknotify: None,
        },
        kstd_exchange::scanner::Gaps::default(),
    )
    .unwrap();
    let rpc = service.serve("127.0.0.1:0".parse().unwrap()).unwrap();
    World {
        _tmp: tmp,
        dir,
        node,
        service,
        rpc,
        token: token.to_string(),
        notes,
        node_rpc,
    }
}

impl World {
    fn mine(&self, finder: LockHash) {
        let mut block = keystead_node::work::template(&self.node, finder).unwrap();
        mine(&mut block.header, NET.params()).unwrap();
        self.node.submit_block(&block, None).unwrap();
    }
    fn bearer(&self) -> String {
        format!("Bearer {}", self.token)
    }
    /// One call, JSON-RPC 1.0, as bitcoind clients send it.
    fn call(&self, method: &str, params: Value) -> Value {
        let (status, body) = post(
            self.rpc,
            Some(&self.bearer()),
            &json!({"method": method, "params": params, "id": 1}).to_string(),
        );
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(status, 200, "{method}: {body}");
        v["result"].clone()
    }
}

/// Sends raw bytes, returns the status and body.
fn raw(addr: SocketAddr, request: &[u8]) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    let _ = s.write_all(request);
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out).to_string();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn post(addr: SocketAddr, auth: Option<&str>, body: &str) -> (u16, String) {
    let auth = auth
        .map(|a| format!("Authorization: {a}\r\n"))
        .unwrap_or_default();
    raw(
        addr,
        format!(
            "POST / HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
}

#[test]
fn only_a_caller_with_the_secret_is_answered() {
    let w = world();
    let body = r#"{"method":"getbalance","params":[],"id":1}"#;
    assert_eq!(post(w.rpc, None, body).0, 401);
    assert_eq!(
        post(w.rpc, Some("Bearer not-the-token-at-all-no"), body).0,
        401
    );
    assert_eq!(post(w.rpc, Some(&w.bearer()), body).0, 200);
    // Basic auth, as bitcoind clients send it: the cookie's user, or any.
    let basic = |user: &str, pass: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"))
        )
    };
    assert_eq!(
        post(w.rpc, Some(&basic("__cookie__", &w.token)), body).0,
        200
    );
    assert_eq!(post(w.rpc, Some(&basic("exchange", PASSWORD)), body).0, 200);
    assert_eq!(post(w.rpc, Some(&basic("exchange", "wrong")), body).0, 401);
    // The cookie file is this account's only, and holds the token.
    let cookie = kstd_exchange::server::cookie_path(&w.dir, NET);
    assert!(keystead_wallet_core::private_file::is_private(&cookie).unwrap());
    assert_eq!(std::fs::read_to_string(cookie).unwrap(), w.token);
}

#[test]
fn replies_are_shaped_as_bitcoind_shapes_them() {
    let w = world();
    let auth = w.bearer();
    // 1.0: result, error, id.
    let (s, b) = post(w.rpc, Some(&auth), r#"{"method":"getbalance","id":"a"}"#);
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(
        (
            s,
            v["result"].as_f64(),
            v["error"].is_null(),
            v["id"].as_str()
        ),
        (200, Some(0.0), true, Some("a"))
    );
    // 1.0 errors: HTTP 404 for an unknown method, 500 for others.
    let (s, b) = post(
        w.rpc,
        Some(&auth),
        r#"{"method":"dumpprivkey","params":["x"],"id":1}"#,
    );
    assert_eq!(
        (
            s,
            serde_json::from_str::<Value>(&b).unwrap()["error"]["code"].as_i64()
        ),
        (404, Some(-32601))
    );
    let (s, _) = post(
        w.rpc,
        Some(&auth),
        r#"{"method":"validateaddress","params":[5],"id":1}"#,
    );
    assert_eq!(s, 500);
    // 2.0: always 200, error without result.
    let (s, b) = post(
        w.rpc,
        Some(&auth),
        r#"{"jsonrpc":"2.0","method":"nope","id":7}"#,
    );
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(
        (
            s,
            v["jsonrpc"].as_str(),
            v.get("result").is_none(),
            v["id"].as_i64()
        ),
        (200, Some("2.0"), true, Some(7))
    );
    // Named parameters.
    let (_, b) = post(
        w.rpc,
        Some(&auth),
        r#"{"jsonrpc":"2.0","method":"getnewaddress","params":{"label":"user-9"},"id":1}"#,
    );
    let address = serde_json::from_str::<Value>(&b).unwrap()["result"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        w.call("validateaddress", json!([address]))["label"],
        "user-9"
    );
    // A batch: one reply each, in order, a bad item answered on its own.
    let (s, b) = post(
        w.rpc,
        Some(&auth),
        r#"[{"method":"getbalance","id":1},{"id":2},{"method":"getunconfirmedbalance","id":3}]"#,
    );
    let v: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(s, 200);
    let ids: Vec<i64> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![1, 2, 3]);
    assert_eq!(v[1]["error"]["code"], -32600);
    // Not JSON; an empty batch; a batch too large.
    let (_, b) = post(w.rpc, Some(&auth), "{not json");
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["error"]["code"],
        -32700
    );
    let (_, b) = post(w.rpc, Some(&auth), "[]");
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["error"]["code"],
        -32600
    );
    let big = format!(
        "[{}]",
        vec![r#"{"method":"getbalance","id":1}"#; MAX_BATCH + 1].join(",")
    );
    let (_, b) = post(w.rpc, Some(&auth), &big);
    assert_eq!(
        serde_json::from_str::<Value>(&b).unwrap()["error"]["code"],
        -32600
    );
}

#[test]
fn malformed_http_is_refused_before_any_work() {
    let w = world();
    let auth = format!("Authorization: {}\r\n", w.bearer());
    let r = |s: String| raw(w.rpc, s.as_bytes()).0;
    assert_eq!(r(format!("GET / HTTP/1.1\r\n{auth}\r\n")), 405);
    assert_eq!(r(format!("POST / HTTP/1.1\r\n{auth}\r\n")), 411);
    assert_eq!(
        r(format!(
            "POST / HTTP/1.1\r\n{auth}Transfer-Encoding: chunked\r\n\r\n"
        )),
        501
    );
    assert_eq!(
        r(format!(
            "POST / HTTP/1.1\r\n{auth}Content-Length: 99999999\r\n\r\n"
        )),
        413
    );
    assert_eq!(
        r(format!(
            "POST / HTTP/1.1\r\n{auth}Content-Length: 1\r\nContent-Length: 1\r\n\r\nx"
        )),
        400
    );
    assert_eq!(
        r(format!(
            "POST / HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(9000)
        )),
        431
    );
    assert_eq!(
        r(format!("POST / HTTP/2\r\n{auth}Content-Length: 0\r\n\r\n")),
        505
    );
    // A body shorter than announced: the caller is cut off at the deadline.
    let start = Instant::now();
    assert_eq!(
        r(format!(
            "POST / HTTP/1.1\r\n{auth}Content-Length: 10\r\n\r\nabc"
        )),
        408
    );
    assert!(start.elapsed() < Duration::from_secs(14));
    // Still serving afterwards.
    assert_eq!(w.call("getbalance", json!([])), json!(0.0));
}

#[test]
fn the_loop_scans_notifies_and_a_withdrawal_goes_out_once_through_the_rpc() {
    let w = world();
    let address = w.call("getnewaddress", json!(["hot"]));
    let lock = kstd_exchange::addresses::parse_any(address.as_str().unwrap())
        .unwrap()
        .lock;
    w.mine(lock);
    let maturity = NET.params().coinbase_maturity;
    for _ in 0..maturity + 1 {
        w.mine(LockHash([5; 32]));
    }
    assert!(w.service.tick().unwrap());
    let seen: Vec<Value> = w
        .call("listtransactions", json!(["*"]))
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(seen.len(), 1);
    let deposit = seen[0]["txid"].as_str().unwrap().to_string();
    // walletnotify ran with the deposit's txid.
    wait_for_note(&w.notes, &deposit);

    // Regtest has no finality: stand in for it (as node_rpc.rs does).
    rusqlite::Connection::open(kstd_exchange::state::db_path(&w.dir, NET))
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('final_height', ?1)",
            [(maturity + 1).to_string()],
        )
        .unwrap();
    assert!(w.call("getbalance", json!([])).as_f64().unwrap() > 1.0);

    let to = keystead_common::address::encode(NET.params().hrp, &[7; 32]).unwrap();
    let send = json!({"jsonrpc": "2.0", "method": "sendtoaddress", "id": 1,
                      "params": {"address": to, "amount": "0.5", "idempotency_key": "wd-1"}})
    .to_string();
    let (_, first) = post(w.rpc, Some(&w.bearer()), &send);
    let (_, again) = post(w.rpc, Some(&w.bearer()), &send);
    let txid = serde_json::from_str::<Value>(&first).unwrap()["result"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        serde_json::from_str::<Value>(&again).unwrap()["result"],
        txid.as_str()
    );
    // In the node's mempool once; walletnotify told of it.
    assert!(!w
        .node_rpc
        .call("getmempoolentry", json!([txid]))
        .unwrap()
        .is_null());
    wait_for_note(&w.notes, &txid);
}

fn wait_for_note(path: &std::path::Path, txid: &str) {
    let start = Instant::now();
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.lines().any(|l| l.trim() == txid) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no notice for {txid}: {text:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
