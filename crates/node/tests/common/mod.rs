//! Helpers shared by the node integration tests.
#![allow(dead_code)]

use keystead_common::{Amount, Hash256};
use keystead_consensus::pow::mine;
use keystead_consensus::{
    Block, LockHash, Network, OutPoint, OutputKind, Params, SpendCondition, Tx, TxIn, TxOut,
    Witness,
};
use keystead_node::chain::Chain;
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template;
use keystead_node::node::unix_now;
use keystead_node::store::MemoryStore;
use keystead_wallet_core::{sign_input, SecretKey};

pub const POW_REWARD: u64 = 349_600_456;
pub const STAKING_BUDGET: u64 = 149_828_767;
pub const FUND_SHARE: u64 = 1_748_002;
pub const FINDER_SHARE: u64 = 346_104_452;

pub fn params() -> &'static Params {
    Network::Regtest.params()
}

pub fn new_chain() -> Chain {
    Chain::open(Box::new(MemoryStore::default()), params()).unwrap()
}

pub fn key(n: u8) -> SecretKey {
    SecretKey::from_bytes(&[n; 32]).unwrap()
}

pub fn condition(key: &SecretKey) -> SpendCondition {
    SpendCondition::single(key.public_key())
}

pub fn lock_of(key: &SecretKey) -> LockHash {
    condition(key).lock_hash()
}

/// Builds and mines (but does not submit) the next block.
pub fn next_block(chain: &Chain, mempool: &Mempool, finder: LockHash) -> Block {
    let mut block = build_template(chain, mempool, finder, unix_now(), &[]).unwrap();
    mine(&mut block.header, params()).unwrap();
    block
}

/// Mines `count` blocks onto `chain`, returning them.
pub fn mine_blocks(chain: &mut Chain, count: usize, finder: LockHash) -> Vec<Block> {
    let mempool = Mempool::default();
    let mut blocks = Vec::with_capacity(count);
    for _ in 0..count {
        let block = next_block(chain, &mempool, finder);
        chain.accept_block(&block, unix_now()).unwrap();
        blocks.push(block);
    }
    assert_fund_totals(chain);
    blocks
}

/// The finder's output of a block's coinbase: after the two fund outputs
/// and one reward output per vote carried.
pub fn finder_coin(block: &Block) -> OutPoint {
    OutPoint {
        txid: block.txs[0].txid(),
        vout: 2 + u32::try_from(block.votes.len()).unwrap(),
    }
}

/// What a block paid its voters, after the funds' fee (the reward outputs).
pub fn rewards_paid(block: &Block) -> u64 {
    block.txs[0].outputs[2..2 + block.votes.len()]
        .iter()
        .map(|o| o.amount.units())
        .sum()
}

/// The staking rewards a coinbase-only block issued, gross (voters' outputs
/// plus the funds' fee on them).
pub fn staking_issued(block: &Block) -> u64 {
    assert_eq!(block.txs.len(), 1, "only for blocks without fees");
    let total: u64 = block.txs[0].outputs.iter().map(|o| o.amount.units()).sum();
    total - POW_REWARD
}

/// A signed transaction moving one coin to `to`, leaving `fee` for the miner.
pub fn spend(
    chain: &Chain,
    prevout: OutPoint,
    spender: &SpendCondition,
    keys: &[&SecretKey],
    to: LockHash,
    fee: u64,
) -> Tx {
    let coin = chain.utxo(&prevout).unwrap().expect("coin exists").output;
    let mut tx = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout,
            witness: Witness {
                condition: spender.clone(),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: coin
                .amount
                .checked_sub(Amount::from_units(fee))
                .expect("fee fits"),
            lock: to,
            kind: OutputKind::Pay,
        }],
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_input(&mut tx, 0, &coin, spender, keys, params()).unwrap();
    tx
}

/// Sum of every unspent output: must always equal the chain's minted total.
/// Every caller checks that invariant, so the running fund and stake totals
/// (ADR 0107) are checked against a full scan here too.
pub fn utxo_total(chain: &Chain) -> Amount {
    assert_fund_totals(chain);
    Amount::checked_sum(chain.utxos().unwrap().iter().map(|(_, e)| e.output.amount)).unwrap()
}

/// The running fund and stake totals equal the old full-scan path.
pub fn assert_fund_totals(chain: &Chain) {
    assert_eq!(
        chain.fund_totals(),
        chain.fund_totals_by_scan().unwrap(),
        "running fund totals drifted from the coin set at height {}",
        chain.height()
    );
}

pub fn balance(chain: &Chain, lock: &LockHash) -> u64 {
    Amount::checked_sum(
        chain
            .utxos_for(lock)
            .unwrap()
            .iter()
            .map(|(_, e)| e.output.amount),
    )
    .unwrap()
    .units()
}

/// The public, deterministic regtest fund key documented in docs/ADDRESSES.md.
pub fn regtest_fund_key(fund: &str, index: u8) -> SecretKey {
    let seed = Hash256::sha256(format!("keystead regtest {fund} key {index}").as_bytes());
    SecretKey::from_bytes(&seed.0).unwrap()
}
