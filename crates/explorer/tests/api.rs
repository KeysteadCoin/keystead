//! The public API end to end against a fake node: every endpoint's shape,
//! and every refusal made before the node is asked.

use std::io::{Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use keystead_common::{address, Amount, Encode, Hash256};
use keystead_consensus::block::PowProof;
use keystead_consensus::pow::block_work;
use keystead_consensus::{
    Block, BlockHeader, LockHash, Network, OutPoint, SpendCondition, Tx, TxIn, TxOut, Witness,
};
use keystead_explorer::api::Api;
use keystead_explorer::backend::{Backend, BackendError};
use keystead_explorer::http::{Config, Request, Response, Server, HEAD_DEADLINE};
use keystead_explorer::pools;
use primitive_types::U256;
use serde_json::{json, Value};

const TIP: u64 = 300;
const SPACING: u64 = 60;
/// Every block at its lane's easiest testnet target.
fn bits_at(height: u64) -> String {
    format!(
        "{:08x}",
        Network::Testnet.params().pow_limits[algo_at(height) as usize]
    )
}
const SECRET: &str = "rpc-secret-detail /var/lib/keystead token=abc";

/// Who each fake block's coinbase pays, besides the two funds.
const FINDER: [u8; 32] = [9; 32];
/// Every fake block's parent hash (blocks aren't chained: only shown).
const PARENT: Hash256 = Hash256([0x77; 32]);

fn tx_count(height: u64) -> u64 {
    if height == 7 {
        300
    } else {
        1 + height % 3
    }
}

/// The fake chain's block at `height`: a coinbase paying 990 base units
/// to [`FINDER`] and 5 to each fund, then `tx_count - 1` payments of
/// `100 × i` units.
fn make_block(height: u64) -> Block {
    let params = Network::Testnet.params();
    let coinbase = Tx {
        version: 2,
        inputs: Vec::new(),
        outputs: vec![
            TxOut::pay(Amount::from_units(990), LockHash(FINDER)),
            TxOut::pay(Amount::from_units(5), LockHash(params.dev_fund_lock.0)),
            TxOut::pay(Amount::from_units(5), LockHash(params.lp_lock.0)),
        ],
        lock_time: height as u32,
        extensions: Vec::new(),
    };
    let mut txs = vec![coinbase];
    for i in 1..tx_count(height) {
        txs.push(Tx {
            version: 2,
            inputs: vec![TxIn {
                prevout: OutPoint {
                    txid: Hash256([1; 32]),
                    vout: i as u32,
                },
                witness: Witness::direct(SpendCondition::single([2; 33]), Vec::new()),
            }],
            outputs: vec![TxOut::pay(Amount::from_units(100 * i), LockHash([2; 32]))],
            lock_time: height as u32,
            extensions: Vec::new(),
        });
    }
    Block {
        header: BlockHeader {
            version: 4,
            prev_hash: if height == 0 { Hash256::ZERO } else { PARENT },
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            time: 1_000 + height * SPACING,
            bits: u32::from_str_radix(&bits_at(height), 16).unwrap(),
            algo: algo_at(height) as u8,
            nonce: height,
            extra: Hash256::ZERO,
        },
        pow_proof: PowProof::default(),
        txs,
        votes: Vec::new(),
        extensions: Vec::new(),
        attestations: Vec::new(),
        evidence: Vec::new(),
    }
}

/// Each fake block's hash, by height.
fn hashes() -> &'static Vec<String> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| (0..=TIP).map(|h| make_block(h).id().to_string()).collect())
}

fn hash_of(height: u64) -> String {
    hashes()[height as usize].clone()
}

fn txid_at(height: u64, i: usize) -> String {
    make_block(height).txs[i].txid().to_string()
}

/// A mempool transaction's id.
fn waiting_txid() -> String {
    "ee".repeat(32)
}

/// A block hash the fake knows off the active chain.
fn stale_hash() -> String {
    "dd".repeat(32)
}

fn algo_at(height: u64) -> u64 {
    if height == 0 {
        0
    } else {
        height % 4
    }
}

/// How the fake answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Unreachable,
    /// Every call refused with a message that must never be shown.
    Refusing,
}

struct Fake {
    calls: Mutex<Vec<String>>,
    mode: Mutex<Mode>,
    voting: AtomicBool,
    stats: Mutex<Option<Value>>,
}

impl Fake {
    fn new() -> Arc<Fake> {
        Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            mode: Mutex::new(Mode::Normal),
            voting: AtomicBool::new(false),
            stats: Mutex::new(Some(pool_stats())),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn summary(height: u64) -> Value {
        json!({
            "height": height,
            "hash": hash_of(height),
            "time": 1_000 + height * SPACING,
            "bits": bits_at(height),
            "algo": algo_at(height),
            "tx_count": tx_count(height),
            "votes": 0,
        })
    }
}

fn pool_stats() -> Value {
    json!({
        "network": "testnet",
        "fee_bp": 100,
        "min_payout": 1_000_000_000u64,
        "miners": 3,
        "recent_blocks": {"found": 2, "of": 100},
        "blocks_last_day": {"found": 12, "of": 1440},
        "last_block_secs": 1_795_061_000u64,
        "lanes": [{"algo": "randomx", "hashes_per_second": 5_000, "workers": 2}],
    })
}

impl Backend for Fake {
    fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        self.calls.lock().unwrap().push(method.to_string());
        match *self.mode.lock().unwrap() {
            Mode::Normal => {}
            Mode::Unreachable => return Err(BackendError::Unavailable),
            Mode::Refusing => {
                return Err(BackendError::Rpc {
                    code: -1,
                    message: SECRET.into(),
                })
            }
        }
        let p = params.as_array().cloned().unwrap_or_default();
        Ok(match method {
            "getblockchaininfo" => json!({
                "network": "testnet",
                "height": TIP,
                "best_block_hash": hash_of(TIP),
                "minted_units": 2_157_950_000_000u64,
                "staking_reserve_units": 12_345_678_900u64,
                "max_supply_units": 2_100_000_000_000_000u64,
                "final_height": 280,
            }),
            "getblockcount" => json!(TIP),
            "getstakeinfo" => json!({
                "voting_active": self.voting.load(Ordering::SeqCst),
                "stakes": 12,
                "staked_units": 620_000_000_000u64,
                "eligible_stakes": 9,
                "eligible_units": 500_000_000_000u64,
                "staking_apr_basis_points": 1_240,
                "min_voting_stakes": 16,
                "first_voting_height": 2_016,
            }),
            "getfundinfo" => {
                let params = Network::Testnet.params();
                let fund = |lock: &LockHash, units: u64| {
                    json!({
                        "address": address::encode("tkstd", &lock.0).unwrap(),
                        "total_units": units,
                        "spendable_units": units / 2,
                        "staked_units": 0,
                        "unlocking_units": 0,
                        "coins": 3,
                    })
                };
                json!({
                    "dev_fund": fund(&params.dev_fund_lock, 7_000_000_000),
                    "liquidity_pool": fund(&params.lp_lock, 7_100_000_000),
                })
            }
            "getblocksummaries" => {
                let from = p[0].as_u64().unwrap();
                let count = p[1].as_u64().unwrap();
                assert!((1..=200).contains(&count), "count {count}");
                let last = (from + count - 1).min(TIP);
                Value::Array((from..=last).map(Fake::summary).collect())
            }
            "getblock" => {
                let hash = p[0].as_str().unwrap();
                if hash == stale_hash() {
                    return Ok(json!({
                        "hash": hash, "height": 5, "in_active_chain": false,
                        "time": 1, "algo": 0, "votes": 0, "txids": [],
                    }));
                }
                let Some(height) = (0..=TIP).find(|h| hash_of(*h) == hash) else {
                    return Err(BackendError::Rpc {
                        code: -1,
                        message: "block not found".into(),
                    });
                };
                let block = make_block(height);
                json!({
                    "hash": hash,
                    "height": height,
                    "in_active_chain": true,
                    "time": block.header.time,
                    "bits": bits_at(height),
                    "algo": block.header.algo,
                    "votes": 0,
                    "txids": block.txs.iter().map(|t| t.txid().to_string()).collect::<Vec<_>>(),
                    "transactions_cancelled": height == 6,
                    "hex": hex::encode(block.to_bytes()),
                })
            }
            "getmempoolentry" => {
                if p[0].as_str() == Some(waiting_txid().as_str()) {
                    json!({
                        "txid": waiting_txid(),
                        "fee_units": 70_000,
                        "outputs": [
                            {"address": address::encode("tkstd", &[2; 32]).unwrap(), "amount_units": 150_000_000},
                            {"address": null, "amount_units": 0},
                        ],
                    })
                } else {
                    Value::Null
                }
            }
            other => panic!("the API called {other}"),
        })
    }

    fn pool_stats(&self, url: &str) -> Option<Value> {
        self.calls.lock().unwrap().push(format!("stats {url}"));
        self.stats.lock().unwrap().clone()
    }
}

fn config() -> Config {
    Config {
        prefix: "/testnet/v1".into(),
        hrp: "tkstd",
        allow_origin: "https://keysteadcoin.com".into(),
        cache_secs: 5,
        stats_cache_secs: 30,
        not_launched: Some(("/mainnet/v1".into(), "kstd")),
        rate_per_minute: 1_000,
        max_connections: 8,
        behind_cloudflare: false,
    }
}

fn pool_list() -> Vec<pools::Pool> {
    pools::parse(
        r#"{"pools": [
            {"name": "Keystead official pool", "official": true,
             "stratum": {"randomx": "stratum+tcp://pool.keysteadcoin.com:3333"},
             "stats_url": "http://127.0.0.1:3380/stats"},
            {"name": "Community pool", "official": false,
             "stratum": {"kawpow": "stratum+tcp://pool.example.org:4444"}}
        ]}"#,
    )
    .unwrap()
}

fn server_with(fake: &Arc<Fake>, cfg: Config) -> Arc<Server> {
    let api = Api::new(fake.clone(), Network::Testnet.params(), pool_list());
    Server::new(api, cfg)
}

fn server(fake: &Arc<Fake>) -> Arc<Server> {
    server_with(fake, config())
}

fn local() -> IpAddr {
    "127.0.0.1".parse().unwrap()
}

fn get(server: &Server, target: &str) -> Response {
    request(server, "GET", target, local(), Instant::now())
}

fn request(server: &Server, method: &str, target: &str, peer: IpAddr, now: Instant) -> Response {
    let req = Request {
        method: method.into(),
        target: target.into(),
        ..Request::default()
    };
    server.handle(&req, peer, now)
}

fn body(r: &Response) -> Value {
    serde_json::from_slice(&r.body).unwrap_or_else(|_| panic!("not JSON: {:?}", r.body))
}

fn ok(server: &Server, target: &str) -> Value {
    let r = get(server, target);
    assert_eq!(
        r.status,
        200,
        "{target}: {}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(
        r.header("Content-Type"),
        Some("application/json; charset=utf-8")
    );
    body(&r)
}

#[test]
fn summary_has_the_contract_shape() {
    let fake = Fake::new();
    let s = ok(&server(&fake), "/testnet/v1/summary");
    assert_eq!(s["height"], TIP);
    assert_eq!(s["time"], 1_000 + TIP * SPACING);
    assert_eq!(s["finalized_height"], 280);
    assert_eq!(s["supply"], "21579.5");
    // Before staking starts: no earning figures, but the stake locked so
    // far and how many stakes there are.
    assert!(
        s.get("staked").is_none() && s.get("apr_bp").is_none(),
        "{s}"
    );
    assert_eq!(s["total_staked"], "6200");
    assert_eq!(s["stake_count"], 12);
    assert_eq!(s["validator_count"], 9);
    let lanes = s["lanes"].as_array().unwrap();
    let names: Vec<&str> = lanes.iter().map(|l| l["algo"].as_str().unwrap()).collect();
    assert_eq!(names, ["sha256d", "scrypt", "randomx", "kawpow"]);
    for lane in lanes {
        // Strings, never JSON numbers.
        assert!(lane["hashrate_hps"].is_string(), "{lane}");
        assert!(lane["difficulty"].is_string(), "{lane}");
        // A lane in four: 25 of the last 100.
        assert_eq!(lane["share_bp"], 2_500, "{lane}");
        // Every block at the easiest target.
        assert_eq!(lane["difficulty"], "1");
    }
    // Each lane's blocks are 4 chain blocks (240 s) apart.
    let expected = block_work(0x1f00_ffff) * U256::from(60u64) / U256::from(60 * 4 * SPACING);
    assert_eq!(lanes[2]["hashrate_hps"], expected.to_string());
    // 301 blocks walked in calls of at most 200 (the fake checks the cap).
    let walked = fake.calls();
    assert_eq!(
        walked.iter().filter(|c| *c == "getblocksummaries").count(),
        2
    );

    // Once voting is in force, staked and the APR appear.
    fake.voting.store(true, Ordering::SeqCst);
    let s = ok(&server(&fake), "/testnet/v1/summary");
    assert_eq!(s["staked"], "6200");
    assert_eq!(s["apr_bp"], 1_240);
}

#[test]
fn blocks_lists_newest_first_within_limits() {
    let fake = Fake::new();
    let server = server(&fake);
    let list = ok(&server, "/testnet/v1/blocks");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), 15);
    assert_eq!(list[0]["height"], TIP);
    assert_eq!(list[14]["height"], TIP - 14);
    assert_eq!(
        list[0],
        json!({
            "height": TIP, "hash": hash_of(TIP), "algo": "sha256d",
            "tx_count": 1, "time": 1_000 + TIP * SPACING,
        })
    );
    assert_eq!(
        ok(&server, "/testnet/v1/blocks?limit=100")
            .as_array()
            .unwrap()
            .len(),
        100
    );
    // Pages back through history: below `before`, newest first.
    let heights = |target: &str| -> Vec<u64> {
        ok(&server, target)
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["height"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(
        heights("/testnet/v1/blocks?before=10&limit=5"),
        [9, 8, 7, 6, 5]
    );
    assert_eq!(heights("/testnet/v1/blocks?limit=5&before=3"), [2, 1, 0]);
    assert_eq!(heights("/testnet/v1/blocks?before=0"), Vec::<u64>::new());
    // Above the tip: from the tip.
    assert_eq!(
        heights("/testnet/v1/blocks?before=9999&limit=2"),
        [TIP, TIP - 1]
    );
    assert_eq!(
        ok(&server, "/testnet/v1/blocks?limit=1")
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let calls = fake.calls().len();
    for bad in [
        "limit=0",
        "limit=101",
        "limit=500",
        "limit=x",
        "before=x",
        "before=1&before=2",
    ] {
        assert_eq!(
            get(&server, &format!("/testnet/v1/blocks?{bad}")).status,
            400
        );
    }
    assert_eq!(
        fake.calls().len(),
        calls,
        "a refused limit reached the node"
    );
}

#[test]
fn a_block_by_height() {
    let fake = Fake::new();
    let server = server(&fake);
    let b = ok(&server, "/testnet/v1/block/5");
    let params = Network::Testnet.params();
    let fund = |lock: &LockHash| address::encode("tkstd", &lock.0).unwrap();
    assert_eq!(
        b,
        json!({
            "kind": "block", "height": 5, "hash": hash_of(5),
            "parent_hash": PARENT.to_string(), "time": 1_300,
            "algo": "scrypt", "difficulty": "1",
            "size": make_block(5).to_bytes().len(),
            "confirmations": TIP + 1 - 5, "final": true, "cancelled": false,
            "votes": 0,
            "reward": "0.00001",
            "miner_outputs": [
                {"address": address::encode("tkstd", &FINDER).unwrap(), "amount": "0.0000099", "role": "payout"},
                {"address": fund(&params.dev_fund_lock), "amount": "0.00000005", "role": "dev_fund"},
                {"address": fund(&params.lp_lock), "amount": "0.00000005", "role": "lp_fund"},
            ],
            "tx_count": 3,
            "txids": [txid_at(5, 0), txid_at(5, 1), txid_at(5, 2)],
            "txs": [
                {"txid": txid_at(5, 0), "kind": "coinbase", "amount": "0.00001", "fee": "0"},
                // Without the index, a payment's fee isn't known.
                {"txid": txid_at(5, 1), "kind": "standard", "amount": "0.000001", "fee": null},
                {"txid": txid_at(5, 2), "kind": "standard", "amount": "0.000002", "fee": null},
            ],
        })
    );
    // A block whose transactions the next block's votes cancelled.
    assert_eq!(ok(&server, "/testnet/v1/block/6")["cancelled"], true);
    // The same block by its hash, in either case.
    assert_eq!(ok(&server, &format!("/testnet/v1/block/{}", hash_of(5))), b);
    assert_eq!(
        ok(
            &server,
            &format!("/testnet/v1/block/{}", hash_of(5).to_uppercase())
        ),
        b
    );
    // A hash that isn't a block, or a block off the active chain: not found.
    assert_eq!(
        get(&server, &format!("/testnet/v1/block/{}", "12".repeat(32))).status,
        404
    );
    assert_eq!(
        get(&server, &format!("/testnet/v1/block/{}", stale_hash())).status,
        404
    );
    // Above the finalized height: not final.
    assert_eq!(ok(&server, "/testnet/v1/block/281")["final"], false);
    assert_eq!(ok(&server, "/testnet/v1/block/280")["final"], true);
    // At most 200 transactions, with the full count.
    let big = ok(&server, "/testnet/v1/block/7");
    assert_eq!(big["tx_count"], 300);
    assert_eq!(big["txids"].as_array().unwrap().len(), 200);
    assert_eq!(big["txs"].as_array().unwrap().len(), 200);
    // Beyond the tip: not found.
    assert_eq!(get(&server, "/testnet/v1/block/301").status, 404);
    assert_eq!(get(&server, "/testnet/v1/block/9999999999").status, 404);
}

#[test]
fn search_finds_blocks_and_waiting_transactions() {
    let fake = Fake::new();
    let server = server(&fake);
    let b = ok(
        &server,
        &format!("/testnet/v1/search/{}", hash_of(9).to_uppercase()),
    );
    assert_eq!(b["kind"], "block");
    assert_eq!(b["height"], 9);
    assert_eq!(b["hash"], hash_of(9));
    assert_eq!(b["final"], true);

    let tx = ok(&server, &format!("/testnet/v1/search/{}", waiting_txid()));
    assert_eq!(
        tx,
        json!({
            "kind": "standard", "txid": waiting_txid(),
            "block_height": null, "block_hash": null, "time": null,
            "confirmations": 0, "final": false,
            "inputs": null, "input_count": null,
            "outputs": [
                {"n": 0, "address": address::encode("tkstd", &[2; 32]).unwrap(), "amount": "1.5"},
                {"n": 1, "address": null, "amount": "0"},
            ],
            "output_count": 2,
            "fee": "0.0007",
            "size": null,
        })
    );
    // /tx answers the same; a block hash is no transaction.
    assert_eq!(
        ok(&server, &format!("/testnet/v1/tx/{}", waiting_txid())),
        tx
    );
    assert_eq!(
        get(&server, &format!("/testnet/v1/tx/{}", hash_of(9))).status,
        404
    );

    // Neither (a mined transaction, on a server without the index: ADR
    // 0110), and a block off the active chain: not found.
    assert_eq!(
        get(&server, &format!("/testnet/v1/search/{}", "12".repeat(32))).status,
        404
    );
    assert_eq!(
        get(&server, &format!("/testnet/v1/search/{}", stale_hash())).status,
        404
    );
}

#[test]
fn stake_totals_and_when_voting_starts() {
    let fake = Fake::new();
    let server = server(&fake);
    assert_eq!(
        ok(&server, "/testnet/v1/stake"),
        json!({
            "total_staked": "6200", "stake_count": 12, "validator_count": 9,
            "eligible_staked": "5000", "voting_active": false, "apr_bp": null,
            "min_voting_stakes": 16, "voting_starts_height": 2_016,
        })
    );
    fake.voting.store(true, Ordering::SeqCst);
    assert_eq!(
        ok(&server_with(&fake, config()), "/testnet/v1/stake")["apr_bp"],
        1_240
    );
}

#[test]
fn funds_come_from_the_networks_parameters_with_emission() {
    let fake = Fake::new();
    let server = server(&fake);
    let params = Network::Testnet.params();
    let f = ok(&server, "/testnet/v1/funds");
    assert_eq!(
        f["dev_fund"],
        json!({
            "address": address::encode("tkstd", &params.dev_fund_lock.0).unwrap(),
            "balance": "70", "spendable": "35",
            // Without the index, what it ever received isn't known.
            "total_received": null,
        })
    );
    assert_eq!(
        f["lp_fund"]["address"],
        address::encode("tkstd", &params.lp_lock.0).unwrap()
    );
    assert_eq!(f["lp_fund"]["balance"], "71");
    let subsidy = keystead_consensus::subsidy::block_subsidy(TIP + 1, params);
    let parts = keystead_consensus::subsidy::subsidy_parts(TIP + 1, params);
    assert_eq!(f["block_subsidy"], subsidy.to_kstd_string());
    assert_eq!(f["block_reward"], parts.pow.to_kstd_string());
    assert_eq!(f["staking_budget"], parts.staking.to_kstd_string());
    assert_eq!(f["fund_share_bp"], 50);
    let interval = params.halving_interval;
    assert_eq!(f["halving_interval"], interval);
    assert_eq!(f["next_halving_height"], interval);
    assert_eq!(f["blocks_to_halving"], interval - TIP);
    assert_eq!(f["issued"], "21579.5");
    assert_eq!(f["max"], "21000000");
    // 21,579.5 of 21,000,000.
    assert_eq!(f["issued_pct"], "0.1027");
    // The reserve, as /supply gives it.
    assert_eq!(f["staking_reserve"], "123.456789");
}

#[test]
fn funds_the_node_names_differently_are_refused() {
    // A node on other parameters (another network's funds): the API won't
    // show its balances under this network's addresses.
    struct Other(Arc<Fake>);
    impl Backend for Other {
        fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError> {
            let mut got = self.0.rpc(method, params)?;
            if method == "getfundinfo" {
                got["dev_fund"]["address"] = json!(address::encode("tkstd", &[3; 32]).unwrap());
            }
            Ok(got)
        }
        fn pool_stats(&self, url: &str) -> Option<Value> {
            self.0.pool_stats(url)
        }
    }
    let api = Api::new(
        Arc::new(Other(Fake::new())),
        Network::Testnet.params(),
        Vec::new(),
    );
    let server = Server::new(api, config());
    assert_eq!(get(&server, "/testnet/v1/funds").status, 503);
}

#[test]
fn addresses_are_checked_then_not_found() {
    let fake = Fake::new();
    let server = server(&fake);
    let good = address::encode("tkstd", &[9; 32]).unwrap();
    assert_eq!(
        get(&server, &format!("/testnet/v1/address/{good}")).status,
        404
    );
    let mainnet = address::encode("kstd", &[9; 32]).unwrap();
    assert_eq!(
        get(&server, &format!("/testnet/v1/address/{mainnet}")).status,
        400
    );
    assert_eq!(get(&server, "/testnet/v1/address/tkstd1nope").status, 400);
    // Without the index, the node is never asked (ADR 0110).
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn pools_come_from_the_config_and_their_stats() {
    let fake = Fake::new();
    let list = ok(&server(&fake), "/testnet/v1/pools");
    assert_eq!(
        list,
        json!([
            {
                "name": "Keystead official pool", "official": true, "fee_bp": 100,
                "min_payout": "10", "miners": 3, "blocks_24h": 12,
                "last_block_secs": 1_795_061_000u64,
                "hashrate": {"randomx": "5000"}, "workers": {"randomx": 2},
                "stratum": {"randomx": "stratum+tcp://pool.keysteadcoin.com:3333"},
            },
            {
                "name": "Community pool", "official": false, "fee_bp": null,
                "min_payout": null, "miners": null, "blocks_24h": null,
                "last_block_secs": null, "hashrate": null, "workers": null,
                "stratum": {"kawpow": "stratum+tcp://pool.example.org:4444"},
            },
        ])
    );
    // Only the configured stats URL was read, and the node not at all.
    assert_eq!(fake.calls(), ["stats http://127.0.0.1:3380/stats"]);

    // Stats that can't be read: still listed, with nulls.
    let fake2 = Fake::new();
    *fake2.stats.lock().unwrap() = None;
    let list = ok(&server(&fake2), "/testnet/v1/pools");
    assert_eq!(list[0]["name"], "Keystead official pool");
    assert_eq!(list[0]["miners"], Value::Null);
}

#[test]
fn supply_and_its_plain_total() {
    let fake = Fake::new();
    let server = server(&fake);
    let supply = ok(&server, "/testnet/v1/supply");
    let mut figures = supply.clone();
    let definitions = figures
        .as_object_mut()
        .unwrap()
        .remove("definitions")
        .unwrap();
    assert_eq!(
        figures,
        json!({
            "height": TIP, "total": "21579.5", "max": "21000000",
            "staking_reserve": "123.456789",
            // Issued less the two funds' 70 and 71 KSTD (ADR 0125).
            "circulating": "21438.5", "dev_fund": "70", "lp_fund": "71",
            "circulating_rule": "total_less_funds",
        })
    );
    // Every figure says what it means.
    for key in [
        "max",
        "total",
        "circulating",
        "staking_reserve",
        "dev_fund",
        "lp_fund",
    ] {
        assert!(
            definitions[key].as_str().is_some_and(|d| d.len() > 20),
            "{key}"
        );
    }
    assert!(definitions["staking_reserve"]
        .as_str()
        .unwrap()
        .contains("Unissued"));
    let r = get(&server, "/testnet/v1/supply/total");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Content-Type"), Some("text/plain; charset=utf-8"));
    assert_eq!(r.body, b"21579.5");
    // The same figure as /summary's supply.
    assert_eq!(ok(&server, "/testnet/v1/summary")["supply"], "21579.5");
    let r = get(&server, "/testnet/v1/supply/circulating");
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Content-Type"), Some("text/plain; charset=utf-8"));
    assert_eq!(r.body, b"21438.5");
}

#[test]
fn hostile_paths_never_reach_the_node() {
    let fake = Fake::new();
    let server = server(&fake);
    let long = format!("/testnet/v1/block/{}", "9".repeat(300));
    for (target, status) in [
        (long.as_str(), 400),
        ("/testnet/v1/../v1/summary", 400),
        ("/testnet/v1/%2e%2e/summary", 400),
        ("/testnet/v1/%2E%2E/summary", 400),
        ("/testnet/v1//summary", 400),
        ("/testnet/v1/summary\u{1}", 400),
        ("/testnet/v1/block/12345678901", 400),
        ("/testnet/v1/block/-1", 400),
        ("/testnet/v1/search/abc", 400),
        ("/testnet/v1/search/../../etc/passwd", 400),
        ("/testnet/v1/summary?x=1", 400),
        ("/mainnet/v1/summary", 404),
        ("/testnet/v1/nothing", 404),
        ("/", 404),
        ("*", 400),
        ("http://evil/testnet/v1/summary", 400),
    ] {
        let r = get(&server, target);
        assert_eq!(r.status, status, "{target:?}");
        assert_eq!(
            r.header("Access-Control-Allow-Origin"),
            Some("https://keysteadcoin.com")
        );
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn only_get_is_served_and_preflight_is_answered() {
    let fake = Fake::new();
    let server = server(&fake);
    for method in [
        "POST", "PUT", "DELETE", "HEAD", "PATCH", "TRACE", "CONNECT", "get",
    ] {
        let r = request(
            &server,
            method,
            "/testnet/v1/summary",
            local(),
            Instant::now(),
        );
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("Allow"), Some("GET, OPTIONS"));
    }
    let r = request(
        &server,
        "OPTIONS",
        "/testnet/v1/summary",
        local(),
        Instant::now(),
    );
    assert_eq!(r.status, 204);
    assert!(r.body.is_empty());
    assert_eq!(r.header("Access-Control-Allow-Methods"), Some("GET"));
    assert_eq!(
        r.header("Access-Control-Allow-Origin"),
        Some("https://keysteadcoin.com")
    );
    // A GET announcing a body is refused unread.
    let req = Request {
        method: "GET".into(),
        target: "/testnet/v1/summary".into(),
        has_body: true,
        ..Request::default()
    };
    assert_eq!(server.handle(&req, local(), Instant::now()).status, 400);
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn every_answer_carries_the_headers() {
    let fake = Fake::new();
    let mut cfg = config();
    cfg.allow_origin = "https://example.org".into();
    cfg.cache_secs = 7;
    let server = server_with(&fake, cfg);
    for target in [
        "/testnet/v1/summary",
        "/testnet/v1/supply/total",
        "/testnet/v1/nothing",
        "/testnet/v1/block/x",
    ] {
        let r = get(&server, target);
        assert_eq!(
            r.header("Access-Control-Allow-Origin"),
            Some("https://example.org")
        );
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
        let cache = r.header("Cache-Control").unwrap();
        // The listing figures keep the stats time (30 here).
        let max_age = if target.ends_with("/total") { 30 } else { 7 };
        if matches!(r.status, 200 | 404) {
            assert_eq!(cache, format!("public, max-age={max_age}"), "{target}");
        } else {
            assert_eq!(cache, "no-store");
        }
    }
}

#[test]
fn a_repeat_inside_the_cache_window_does_not_ask_the_node() {
    let fake = Fake::new();
    let server = server(&fake);
    let now = Instant::now();
    let first = request(&server, "GET", "/testnet/v1/blocks", local(), now);
    let asked = fake.calls().len();
    assert!(asked > 0);
    // The same route, spelled the other way, a moment later.
    let again = request(
        &server,
        "GET",
        "/testnet/v1/blocks?limit=15",
        local(),
        now + Duration::from_secs(4),
    );
    assert_eq!(again, first);
    assert_eq!(fake.calls().len(), asked);
    // Past the window: asked again.
    request(
        &server,
        "GET",
        "/testnet/v1/blocks",
        local(),
        now + Duration::from_secs(6),
    );
    assert!(fake.calls().len() > asked);
}

#[test]
fn the_rate_limit_applies_per_client() {
    let fake = Fake::new();
    let mut cfg = config();
    cfg.rate_per_minute = 5;
    let server = server_with(&fake, cfg);
    let now = Instant::now();
    let a: IpAddr = "192.0.2.10".parse().unwrap();
    let statuses: Vec<u16> = (0..7)
        .map(|_| request(&server, "GET", "/testnet/v1/supply", a, now).status)
        .collect();
    assert_eq!(statuses, [200, 200, 200, 200, 200, 429, 429]);
    let refused = request(&server, "GET", "/testnet/v1/supply", a, now);
    assert_eq!(refused.header("Retry-After"), Some("60"));
    // Someone else is still served.
    let b: IpAddr = "192.0.2.11".parse().unwrap();
    assert_eq!(
        request(&server, "GET", "/testnet/v1/supply", b, now).status,
        200
    );
    // And the first again after a while.
    assert_eq!(
        request(
            &server,
            "GET",
            "/testnet/v1/supply",
            a,
            now + Duration::from_secs(13)
        )
        .status,
        200
    );
}

fn with_cf(server: &Server, peer: IpAddr, cf: &str) -> u16 {
    let req = Request {
        method: "GET".into(),
        target: "/testnet/v1/supply".into(),
        cf_connecting_ip: Some(cf.into()),
        has_body: false,
    };
    server.handle(&req, peer, Instant::now()).status
}

#[test]
fn cf_connecting_ip_counts_only_from_loopback_with_the_flag() {
    let mut cfg = config();
    cfg.rate_per_minute = 2;
    cfg.behind_cloudflare = true;
    let fake = Fake::new();
    let server = server_with(&fake, cfg.clone());
    // Through the local tunnel: each visitor has its own allowance.
    for visitor in ["198.51.100.1", "198.51.100.2", "2001:db8::5"] {
        assert_eq!(with_cf(&server, local(), visitor), 200);
        assert_eq!(with_cf(&server, local(), visitor), 200);
        assert_eq!(with_cf(&server, local(), visitor), 429, "{visitor}");
    }
    // A header that isn't an address is refused.
    assert_eq!(with_cf(&server, local(), "not-an-ip"), 400);
    assert_eq!(
        with_cf(&server, "::1".parse().unwrap(), "1.2.3.4, 5.6.7.8"),
        400
    );
    // From a remote peer the header is ignored: one allowance for the peer.
    let remote: IpAddr = "203.0.113.9".parse().unwrap();
    assert_eq!(with_cf(&server, remote, "198.51.100.50"), 200);
    assert_eq!(with_cf(&server, remote, "198.51.100.51"), 200);
    assert_eq!(with_cf(&server, remote, "198.51.100.52"), 429);

    // Without the flag, loopback's header is ignored too.
    cfg.behind_cloudflare = false;
    let server = server_with(&Fake::new(), cfg);
    assert_eq!(with_cf(&server, local(), "198.51.100.1"), 200);
    assert_eq!(with_cf(&server, local(), "198.51.100.2"), 200);
    assert_eq!(with_cf(&server, local(), "198.51.100.3"), 429);
    assert_eq!(with_cf(&server, local(), "not-an-ip"), 429);
}

#[test]
fn a_node_failure_is_503_without_details_and_not_cached() {
    for mode in [Mode::Unreachable, Mode::Refusing] {
        let fake = Fake::new();
        *fake.mode.lock().unwrap() = mode;
        let server = server(&fake);
        for target in [
            "/testnet/v1/summary",
            "/testnet/v1/blocks",
            "/testnet/v1/block/3",
            "/testnet/v1/supply",
            "/testnet/v1/supply/total",
            "/testnet/v1/supply/circulating",
            "/testnet/v1/stats",
            "/testnet/api/getblockcount",
            "/testnet/api/blocks/tip/height",
            "/testnet/api/blocks/tip/hash",
            "/testnet/api/getdifficulty",
            "/testnet/api/getdifficulty?algo=scrypt",
            "/testnet/api/getnetworkhashps",
            "/testnet/api/getnetworkhashps?algo=kawpow",
            "/testnet/ext/getmoneysupply",
            "/testnet/v1/stake",
            "/testnet/v1/funds",
            &format!("/testnet/v1/search/{}", "ab".repeat(32)),
            &format!("/testnet/v1/tx/{}", "ab".repeat(32)),
            &format!("/testnet/v1/block/{}", "ab".repeat(32)),
        ] {
            let r = get(&server, target);
            assert_eq!(r.status, 503, "{target}");
            assert_eq!(body(&r), json!({"error": "node unavailable"}));
            assert_eq!(r.header("Cache-Control"), Some("no-store"));
            let text = String::from_utf8_lossy(&r.body);
            assert!(
                !text.contains("secret") && !text.contains("token"),
                "{text}"
            );
        }
        // Back: answered at once, nothing kept from the failure.
        *fake.mode.lock().unwrap() = Mode::Normal;
        assert_eq!(get(&server, "/testnet/v1/supply").status, 200);
    }
}

/// One request over TCP: the status line, the headers and the body.
fn http(port: u16, raw: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    // A connection closed at once may refuse the write: its reply is empty.
    let _ = s.write_all(raw.as_bytes());
    let mut reply = String::new();
    let _ = s.read_to_string(&mut reply);
    reply
}

/// Waits until `server` is serving exactly `n` connections: a reply can
/// reach the client a moment before the server's thread gives its place
/// back, and under load that moment is long. Fails after 10 seconds.
fn wait_for_connections(server: &Server, n: usize) {
    let until = Instant::now() + Duration::from_secs(10);
    while server.active_connections() != n {
        assert!(
            Instant::now() < until,
            "still {} connections, waiting for {n}",
            server.active_connections()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn over_tcp_with_a_cap_on_connections() {
    let fake = Fake::new();
    let mut cfg = config();
    cfg.max_connections = 1;
    let server = server_with(&fake, cfg);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = Arc::clone(&server);
    std::thread::spawn(move || serving.serve(listener));

    let reply = http(
        port,
        "GET /testnet/v1/supply/total HTTP/1.1\r\nHost: api\r\n\r\n",
    );
    assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
    assert!(reply.contains("\r\nContent-Type: text/plain; charset=utf-8\r\n"));
    assert!(reply.contains("\r\nAccess-Control-Allow-Origin: https://keysteadcoin.com\r\n"));
    assert!(reply.contains("\r\nCache-Control: public, max-age=30\r\n"));
    assert!(reply.contains("\r\nX-Content-Type-Options: nosniff\r\n"));
    assert!(reply.ends_with("\r\n\r\n21579.5"), "{reply}");

    // A body is refused unread; a garbled head is a 400. Each request
    // waits for the last one's place to be given back (only one exists).
    wait_for_connections(&server, 0);
    let reply = http(
        port,
        "POST /testnet/v1/supply HTTP/1.1\r\nContent-Length: 4\r\n\r\nabcd",
    );
    assert!(reply.starts_with("HTTP/1.1 405"), "{reply}");
    wait_for_connections(&server, 0);
    let reply = http(port, "GARBAGE\r\n\r\n");
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");

    // One silent connection takes the only place: the next is closed at
    // once, without an answer, well before the silent one's head deadline
    // would have let it be served.
    wait_for_connections(&server, 0);
    let silent = TcpStream::connect(("127.0.0.1", port)).unwrap();
    wait_for_connections(&server, 1);
    let started = Instant::now();
    let reply = http(port, "GET /testnet/v1/supply/total HTTP/1.1\r\n\r\n");
    assert!(reply.is_empty(), "{reply}");
    assert!(started.elapsed() < HEAD_DEADLINE, "{:?}", started.elapsed());
    drop(silent);
    // Once it's gone, served again.
    wait_for_connections(&server, 0);
    let reply = http(port, "GET /testnet/v1/supply/total HTTP/1.1\r\n\r\n");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}

/// The network page's node counts (docs/design/network-stats.md): not
/// found until seed files are there; with two seeds' files for the last
/// complete UTC day, merged (a node both saw counts once), totals only,
/// countries under 3 folded into "other".
#[test]
fn network_merges_the_seeds_counts_and_shows_totals_only() {
    use keystead_common::netstats::DayCounts;
    let fake = Fake::new();
    assert_eq!(get(&server(&fake), "/testnet/v1/network").status, 404);

    let dir = tempfile::tempdir().unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let day = now / 86_400 - 1;
    let id = |n: u32| {
        let mut id = [0u8; 16];
        id[..4].copy_from_slice(&n.to_be_bytes());
        id
    };
    let mut seed1 = DayCounts::new(day);
    let mut seed2 = DayCounts::new(day);
    for n in 0..10 {
        seed1.record(&id(n), "US", "0.2.4");
    }
    // Five of seed 1's nodes reached seed 2 too, plus two in New Zealand.
    for n in 5..10 {
        seed2.record(&id(n), "US", "0.2.4");
    }
    for n in 100..102 {
        seed2.record(&id(n), "NZ", "0.2.3");
    }
    for (name, counts) in [("seed1", &seed1), ("seed2", &seed2)] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(
            dir.path().join(name).join(format!("day-{day}.counts")),
            counts.to_bytes(),
        )
        .unwrap();
    }
    // A damaged file from a third seed is left out, not trusted.
    std::fs::create_dir(dir.path().join("seed3")).unwrap();
    std::fs::write(
        dir.path().join("seed3").join(format!("day-{day}.counts")),
        b"junk",
    )
    .unwrap();

    let api = Api::new(fake.clone(), Network::Testnet.params(), pool_list())
        .with_stats(dir.path().to_path_buf());
    let server = Server::new(api, config());
    let n = ok(&server, "/testnet/v1/network");
    assert_eq!(n["nodes"]["seeds"], 2);
    assert_eq!(n["nodes"]["community"], 12, "{n}");
    assert_eq!(n["nodes"]["founder"], 0, "{n}");
    assert_eq!(n["nodes"]["reachable"], 0, "{n}");
    assert_eq!(n["nodes"]["total"], 12, "{n}");
    assert_eq!(
        n["countries"],
        json!([{"code": "US", "count": 10}, {"code": "other", "count": 2}])
    );
    assert_eq!(n["versions"][0]["version"], "0.2.4");
    assert_eq!(n["window_secs"], 86_400);
    assert_eq!(n["day"], keystead_explorer::api::civil_date(day));
    // Totals only: no address-like text anywhere in the answer.
    let text = n.to_string();
    assert!(
        !text.contains("127.0.0.1") && !text.contains("::"),
        "{text}"
    );
}

#[test]
fn days_are_written_as_utc_dates() {
    use keystead_explorer::api::civil_date;
    assert_eq!(civil_date(0), "1970-01-01");
    assert_eq!(civil_date(19_723), "2024-01-01");
    assert_eq!(civil_date(19_782), "2024-02-29");
    assert_eq!(civil_date(20_796), "2026-12-09");
}

fn text(server: &Server, target: &str) -> String {
    let r = get(server, target);
    assert_eq!(
        r.status,
        200,
        "{target}: {}",
        String::from_utf8_lossy(&r.body)
    );
    assert_eq!(
        r.header("Content-Type"),
        Some("text/plain; charset=utf-8"),
        "{target}"
    );
    String::from_utf8(r.body).unwrap()
}

#[test]
fn stats_has_the_listing_figures() {
    let fake = Fake::new();
    let s = ok(&server(&fake), "/testnet/v1/stats");
    assert_eq!(s["network"], "testnet");
    assert_eq!(s["height"], TIP);
    assert_eq!(s["best_block_hash"], hash_of(TIP));
    assert_eq!(s["best_block_time"], 1_000 + TIP * SPACING);
    // 100 blocks a minute apart.
    assert_eq!(s["avg_block_secs"], "60.00");
    assert_eq!(s["avg_block_window"], 100);
    assert_eq!(s["target_block_secs"], 60);
    assert_eq!(s["total_staked"], "6200");
    assert_eq!(s["stake_count"], 12);
    assert_eq!(s["voting_active"], false);
    assert_eq!(s["apr_bp"], Value::Null);
    assert_eq!(s["finalized_height"], 280);
    let lanes = s["lanes"].as_array().unwrap();
    let names: Vec<&str> = lanes.iter().map(|l| l["algo"].as_str().unwrap()).collect();
    assert_eq!(names, ["sha256d", "scrypt", "randomx", "kawpow"]);
    // The same lane figures as /summary's.
    let summary = ok(&server(&fake), "/testnet/v1/summary");
    for (lane, theirs) in lanes.iter().zip(summary["lanes"].as_array().unwrap()) {
        assert!(lane["hashrate_hps"].is_string() && lane["difficulty"].is_string());
        assert_eq!(lane["hashrate_hps"], theirs["hashrate_hps"]);
        assert_eq!(lane["difficulty"], theirs["difficulty"]);
        assert_eq!(lane["share_bp"], theirs["share_bp"]);
    }
    fake.voting.store(true, Ordering::SeqCst);
    let s = ok(&server(&fake), "/testnet/v1/stats");
    assert_eq!(s["voting_active"], true);
    assert_eq!(s["apr_bp"], 1_240);
}

#[test]
fn the_compatibility_aliases_give_bare_figures() {
    let fake = Fake::new();
    let server = server(&fake);
    assert_eq!(text(&server, "/testnet/api/getblockcount"), TIP.to_string());
    assert_eq!(
        text(&server, "/testnet/api/blocks/tip/height"),
        TIP.to_string()
    );
    assert_eq!(text(&server, "/testnet/api/blocks/tip/hash"), hash_of(TIP));
    assert_eq!(text(&server, "/testnet/ext/getmoneysupply"), "21579.5");
    // Per lane: JSON by algorithm without ?algo=, a bare number with it.
    let summary = ok(&server, "/testnet/v1/summary");
    let lanes = summary["lanes"].as_array().unwrap();
    let difficulty = ok(&server, "/testnet/api/getdifficulty");
    let hashps = ok(&server, "/testnet/api/getnetworkhashps");
    assert_eq!(difficulty.as_object().unwrap().len(), 4);
    assert_eq!(hashps.as_object().unwrap().len(), 4);
    for lane in lanes {
        let algo = lane["algo"].as_str().unwrap();
        assert_eq!(difficulty[algo], lane["difficulty"], "{algo}");
        assert_eq!(hashps[algo], lane["hashrate_hps"], "{algo}");
        assert_eq!(
            text(&server, &format!("/testnet/api/getdifficulty?algo={algo}")),
            lane["difficulty"].as_str().unwrap()
        );
        assert_eq!(
            text(
                &server,
                &format!("/testnet/api/getnetworkhashps?algo={algo}")
            ),
            lane["hashrate_hps"].as_str().unwrap()
        );
    }
}

#[test]
fn only_the_listed_aliases_exist_and_their_queries_are_strict() {
    let fake = Fake::new();
    let server = server(&fake);
    for (target, status) in [
        // Formats we can't answer truthfully stay 404.
        ("/testnet/api/getconnectioncount", 404),
        ("/testnet/api/getblockhash", 404),
        ("/testnet/api/getrawtransaction", 404),
        ("/testnet/api/blocks", 404),
        ("/testnet/api/blocks/tip", 404),
        ("/testnet/api/status", 404),
        ("/testnet/api/v2/stats", 404),
        ("/testnet/api/blockchain/info", 404),
        ("/testnet/api/v1/blocks", 404),
        ("/testnet/ext/getsummary", 404),
        ("/testnet/ext/getdistribution", 404),
        ("/api/getblockcount", 404),
        ("/api/blocks/tip/height", 404),
        ("/testnet/v1/api/getblockcount", 404),
        ("/testnet/api/getmoneysupply", 404),
        // Queries: only algo=, once, a known name, and only where taken.
        ("/testnet/api/getdifficulty?algo=sha256", 400),
        ("/testnet/api/getdifficulty?algo=SHA256D", 400),
        ("/testnet/api/getdifficulty?algo=", 400),
        ("/testnet/api/getdifficulty?algo=scrypt&algo=kawpow", 400),
        ("/testnet/api/getdifficulty?x=1", 400),
        ("/testnet/api/getdifficulty?", 400),
        ("/testnet/api/getnetworkhashps?algo=randomx&limit=5", 400),
        ("/testnet/api/getblockcount?algo=scrypt", 400),
        ("/testnet/api/blocks/tip/hash?x=1", 400),
        ("/testnet/ext/getmoneysupply?x=1", 400),
        ("/testnet/v1/stats?x=1", 400),
        ("/testnet/v1/supply/circulating?x=1", 400),
        ("/testnet/api/getdifficulty/", 404),
        ("/testnet/api/getblockcount.json", 400),
    ] {
        assert_eq!(get(&server, target).status, status, "{target}");
    }
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn mainnet_answers_not_launched_yet_without_a_node() {
    let fake = Fake::new();
    let server = server(&fake);
    for target in [
        "/mainnet/v1/stats",
        "/mainnet/v1/supply",
        "/mainnet/v1/summary",
        "/mainnet/v1/blocks?limit=5",
        "/mainnet/api/getdifficulty",
    ] {
        let r = get(&server, target);
        assert_eq!(r.status, 404, "{target}");
        let b = body(&r);
        assert_eq!(b["error"], "not launched", "{target}");
        assert_eq!(b["network"], "mainnet");
        assert!(b["message"].as_str().unwrap().contains("not launched yet"));
    }
    for target in [
        "/mainnet/v1/supply/total",
        "/mainnet/v1/supply/circulating",
        "/mainnet/api/getblockcount",
        "/mainnet/api/blocks/tip/height",
        "/mainnet/api/blocks/tip/hash",
        "/mainnet/ext/getmoneysupply",
        "/mainnet/api/getnetworkhashps?algo=sha256d",
    ] {
        let r = get(&server, target);
        assert_eq!(r.status, 404, "{target}");
        assert_eq!(r.header("Content-Type"), Some("text/plain; charset=utf-8"));
        // Never a number a listing site could take for a figure.
        assert_eq!(r.body, b"mainnet not launched yet", "{target}");
    }
    // Malformed is still malformed, unknown still unknown, and a mainnet
    // address is checked as one.
    assert_eq!(get(&server, "/mainnet/v1/block/abc").status, 400);
    assert_eq!(
        get(&server, "/mainnet/api/getdifficulty?algo=x").status,
        400
    );
    assert_eq!(get(&server, "/mainnet/v1/nothing").status, 404);
    let testnet_addr = address::encode("tkstd", &[7; 32]).unwrap();
    assert_eq!(
        get(&server, &format!("/mainnet/v1/address/{testnet_addr}")).status,
        400
    );
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());

    // A server without the flag doesn't know mainnet at all.
    let mut cfg = config();
    cfg.not_launched = None;
    let plain = server_with(&fake, cfg);
    let r = get(&plain, "/mainnet/v1/stats");
    assert_eq!(r.status, 404);
    assert_eq!(body(&r), json!({"error": "not found"}));
}

#[test]
fn the_listing_figures_are_cached_longer() {
    let fake = Fake::new();
    let server = server(&fake);
    let now = Instant::now();
    for (target, max_age) in [
        ("/testnet/v1/stats", 30),
        ("/testnet/v1/supply", 30),
        ("/testnet/v1/supply/total", 30),
        ("/testnet/v1/supply/circulating", 30),
        ("/testnet/api/getblockcount", 30),
        ("/testnet/api/blocks/tip/hash", 30),
        ("/testnet/api/getdifficulty", 30),
        ("/testnet/api/getnetworkhashps?algo=scrypt", 30),
        ("/testnet/ext/getmoneysupply", 30),
        // The explorer's own pages keep their short time.
        ("/testnet/v1/summary", 5),
        ("/testnet/v1/blocks", 5),
    ] {
        let r = request(&server, "GET", target, local(), now);
        assert_eq!(r.status, 200, "{target}");
        assert_eq!(
            r.header("Cache-Control"),
            Some(format!("public, max-age={max_age}").as_str()),
            "{target}"
        );
        let asked = fake.calls().len();
        // Inside the window: not asked again.
        let later = now + Duration::from_secs(max_age - 1);
        assert_eq!(
            request(&server, "GET", target, local(), later),
            r,
            "{target}"
        );
        assert_eq!(fake.calls().len(), asked, "{target}");
        // Past it: asked again.
        let past = now + Duration::from_secs(max_age + 1);
        request(&server, "GET", target, local(), past);
        assert!(fake.calls().len() > asked, "{target}");
    }
    let r = get(&server, "/mainnet/v1/stats");
    assert_eq!(r.header("Cache-Control"), Some("public, max-age=30"));
}

#[test]
fn the_rate_limit_covers_the_new_routes_and_mainnet() {
    let fake = Fake::new();
    let mut cfg = config();
    cfg.rate_per_minute = 3;
    let server = server_with(&fake, cfg);
    let now = Instant::now();
    let a: IpAddr = "198.51.100.7".parse().unwrap();
    let targets = [
        "/testnet/v1/stats",
        "/testnet/api/getblockcount",
        "/mainnet/v1/supply/circulating",
        "/testnet/v1/supply/circulating",
        "/testnet/ext/getmoneysupply",
    ];
    let statuses: Vec<u16> = targets
        .iter()
        .map(|t| request(&server, "GET", t, a, now).status)
        .collect();
    assert_eq!(statuses, [200, 200, 404, 429, 429]);
    // A 429 says when to come back, and is never cached.
    let r = request(&server, "GET", "/testnet/v1/stats", a, now);
    assert_eq!(r.status, 429);
    assert_eq!(r.header("Retry-After"), Some("60"));
    assert_eq!(r.header("Cache-Control"), Some("no-store"));
}

#[test]
fn funds_holding_more_than_was_issued_are_refused() {
    // The fake's funds hold 141 KSTD; a node claiming fewer coins issued
    // than that is wrong, and circulating can't be computed.
    struct Tiny(Arc<Fake>);
    impl Backend for Tiny {
        fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError> {
            let mut v = self.0.rpc(method, params)?;
            if method == "getblockchaininfo" {
                v["minted_units"] = json!(100);
            }
            Ok(v)
        }
        fn pool_stats(&self, url: &str) -> Option<Value> {
            self.0.pool_stats(url)
        }
    }
    let fake = Fake::new();
    let api = Api::new(
        Arc::new(Tiny(fake.clone())),
        Network::Testnet.params(),
        pool_list(),
    );
    let server = Server::new(api, config());
    for target in ["/testnet/v1/supply", "/testnet/v1/supply/circulating"] {
        assert_eq!(get(&server, target).status, 503, "{target}");
    }
    // The issued total alone is still given.
    assert_eq!(text(&server, "/testnet/v1/supply/total"), "0.000001");
}
