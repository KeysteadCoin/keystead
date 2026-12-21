//! The ASIC lanes end to end on a real regtest node (docs/plans/
//! asic-lanes.md, part 8): a simulated mining machine speaks Bitcoin's
//! stratum to the pool, which asks a `kstd-node` (in this process, over its
//! JSON-RPC, as in production) for merged-mining blocks. A share that meets
//! KSTD's target becomes a block the node accepts, on SHA-256d and on
//! Scrypt, and the ledger records it with the miner's credit.
//!
//! The machine's side is written here on its own, from the stratum
//! messages alone, as ASIC firmware does it: it doesn't use the pool's
//! `parent` module, so a mistake there can't hide behind the same mistake
//! here.

use std::net::TcpListener;
use std::sync::Arc;

use keystead_common::address;
use keystead_consensus::block::PowProof;
use keystead_consensus::multi::{SCRYPT, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{LockHash, Network};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_pool::asic_protocol::Difficulty;
use keystead_pool::chain::RpcChain;
use keystead_pool::server::{AsicLane, Config, Pool};
use primitive_types::U256;
use serde_json::json;

mod common;
use common::{wait_for, Machine, Notified};

const POOL: LockHash = LockHash([7; 32]);
const MINER: LockHash = LockHash([9; 32]);

#[test]
fn a_mining_machine_finds_kstd_blocks_through_the_pool_on_both_lanes() {
    let params = Network::Regtest.params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let lane = AsicLane::starting_at(Difficulty(1));
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: Default::default(),
        asic_lanes: [(SHA256D, lane.clone()), (SCRYPT, lane)]
            .into_iter()
            .collect(),
        window_factor: 2,
        max_connections: 8,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(
        cfg,
        Arc::new(RpcChain::new(format!("http://{rpc_addr}/"), "t".into())),
    )
    .unwrap();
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
    // KSTD's regtest target, the same for both lanes' blocks here.
    let kstd_target = |algo: u8| compact_to_target(params.pow_limits[usize::from(algo)]).unwrap();

    for (n, (algo, port)) in [(SHA256D, ports[0]), (SCRYPT, ports[1])]
        .into_iter()
        .enumerate()
    {
        let scrypt = algo == SCRYPT;
        // A password naming payout addresses (the hijack in the review of
        // part B, finding 1): the login works, and sets nothing. Addresses
        // come only in a message signed by the KSTD key.
        let mut m = Machine::connect_with(
            port,
            &user,
            "btc=bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080,ltc=rltc1qsomeone",
        );
        assert!(pool
            .parent_ledger()
            .addresses
            .values()
            .all(|a| a.is_empty()));
        // A job on the node's tip: right after a block, the pool may still
        // hand out the last one for up to its one-second tip poll.
        let tip = lock(&node.chain).tip_hash();
        let mut job = m.job();
        while Machine::prev(&job) != tip.0 {
            job = m.job();
        }
        // The version bits miners roll (BIP310): inside the mask.
        let bits = 0x0000_6000 & m.mask;

        // Refused before any hashing.
        let r = m.submit(10, &job, [0, 0, 0, 1], 0, 0x0000_0001);
        assert_eq!(r["error"][0], 20, "bits outside the mask: {r}");
        let r = m.submit(
            11,
            &Notified {
                job: "ffffffff".into(),
                ..job.clone()
            },
            [0; 4],
            0,
            bits,
        );
        assert_eq!(r["error"][0], 21, "an unknown job: {r}");
        m.send(json!({"id":12,"method":"mining.submit","params":[user, job.job, "0001", format!("{:08x}", job.ntime), "00000000"]}));
        // Malformed: answered without its id, which couldn't be trusted.
        let r = loop {
            let v = m.line();
            if v["error"].is_array() {
                break v;
            }
        };
        assert_eq!(r["error"][0], -32602, "a short extranonce2: {r}");
        let late = Notified {
            ntime: job.ntime + 3600,
            ..job.clone()
        };
        assert_eq!(
            m.submit(13, &late, [0; 4], 0, bits)["error"][0],
            20,
            "ntime too far ahead"
        );

        // A share meeting KSTD's target: a block, through the node.
        let height = lock(&node.chain).height();
        let en2 = [0, 0, 0, 7];
        let nonce = m.grind(&job, scrypt, en2, bits, kstd_target(algo));
        let r = m.submit(14, &job, en2, nonce, bits);
        assert_eq!(r["result"], true, "{r}");
        wait_for("the node to take the block", || {
            lock(&node.chain).height() == height + 1
        });
        let tip = lock(&node.chain).tip_hash();
        let block = lock(&node.chain).block(&tip).unwrap().unwrap();
        assert_eq!(block.header.algo, algo);
        assert!(
            matches!(block.pow_proof, PowProof::AuxPow(_)),
            "a merged-mining proof"
        );
        assert!(block.txs[0].outputs.iter().any(|o| o.lock == POOL));
        // The same share again: a duplicate (or stale, now the tip moved).
        let again = m.submit(15, &job, en2, nonce, bits);
        assert!(
            again["error"][0] == 22 || again["error"][0] == 21,
            "{again}"
        );
        // Another winning share for the same block (another extranonce):
        // taken as work or refused as stale, but never a second block
        // (ADR 0114 review, L1).
        let en2b = [0, 0, 0, 8];
        let nonce_b = m.grind(&job, scrypt, en2b, bits, kstd_target(algo));
        let _ = m.submit(16, &job, en2b, nonce_b, bits);

        // The ledger has it, the miner credited.
        let ledger = pool.ledger();
        assert_eq!(ledger.blocks.len(), n + 1);
        let found = ledger.blocks.last().unwrap();
        assert_eq!(found.hash, tip);
        assert_eq!(found.algo, algo);
        assert!(found.miners.get(&MINER).is_some_and(|c| *c > 0));
        assert_eq!(
            found.dev + found.lp + found.miners.values().sum::<u64>(),
            found.reward
        );
    }

    // Both lanes in the stats, with their difficulty.
    let stats = pool.stats_json(keystead_pool::server::Terms {
        threshold: 1,
        stratum_port: 0,
        sha256d_port: Some(ports[0]),
        scrypt_port: Some(ports[1]),
    });
    let lanes = stats["lanes"].as_array().unwrap();
    assert_eq!(lanes.len(), 2);
    assert_eq!(lanes[0]["algo"], "sha256d");
    assert_eq!(lanes[0]["asic"], true);
    assert_eq!(lanes[0]["port"], ports[0]);
    assert_eq!(lanes[1]["algo"], "scrypt");
    assert_eq!(stats["miners"], 1);
    node.request_shutdown();
}

/// Vardiff: a fast machine is sent a higher difficulty, which then holds
/// for the jobs after it.
#[test]
fn a_fast_machine_is_moved_up() {
    let params = Network::Regtest.params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let lane = AsicLane::starting_at(Difficulty(1));
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: Default::default(),
        asic_lanes: [(SHA256D, lane)].into_iter().collect(),
        window_factor: 2,
        max_connections: 8,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(
        cfg,
        Arc::new(RpcChain::new(format!("http://{rpc_addr}/"), "t".into())),
    )
    .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.serve_asic(SHA256D, l));
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    let user = address::encode(params.hrp, &MINER.0).unwrap();
    let mut m = Machine::connect(port, &user);
    // Shares at the session's own target (difficulty 1/65,536: one hash in
    // 65,536), sent as fast as they're found: far faster than one per 12 s.
    // On regtest each is a block too, so each needs the next job.
    let target = Difficulty(1).target();
    for i in 0..8u32 {
        let job = m.job();
        assert_eq!(m.difficulty, Some(1.0 / 65_536.0), "share {i}");
        let nonce = m.grind(&job, false, i.to_be_bytes(), 0, target);
        let r = m.submit(100 + u64::from(i), &job, i.to_be_bytes(), nonce, 0);
        assert_eq!(r["result"], true, "{r}");
    }
    // After the eighth, within the minute: four times the difficulty (the
    // most one step moves), sent before the job it applies to.
    m.job();
    assert_eq!(m.difficulty, Some(4.0 / 65_536.0));
    node.request_shutdown();
}

/// The node, with every merged-mining block's target made hard (Bitcoin's
/// difficulty 1), so a share at a session's easy regtest difficulty is a
/// share and not a block: the jobs stay live across a vardiff step.
struct HardBlocks(RpcChain);

impl keystead_pool::chain::PoolChain for HardBlocks {
    fn tip(&self) -> Result<(keystead_common::Hash256, u64), String> {
        self.0.tip()
    }
    fn template(&self, a: &str, algo: u8) -> Result<(keystead_consensus::Block, u64), String> {
        self.0.template(a, algo)
    }
    fn submit(&self, block: &keystead_consensus::Block) -> Result<(), String> {
        self.0.submit(block)
    }
    fn hash_at(&self, height: u64) -> Result<Option<keystead_common::Hash256>, String> {
        self.0.hash_at(height)
    }
    fn voided(&self, hash: &keystead_common::Hash256) -> Result<bool, String> {
        self.0.voided(hash)
    }
    fn aux_template(&self, a: &str, algo: u8) -> Result<keystead_pool::chain::AuxTemplate, String> {
        let mut t = self.0.aux_template(a, algo)?;
        t.bits = 0x1d00_ffff;
        Ok(t)
    }
}

/// A regtest node and a pool with one SHA-256d lane starting at
/// difficulty 1, whose node never gives an easy block ([`HardBlocks`]):
/// the node, and the lane's port.
fn sha256d_pool_on_hard_blocks() -> (Arc<Node>, u16) {
    let params = Network::Regtest.params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: Default::default(),
        asic_lanes: [(SHA256D, AsicLane::starting_at(Difficulty(1)))]
            .into_iter()
            .collect(),
        window_factor: 2,
        max_connections: 8,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(
        cfg,
        Arc::new(HardBlocks(RpcChain::new(
            format!("http://{rpc_addr}/"),
            "t".into(),
        ))),
    )
    .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.serve_asic(SHA256D, l));
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    (node, port)
}

/// The ASIC hour (2026-12-20): a machine re-sent its job under a new id
/// (vardiff, as M1's fix sends it) searched the same work again and sent
/// the same shares twice, about a tenth refused as duplicates. Replayed:
/// after a re-send, the machine starts its nonce range again with the same
/// extranonce2. The new id is different work, so what it finds there is
/// new shares, accepted; only a share sent twice under one id is refused.
#[test]
fn a_job_sent_again_is_new_work_so_its_shares_are_not_duplicates() {
    let (node, port) = sha256d_pool_on_hard_blocks();
    let params = Network::Regtest.params();
    let user = address::encode(params.hrp, &MINER.0).unwrap();
    let mut m = Machine::connect(port, &user);
    let old = m.job();
    let easy = Difficulty(1).target();
    let hard = Difficulty(4).target();
    // As tonight: shares on the first id until vardiff re-sends the job.
    let mut found = Vec::new();
    for i in 0..8u32 {
        let en2 = i.to_be_bytes();
        let nonce = m.grind(&old, false, en2, 0, easy);
        let r = m.submit(400 + u64::from(i), &old, en2, nonce, 0);
        assert_eq!(r["result"], true, "share {i}: {r}");
        found.push((en2, nonce));
    }
    let new = m.job();
    assert_ne!(new.job, old.job, "a new difficulty comes with a new id");
    assert_eq!(
        (&new.coinb1, &new.prev_words, new.ntime),
        (&old.coinb1, &old.prev_words, old.ntime),
        "the same pool job, sent again"
    );
    assert_ne!(new.coinb2, old.coinb2, "but different work");
    let mut id = 500;
    for (en2, old_nonce) in found {
        // The machine starts its range again on the new id, same extranonce2.
        assert_ne!(
            m.header(&new, en2, old_nonce, 0),
            m.header(&old, en2, old_nonce, 0),
            "the same nonce is another header"
        );
        let nonce = m.grind(&new, false, en2, 0, hard);
        id += 1;
        let r = m.submit(id, &new, en2, nonce, 0);
        assert_eq!(r["result"], true, "a new share on the new id: {r}");
        // Tonight's duplicate: what was sent under the old id, sent again
        // under the new one, is another header, never a duplicate.
        id += 1;
        let r = m.submit(id, &new, en2, old_nonce, 0);
        assert!(
            r["result"] == true || r["error"][0] == 23,
            "another header: counted or too easy, never a duplicate: {r}"
        );
        // The same share twice under one id still counts once.
        id += 1;
        let r = m.submit(id, &new, en2, nonce, 0);
        assert_eq!(r["error"][0], 22, "{r}");
    }
    node.request_shutdown();
}

/// Review of the mainnet ASIC lanes, M1: when vardiff raises a machine's
/// difficulty, the latest job goes out again under a new id, so a share the
/// machine already had in flight on the old id, good at the difficulty that
/// id was sent with, still counts. The new id is different work (its own
/// tag in the coinbase), and a share on it is held to the new difficulty.
#[test]
fn a_share_in_flight_keeps_the_difficulty_its_job_was_sent_with() {
    let (node, port) = sha256d_pool_on_hard_blocks();
    let params = Network::Regtest.params();
    let user = address::encode(params.hrp, &MINER.0).unwrap();
    let mut m = Machine::connect(port, &user);
    let old = m.job();
    let easy = Difficulty(1).target();
    let hard = Difficulty(4).target();
    // Eight quick shares on the same job: vardiff moves the session up
    // fourfold after the eighth.
    for i in 0..8u32 {
        let nonce = m.grind(&old, false, i.to_be_bytes(), 0, easy);
        let r = m.submit(200 + u64::from(i), &old, i.to_be_bytes(), nonce, 0);
        assert_eq!(r["result"], true, "share {i}: {r}");
    }
    let new = m.job();
    assert_eq!(m.difficulty, Some(4.0 / 65_536.0));
    assert_ne!(new.job, old.job, "a new difficulty comes with a new job id");

    // A share good at the old difficulty but not the new one.
    let en2 = [0xee; 4];
    let between = (0..u32::MAX)
        .find(|&n| {
            let hash = U256::from_little_endian(&common::sha256d(&m.header(&old, en2, n, 0)));
            hash <= easy && hash > hard
        })
        .unwrap();
    let r = m.submit(300, &old, en2, between, 0);
    assert_eq!(r["result"], true, "in flight on the old id: {r}");
    assert_ne!(
        (&new.coinb1, &new.coinb2),
        (&old.coinb1, &old.coinb2),
        "each id is different work"
    );
    // On the new id the new difficulty holds.
    let en2 = [0xef; 4];
    let between = (0..u32::MAX)
        .find(|&n| {
            let hash = U256::from_little_endian(&common::sha256d(&m.header(&new, en2, n, 0)));
            hash <= easy && hash > hard
        })
        .unwrap();
    let r = m.submit(302, &new, en2, between, 0);
    assert_eq!(r["error"][0], 23, "{r}");
    node.request_shutdown();
}

/// The launch beacon (ADR 0126) through the official pool: with no beacon
/// on the node, the ASIC lanes have no KSTD block 1 to offer; once it is
/// given (here by hand, as `setlaunchbeacon` does), a mining machine finds
/// block 1 through the pool, and the block carries the beacon last.
#[test]
fn the_pool_mines_block_one_with_the_launch_beacon() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
    let params: &'static keystead_consensus::Params =
        Box::leak(Box::new(keystead_consensus::Params {
            launch_beacon: Some(LaunchBeacon {
                round: 1000,
                ..MAINNET_LAUNCH_BEACON
            }),
            ..Network::Regtest.params().clone()
        }));
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: Default::default(),
        asic_lanes: [(SHA256D, AsicLane::starting_at(Difficulty(1)))]
            .into_iter()
            .collect(),
        window_factor: 2,
        max_connections: 8,
        ledger_path: None,
        name: None,
        independent: None,
    };
    let pool = Pool::new(
        cfg,
        Arc::new(RpcChain::new(format!("http://{rpc_addr}/"), "t".into())),
    )
    .unwrap();
    // No beacon yet: the node gives the pool no block 1 (`createauxblock`,
    // what the ASIC lanes ask), and says why.
    use keystead_pool::chain::PoolChain as _;
    let client = RpcChain::new(format!("http://{rpc_addr}/"), "t".into());
    let pool_address = address::encode(params.hrp, &POOL.0).unwrap();
    let refused = client.aux_template(&pool_address, SHA256D).err().unwrap();
    assert!(refused.contains("launch beacon"), "{refused}");

    let sig = hex::decode(ROUND_1000).unwrap();
    lock(&node.chain).set_launch_beacon(&sig).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.serve_asic(SHA256D, l));
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    let user = format!("{}.rig1", address::encode(params.hrp, &MINER.0).unwrap());
    let mut m = Machine::connect_with(port, &user, "x");
    let genesis = lock(&node.chain).tip_hash();
    let mut job = m.job();
    while Machine::prev(&job) != genesis.0 {
        job = m.job();
    }
    let bits = 0x0000_6000 & m.mask;
    let target = compact_to_target(params.pow_limits[usize::from(SHA256D)]).unwrap();
    let en2 = [0, 0, 0, 7];
    let nonce = m.grind(&job, false, en2, bits, target);
    let r = m.submit(1, &job, en2, nonce, bits);
    assert_eq!(r["result"], true, "{r}");
    wait_for("block 1", || lock(&node.chain).height() == 1);
    let tip = lock(&node.chain).tip_hash();
    let block = lock(&node.chain).block(&tip).unwrap().unwrap();
    assert!(matches!(block.pow_proof, PowProof::AuxPow(_)));
    let last = block.txs[0].outputs.last().unwrap();
    assert_eq!(last.kind.data_bytes(), Some(sig.as_slice()));
    assert!(block.txs[0].outputs.iter().any(|o| o.lock == POOL));
    node.request_shutdown();
}
