//! A scripted node whose finality, cancellations, reorganisations, mempool
//! and refusals the tests control, and a world around the adapter.
#![allow(dead_code)]

use std::cell::RefCell;

use anyhow::{bail, Result};
use keystead_common::{Amount, Hash256};
use keystead_consensus::{LockHash, Network, OutPoint, SpendCondition, Tx, TxIn, TxOut, Witness};
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::HdRoot;
use kstd_exchange::methods::{dispatch, Ctx};
use kstd_exchange::node::{BlockData, ChainInfo, NodeApi};
use kstd_exchange::scanner::{scan, ScanReport};
use kstd_exchange::state::State;
use kstd_exchange::status::Policy;
use kstd_exchange::withdraw::Limits;
use serde_json::{json, Value};

pub const NET: Network = Network::Regtest;
pub const COIN: u64 = 100_000_000;
pub const PHRASE: &str =
    "legal winner thank year wave sausage worth useful legal winner thank yellow";

/// A chain the test writes: blocks by height (index = height), the final
/// height, and each block's "cancelled" flag.
#[derive(Default)]
pub struct Chain {
    pub blocks: Vec<BlockData>,
    pub final_height: Option<u64>,
    pub network: String,
    /// Transactions handed to the node, waiting for a block.
    pub mempool: Vec<Tx>,
    /// Refuse what is sent (as a node refusing an invalid transaction).
    pub refuse: bool,
    /// Every transaction sent, in order.
    pub sent: Vec<Tx>,
    /// Once the block at this height has been read, the node switches to
    /// `alt` (a reorganisation in the middle of a pass).
    pub switch_after: Option<u64>,
    pub alt: Vec<BlockData>,
    /// Reading the block at this height fails once (a node restarting).
    pub fail_at: Option<u64>,
    /// The node says it is still catching up.
    pub unsynced: bool,
}

pub struct FakeNode(pub RefCell<Chain>);

impl FakeNode {
    pub fn new() -> Self {
        let mut chain = Chain {
            network: NET.name().into(),
            ..Chain::default()
        };
        // Genesis and a few empty blocks, so there is history to scan.
        for _ in 0..5 {
            push(&mut chain, vec![]);
        }
        FakeNode(RefCell::new(chain))
    }
    pub fn mine(&self, txs: Vec<Tx>) -> u64 {
        push(&mut self.0.borrow_mut(), txs)
    }
    pub fn set_final(&self, h: Option<u64>) {
        self.0.borrow_mut().final_height = h;
    }
    pub fn cancel(&self, h: u64, cancelled: bool) {
        self.0.borrow_mut().blocks[h as usize].cancelled = cancelled;
    }
    /// Drops every block from `h` up (a reorganisation's first half).
    pub fn truncate(&self, h: u64) {
        self.0.borrow_mut().blocks.truncate(h as usize);
    }
    pub fn tip(&self) -> u64 {
        self.0.borrow().blocks.len() as u64 - 1
    }
}

pub fn push(chain: &mut Chain, txs: Vec<Tx>) -> u64 {
    let height = chain.blocks.len() as u64;
    // A distinct hash per block, including a block replacing another at
    // the same height (it hashes the transactions and the chain so far).
    let mut seed = height.to_le_bytes().to_vec();
    for t in &txs {
        seed.extend_from_slice(&t.txid().0);
    }
    seed.extend_from_slice(&chain.blocks.last().map_or([0; 32], |b| b.hash.0));
    // Height 0 is the network's real genesis block (the scanner checks it).
    let hash = if height == 0 {
        NET.params().genesis_block().id()
    } else {
        Hash256::sha256(&seed)
    };
    let prev = chain.blocks.last().map_or(Hash256::ZERO, |b| b.hash);
    chain.blocks.push(BlockData {
        hash,
        prev,
        height,
        time: 1_800_000_000 + height * 60,
        txs,
        cancelled: false,
    });
    height
}

impl NodeApi for FakeNode {
    fn info(&self) -> Result<ChainInfo> {
        let c = self.0.borrow();
        let tip = c.blocks.last().unwrap();
        Ok(ChainInfo {
            network: c.network.clone(),
            height: tip.height,
            best_block_hash: tip.hash,
            final_height: c.final_height,
            synced: !c.unsynced,
            warnings: vec![],
            raw: json!({"network": c.network, "height": tip.height, "final_height": c.final_height}),
        })
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>> {
        Ok(self.0.borrow().blocks.get(height as usize).map(|b| b.hash))
    }
    fn block(&self, hash: &Hash256) -> Result<BlockData> {
        let mut c = self.0.borrow_mut();
        let found = match c.blocks.iter().find(|b| b.hash == *hash) {
            Some(b) => b.clone(),
            None => bail!("block not found"),
        };
        if c.fail_at == Some(found.height) {
            c.fail_at = None;
            bail!("could not reach the node");
        }
        if c.switch_after == Some(found.height) {
            c.switch_after = None;
            c.blocks = std::mem::take(&mut c.alt);
        }
        Ok(found)
    }
    fn send_raw(&self, tx: &Tx) -> Result<Hash256> {
        let mut c = self.0.borrow_mut();
        if c.refuse {
            return Err(kstd_exchange::node::NodeRefused {
                method: "sendrawtransaction".into(),
                message: "invalid transaction".into(),
            }
            .into());
        }
        c.sent.push(tx.clone());
        if !c.mempool.iter().any(|t| t.txid() == tx.txid()) {
            c.mempool.push(tx.clone());
        }
        Ok(tx.txid())
    }
    fn in_mempool(&self, txid: &Hash256) -> Result<bool> {
        Ok(self.0.borrow().mempool.iter().any(|t| t.txid() == *txid))
    }
    fn txout(&self, outpoint: &OutPoint) -> Result<Option<(u64, LockHash)>> {
        let c = self.0.borrow();
        let live: Vec<&BlockData> = c.blocks.iter().filter(|b| !b.cancelled).collect();
        let spent = live
            .iter()
            .flat_map(|b| &b.txs)
            .any(|t| t.inputs.iter().any(|i| i.prevout == *outpoint));
        if spent {
            return Ok(None);
        }
        Ok(live
            .iter()
            .flat_map(|b| &b.txs)
            .find(|t| t.txid() == outpoint.txid)
            .and_then(|t| t.outputs.get(outpoint.vout as usize))
            .map(|o| (o.amount.units(), o.lock)))
    }
}

/// A payment from someone to `lock`, unique by `tag`.
pub fn payment(lock: LockHash, units: u64, tag: u8) -> Tx {
    Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: OutPoint {
                txid: Hash256([tag; 32]),
                vout: 0,
            },
            witness: Witness::direct(SpendCondition::single([2; 33]), vec![]),
        }],
        outputs: vec![TxOut::pay(Amount::from_units(units), lock)],
        lock_time: 0,
        extensions: vec![],
    }
}

/// Spends `prevout` to someone else.
pub fn spend_of(prevout: OutPoint) -> Tx {
    Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout,
            witness: Witness::direct(SpendCondition::single([3; 33]), vec![]),
        }],
        outputs: vec![TxOut::pay(Amount::from_units(1), LockHash([9; 32]))],
        lock_time: 0,
        extensions: vec![],
    }
}

pub struct World {
    pub _tmp: tempfile::TempDir,
    pub state: State,
    pub root: HdRoot,
    pub node: FakeNode,
    pub now: u64,
    pub limits: Limits,
}

impl World {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        kstd_exchange::seed::import(&dir, NET, PHRASE, "a long enough test password", fast)
            .unwrap();
        let root = kstd_exchange::seed::unlock(&dir, NET, "a long enough test password").unwrap();
        let state = State::open(&dir, &root).unwrap();
        World {
            _tmp: tmp,
            state,
            root,
            node: FakeNode::new(),
            now: 1_900_000_000,
            limits: Limits::default(),
        }
    }
    pub fn policy(&self) -> Policy {
        Policy::for_network(NET)
    }
    pub fn call_with(&self, policy: Policy, method: &str, params: Value) -> Value {
        let ctx = Ctx {
            state: &self.state,
            root: Some(&self.root),
            network: NET,
            policy,
            limits: self.limits,
            node: Some(&self.node),
            now: self.now,
        };
        dispatch(&ctx, method, &params).unwrap_or_else(|e| panic!("{method}: {e:?}"))
    }
    pub fn try_call(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, kstd_exchange::methods::RpcError> {
        let ctx = Ctx {
            state: &self.state,
            root: Some(&self.root),
            network: NET,
            policy: self.policy(),
            limits: self.limits,
            node: Some(&self.node),
            now: self.now,
        };
        dispatch(&ctx, method, &params)
    }
    /// Mines what is waiting in the node's mempool, then one more block.
    pub fn mine_mempool(&self) -> u64 {
        let waiting = std::mem::take(&mut self.node.0.borrow_mut().mempool);
        let b = self.node.mine(waiting);
        self.node.mine(vec![]);
        b
    }
    pub fn call(&self, method: &str, params: Value) -> Value {
        self.call_with(self.policy(), method, params)
    }
    pub fn scan(&self) -> ScanReport {
        scan(&self.state, &self.node, NET.name(), self.now, None).unwrap()
    }
    /// The same seed imported into a new, empty data folder.
    pub fn restored(&self) -> (tempfile::TempDir, State, HdRoot) {
        let tmp = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        kstd_exchange::seed::import(tmp.path(), NET, PHRASE, "a long enough test password", fast)
            .unwrap();
        let root =
            kstd_exchange::seed::unlock(tmp.path(), NET, "a long enough test password").unwrap();
        let state = State::open(tmp.path(), &root).unwrap();
        (tmp, state, root)
    }
    /// A call context over another state (a restored one).
    pub fn ctx_for<'a>(&'a self, state: &'a State, root: &'a HdRoot) -> Ctx<'a> {
        Ctx {
            state,
            root: Some(root),
            network: NET,
            policy: self.policy(),
            limits: self.limits,
            node: Some(&self.node),
            now: self.now,
        }
    }
    /// A new deposit address and its lock.
    pub fn address(&self, label: &str) -> (String, LockHash) {
        let a = self.call("getnewaddress", json!([label]));
        let a = a.as_str().unwrap().to_string();
        let lock = kstd_exchange::addresses::parse_any(&a).unwrap().lock;
        (a, lock)
    }
}

pub fn units(v: &Value) -> u64 {
    // The bitcoind-style amount, back to units, exactly.
    (v.as_f64().unwrap() * COIN as f64).round() as u64
}
