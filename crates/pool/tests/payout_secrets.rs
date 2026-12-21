//! Payout plan §2.6: every `kstd-payout` command and RPC method, run with
//! known secrets, never prints one. The key, its password, the node's
//! secret, the RPC password and the cookie token are searched for in
//! everything the binary writes to stdout and stderr (its log).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use keystead_consensus::Network;
use keystead_node::chain::Chain;
use keystead_node::node::Node;
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use serde_json::json;

const KEY_PASSWORD: &str = "key-password-7f3a9c";
const KEY_HEX: &str = "4e4f5445535420414e4420504c41494e204b4559205345435245542021212121";
const NODE_SECRET: &str = "node-secret-token-91b2c3d4e5f6";
const RPC_PASSWORD: &str = "rpc-password-0123456789abcdefghijklmn";

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kstd-payout"))
}

/// Runs to the end with the password in the environment; its output.
fn run(args: &[&str]) -> String {
    let out = bin()
        .args(args)
        .env("KSTD_PAYOUT_KEY_PASSWORD", KEY_PASSWORD)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn post(url: &str, auth: &str, method: &str, params: serde_json::Value) -> String {
    let body = json!({"id": 1, "method": method, "params": params}).to_string();
    match ureq::post(url)
        .set("Authorization", auth)
        .send_string(&body)
    {
        Ok(r) => r.into_string().unwrap(),
        Err(ureq::Error::Status(_, r)) => r.into_string().unwrap(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn no_command_or_method_ever_prints_a_secret() {
    use base64::Engine as _;
    let dir = tempfile::tempdir().unwrap();
    let path = |n: &str| dir.path().join(n).to_string_lossy().into_owned();
    let mut seen = String::new();

    // init and import.
    seen += &run(&["init", "--network", "regtest", "--key", &path("new.key")]);
    std::fs::write(path("plain.secret"), format!("{KEY_HEX}\n")).unwrap();
    seen += &run(&[
        "import",
        "--network",
        "regtest",
        "--plain",
        &path("plain.secret"),
        "--key",
        &path("payout.key"),
    ]);
    // A wrong password and a missing key, for their errors.
    seen += &bin()
        .args([
            "serve",
            "--network",
            "regtest",
            "--key",
            &path("payout.key"),
            "--data",
            &path("x"),
        ])
        .env("KSTD_PAYOUT_KEY_PASSWORD", "not-the-key-password")
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap();

    // A node, then serve with every secret set.
    let params = Network::Regtest.params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let node_addr = rpc::serve(node, "127.0.0.1:0".parse().unwrap(), NODE_SECRET.into()).unwrap();
    std::fs::write(path("node.cookie"), NODE_SECRET).unwrap();
    std::fs::write(path("rpc.password"), RPC_PASSWORD).unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut child = bin()
        .args([
            "serve",
            "--network",
            "regtest",
            "--key",
            &path("payout.key"),
            "--data",
            &path("data"),
            "--node-rpc",
            &format!("http://{node_addr}"),
            "--node-cookie",
            &path("node.cookie"),
            "--rpc-port",
            &port.to_string(),
            "--rpc-password-file",
            &path("rpc.password"),
            "--rpc-user",
            "pool",
        ])
        .env("KSTD_PAYOUT_KEY_PASSWORD", KEY_PASSWORD)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let cookie_path = dir.path().join("data").join(".cookie");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !cookie_path.exists()
        || std::fs::read_to_string(&cookie_path)
            .unwrap_or_default()
            .is_empty()
    {
        assert!(Instant::now() < deadline, "serve didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Give it a moment to listen after writing the cookie.
    std::thread::sleep(Duration::from_millis(500));
    let cookie_line = std::fs::read_to_string(&cookie_path).unwrap();
    let cookie_token = cookie_line
        .trim()
        .strip_prefix("__cookie__:")
        .unwrap()
        .to_string();
    let url = format!("http://127.0.0.1:{port}");
    let basic = |u: &str, p: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"))
        )
    };
    let good = basic("pool", RPC_PASSWORD);
    let mut replies = String::new();
    for (method, params) in [
        ("validateaddress", json!(["rkstd1nothing"])),
        ("getbalance", json!([])),
        ("sendmany", json!(["", {"rkstd1x": 1}])),
        ("sendtoaddress", json!(["rkstd1x", 1])),
        ("gettransaction", json!(["00".repeat(32)])),
        ("kstd_status", json!([])),
        ("walletpassphrase", json!([KEY_PASSWORD, 60])),
        ("dumpprivkey", json!(["rkstd1x"])),
        ("getblockcount", json!([])),
        ("nonsense", json!([])),
    ] {
        replies += &post(&url, &good, method, params);
    }
    replies += &post(
        &url,
        &basic("__cookie__", &cookie_token),
        "getbalance",
        json!([]),
    );
    replies += &post(&url, &basic("pool", "wrong"), "getbalance", json!([]));
    replies += &post(
        &url,
        &format!("Bearer {RPC_PASSWORD}x"),
        "getbalance",
        json!([]),
    );
    // status and resume, beside the running service.
    seen += &run(&[
        "status",
        "--network",
        "regtest",
        "--data",
        &path("data"),
        "--rpc-port",
        &port.to_string(),
    ]);
    seen += &run(&["resume", "--network", "regtest", "--data", &path("data")]);
    child.kill().unwrap();
    child.wait().unwrap();
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    seen += &out;
    // The walletpassphrase call carried the key password as a parameter:
    // its reply must not echo it either.
    seen += &replies;

    assert!(seen.contains("rkstd1"), "the commands ran: {seen}");
    assert!(
        replies.contains("\"result\""),
        "the RPC answered: {replies}"
    );
    for secret in [
        KEY_PASSWORD,
        KEY_HEX,
        NODE_SECRET,
        RPC_PASSWORD,
        cookie_token.as_str(),
    ] {
        assert!(!seen.contains(secret), "a secret was printed:\n{seen}");
    }
}
