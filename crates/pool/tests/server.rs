//! The pool end to end over TCP, against a fake chain: a miner subscribes,
//! gets a job, authorizes, submits shares; a share that is a block reaches
//! the chain and the ledger, and pays out once it has matured.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keystead_common::{address, Amount, Hash256};
use keystead_consensus::SpendCondition;
use keystead_consensus::{multi, Block, LockHash, Network, TxOut};
use keystead_pool::chain::PoolChain;
use keystead_pool::ledger::{self, BlockState};
use keystead_pool::parent_chain::ParentCoin;
use keystead_pool::parent_payout::ParentKey;
use keystead_pool::server::{Config, Independent, Pool, Terms};
use keystead_wallet_core::keys::SecretKey;
use keystead_wallet_core::message;
use serde_json::{json, Value};

const POOL: LockHash = LockHash([7; 32]);

/// A chain whose tip never moves, which takes every block.
struct Fake {
    submitted: Mutex<Vec<Block>>,
    height: Mutex<u64>,
}

impl PoolChain for Fake {
    fn tip(&self) -> Result<(Hash256, u64), String> {
        Ok((Hash256([1; 32]), *self.height.lock().unwrap()))
    }
    fn template(&self, _: &str, algo: u8) -> Result<(Block, u64), String> {
        let params = Network::Regtest.params();
        let mut block = params.genesis_block();
        block.header.prev_hash = Hash256([1; 32]);
        block.header.algo = algo;
        // Regtest's easiest target: every share is also a block.
        block.header.bits = params.pow_limits[usize::from(algo)];
        block.txs[0].outputs = vec![TxOut::pay(Amount::from_units(500_000_000), POOL)];
        Ok((block, 1))
    }
    fn submit(&self, block: &Block) -> Result<(), String> {
        self.submitted.lock().unwrap().push(block.clone());
        Ok(())
    }
    fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String> {
        let submitted = self.submitted.lock().unwrap();
        Ok((height == 1)
            .then(|| submitted.first().map(Block::id))
            .flatten())
    }
    fn voided(&self, _: &Hash256) -> Result<bool, String> {
        Ok(false)
    }
}

/// One plain HTTP request to the stats listener: its status line and body.
fn http_get(port: u16, path: &str) -> (String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_string(), body.to_string())
}

/// One request with headers and a body; the status line and the body back.
fn http(port: u16, method: &str, path: &str, headers: &str, body: &str) -> (String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: x\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_string(), body.to_string())
}

/// A miner's signed payout addresses, as the wallet sends them.
fn signed_body(key: &SecretKey, kstd: &str, btc: Option<&str>, time: u64) -> String {
    let pool = address::encode(Network::Regtest.params().hrp, &POOL.0).unwrap();
    let text = message::pool_payout_addresses("regtest", &pool, kstd, btc, None, time);
    let signature = message::sign(key, Network::Regtest.params().magic, &text).unwrap();
    json!({"btc": btc, "ltc": null, "time": time, "signature": signature}).to_string()
}

fn line(reader: &mut BufReader<TcpStream>) -> Value {
    let mut text = String::new();
    reader.read_line(&mut text).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_miner_finds_a_block_through_the_pool_and_is_paid_once_it_matures() {
    let params = Network::Regtest.params();
    let fake = Arc::new(Fake {
        submitted: Mutex::new(Vec::new()),
        height: Mutex::new(1),
    });
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: [(multi::SHA256D, 1u64)].into_iter().collect(),
        asic_lanes: Default::default(),
        window_factor: 2,
        max_connections: 4,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(cfg, fake.clone()).unwrap();
    assert_eq!(pool.refresh_jobs().len(), 1);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = Arc::clone(&pool);
    std::thread::spawn(move || serving.serve(listener));

    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut send = |v: Value| {
        writer.write_all(format!("{v}\n").as_bytes()).unwrap();
    };

    // Submitting before anything else is refused.
    send(json!({"id":1,"method":"mining.submit","params":["00000001","0000000000000001"]}));
    assert_eq!(line(&mut reader)["error"][0], 24);

    send(json!({"id":2,"method":"mining.subscribe","params":["test/1","sha256d"]}));
    let subscribed = line(&mut reader);
    assert_eq!(subscribed["result"]["algo"], "sha256d");
    // Each session its own nonce range (review H2): shares use it.
    let prefix =
        u64::from_str_radix(subscribed["result"]["nonce_prefix"].as_str().unwrap(), 16).unwrap();
    let base = prefix << 48;
    let notice = line(&mut reader);
    assert_eq!(notice["method"], "mining.notify");
    let job = notice["params"]["job"].as_str().unwrap().to_string();

    send(json!({"id":3,"method":"mining.authorize","params":["not-an-address","rig"]}));
    assert_eq!(line(&mut reader)["error"][0], 24);
    // The miner's KSTD key: it later signs the miner's parent payout
    // addresses.
    let alice_key = SecretKey::from_bytes(&[21; 32]).unwrap();
    let miner = SpendCondition::single(alice_key.public_key()).lock_hash();
    let miner_address = address::encode(params.hrp, &miner.0).unwrap();
    send(json!({"id":4,"method":"mining.authorize","params":[miner_address,"rig"]}));
    assert_eq!(line(&mut reader)["result"], true);

    // Regtest's easiest target still rejects about half of all hashes:
    // nonces are tried until one meets it (and, here, is a block).
    // Outside the session's range: refused.
    send(
        json!({"id":5,"method":"mining.submit","params":[job, format!("{:016x}", base ^ (1 << 63))]}),
    );
    assert_eq!(line(&mut reader)["error"][0], 20);
    let mut found = None;
    for nonce in (base + 1)..(base + 200) {
        send(json!({"id":5,"method":"mining.submit","params":[job, format!("{nonce:016x}")]}));
        let reply = line(&mut reader);
        if reply["result"] == true {
            found = Some(nonce);
            break;
        }
        assert_eq!(reply["error"][0], 23, "{reply}");
    }
    let nonce = found.expect("a nonce meeting the easiest target");
    // The same share again: a duplicate.
    send(json!({"id":6,"method":"mining.submit","params":[job, format!("{nonce:016x}")]}));
    assert_eq!(line(&mut reader)["error"][0], 22);
    // An unknown job: stale.
    send(
        json!({"id":7,"method":"mining.submit","params":["ffffffff", format!("{:016x}", base + 300)]}),
    );
    assert_eq!(line(&mut reader)["error"][0], 21);
    // A line far over the limit closes the connection.
    send(json!({"id":8,"method":"mining.ping","params":["x".repeat(5000)]}));
    assert_eq!(line(&mut reader)["error"][1], "line too long");

    // The block reached the chain and the ledger, waiting to mature.
    assert_eq!(fake.submitted.lock().unwrap().len(), 1);
    let ledger = pool.ledger();
    assert_eq!(ledger.blocks.len(), 1);
    assert_eq!(ledger.blocks[0].state, BlockState::Pending);
    assert_eq!(ledger.blocks[0].reward, 500_000_000);
    assert_eq!(ledger.blocks[0].miners.get(&miner), Some(&495_000_000));
    pool.settle().unwrap();
    assert_eq!(pool.ledger().owed(), 0);

    // The stats the wallet's pool list reads: one miner, its lane's power,
    // the pool's share of recent blocks, and the terms (ADR 0099).
    let stats = TcpListener::bind("127.0.0.1:0").unwrap();
    let stats_port = stats.local_addr().unwrap().port();
    let serving = Arc::clone(&pool);
    let terms = Terms {
        threshold: ledger::DEFAULT_THRESHOLD,
        stratum_port: port,
        sha256d_port: None,
        scrypt_port: None,
    };
    std::thread::spawn(move || serving.serve_stats(stats, terms));
    let (status, body) = http_get(stats_port, "/stats");
    assert!(status.contains("200"), "{status}");
    let stats: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stats["network"], "regtest");
    assert_eq!(stats["fee_bp"], 100);
    assert_eq!(stats["mode"], "official");
    assert_eq!(stats["official"], true);
    assert_eq!(stats["notice"], Value::Null);
    assert_eq!(stats["min_payout"], 1_000_000_000u64);
    assert_eq!(stats["payout_every_secs"], 10_800);
    assert_eq!(stats["stratum_port"], port);
    assert_eq!(stats["miners"], 1);
    assert_eq!(stats["recent_blocks"], json!({"found": 1, "of": 1}));
    assert_eq!(stats["blocks_last_day"], json!({"found": 1, "of": 1}));
    assert_eq!(stats["lanes"][0]["algo"], "sha256d");
    assert!(stats["lanes"][0]["hashes_per_second"].as_u64().unwrap() > 0);
    // A miner's balances, by their address: its part of the block,
    // maturing. No parent coins without the miner's read token.
    let (status, body) = http_get(stats_port, &format!("/miner/{miner_address}"));
    assert!(status.contains("200"), "{status}");
    let mine: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        mine["kstd"],
        json!({"maturing": 495_000_000u64, "owed": 0, "in_payout": 0})
    );
    assert_eq!(mine["parents"], Value::Null);
    // Someone else: nothing held for them.
    let other = address::encode(params.hrp, &[3; 32]).unwrap();
    let theirs: Value =
        serde_json::from_str(&http_get(stats_port, &format!("/miner/{other}")).1).unwrap();
    assert_eq!(
        theirs["kstd"],
        json!({"maturing": 0, "owed": 0, "in_payout": 0})
    );
    // Anything else is not found, and changes nothing: another network's
    // address, a malformed one, an over-long one, other paths.
    let mainnet = address::encode(Network::Mainnet.params().hrp, &miner.0).unwrap();
    for path in [
        "/ledger".to_string(),
        format!("/miner/{mainnet}"),
        format!("/miner/{}", miner_address.to_uppercase()),
        format!("/miner/{miner_address}x"),
        format!("/miner/{}", "a".repeat(200)),
        "/miner/".to_string(),
        format!("/miner/{miner_address}/../stats"),
    ] {
        assert!(http_get(stats_port, &path).0.contains("404"), "{path}");
    }

    // Parent payout addresses: only in a message signed by the KSTD key.
    // Alice is the miner who found the block above.
    let alice = miner;
    let alice_address = miner_address.clone();
    let mallory_key = SecretKey::from_bytes(&[22; 32]).unwrap();
    let btc_of = || {
        ParentKey::generate()
            .unwrap()
            .address(ParentCoin::Btc, Network::Regtest)
            .unwrap()
    };
    let (theirs, mallorys) = (btc_of(), btc_of());
    let (theirs_btc, mallorys_btc) = (theirs.as_str(), mallorys.as_str());
    let register = |body: &str| {
        http(
            stats_port,
            "POST",
            &format!("/miner/{alice_address}/addresses"),
            "",
            body,
        )
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let body = signed_body(&alice_key, &alice_address, Some(theirs_btc), now);
    let (status, answer) = register(&body);
    assert!(status.contains("200"), "{status} {answer}");
    let token = serde_json::from_str::<Value>(&answer).unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        pool.parent_ledger().addresses[&ParentCoin::Btc][&hex::encode(alice.0)],
        theirs_btc
    );
    // The hijack (review of part B, finding 1): someone else's key, or a
    // changed address under Alice's signature, or her own message again.
    let refused = [
        signed_body(&mallory_key, &alice_address, Some(mallorys_btc), now + 1),
        body.replace(theirs_btc, mallorys_btc)
            .replace(&format!("\"time\":{now}"), &format!("\"time\":{}", now + 1)),
        body.clone(),
        signed_body(
            &alice_key,
            &alice_address,
            Some(mallorys_btc),
            now + 100_000,
        ),
        signed_body(
            &alice_key,
            &alice_address,
            Some("tltc1qwrongchain"),
            now + 2,
        ),
        "not json".to_string(),
    ];
    for bad in &refused {
        let (status, _) = register(bad);
        assert!(status.contains("400"), "{status} for {bad}");
    }
    // Her own message again is refused for being old, before it can take
    // her minute: a replay can't keep her from changing her addresses
    // (second re-review, finding 1).
    let (status, answer) = register(&body);
    assert!(
        status.contains("400") && answer.contains("a later signed message"),
        "{status} {answer}"
    );
    // A good message from someone the pool has no shares or balance from:
    // refused, so throwaway keys can't fill the record (re-review, M2).
    let stranger_key = SecretKey::from_bytes(&[23; 32]).unwrap();
    let stranger = address::encode(
        params.hrp,
        &SpendCondition::single(stranger_key.public_key())
            .lock_hash()
            .0,
    )
    .unwrap();
    let (status, answer) = http(
        stats_port,
        "POST",
        &format!("/miner/{stranger}/addresses"),
        "",
        &signed_body(&stranger_key, &stranger, Some(theirs_btc), now),
    );
    assert!(
        status.contains("400") && answer.contains("mine first"),
        "{status} {answer}"
    );
    // Alice again within the minute, with a later message: refused too.
    let (status, answer) = register(&signed_body(
        &alice_key,
        &alice_address,
        Some(mallorys_btc),
        now + 5,
    ));
    assert!(
        status.contains("400") && answer.contains("less than a minute"),
        "{status} {answer}"
    );
    // A mining login with an address in its password changes nothing
    // either (the ASIC lanes ignore the password): covered in tests/asic.rs.
    assert_eq!(
        pool.parent_ledger().addresses[&ParentCoin::Btc][&hex::encode(alice.0)],
        theirs_btc
    );
    // Her token reads her parent coins' figures; none, or another, doesn't.
    let read = |headers: &str| -> Value {
        serde_json::from_str(
            &http(
                stats_port,
                "GET",
                &format!("/miner/{alice_address}"),
                headers,
                "",
            )
            .1,
        )
        .unwrap()
    };
    assert_eq!(
        read(&format!("X-Keystead-Token: {token}\r\n"))["parents"],
        json!([])
    );
    assert_eq!(read("")["parents"], Value::Null);
    assert_eq!(
        read(&format!("x-keystead-token: {}\r\n", "0".repeat(64)))["parents"],
        Value::Null
    );
    // A body over the limit is refused unread: a 413, or the connection
    // reset by closing with the body unread (as Windows does).
    let mut stream = TcpStream::connect(("127.0.0.1", stats_port)).unwrap();
    let _ = write!(
        stream,
        "POST /miner/{alice_address}/addresses HTTP/1.1\r\nContent-Length: 3000\r\n\r\n{}",
        "x".repeat(3000)
    );
    let mut reply = String::new();
    if stream.read_to_string(&mut reply).is_ok() {
        assert!(reply.starts_with("HTTP/1.1 413"), "{reply}");
    }
    assert_eq!(
        pool.parent_ledger().addresses[&ParentCoin::Btc][&hex::encode(alice.0)],
        theirs_btc
    );

    // Mature: credited, and in the unsigned payout plan with the funds' 1%.
    *fake.height.lock().unwrap() = 1 + params.coinbase_maturity;
    pool.settle().unwrap();
    let mine: Value =
        serde_json::from_str(&http_get(stats_port, &format!("/miner/{miner_address}")).1).unwrap();
    assert_eq!(
        mine["kstd"],
        json!({"maturing": 0, "owed": 495_000_000u64, "in_payout": 0})
    );
    let plan = pool.payout_plan(1);
    assert_eq!(plan.miners.len(), 1);
    assert_eq!(plan.miners[0].to, miner);
    assert_eq!(plan.miners[0].amount, 495_000_000);
    assert_eq!(plan.dev_fund.amount, 2_500_000);
    assert_eq!(plan.lp_fund.amount, 2_500_000);
    assert_eq!(plan.dev_fund.to, params.dev_fund_lock);
    assert_eq!(plan.total, 500_000_000);
}

/// Payout plan §4.1 (Q10): the pool runs on mainnet in either mode (the
/// binary requires the mode to be given there); an address of another
/// network is still refused.
#[test]
fn the_pool_takes_mainnet_and_refuses_a_foreign_address() {
    let fake = Arc::new(Fake {
        submitted: Mutex::new(Vec::new()),
        height: Mutex::new(1),
    });
    let mut cfg = Config {
        network: Network::Mainnet,
        pool_address: address::encode(Network::Mainnet.params().hrp, &POOL.0).unwrap(),
        lanes: [(multi::SHA256D, 1u64)].into_iter().collect(),
        asic_lanes: Default::default(),
        window_factor: 2,
        max_connections: 4,
        ledger_path: None,
        name: None,
        independent: None,
    };
    assert!(Pool::new(cfg.clone(), fake.clone()).is_ok());
    let fee_address = address::encode(Network::Mainnet.params().hrp, &[8; 32]).unwrap();
    let mut independent = cfg.clone();
    independent.independent = Some(Independent {
        fee_bp: 100,
        fee_address,
    });
    assert!(Pool::new(independent, fake.clone()).is_ok());
    cfg.network = Network::Regtest;
    assert!(
        Pool::new(cfg, fake).is_err(),
        "a mainnet address on regtest"
    );
}

fn independent_cfg(fee_bp: u64) -> Config {
    let hrp = Network::Regtest.params().hrp;
    Config {
        network: Network::Regtest,
        pool_address: address::encode(hrp, &POOL.0).unwrap(),
        lanes: [(multi::SHA256D, 1u64)].into_iter().collect(),
        asic_lanes: Default::default(),
        window_factor: 2,
        max_connections: 4,
        ledger_path: None,
        name: Some("Example pool".into()),
        independent: Some(Independent {
            fee_bp,
            fee_address: address::encode(hrp, &[8; 32]).unwrap(),
        }),
    }
}

/// Payout plan §4.1: an independent pool's fee address is required to be
/// another address of this network, its fee at most 10%, and its name
/// never Keystead's official pool's.
#[test]
fn an_independent_pools_terms_are_checked() {
    let fake = || {
        Arc::new(Fake {
            submitted: Mutex::new(Vec::new()),
            height: Mutex::new(1),
        })
    };
    assert!(Pool::new(independent_cfg(0), fake()).is_ok());
    assert!(Pool::new(independent_cfg(1_000), fake()).is_ok());
    assert!(Pool::new(independent_cfg(1_001), fake()).is_err());
    let mut cfg = independent_cfg(100);
    cfg.independent.as_mut().unwrap().fee_address = cfg.pool_address.clone();
    let refused = Pool::new(cfg, fake()).err().unwrap();
    assert!(refused.contains("must not be the pool's own"), "{refused}");
    let mut cfg = independent_cfg(100);
    cfg.independent.as_mut().unwrap().fee_address =
        address::encode(Network::Testnet.params().hrp, &[8; 32]).unwrap();
    assert!(Pool::new(cfg, fake()).is_err(), "a testnet fee address");
    for name in ["Keystead Official Pool", "my KEYSTEAD OFFICIAL mirror"] {
        let mut cfg = independent_cfg(100);
        cfg.name = Some(name.into());
        assert!(Pool::new(cfg.clone(), fake()).is_err(), "{name}");
        // The official pool may call itself that.
        cfg.independent = None;
        assert!(Pool::new(cfg, fake()).is_ok(), "{name}");
    }
    let mut cfg = independent_cfg(100);
    cfg.name = Some("pool\u{202E}evil".into());
    assert!(
        Pool::new(cfg, fake()).is_err(),
        "a bidi override in the name"
    );
}

/// Payout plan §4.2, §4.3: an independent pool keeps its own fee and the
/// dust, pays the operator's fee address in its plan and never the funds,
/// and says what it is in its stats; its ledger file refuses the official
/// pool, and the official pool's refuses it.
#[test]
fn an_independent_pool_keeps_its_fee_and_says_so() {
    let params = Network::Regtest.params();
    let fake = Arc::new(Fake {
        submitted: Mutex::new(Vec::new()),
        height: Mutex::new(1),
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.json");
    let mut cfg = independent_cfg(250);
    cfg.ledger_path = Some(path.clone());
    let pool = Pool::new(cfg.clone(), fake.clone()).unwrap();
    let fee_address = cfg.independent.as_ref().unwrap().fee_address.clone();
    let notice = pool.notice().unwrap();
    assert_eq!(
        notice,
        format!(
            "This is an independent Keystead pool. Keystead does not run, check or back it. The \
             pool's operator holds miners' coins until they are paid, and is responsible for \
             paying them. Pool fee: 2.50% to {fee_address}. Every block still pays the \
             protocol's 0.5% dev fund and 0.5% liquidity-pool outputs, as all Keystead blocks do."
        )
    );
    assert_eq!(pool.refresh_jobs().len(), 1);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = Arc::clone(&pool);
    std::thread::spawn(move || serving.serve(listener));
    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut send = |v: Value| {
        writer.write_all(format!("{v}\n").as_bytes()).unwrap();
    };
    send(json!({"id":1,"method":"mining.subscribe","params":["test/1","sha256d"]}));
    let subscribed = line(&mut reader);
    let prefix =
        u64::from_str_radix(subscribed["result"]["nonce_prefix"].as_str().unwrap(), 16).unwrap();
    let job = line(&mut reader)["params"]["job"]
        .as_str()
        .unwrap()
        .to_string();
    let miner = LockHash([3; 32]);
    let miner_address = address::encode(params.hrp, &miner.0).unwrap();
    send(json!({"id":2,"method":"mining.authorize","params":[miner_address,"rig"]}));
    assert_eq!(line(&mut reader)["result"], true);
    let base = prefix << 48;
    let mut found = false;
    for nonce in (base + 1)..(base + 200) {
        send(json!({"id":3,"method":"mining.submit","params":[job, format!("{nonce:016x}")]}));
        if line(&mut reader)["result"] == true {
            found = true;
            break;
        }
    }
    assert!(found, "a nonce meeting the easiest target");
    // 2.5% of 500,000,000 is 12,500,000; the funds get nothing from the pool.
    let ledger = pool.ledger();
    assert_eq!(ledger.mode, ledger::PoolMode::Independent);
    assert_eq!(ledger.blocks[0].operator, 12_500_000);
    assert_eq!((ledger.blocks[0].dev, ledger.blocks[0].lp), (0, 0));
    assert_eq!(ledger.blocks[0].miners[&miner], 487_500_000);
    *fake.height.lock().unwrap() = 1 + params.coinbase_maturity;
    pool.settle().unwrap();
    let plan = pool.payout_plan(1);
    assert_eq!(
        plan.operator,
        Some(ledger::PayoutOutput {
            to: LockHash([8; 32]),
            amount: 12_500_000
        })
    );
    assert_eq!((plan.dev_fund.amount, plan.lp_fund.amount), (0, 0));
    assert_eq!(plan.total, 500_000_000);
    let stats = pool.stats_json(Terms {
        threshold: ledger::DEFAULT_THRESHOLD,
        stratum_port: port,
        sha256d_port: None,
        scrypt_port: None,
    });
    assert_eq!(stats["fee_bp"], 250);
    assert_eq!(stats["official"], false);
    assert_eq!(stats["mode"], "independent");
    assert_eq!(stats["name"], "Example pool");
    assert_eq!(stats["notice"], notice);

    // Its ledger file (a copy: the serving thread keeps the pool and its
    // lock) refuses to be the official pool's.
    let copy = dir.path().join("copy.json");
    std::fs::copy(&path, &copy).unwrap();
    cfg.ledger_path = Some(copy);
    let mut official = cfg.clone();
    official.independent = None;
    let refused = Pool::new(official, fake.clone()).err().unwrap();
    assert!(refused.contains("never switches mode"), "{refused}");
    assert!(Pool::new(cfg, fake).is_ok());
}

/// The running pool holds its ledger's lock, so `kstd-pool plan` and
/// `paid` can't change the file under it (the pool would save over them).
#[test]
fn a_running_pool_holds_its_ledger() {
    let params = Network::Regtest.params();
    let dir = std::env::temp_dir().join(format!("kstd-pool-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ledger.json");
    let fake = Arc::new(Fake {
        submitted: Mutex::new(Vec::new()),
        height: Mutex::new(1),
    });
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: [(multi::SHA256D, 1u64)].into_iter().collect(),
        asic_lanes: Default::default(),
        window_factor: 2,
        max_connections: 4,
        ledger_path: Some(path.clone()),
        name: None,
        independent: None,
    };
    let pool = Pool::new(cfg.clone(), fake.clone()).unwrap();
    assert!(ledger::lock_file(&path).is_err());
    assert!(Pool::new(cfg, fake).is_err(), "a second pool on one ledger");
    drop(pool);
    drop(ledger::lock_file(&path).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A chain whose tip can move, and whose node can refuse templates (as it
/// does while waiting for stake votes on a new tip).
struct Moving {
    tip: Mutex<u8>,
    refusing: Mutex<Option<String>>,
    submitted: Mutex<Vec<Block>>,
}

impl PoolChain for Moving {
    fn tip(&self) -> Result<(Hash256, u64), String> {
        let tip = *self.tip.lock().unwrap();
        Ok((Hash256([tip; 32]), u64::from(tip)))
    }
    fn template(&self, _: &str, algo: u8) -> Result<(Block, u64), String> {
        if let Some(why) = self.refusing.lock().unwrap().clone() {
            return Err(why);
        }
        let tip = *self.tip.lock().unwrap();
        let params = Network::Regtest.params();
        let mut block = params.genesis_block();
        block.header.prev_hash = Hash256([tip; 32]);
        block.header.algo = algo;
        block.header.bits = params.pow_limits[usize::from(algo)];
        block.txs[0].outputs = vec![TxOut::pay(Amount::from_units(500_000_000), POOL)];
        Ok((block, u64::from(tip) + 1))
    }
    fn submit(&self, block: &Block) -> Result<(), String> {
        self.submitted.lock().unwrap().push(block.clone());
        Ok(())
    }
    fn hash_at(&self, _: u64) -> Result<Option<Hash256>, String> {
        Ok(None)
    }
    fn voided(&self, _: &Hash256) -> Result<bool, String> {
        Ok(false)
    }
}

/// 2026-11-28: the tip moved and the node gave no template for an hour
/// (waiting for stake votes); the GPUs kept hashing the old job, and every
/// block they found was refused, yet recorded as found. Now the old job is
/// retired: its shares are stale, nothing reaches the node or the ledger.
#[test]
fn a_new_tip_without_a_template_retires_the_old_job() {
    let params = Network::Regtest.params();
    let chain = Arc::new(Moving {
        tip: Mutex::new(1),
        refusing: Mutex::new(None),
        submitted: Mutex::new(Vec::new()),
    });
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: [(multi::SHA256D, 1u64)].into_iter().collect(),
        asic_lanes: Default::default(),
        window_factor: 2,
        max_connections: 4,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(cfg, chain.clone()).unwrap();
    assert_eq!(pool.refresh_jobs().len(), 1);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = Arc::clone(&pool);
    std::thread::spawn(move || serving.serve(listener));

    let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut send = |v: Value| {
        writer.write_all(format!("{v}\n").as_bytes()).unwrap();
    };
    send(json!({"id":1,"method":"mining.subscribe","params":["test/1","sha256d"]}));
    let subscribed = line(&mut reader);
    let prefix =
        u64::from_str_radix(subscribed["result"]["nonce_prefix"].as_str().unwrap(), 16).unwrap();
    let base = prefix << 48;
    let job = line(&mut reader)["params"]["job"]
        .as_str()
        .unwrap()
        .to_string();
    let key = SecretKey::from_bytes(&[21; 32]).unwrap();
    let miner = SpendCondition::single(key.public_key()).lock_hash();
    send(
        json!({"id":2,"method":"mining.authorize","params":[address::encode(params.hrp, &miner.0).unwrap(),"rig"]}),
    );
    assert_eq!(line(&mut reader)["result"], true);

    // The tip moves; the node won't give a template for it yet.
    *chain.tip.lock().unwrap() = 2;
    *chain.refusing.lock().unwrap() =
        Some("waiting for stake votes on the latest block (0 of 3 so far)".into());
    assert!(pool.refresh_jobs().is_empty());

    // Every share on the old job is now stale: none is taken as a block.
    // (About half of all nonces meet regtest's target, so before the fix
    // one of these 20 was a block, sent to the node and recorded.)
    for nonce in (base + 1)..(base + 21) {
        send(json!({"id":3,"method":"mining.submit","params":[job, format!("{nonce:016x}")]}));
        assert_eq!(line(&mut reader)["error"][0], 21);
    }
    assert!(chain.submitted.lock().unwrap().is_empty());
    assert!(pool.ledger().blocks.is_empty());

    // The votes arrive: a job on the new tip goes out.
    *chain.refusing.lock().unwrap() = None;
    let jobs = pool.refresh_jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].block.header.prev_hash, Hash256([2; 32]));
}
