//! The ASIC lanes on mainnet's rules with a standalone parent (owner,
//! 2026-12-20: KSTD-only payouts on SHA-256 and Scrypt at launch, no BTC
//! or LTC node). A `kstd-node` on mainnet's parameters (only the genesis
//! time moved to yesterday, so blocks made now are valid), the pool in
//! official mode, and a machine on each lane speaking stratum as firmware
//! does (`common::Machine`, written without the pool's `parent` module).
//!
//! What a regtest run can't show, shown here at mainnet's real limits and
//! starting bits: the pool starts on mainnet with both lanes; each job is a
//! standalone parent (the coinbase alone, the standalone version and bits,
//! KSTD's previous block, the commitment once, KSTD's height); the starting
//! difficulty reaches the machine in its lane's units; a share short of it
//! is refused; the KSTD block each lane works on is at mainnet's starting
//! bits; and the stats say no parent coin. Finding a block isn't tried:
//! mainnet's easiest share is about 2^32 hashes, its blocks far more. The
//! regtest run (`tests/asic.rs`) has the node accept pool-built blocks
//! through the same code, and `parent.rs` checks the proofs at mainnet's
//! targets.

use std::net::TcpListener;
use std::sync::Arc;

use keystead_common::address;
use keystead_consensus::auxpow::MERGED_MINING_MARKER;
use keystead_consensus::multi::{SCRYPT, SHA256D};
use keystead_consensus::{LockHash, Network, Params};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_pool::asic_protocol::Difficulty;
use keystead_pool::chain::{PoolChain, RpcChain};
use keystead_pool::parent::{STANDALONE_BITS, STANDALONE_VERSION};
use keystead_pool::server::{AsicLane, Config, Pool, Terms};
use serde_json::json;

mod common;
use common::Machine;

const POOL: LockHash = LockHash([7; 32]);
const MINER: LockHash = LockHash([9; 32]);
/// The official pool's starting difficulty on both lanes (the testnet
/// pool's flag value): 65,536 in each lane's own units.
const START: u64 = 65_536;

/// drand quicknet's round 1000, as published.
const QUICKNET_ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";

/// Mainnet's parameters with the genesis time a day back: the limits,
/// starting bits, hold, address prefix and chain ID are mainnet's own. The
/// launch beacon (ADR 0126) is a past quicknet round, since mainnet's isn't
/// published until the launch.
fn mainnet_now() -> &'static Params {
    let mut p = Network::Mainnet.params().clone();
    p.launch_beacon = p
        .launch_beacon
        .map(|b| keystead_consensus::beacon::LaunchBeacon { round: 1000, ..b });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    p.genesis_time = now - 86_400;
    Box::leak(Box::new(p))
}

#[test]
fn mainnet_asic_lanes_run_on_a_standalone_parent_and_pay_kstd_only() {
    let params = mainnet_now();
    let mainnet = Network::Mainnet.params();
    assert_eq!(params.pow_limits, mainnet.pow_limits);
    assert_eq!(params.start_bits, mainnet.start_bits);
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    // Block 1 needs the launch beacon (ADR 0126), given as setlaunchbeacon would.
    lock(&node.chain)
        .set_launch_beacon(&hex::decode(QUICKNET_ROUND_1000).unwrap())
        .unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let url = format!("http://{rpc_addr}/");
    let lane =
        |scrypt: bool| AsicLane::starting_at(Difficulty::from_json(&json!(START), scrypt).unwrap());
    let pool_address = address::encode(params.hrp, &POOL.0).unwrap();
    let cfg = Config {
        network: Network::Mainnet,
        pool_address: pool_address.clone(),
        lanes: Default::default(),
        asic_lanes: [(SHA256D, lane(false)), (SCRYPT, lane(true))]
            .into_iter()
            .collect(),
        window_factor: 2,
        max_connections: 8,
        ledger_path: None,
        name: None,
        // The official pool.
        independent: None,
    };
    let pool = Pool::new(cfg, Arc::new(RpcChain::new(url.clone(), "t".into())))
        .expect("the official pool starts on mainnet");
    let mut ports = Vec::new();
    for algo in [SHA256D, SCRYPT] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        ports.push(l.local_addr().unwrap().port());
        let p = Arc::clone(&pool);
        std::thread::spawn(move || p.serve_asic(algo, l));
    }
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    let user = format!("{}.rig1", address::encode(params.hrp, &MINER.0).unwrap());
    let tip = lock(&node.chain).tip_hash();
    let node_rpc = RpcChain::new(url, "t".into());
    for (algo, port) in [(SHA256D, ports[0]), (SCRYPT, ports[1])] {
        let name = if algo == SHA256D { "SHA-256" } else { "Scrypt" };
        // KSTD's block for this lane: height 1 at mainnet's starting bits
        // (the 11-block hold), whatever the parent.
        let t = node_rpc.aux_template(&pool_address, algo).unwrap();
        assert_eq!(t.height, 1, "{name}");
        assert_eq!(t.bits, mainnet.start_bits[usize::from(algo)], "{name}");

        let mut m = Machine::connect(port, &user);
        let job = m.job();
        // The starting difficulty, in the lane's own units (Bitcoin's on
        // SHA-256, Litecoin's on Scrypt), as the firmware shows it.
        assert_eq!(m.difficulty, Some(START as f64), "{name}");
        // A standalone parent: the coinbase alone in its block, the
        // standalone header fields, KSTD's previous block in the header.
        assert!(
            job.branch.is_empty(),
            "{name}: a real parent's transactions"
        );
        assert_eq!(job.nbits, STANDALONE_BITS, "{name}");
        assert_eq!(
            job.version & !m.mask,
            STANDALONE_VERSION & !m.mask,
            "{name}"
        );
        assert_eq!(Machine::prev(&job), tip.0, "{name}");
        // The coinbase: KSTD's height first (BIP34 form: 1 is OP_1), the
        // merged-mining commitment exactly once, one output paying nothing.
        let mut coinbase = job.coinb1.clone();
        coinbase.extend_from_slice(&m.extranonce1);
        coinbase.extend_from_slice(&[0; 4]);
        coinbase.extend_from_slice(&job.coinb2);
        let script = &coinbase[42..42 + usize::from(coinbase[41])];
        assert_eq!(script[0], 0x51, "{name}: the height push");
        let markers = script
            .windows(MERGED_MINING_MARKER.len())
            .filter(|w| *w == MERGED_MINING_MARKER)
            .count();
        assert_eq!(markers, 1, "{name}");
        let outputs_at = 42 + usize::from(coinbase[41]) + 4;
        assert_eq!(coinbase[outputs_at], 1, "{name}: one output");
        assert_eq!(
            &coinbase[outputs_at + 1..outputs_at + 9],
            &[0; 8],
            "{name}: paying nothing"
        );
        // A share short of the difficulty (nonce 0, almost surely far
        // short at 2^48 hashes a share) is refused as such.
        let r = m.submit(20, &job, [0, 0, 0, 1], 0, 0);
        assert_eq!(r["error"][0], 23, "{name}: {r}");
    }

    // The stats: both lanes, their ports, and no parent coin.
    let stats = pool.stats_json(Terms {
        threshold: 1_000_000_000,
        stratum_port: 3333,
        sha256d_port: Some(ports[0]),
        scrypt_port: Some(ports[1]),
    });
    // Paid hourly on mainnet (owner 2026-12-16).
    assert_eq!(stats["payout_every_secs"], 3_600);
    let asic: Vec<_> = stats["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["asic"] == true)
        .collect();
    assert_eq!(asic.len(), 2, "{stats}");
    for (lane, (algo, port)) in asic
        .iter()
        .zip([("sha256d", ports[0]), ("scrypt", ports[1])])
    {
        assert_eq!(lane["algo"], algo, "{stats}");
        assert_eq!(lane["port"], port, "{stats}");
        assert!(
            lane["parent"].is_null(),
            "{algo} has a parent coin: {stats}"
        );
    }
    // Nothing for a parent coin was ever counted.
    assert!(pool
        .parent_ledger()
        .addresses
        .values()
        .all(|a| a.is_empty()));
}
