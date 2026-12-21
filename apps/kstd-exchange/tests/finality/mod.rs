//! A regtest network that really finalises: stakers' wallets voting on
//! blocks and signing finality votes as the app does. Copied, trimmed, from
//! `crates/node/tests/finality_network.rs` (its `Staker`, `staked_world`,
//! `mine_to`, `copy_of`, `round`): keep the two in step if the node's
//! signing or template API changes.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_common::{address, Amount};
use keystead_consensus::ffg::Attestation;
use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network, Params, SpendCondition};
use keystead_node::attest::bits_for;
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::source::NodeSource;
use keystead_node::store::MemoryStore;
use keystead_node::work::template;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{SecretKey, Wallet};
use tempfile::TempDir;

pub const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
pub const COIN: u64 = 100_000_000;

pub fn params() -> &'static Params {
    Network::Regtest.params()
}

pub fn new_node() -> Arc<Node> {
    Node::new(Chain::open(Box::new(MemoryStore::default()), params()).unwrap()).unwrap()
}

/// Somebody else: a lock no one in the test holds a wallet for.
pub fn lock_of_seed(n: u8) -> LockHash {
    SpendCondition::single(SecretKey::from_bytes(&[n; 32]).unwrap().public_key()).lock_hash()
}

pub fn listen(node: &Arc<Node>) -> SocketAddr {
    node.listen("127.0.0.1:0".parse().unwrap()).unwrap()
}

pub fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn lock_of_address(addr: &str) -> LockHash {
    LockHash(address::decode(params().hrp, addr).unwrap())
}

pub fn tip(node: &Node) -> keystead_common::Hash256 {
    lock(&node.chain).tip_hash()
}

/// Mines one block on `node` paying `finder`, from its own template, waiting
/// for relayed votes and stamping later (a step at a time) until backups'
/// votes count, as in the node's test.
pub fn mine_to(node: &Node, finder: LockHash) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = Instant::now();
    let mut later = 0;
    let mut block = loop {
        let built = if started.elapsed() < Duration::from_millis(300) {
            template(node, finder).map_err(|e| e.to_string())
        } else {
            later += 1;
            let votes = node.votes_for_tip();
            let chain = lock(&node.chain);
            let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
            let finality = node.finality_for(&chain);
            let mempool = lock(&node.mempool);
            keystead_node::miner::build_template_carrying(
                &chain,
                &mempool,
                finder,
                tip_time + later * chain.params().vote_step_secs,
                &votes,
                0,
                &finality,
            )
            .map_err(|e| e.to_string())
        };
        match built {
            Ok(block) => break block,
            Err(e) => {
                assert!(Instant::now() < deadline, "no template: {e}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
}

/// A staker: a wallet holding one 10 KSTD stake, signing on `node`.
pub struct Staker {
    _dir: TempDir,
    pub wallet: Wallet,
    pub node: usize,
    watching: bool,
}

impl Staker {
    /// The app's signing tick, less its random delay: block votes, then the
    /// finality duty if the signing protection allows.
    pub fn tick(&mut self, node: &Node) {
        let (tip, wanted) = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            let voters = chain.voters_for(&tip).unwrap();
            let seed = chain.seed_of(&tip).unwrap();
            let ranked = voters.ranking(seed.as_hash(), voters.len());
            (tip, ranked)
        };
        for stake in &wanted {
            if let Some(vote) = self.wallet.sign_vote(stake, &tip, true).unwrap() {
                let _ = node.submit_vote(vote, None);
            }
        }
        let l = params().ffg.checkpoint_interval;
        let (height, justified) = {
            let chain = lock(&node.chain);
            (chain.height(), chain.justified_epoch().unwrap())
        };
        let epoch = height / l;
        if !self.watching {
            self.wallet.begin_finality_watch(epoch, justified).unwrap();
            self.watching = true;
        }
        let key = self.wallet.finality_public_key();
        self.wallet
            .observe_finality_votes(&node.seen_votes(&key))
            .unwrap();
        let Some(duty) = node.finality_duty(&key).unwrap() else {
            return;
        };
        self.wallet
            .note_finality_duty(duty.data.target_epoch)
            .unwrap();
        let Some(sig) = self.wallet.sign_finality_vote(&duty.data, epoch).unwrap() else {
            return;
        };
        let attestation = Attestation {
            committee: duty.committee,
            data: duty.data,
            bits: bits_for(duty.size, &[duty.position]),
            sig,
        };
        let _ = node.submit_attestation(attestation, None);
    }
}

/// `count` stakers, each with one 10 KSTD stake, on a chain built on a
/// fresh node; and that node.
pub fn staked_world(count: usize) -> (Arc<Node>, Vec<Staker>) {
    let node = new_node();
    let source = NodeSource(node.clone());
    let mut stakers: Vec<Staker> = (0..count)
        .map(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (mut wallet, _phrase) =
                Wallet::create(dir.path(), Network::Regtest, "password", FAST).unwrap();
            wallet.mark_backup_confirmed().unwrap();
            Staker {
                _dir: dir,
                wallet,
                node: 0,
                watching: false,
            }
        })
        .collect();
    // Regtest's genesis is old: one block stamped now catches the chain up
    // with the clock (see the node's test).
    {
        let mut block = template(&node, lock_of_seed(9)).unwrap();
        block.header.time = keystead_node::node::unix_now();
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
    for staker in &stakers {
        let address = staker.wallet.receive_address().unwrap();
        for _ in 0..25 {
            mine_to(&node, lock_of_address(&address));
        }
    }
    for _ in 0..101 {
        mine_to(&node, lock_of_seed(9));
    }
    for staker in stakers.iter_mut() {
        staker.wallet.sync(&source).unwrap();
        let stake = staker
            .wallet
            .prepare_stake(Amount::from_units(10 * COIN))
            .unwrap();
        staker.wallet.send_staking(&stake, &source).unwrap();
    }
    mine_to(&node, lock_of_seed(9));
    (node, stakers)
}

/// A node holding `from`'s active chain, fed block by block (no network).
pub fn copy_of(from: &Node) -> Arc<Node> {
    let node =
        Node::new(Chain::open(Box::new(MemoryStore::default()), from.params).unwrap()).unwrap();
    let chain = lock(&from.chain);
    for height in 1..=chain.height() {
        let block = chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        node.submit_block(&block, None).unwrap();
    }
    node
}

/// One round: every staker signs on its node, `miner` mines paying
/// `finder`, and every node reaches its tip.
pub fn round(nodes: &[Arc<Node>], stakers: &mut [Staker], miner: usize, finder: LockHash) {
    for staker in stakers.iter_mut() {
        let node = nodes[staker.node].clone();
        staker.tick(&node);
    }
    thread::sleep(Duration::from_millis(30));
    mine_to(&nodes[miner], finder);
    let want = tip(&nodes[miner]);
    wait_for("the block to reach every node", || {
        nodes.iter().all(|n| tip(n) == want)
    });
}

pub fn shut(nodes: &[Arc<Node>]) {
    for node in nodes {
        node.request_shutdown();
    }
}
