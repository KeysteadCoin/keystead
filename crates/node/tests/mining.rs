//! The mining core against a real node: in-process, and over RPC the way
//! the standalone `kstd-miner` uses it.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::Hash256;
use keystead_consensus::pow::check_pow;
use keystead_consensus::{Block, LockHash, Params};
use keystead_miner::rpc::RpcWork;
use keystead_miner::{FixedEnvironment, Miner, MinerConfig, WorkError, WorkSource};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_node::store::MemoryStore;
use keystead_node::work::NodeWork;

fn config(finder: LockHash) -> MinerConfig {
    MinerConfig {
        // These tests pin the SHA-256d path; the RandomX lane has its own.
        algo: keystead_consensus::multi::SHA256D,
        randomx_fast: false,
        randomx_large_pages: false,
        threads: 2,
        finder,
        min_block_interval: Duration::ZERO,
        pause_on_battery: true,
        max_temperature: 85.0,
    }
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn mines_valid_blocks_in_process_and_pays_the_finder() {
    let node = Node::new(new_chain()).unwrap();
    let finder = lock_of(&key(1));
    let miner = Miner::start(
        Arc::new(NodeWork(node.clone())),
        Arc::new(FixedEnvironment::default()),
        config(finder),
    );
    wait_until("five blocks", || lock(&node.chain).height() >= 5);
    miner.stop();

    let chain = lock(&node.chain);
    let height = chain.height();
    // Full consensus validation accepted every block, and the rewards and
    // fund shares landed where the rules say.
    assert_eq!(balance(&chain, &finder), height * FINDER_SHARE);
    assert_eq!(
        balance(&chain, &params().dev_fund_lock),
        height * FUND_SHARE
    );
    assert_eq!(balance(&chain, &params().lp_lock), height * FUND_SHARE);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn includes_waiting_transactions_in_mined_blocks() {
    let node = Node::new(new_chain()).unwrap();
    let miner_key = key(1);
    {
        let mut chain = lock(&node.chain);
        mine_blocks(&mut chain, 101, lock_of(&miner_key));
    }
    let tx = {
        let chain = lock(&node.chain);
        let first = chain.block(&chain.hash_at(1).unwrap()).unwrap().unwrap();
        spend(
            &chain,
            finder_coin(&first),
            &condition(&miner_key),
            &[&miner_key],
            lock_of(&key(2)),
            40_000,
        )
    };
    node.submit_tx(tx, None).unwrap();

    let miner = Miner::start(
        Arc::new(NodeWork(node.clone())),
        Arc::new(FixedEnvironment::default()),
        config(lock_of(&miner_key)),
    );
    wait_until("the payment to confirm", || lock(&node.mempool).is_empty());
    miner.stop();
    assert_eq!(
        balance(&lock(&node.chain), &lock_of(&key(2))),
        FINDER_SHARE - 40_000
    );
}

#[test]
fn solo_mines_over_rpc() {
    let node = Node::new(new_chain()).unwrap();
    let addr = rpc::serve(node.clone(), "127.0.0.1:0".parse().unwrap(), "token".into()).unwrap();
    let finder = lock_of(&key(3));
    let work = Arc::new(RpcWork::new(
        format!("http://{addr}/"),
        "token".into(),
        params().hrp,
    ));
    assert_eq!(work.network_name().unwrap(), "regtest");
    assert_eq!(work.tip().unwrap(), lock(&node.chain).tip_hash());

    let miner = Miner::start(
        work.clone(),
        Arc::new(FixedEnvironment::default()),
        config(finder),
    );
    wait_until("three blocks over RPC", || lock(&node.chain).height() >= 3);
    miner.stop();
    let height = lock(&node.chain).height();
    assert_eq!(balance(&lock(&node.chain), &finder), height * FINDER_SHARE);

    // A wrong token is refused with a readable message, not a crash.
    let locked_out = RpcWork::new(format!("http://{addr}/"), "wrong".into(), params().hrp);
    assert!(locked_out
        .tip()
        .unwrap_err()
        .to_string()
        .contains("RPC token"));
    // So is a block that is not valid work.
    let unmined = work.template(finder, 0).unwrap();
    assert!(work.submit(&unmined).is_err() || lock(&node.chain).height() == height + 1);
    node.request_shutdown();
}

/// Regtest's rules at a real difficulty: one hash in 2^16 meets the target,
/// not regtest's one in two, so a miner that hashes anything but the exact
/// header it submits is caught (header v4 put the nonce before `extra`).
fn hard_params() -> &'static Params {
    Box::leak(Box::new(Params {
        pow_limit_bits: 0x1f00_ffff,
        pow_limits: [0x1f00_ffff; 4],
        ..params().clone()
    }))
}

/// Records every block the miner hands back and what the node said.
struct Recording {
    inner: NodeWork,
    rejected: Mutex<Vec<String>>,
    accepted: AtomicUsize,
}

impl WorkSource for Recording {
    fn tip(&self) -> Result<Hash256, WorkError> {
        self.inner.tip()
    }
    fn template(&self, finder: LockHash, algo: u8) -> Result<Block, WorkError> {
        self.inner.template(finder, algo)
    }
    fn submit(&self, block: &Block) -> Result<(), WorkError> {
        let result = self.inner.submit(block);
        match &result {
            Ok(()) => {
                self.accepted.fetch_add(1, Ordering::SeqCst);
            }
            Err(e) => lock(&self.rejected).push(e.to_string()),
        }
        result
    }
}

/// End to end: the wallet's built-in miner (the shared `crates/miner` core
/// and its midstate hasher) mines blocks the node accepts, at a difficulty
/// where a wrong hash essentially never passes by luck, and the node
/// rejects none of what it submits.
#[test]
fn the_built_in_miner_mines_blocks_a_node_accepts_at_a_real_difficulty() {
    let params = hard_params();
    let chain = Chain::open(Box::new(MemoryStore::default()), params).unwrap();
    let node = Node::new(chain).unwrap();
    let work = Arc::new(Recording {
        inner: NodeWork(node.clone()),
        rejected: Mutex::new(Vec::new()),
        accepted: AtomicUsize::new(0),
    });
    let finder = lock_of(&key(4));
    // One thread: two finding blocks on the same job at once would make
    // the second stale, a rejection that says nothing about the hasher.
    let miner = Miner::start(
        work.clone(),
        Arc::new(FixedEnvironment::default()),
        MinerConfig {
            threads: 1,
            ..config(finder)
        },
    );
    let deadline = Instant::now() + Duration::from_secs(90);
    while lock(&node.chain).height() < 3
        && lock(&work.rejected).is_empty()
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(20));
    }
    miner.stop();
    assert_eq!(*lock(&work.rejected), Vec::<String>::new());
    let chain = lock(&node.chain);
    assert!(
        chain.height() >= 3,
        "only {} blocks in 90 s",
        chain.height()
    );
    assert_eq!(work.accepted.load(Ordering::SeqCst) as u64, chain.height());
    for height in 1..=chain.height() {
        let header = chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap()
            .header;
        assert_eq!(header.bits, 0x1f00_ffff);
        assert!(check_pow(&header.commitment(), header.bits, params).is_ok());
    }
}
