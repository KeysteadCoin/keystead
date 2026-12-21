//! The ASIC lanes on **real** parents (docs/plans/asic-lanes.md, B): a real
//! `bitcoind` and `litecoind` on regtest, a real `kstd-node` on regtest, and
//! the pool between them. One share from a simulated mining machine is a
//! BTC (or LTC) block and a KSTD block at once: each chain's own node must
//! accept its block, the pool's parent ledger records the parent reward,
//! and after 100 more parent blocks it is credited.
//!
//! For Litecoin it mines past MWEB's activation first, so `litecoind`
//! itself confirms the block format the pool builds (the MWEB tail was
//! inferred from Litecoin Core's source).
//!
//! Needs the daemons, so it is ignored unless asked for:
//!
//! ```text
//! KSTD_BITCOIND=<path to>\bitcoin-32.1\bin\bitcoind.exe \
//! KSTD_LITECOIND=<path to>\litecoin-0.21.5.8\bin\litecoind.exe \
//!   cargo test -p keystead-pool --test asic_parents -- --ignored --test-threads=1
//! ```

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use keystead_btc::bitcoin::{Address, Network as BitcoinNetwork, ScriptBuf};
use keystead_btc::{ltc_address, LitecoinNetwork};
use keystead_common::address;
use keystead_consensus::block::PowProof;
use keystead_consensus::multi::{SCRYPT, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::SpendCondition;
use keystead_consensus::{LockHash, Network};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_pool::asic_protocol::Difficulty;
use keystead_pool::chain::RpcChain;
use keystead_pool::parent_chain::{ParentAuth, ParentCoin, ParentRpc};
use keystead_pool::parent_ledger::{ParentState, SentPlan};
use keystead_pool::parent_payout::{self, ParentKey};
use keystead_pool::server::{AsicLane, Config, ParentSource, Pool};
use keystead_wallet_core::keys::SecretKey;
use keystead_wallet_core::message;
use primitive_types::U256;
use serde_json::{json, Value};

mod common;
use common::{wait_for, Machine};

const POOL: LockHash = LockHash([7; 32]);
/// The miner's KSTD key: its address is the miner's name on every lane,
/// and it signs the miner's parent payout addresses.
fn miner_key() -> SecretKey {
    SecretKey::from_bytes(&[9; 32]).unwrap()
}

fn miner_lock() -> LockHash {
    SpendCondition::single(miner_key().public_key()).lock_hash()
}
const USER: &str = "kstd";
const PASS: &str = "regtest-only-password";

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A parent daemon on regtest in a folder of its own, stopped when dropped.
struct Daemon {
    child: Child,
    _dir: tempfile::TempDir,
    url: String,
}

impl Daemon {
    fn start(exe: &str, wallet: bool) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let rpc_port = free_port();
        let url = format!("http://127.0.0.1:{rpc_port}/");
        let child = Command::new(exe)
            .args([
                "-regtest".to_string(),
                format!("-datadir={}", dir.path().display()),
                format!("-rpcport={rpc_port}"),
                format!("-port={}", free_port()),
                format!("-rpcuser={USER}"),
                format!("-rpcpassword={PASS}"),
                "-listen=0".into(),
                "-server=1".into(),
                format!("-disablewallet={}", u8::from(!wallet)),
                "-printtoconsole=0".into(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("couldn't start {exe}: {e}"));
        let d = Daemon {
            child,
            _dir: dir,
            url,
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while d.try_call("getblockchaininfo", json!([])).is_err() {
            assert!(Instant::now() < deadline, "{exe} didn't answer");
            std::thread::sleep(Duration::from_millis(250));
        }
        d
    }

    fn try_call(&self, method: &str, params: Value) -> Result<Value, String> {
        use base64::Engine as _;
        let auth = base64::engine::general_purpose::STANDARD.encode(format!("{USER}:{PASS}"));
        let body = json!({"jsonrpc": "1.0", "id": "t", "method": method, "params": params});
        let reply = match ureq::post(&self.url)
            .set("Authorization", &format!("Basic {auth}"))
            .send_string(&body.to_string())
        {
            Ok(r) => r.into_string().map_err(|e| e.to_string())?,
            Err(ureq::Error::Status(_, r)) => r.into_string().map_err(|e| e.to_string())?,
            Err(e) => return Err(e.to_string()),
        };
        let v: Value = serde_json::from_str(&reply).map_err(|e| e.to_string())?;
        if v["error"].is_null() {
            Ok(v["result"].clone())
        } else {
            Err(v["error"].to_string())
        }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.try_call(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    /// Mines `n` blocks paying a script anyone can spend.
    fn mine(&self, n: u64) {
        // In batches: a large generate call can outlast the RPC timeout.
        let mut left = n;
        while left > 0 {
            let k = left.min(100);
            self.call("generatetodescriptor", json!([k, "raw(51)"]));
            left -= k;
        }
    }

    /// Mines `n` more blocks: to a wallet address on Litecoin (its own
    /// miner needs the wallet's HogEx handling after MWEB), else anyone's.
    fn mine_more(&self, coin: ParentCoin, n: u64) {
        if coin == ParentCoin::Ltc {
            let to = self.call("getnewaddress", json!([]));
            for _ in 0..n.div_ceil(100) {
                self.call("generatetoaddress", json!([n.min(100), to]));
            }
        } else {
            self.mine(n);
        }
    }

    fn height(&self) -> u64 {
        self.call("getblockcount", json!([])).as_u64().unwrap()
    }

    fn rpc(&self, coin: ParentCoin) -> ParentRpc {
        ParentRpc::new(
            coin,
            self.url.clone(),
            ParentAuth::UserPass(USER.into(), PASS.into()),
        )
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.try_call("stop", json!([]));
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = self.child.kill();
    }
}

/// A regtest address paying `OP_TRUE` through P2WSH on `coin`'s chain.
fn regtest_address(coin: ParentCoin) -> String {
    let script = ScriptBuf::new_p2wsh(&ScriptBuf::from(vec![0x51]).wscript_hash());
    match coin {
        ParentCoin::Btc => Address::from_script(&script, BitcoinNetwork::Regtest)
            .unwrap()
            .to_string(),
        ParentCoin::Ltc => ltc_address(&script, LitecoinNetwork::Regtest).unwrap(),
    }
}

/// Mines Litecoin's regtest up to MWEB's activation, then pegs coins into
/// MWEB, so the next block (the pool's) is the first MWEB block, with a
/// real HogEx and MWEB data. Litecoin's own miner can't make that block
/// without a peg-in (`bad-txns-vin-empty`), as its functional tests show.
fn to_mweb_activation(daemon: &Daemon, most: u64) {
    daemon.call("createwallet", json!(["t"]));
    let mine_to = daemon.call("getnewaddress", json!([]));
    for _ in 0..most {
        match daemon.try_call("generatetoaddress", json!([1, mine_to])) {
            Ok(_) => continue,
            Err(e) if e.contains("bad-txns-vin-empty") => {
                let mweb = daemon.call("getnewaddress", json!(["", "mweb"]));
                daemon.call("sendtoaddress", json!([mweb, 1]));
                return;
            }
            Err(e) => panic!("generatetoaddress: {e}"),
        }
    }
    panic!("MWEB didn't activate within {most} blocks");
}

/// One share, a parent block and a KSTD block at once, through the pool.
fn one_share_two_blocks(coin: ParentCoin, exe: &str, premine: u64) {
    let algo = match coin {
        ParentCoin::Btc => SHA256D,
        ParentCoin::Ltc => SCRYPT,
    };
    let daemon = Daemon::start(exe, coin == ParentCoin::Ltc);
    // Out of initial download; for Litecoin, up to MWEB's activation.
    if coin == ParentCoin::Ltc {
        to_mweb_activation(&daemon, premine);
    } else {
        daemon.mine(premine);
    }
    let template = daemon.call(
        "getblocktemplate",
        json!([{"rules": if coin == ParentCoin::Ltc { json!(["segwit", "mweb"]) } else { json!(["segwit"]) }}]),
    );
    if coin == ParentCoin::Ltc {
        assert!(
            template.get("mweb").is_some(),
            "MWEB isn't active after {premine} blocks: the test needs it to check the block format"
        );
    }

    let params = Network::Regtest.params();
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), params).unwrap()).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    // The pool's hot key on the parent chain: its address is what parent
    // coinbases pay, and what the payout below spends.
    let pool_key = ParentKey::generate().unwrap();
    let pool_payout = pool_key.address(coin, Network::Regtest).unwrap();
    let mut lane = AsicLane::starting_at(Difficulty(1));
    lane.parent = Some(Arc::new(ParentSource {
        rpc: daemon.rpc(coin),
        payout_script: coin.payout_script(Network::Regtest, &pool_payout).unwrap(),
        payout_address: pool_payout.clone(),
        chain: "regtest",
    }));
    let cfg = Config {
        network: Network::Regtest,
        pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
        lanes: Default::default(),
        asic_lanes: [(algo, lane)].into_iter().collect(),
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
    std::thread::spawn(move || p.serve_asic(algo, l));
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    // The machine's password says nothing about payout addresses.
    let miner = miner_lock();
    let kstd_address = address::encode(params.hrp, &miner.0).unwrap();
    let miner_payout = regtest_address(coin);
    let (btc, ltc) = match coin {
        ParentCoin::Btc => (Some(miner_payout.as_str()), None),
        ParentCoin::Ltc => (None, Some(miner_payout.as_str())),
    };
    let user = format!("{kstd_address}.rig1");
    let mut m = Machine::connect_with(port, &user, "x");
    // A job on the parent's own tip (a standalone parent would carry
    // KSTD's previous block there instead).
    let mut parent_tip = [0u8; 32];
    parent_tip.copy_from_slice(
        &hex::decode(daemon.call("getbestblockhash", json!([])).as_str().unwrap()).unwrap(),
    );
    parent_tip.reverse();
    let mut job = m.job();
    while Machine::prev(&job) != parent_tip {
        job = m.job();
    }

    // Both chains' regtest targets: a share meeting the harder of the two
    // is a block on both.
    let parent_target = compact_to_target(job.nbits).unwrap();
    let kstd_target = compact_to_target(params.pow_limits[usize::from(algo)]).unwrap();
    let target: U256 = parent_target.min(kstd_target);
    let parent_height = daemon.height();
    let en2 = [0, 0, 0, 5];
    let bits = 0x0000_2000 & m.mask;
    let nonce = m.grind(&job, algo == SCRYPT, en2, bits, target);
    let r = m.submit(20, &job, en2, nonce, bits);
    assert_eq!(r["result"], true, "{r}");
    // Once the pool has its shares, the miner's wallet links its parent
    // payout address: a message signed by its KSTD key, naming this pool.
    let pool_address = address::encode(params.hrp, &POOL.0).unwrap();
    let time = 1_794_000_000;
    let text =
        message::pool_payout_addresses("regtest", &pool_address, &kstd_address, btc, ltc, time);
    let signature = message::sign(&miner_key(), params.magic, &text).unwrap();
    let body = json!({"btc": btc, "ltc": ltc, "time": time, "signature": signature}).to_string();
    let answer: Value = serde_json::from_str(
        &pool
            .register_addresses(&kstd_address, body.as_bytes(), time)
            .unwrap(),
    )
    .unwrap();
    let token = answer["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64);

    // The parent's own node took its block...
    wait_for("the parent's node to take the block", || {
        daemon.height() == parent_height + 1
    });
    let best = daemon.call("getbestblockhash", json!([]));
    let block = daemon.call("getblock", json!([best, 2]));
    let coinbase = &block["tx"][0];
    assert_eq!(
        coinbase["vout"][0]["scriptPubKey"]["hex"],
        json!(hex::encode(
            coin.payout_script(Network::Regtest, &pool_payout).unwrap()
        )),
        "the parent coinbase pays the pool"
    );
    assert!(
        coinbase["vin"][0]["coinbase"]
            .as_str()
            .unwrap()
            .contains("fabe6d6d"),
        "KSTD's commitment in the parent coinbase"
    );
    // ...and KSTD's node took the same share as a merged-mining block.
    wait_for("the KSTD node to take the block", || {
        lock(&node.chain).height() == 1
    });
    let tip = lock(&node.chain).tip_hash();
    let kstd_block = lock(&node.chain).block(&tip).unwrap().unwrap();
    assert!(matches!(kstd_block.pow_proof, PowProof::AuxPow(_)));
    assert_eq!(kstd_block.header.algo, algo);

    // The parent ledger has the reward, pending; the miner's address too.
    let ledger = pool.parent_ledger();
    assert_eq!(ledger.blocks.len(), 1);
    let found = &ledger.blocks[0];
    assert_eq!(found.coin, coin);
    assert_eq!(found.hash, best.as_str().unwrap());
    assert_eq!(found.state, ParentState::Pending);
    assert_eq!(ledger.addresses[&coin][&hex::encode(miner.0)], miner_payout);
    // Matured after 100 more parent blocks: credited, every unit of it.
    daemon.mine_more(coin, 100);
    pool.settle_parent_blocks();
    let mut ledger = pool.parent_ledger();
    assert_eq!(ledger.blocks[0].state, ParentState::Credited);
    assert_eq!(ledger.owed(coin), found.reward);
    let miner_owed = ledger.balances[&coin][&hex::encode(miner.0)];
    assert!(miner_owed > 0);
    // What the wallet's pool screen reads (`GET /miner/<address>`).
    let ticker = coin.ticker().to_ascii_lowercase();
    let mine = pool.miner_json(miner, true);
    assert_eq!(
        mine["parents"],
        serde_json::json!([{"coin": ticker, "maturing": 0, "owed": miner_owed,
                            "in_payout": 0, "address_set": true}])
    );

    // The payout (B3), as `kstd-pool parent plan` then `pay` do it: the
    // pool's address holds what the ledger owes; the batch pays the miner
    // (less its fee) and keeps the funds' parts as change, their fund
    // addresses not given yet.
    let rpc = daemon.rpc(coin);
    let (utxos, tip) = rpc.unspent(&pool_payout).unwrap();
    assert_eq!(utxos.len(), 1, "the parent coinbase");
    let held =
        parent_payout::check_reserves(coin, &utxos, &pool_key, tip, ledger.owed(coin)).unwrap();
    assert_eq!(held, found.reward);
    let plan = ledger.plan(coin, 1, None, None).unwrap();
    assert_eq!(plan.outputs.len(), 1);
    assert_eq!(plan.outputs[0].address, miner_payout);
    let signed =
        parent_payout::build(&plan, coin, Network::Regtest, &utxos, &pool_key, tip, 2, 0).unwrap();
    let txid = signed.tx.compute_txid().to_string();
    ledger
        .mark_sent(
            plan.id,
            SentPlan {
                txid: txid.clone(),
                inputs: vec![(utxos[0].txid.to_string(), utxos[0].vout)],
                fee: signed.fee,
                burned: signed.burned,
            },
        )
        .unwrap();
    // The parent's own node takes it: the signature checks there.
    assert_eq!(rpc.send(&signed.hex).unwrap(), txid);
    assert!(rpc.waiting(&txid).unwrap());
    daemon.mine_more(coin, 1);
    assert!(!rpc.waiting(&txid).unwrap());
    assert!(!rpc
        .coin_unspent(&utxos[0].txid.to_string(), utxos[0].vout)
        .unwrap());
    // The miner's address got exactly what the batch paid it.
    let (got, _) = rpc.unspent(&miner_payout).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].amount, signed.paid[0].1);
    assert_eq!(got[0].amount + signed.fee, miner_owed);
    // The funds' parts came back as change, still owed.
    assert_eq!(signed.change, found.dev + found.lp);
    ledger.paid(plan.id).unwrap();
    assert_eq!(ledger.owed(coin), found.dev + found.lp);
    node.request_shutdown();
}

#[test]
#[ignore = "needs bitcoind: set KSTD_BITCOIND"]
fn a_share_is_a_bitcoin_block_and_a_kstd_block() {
    let Ok(exe) = std::env::var("KSTD_BITCOIND") else {
        eprintln!("KSTD_BITCOIND not set: skipped");
        return;
    };
    one_share_two_blocks(ParentCoin::Btc, &exe, 101);
}

#[test]
#[ignore = "needs litecoind: set KSTD_LITECOIND"]
fn a_share_is_a_litecoin_block_with_mweb_and_a_kstd_block() {
    let Ok(exe) = std::env::var("KSTD_LITECOIND") else {
        eprintln!("KSTD_LITECOIND not set: skipped");
        return;
    };
    // MWEB activates on Litecoin's regtest after BIP9 signalling over
    // 144-block windows: at most this many blocks to get there.
    one_share_two_blocks(ParentCoin::Ltc, &exe, 1_000);
}

/// The KSTD node as the pool sees it, refusing merged-mining blocks while
/// `refused` is set, as it does while the 40% cap holds the lane's
/// algorithm back.
struct Refusing {
    inner: RpcChain,
    refused: std::sync::atomic::AtomicBool,
}

impl keystead_pool::chain::PoolChain for Refusing {
    fn tip(&self) -> Result<(keystead_common::Hash256, u64), String> {
        self.inner.tip()
    }
    fn template(&self, a: &str, algo: u8) -> Result<(keystead_consensus::Block, u64), String> {
        self.inner.template(a, algo)
    }
    fn submit(&self, block: &keystead_consensus::Block) -> Result<(), String> {
        self.inner.submit(block)
    }
    fn hash_at(&self, height: u64) -> Result<Option<keystead_common::Hash256>, String> {
        self.inner.hash_at(height)
    }
    fn voided(&self, hash: &keystead_common::Hash256) -> Result<bool, String> {
        self.inner.voided(hash)
    }
    fn aux_template(&self, a: &str, algo: u8) -> Result<keystead_pool::chain::AuxTemplate, String> {
        if self.refused.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(
                "algorithm 0 has 40 of the last 100 blocks while the cap is in force".into(),
            );
        }
        self.inner.aux_template(a, algo)
    }
    fn aux_submit(
        &self,
        leaf: &keystead_common::Hash256,
        proof: &keystead_consensus::auxpow::AuxPow,
    ) -> Result<(), String> {
        self.inner.aux_submit(leaf, proof)
    }
}

/// While the node gives no KSTD block for the lane, the machine
/// merge-mines Bitcoin alone instead of sitting idle: its share is a
/// Bitcoin block, recorded in the parent ledger, and no KSTD block. Once
/// the node gives KSTD blocks again, the lane's jobs carry KSTD again.
#[test]
#[ignore = "needs bitcoind: set KSTD_BITCOIND"]
fn a_lane_refused_kstd_blocks_mines_bitcoin_alone() {
    let Ok(exe) = std::env::var("KSTD_BITCOIND") else {
        eprintln!("KSTD_BITCOIND not set: skipped");
        return;
    };
    let coin = ParentCoin::Btc;
    let daemon = Daemon::start(&exe, false);
    daemon.mine(101);
    let params = Network::Regtest.params();
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), params).unwrap()).unwrap();
    let rpc_addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "t".into()).unwrap();
    let pool_key = ParentKey::generate().unwrap();
    let pool_payout = pool_key.address(coin, Network::Regtest).unwrap();
    let mut lane = AsicLane::starting_at(Difficulty(1));
    lane.parent = Some(Arc::new(ParentSource {
        rpc: daemon.rpc(coin),
        payout_script: coin.payout_script(Network::Regtest, &pool_payout).unwrap(),
        payout_address: pool_payout.clone(),
        chain: "regtest",
    }));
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
    let chain = Arc::new(Refusing {
        inner: RpcChain::new(format!("http://{rpc_addr}/"), "t".into()),
        refused: std::sync::atomic::AtomicBool::new(true),
    });
    let pool = Pool::new(
        cfg,
        Arc::clone(&chain) as Arc<dyn keystead_pool::chain::PoolChain>,
    )
    .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.serve_asic(SHA256D, l));
    let p = Arc::clone(&pool);
    std::thread::spawn(move || p.run_jobs());

    let kstd_address = address::encode(params.hrp, &miner_lock().0).unwrap();
    let mut m = Machine::connect_with(port, &format!("{kstd_address}.rig1"), "x");
    // A job on Bitcoin's tip, though KSTD gives no block.
    let tip_of = |daemon: &Daemon| {
        let mut t = [0u8; 32];
        t.copy_from_slice(
            &hex::decode(daemon.call("getbestblockhash", json!([])).as_str().unwrap()).unwrap(),
        );
        t.reverse();
        t
    };
    let mut job = m.job();
    while Machine::prev(&job) != tip_of(&daemon) {
        job = m.job();
    }
    let parent_height = daemon.height();
    // Hard enough to be a share too: with no KSTD block the share target
    // is the session's difficulty (1, the 0xffff << 224 target), not
    // KSTD's easier regtest limit, so it counts for the lane's figures.
    let share_target = U256::from(0xffffu64) << 224;
    let target: U256 = compact_to_target(job.nbits).unwrap().min(share_target);
    let bits = 0x0000_2000 & m.mask;
    let en2 = [0, 0, 0, 6];
    let nonce = m.grind(&job, false, en2, bits, target);
    let r = m.submit(20, &job, en2, nonce, bits);
    assert_eq!(r["result"], true, "{r}");
    wait_for("the parent's node to take the block", || {
        daemon.height() == parent_height + 1
    });
    let ledger = pool.parent_ledger();
    assert_eq!(ledger.blocks.len(), 1, "the Bitcoin block, recorded");
    assert_eq!(ledger.blocks[0].state, ParentState::Pending);
    // No KSTD block: none was offered.
    assert_eq!(lock(&node.chain).height(), 0);
    assert!(pool.ledger().blocks.is_empty());
    // The share counted for the lane's figures.
    let stats = pool.stats_json(keystead_pool::server::Terms {
        threshold: 1,
        stratum_port: 3333,
        sha256d_port: Some(3334),
        scrypt_port: None,
    });
    let lane = stats["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["algo"] == "sha256d")
        .unwrap()
        .clone();
    assert_eq!(lane["workers"], 1, "{lane}");

    // The node gives KSTD blocks again: the next jobs carry one, so a share
    // meeting both targets is a block on both chains.
    chain
        .refused
        .store(false, std::sync::atomic::Ordering::SeqCst);
    daemon.mine_more(coin, 1);
    let kstd_target = compact_to_target(params.pow_limits[usize::from(SHA256D)]).unwrap();
    let parent_height = daemon.height();
    let mut job = m.job();
    while Machine::prev(&job) != tip_of(&daemon) {
        job = m.job();
    }
    let target: U256 = compact_to_target(job.nbits).unwrap().min(kstd_target);
    let en2 = [0, 0, 0, 7];
    let nonce = m.grind(&job, false, en2, bits, target);
    let r = m.submit(21, &job, en2, nonce, bits);
    assert_eq!(r["result"], true, "{r}");
    wait_for("the KSTD node to take the block", || {
        lock(&node.chain).height() == 1
    });
    wait_for("the parent's node to take the block", || {
        daemon.height() == parent_height + 1
    });
    node.request_shutdown();
}
