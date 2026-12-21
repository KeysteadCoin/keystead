//! Chain-state integration tests: supply accounting, spending, reorgs,
//! invalid branches, and persistence.

mod common;

use common::*;
use keystead_common::Amount;
use keystead_common::Encode;
use keystead_common::Hash256;
use keystead_consensus::pow::mine;
use keystead_consensus::{BlockError, Network, SpendCondition, TxError};
use keystead_node::chain::{Accepted, Chain, ChainError};
use keystead_node::mempool::{Mempool, MempoolError};
use keystead_node::node::unix_now;
use keystead_node::store::{Column, KeyValue, MemoryStore, RocksStore, Store, StoreError, WriteOp};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[test]
fn genesis_state_is_empty() {
    let chain = new_chain();
    assert_eq!(chain.height(), 0);
    assert_eq!(chain.tip_hash(), params().genesis_block().id());
    assert!(
        chain.utxos().unwrap().is_empty(),
        "genesis must create no coins"
    );
    assert_eq!(chain.totals().minted, Amount::ZERO);
    assert_eq!(chain.totals().reserved, Amount::ZERO);
}

#[test]
fn supply_ledger_matches_the_utxo_set() {
    let mut chain = new_chain();
    let miner = key(1);
    mine_blocks(&mut chain, 10, lock_of(&miner));

    assert_eq!(chain.height(), 10);
    assert_eq!(chain.totals().minted.units(), 10 * POW_REWARD);
    assert_eq!(chain.totals().reserved.units(), 10 * STAKING_BUDGET);
    // Reconciliation: coins that exist == coins the ledger says were minted.
    assert_eq!(utxo_total(&chain), chain.totals().minted);

    assert_eq!(balance(&chain, &lock_of(&miner)), 10 * FINDER_SHARE);
    assert_eq!(balance(&chain, &params().dev_fund_lock), 10 * FUND_SHARE);
    assert_eq!(balance(&chain, &params().lp_lock), 10 * FUND_SHARE);
}

#[test]
fn subsidy_halves_on_regtest_schedule() {
    let mut chain = new_chain();
    let interval = params().halving_interval as usize;
    mine_blocks(&mut chain, interval, lock_of(&key(1)));
    // Blocks 1..=149 pay the full subsidy; block 150 pays half.
    let full = (interval as u64 - 1) * POW_REWARD;
    let halved = 249_714_611 * 70 / 100;
    assert_eq!(chain.totals().minted.units(), full + halved);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn spending_a_reward_pays_fees_through_the_same_split() {
    let mut chain = new_chain();
    let mut mempool = Mempool::default();
    let (miner, alice) = (key(1), key(2));
    let blocks = mine_blocks(&mut chain, 50, lock_of(&miner));
    let fee = 400_000;

    // Too early: the reward from block 1 matures at block 101.
    let tx = spend(
        &chain,
        finder_coin(&blocks[0]),
        &condition(&miner),
        &[&miner],
        lock_of(&alice),
        fee,
    );
    assert!(matches!(
        mempool.accept(tx.clone(), &chain),
        Err(MempoolError::Invalid(TxError::ImmatureCoinbase(0)))
    ));

    mine_blocks(&mut chain, 50, lock_of(&miner));
    let txid = mempool.accept(tx.clone(), &chain).unwrap();
    assert!(mempool.contains(&txid));
    // The same coin cannot be queued twice.
    let double = spend(
        &chain,
        finder_coin(&blocks[0]),
        &condition(&miner),
        &[&miner],
        lock_of(&miner),
        fee + 1,
    );
    assert!(matches!(
        mempool.accept(double, &chain),
        Err(MempoolError::Conflict)
    ));

    let dev_before = balance(&chain, &params().dev_fund_lock);
    let block = next_block(&chain, &mempool, lock_of(&miner));
    assert_eq!(block.txs.len(), 2);
    let Accepted::NewTip {
        connected,
        disconnected,
    } = chain.accept_block(&block, unix_now()).unwrap()
    else {
        panic!("block should become the tip");
    };
    mempool.chain_changed(&connected, &disconnected, &chain);
    assert!(mempool.is_empty());

    assert_eq!(balance(&chain, &lock_of(&alice)), FINDER_SHARE - fee);
    // Dev fund got 0.5% of (reward + fee), rounded down.
    assert_eq!(
        balance(&chain, &params().dev_fund_lock) - dev_before,
        (POW_REWARD + fee) / 200
    );
    // Fees move coins around but never create any.
    assert_eq!(chain.totals().minted.units(), 101 * POW_REWARD);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn mempool_enforces_minimum_fee() {
    let mut chain = new_chain();
    let miner = key(1);
    let blocks = mine_blocks(&mut chain, 101, lock_of(&miner));
    let tx = spend(
        &chain,
        finder_coin(&blocks[0]),
        &condition(&miner),
        &[&miner],
        lock_of(&key(2)),
        10,
    );
    assert!(matches!(
        Mempool::default().accept(tx, &chain),
        Err(MempoolError::FeeTooLow { .. })
    ));
}

#[test]
fn regtest_dev_fund_is_the_documented_two_of_three_multisig() {
    let keys: Vec<_> = (1..=3).map(|i| regtest_fund_key("dev-fund", i)).collect();
    let multisig =
        SpendCondition::multisig(2, keys.iter().map(|k| k.public_key()).collect()).unwrap();
    assert_eq!(multisig.lock_hash(), params().dev_fund_lock);

    let lp_keys: Vec<_> = (1..=3)
        .map(|i| regtest_fund_key("liquidity-pool", i).public_key())
        .collect();
    assert_eq!(
        SpendCondition::multisig(2, lp_keys).unwrap().lock_hash(),
        params().lp_lock
    );

    // Spend a matured dev-fund output with two of the three keys.
    let mut chain = new_chain();
    let mut mempool = Mempool::default();
    let blocks = mine_blocks(&mut chain, 101, lock_of(&key(1)));
    let dev_coin = keystead_consensus::OutPoint {
        txid: blocks[0].txs[0].txid(),
        vout: 0,
    };
    let payee = lock_of(&key(7));

    // One signature is not enough: the signer refuses, and a hand-built
    // one-signature witness is rejected by validation.
    let mut short = spend(
        &chain,
        dev_coin,
        &multisig,
        &[&keys[0], &keys[2]],
        payee,
        1_000,
    );
    short.inputs[0].witness.sigs.pop();
    assert!(matches!(
        mempool.accept(short, &chain),
        Err(MempoolError::Invalid(TxError::BadSignatureList))
    ));

    let tx = spend(
        &chain,
        dev_coin,
        &multisig,
        &[&keys[0], &keys[2]],
        payee,
        1_000,
    );
    mempool.accept(tx, &chain).unwrap();
    let dev_before = chain.fund_totals().dev_fund;
    let block = next_block(&chain, &mempool, lock_of(&key(1)));
    chain.accept_block(&block, unix_now()).unwrap();
    assert_eq!(balance(&chain, &payee), FUND_SHARE - 1_000);
    // The running total follows the fund's spend (ADR 0107): it lost the
    // coin and gained this block's equal share plus its 0.5% of the fee.
    assert_fund_totals(&chain);
    assert_eq!(chain.fund_totals().dev_fund.units(), dev_before.units() + 5);
}

#[test]
fn reorgs_to_the_chain_with_more_work() {
    let (mut ours, mut theirs) = (new_chain(), new_chain());
    let (us, them) = (key(1), key(2));
    mine_blocks(&mut ours, 3, lock_of(&us));
    let their_blocks = mine_blocks(&mut theirs, 5, lock_of(&them));
    let our_old_tip = ours.tip_hash();

    // Their first three blocks do not beat our three: stored, not adopted.
    for block in &their_blocks[..3] {
        assert!(matches!(
            ours.accept_block(block, unix_now()).unwrap(),
            Accepted::SideChain
        ));
        assert_eq!(ours.tip_hash(), our_old_tip);
    }
    // The fourth does: three of ours are undone, four of theirs applied.
    match ours.accept_block(&their_blocks[3], unix_now()).unwrap() {
        Accepted::NewTip {
            connected,
            disconnected,
        } => {
            assert_eq!((connected.len(), disconnected.len()), (4, 3));
        }
        other => panic!("expected a reorg, got {other:?}"),
    }
    ours.accept_block(&their_blocks[4], unix_now()).unwrap();

    assert_eq!(ours.tip_hash(), theirs.tip_hash());
    assert_eq!(ours.height(), 5);
    assert_eq!(ours.utxos().unwrap(), theirs.utxos().unwrap());
    assert_eq!(ours.totals(), theirs.totals());
    assert_eq!(utxo_total(&ours), ours.totals().minted);
    // Our abandoned rewards are gone.
    assert_eq!(balance(&ours, &lock_of(&us)), 0);
    assert!(!ours.is_active(&our_old_tip));
    assert!(matches!(
        ours.accept_block(&their_blocks[0], unix_now()).unwrap(),
        Accepted::AlreadyKnown
    ));
}

#[test]
fn reorg_returns_transactions_to_the_mempool_when_still_valid() {
    // Both chains share 101 blocks, then diverge.
    let (mut ours, mut theirs) = (new_chain(), new_chain());
    let miner = key(1);
    let shared = mine_blocks(&mut ours, 101, lock_of(&miner));
    for block in &shared {
        theirs.accept_block(block, unix_now()).unwrap();
    }

    let mut mempool = Mempool::default();
    let tx = spend(
        &ours,
        finder_coin(&shared[0]),
        &condition(&miner),
        &[&miner],
        lock_of(&key(2)),
        500_000,
    );
    let txid = mempool.accept(tx, &ours).unwrap();
    let block = next_block(&ours, &mempool, lock_of(&miner));
    if let Accepted::NewTip {
        connected,
        disconnected,
    } = ours.accept_block(&block, unix_now()).unwrap()
    {
        mempool.chain_changed(&connected, &disconnected, &ours);
    }
    assert!(mempool.is_empty());
    assert_eq!(balance(&ours, &lock_of(&key(2))), FINDER_SHARE - 500_000);

    // A longer branch without the transaction replaces our block.
    for block in mine_blocks(&mut theirs, 2, lock_of(&key(3))) {
        if let Accepted::NewTip {
            connected,
            disconnected,
        } = ours.accept_block(&block, unix_now()).unwrap()
        {
            mempool.chain_changed(&connected, &disconnected, &ours);
        }
    }
    assert_eq!(ours.tip_hash(), theirs.tip_hash());
    // The payment is unconfirmed again, not lost.
    assert_eq!(balance(&ours, &lock_of(&key(2))), 0);
    assert!(mempool.contains(&txid));
    assert_eq!(utxo_total(&ours), ours.totals().minted);
}

#[test]
fn invalid_branch_never_replaces_a_valid_chain() {
    let (mut ours, mut theirs) = (new_chain(), new_chain());
    mine_blocks(&mut ours, 2, lock_of(&key(1)));
    let honest_tip = ours.tip_hash();
    let utxos_before = ours.utxos().unwrap();

    let fork = mine_blocks(&mut theirs, 2, lock_of(&key(2)));
    for block in &fork {
        ours.accept_block(block, unix_now()).unwrap();
    }
    // A third block with valid proof of work that pays its finder one unit
    // too much. It has more work than our chain, so it triggers a reorg
    // attempt, which must fail cleanly.
    let mut bad = next_block(&theirs, &Mempool::default(), lock_of(&key(2)));
    bad.txs[0].outputs[2].amount = bad.txs[0].outputs[2]
        .amount
        .checked_add(Amount::from_units(1))
        .unwrap();
    bad.header.merkle_root = bad.compute_merkle_root();
    mine(&mut bad.header, params()).unwrap();

    assert!(matches!(
        ours.accept_block(&bad, unix_now()),
        Err(ChainError::Invalid(BlockError::BadFinderOutputs))
    ));
    assert_eq!(ours.tip_hash(), honest_tip);
    assert_eq!(ours.utxos().unwrap(), utxos_before);
    assert_eq!(utxo_total(&ours), ours.totals().minted);

    // It stays rejected, and nothing may build on it.
    assert!(matches!(
        ours.accept_block(&bad, unix_now()),
        Err(ChainError::KnownInvalid)
    ));
    let mut child = next_block(&theirs, &Mempool::default(), lock_of(&key(2)));
    child.header.prev_hash = bad.id();
    mine(&mut child.header, params()).unwrap();
    assert!(matches!(
        ours.accept_block(&child, unix_now()),
        Err(ChainError::InvalidParent)
    ));
}

#[test]
fn rejects_orphans_and_wrong_difficulty() {
    let mut chain = new_chain();
    let mempool = Mempool::default();

    let mut orphan = next_block(&chain, &mempool, lock_of(&key(1)));
    orphan.header.prev_hash = keystead_common::Hash256::sha256(b"unknown parent");
    mine(&mut orphan.header, params()).unwrap();
    assert!(matches!(
        chain.accept_block(&orphan, unix_now()),
        Err(ChainError::Orphan)
    ));

    let mut wrong_bits = next_block(&chain, &mempool, lock_of(&key(1)));
    wrong_bits.header.bits = 0x2000ffff;
    mine(&mut wrong_bits.header, params()).unwrap();
    assert!(matches!(
        chain.accept_block(&wrong_bits, unix_now()),
        Err(ChainError::Invalid(BlockError::WrongBits { .. }))
    ));

    let mut future = next_block(&chain, &mempool, lock_of(&key(1)));
    future.header.time = unix_now() + params().max_future_secs + 600;
    mine(&mut future.header, params()).unwrap();
    assert!(matches!(
        chain.accept_block(&future, unix_now()),
        Err(ChainError::Invalid(BlockError::TimeTooNew))
    ));
    assert_eq!(chain.height(), 0);
    // Too early is not the same as invalid: once the clock catches up the
    // very same block is accepted.
    assert!(matches!(
        chain.accept_block(&future, future.header.time),
        Ok(Accepted::NewTip { .. })
    ));
    assert_eq!(chain.height(), 1);
}

#[test]
fn state_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let open = |network: Network| {
        let store = RocksStore::open(&dir.path().join("chain")).unwrap();
        Chain::open(Box::new(store), network.params())
    };

    let (tip, totals, utxos, served) = {
        let mut chain = open(Network::Regtest).unwrap();
        mine_blocks(&mut chain, 12, lock_of(&key(1)));
        let period_start = chain.hash_at(10).unwrap();
        let served = (
            chain.votes_reply(&chain.tip_hash()).unwrap(),
            chain.stake_diff_page(&period_start, 0).unwrap(),
            chain.served_page_counts(&period_start).unwrap(),
        );
        (
            chain.tip_hash(),
            chain.totals(),
            chain.utxos().unwrap(),
            served,
        )
    };

    let mut chain = open(Network::Regtest).unwrap();
    assert_eq!(chain.height(), 12);
    assert_eq!(chain.tip_hash(), tip);
    assert_eq!(chain.totals(), totals);
    assert_eq!(chain.utxos().unwrap(), utxos);
    // What light clients are served is stored, not rebuilt (header-v4 §5).
    let period_start = chain.hash_at(10).unwrap();
    assert!(served.0.is_some() && served.1.is_some());
    assert_eq!((served.2.diff, served.2.set), (1, 1));
    assert_eq!(
        (
            chain.votes_reply(&chain.tip_hash()).unwrap(),
            chain.stake_diff_page(&period_start, 0).unwrap(),
            chain.served_page_counts(&period_start).unwrap(),
        ),
        served
    );
    // And it keeps working.
    mine_blocks(&mut chain, 1, lock_of(&key(1)));
    assert_eq!(chain.height(), 13);
    drop(chain);

    // A store from before the running fund totals (ADR 0107) gets them
    // from one scan when opened, and keeps them from then on.
    let chain = open(Network::Regtest).unwrap();
    let running = chain.fund_totals();
    drop(chain);
    {
        let mut store = RocksStore::open(&dir.path().join("chain")).unwrap();
        store
            .write(vec![WriteOp::Delete(Column::Meta, b"fund-totals".to_vec())])
            .unwrap();
        assert!(store.get(Column::Meta, b"fund-totals").unwrap().is_none());
    }
    // Opened first as the wrong network, nothing is saved (review M1) ...
    assert!(matches!(
        open(Network::Testnet),
        Err(ChainError::WrongChain)
    ));
    {
        let store = RocksStore::open(&dir.path().join("chain")).unwrap();
        assert!(store.get(Column::Meta, b"fund-totals").unwrap().is_none());
    }
    // ... and the right network works them out.
    let mut chain = open(Network::Regtest).unwrap();
    assert_eq!(chain.fund_totals(), running);
    assert!(chain.fund_totals().dev_fund.units() > 0);
    mine_blocks(&mut chain, 1, lock_of(&key(1)));
    assert_fund_totals(&chain);
    drop(chain);

    // Opening the same directory as another network must fail loudly.
    assert!(matches!(
        open(Network::Testnet),
        Err(ChainError::WrongChain)
    ));
}

#[test]
fn full_mempool_evicts_only_cheaper_transactions() {
    let mut chain = new_chain();
    let miner = key(1);
    let blocks = mine_blocks(&mut chain, 104, lock_of(&miner));
    let pay = |block: usize, fee: u64| {
        spend(
            &chain,
            finder_coin(&blocks[block]),
            &condition(&miner),
            &[&miner],
            lock_of(&key(2)),
            fee,
        )
    };
    let (low, mid, high, lowest) = (pay(0, 300), pay(1, 3_000), pay(2, 30_000), pay(3, 250));
    let size = low.to_bytes().len();

    // Room for exactly two transactions.
    let mut mempool = Mempool::with_capacity(2 * size + size / 2);
    let low_id = mempool.accept(low, &chain).unwrap();
    let mid_id = mempool.accept(mid, &chain).unwrap();

    // A cheaper newcomer is refused and nothing is thrown out for it.
    assert!(matches!(
        mempool.accept(lowest, &chain),
        Err(MempoolError::Full)
    ));
    assert!(mempool.contains(&low_id) && mempool.contains(&mid_id));

    // A better-paying one pushes out the cheapest.
    let high_id = mempool.accept(high, &chain).unwrap();
    assert!(!mempool.contains(&low_id));
    assert!(mempool.contains(&mid_id) && mempool.contains(&high_id));
    assert_eq!(mempool.len(), 2);
}

#[test]
fn a_heavier_chain_wins_however_deep_the_fork() {
    // Regression test: an earlier "refuse forks far below the tip" rule let
    // whoever reached a new node first lock it onto a weaker chain.
    let (mut ours, mut theirs) = (new_chain(), new_chain());
    mine_blocks(&mut ours, 300, lock_of(&key(1)));
    let heavier = mine_blocks(&mut theirs, 301, lock_of(&key(2)));
    for block in &heavier {
        ours.accept_block(block, unix_now()).unwrap();
    }
    assert_eq!(ours.tip_hash(), theirs.tip_hash());
    assert_eq!(ours.height(), 301);
    assert_eq!(utxo_total(&ours), ours.totals().minted);
}
/// A store whose next tip update can be made to fail, to imitate a crash
/// between "block saved" and "block made the tip".
#[derive(Clone, Default)]
struct FlakyStore {
    inner: Arc<Mutex<MemoryStore>>,
    fail_next_tip_update: Arc<AtomicBool>,
}

impl Store for FlakyStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.inner.lock().unwrap().get(column, key)
    }

    fn write(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        let updates_tip = ops
            .iter()
            .any(|op| matches!(op, WriteOp::Put(Column::Meta, ..)));
        if updates_tip && self.fail_next_tip_update.swap(false, Ordering::SeqCst) {
            return Err(StoreError("simulated crash".into()));
        }
        self.inner.lock().unwrap().write(ops)
    }

    fn scan(&self, column: Column) -> Result<Vec<KeyValue>, StoreError> {
        self.inner.lock().unwrap().scan(column)
    }
}

#[test]
fn a_block_saved_before_a_crash_becomes_the_tip_afterwards() {
    let store = FlakyStore::default();
    let mut chain = Chain::open(Box::new(store.clone()), params()).unwrap();
    mine_blocks(&mut chain, 3, lock_of(&key(1)));
    let block = next_block(&chain, &Mempool::default(), lock_of(&key(1)));

    store.fail_next_tip_update.store(true, Ordering::SeqCst);
    assert!(matches!(
        chain.accept_block(&block, unix_now()),
        Err(ChainError::Store(_))
    ));
    // The block is on disk but the tip did not move.
    assert_eq!(chain.height(), 3);
    assert!(chain.contains(&block.id()));

    // Restart: the node notices the heavier chain it already has.
    let reopened = Chain::open(Box::new(store.clone()), params()).unwrap();
    assert_eq!(reopened.height(), 4);
    assert_eq!(reopened.tip_hash(), block.id());
    assert_eq!(utxo_total(&reopened), reopened.totals().minted);
    drop(reopened);

    // Without a restart, seeing the same block again also finishes the job.
    let other = FlakyStore::default();
    let mut chain = Chain::open(Box::new(other.clone()), params()).unwrap();
    mine_blocks(&mut chain, 3, lock_of(&key(1)));
    let block = next_block(&chain, &Mempool::default(), lock_of(&key(1)));
    other.fail_next_tip_update.store(true, Ordering::SeqCst);
    assert!(chain.accept_block(&block, unix_now()).is_err());
    assert!(matches!(
        chain.accept_block(&block, unix_now()),
        Ok(Accepted::NewTip { .. })
    ));
    assert_eq!(chain.height(), 4);
}

#[test]
fn chain_data_from_an_older_version_is_refused_not_misread() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain");
    {
        let mut chain = Chain::open(Box::new(RocksStore::open(&path).unwrap()), params()).unwrap();
        mine_blocks(&mut chain, 3, lock_of(&key(1)));
    }
    // Data written before chain data had a format number.
    {
        let mut store = RocksStore::open(&path).unwrap();
        store
            .write(vec![WriteOp::Delete(Column::Meta, b"format".to_vec())])
            .unwrap();
    }
    assert!(matches!(
        Chain::open(Box::new(RocksStore::open(&path).unwrap()), params()),
        Err(ChainError::OutdatedData)
    ));
}

/// ADR 0107's benchmark: the chain-wide figures' fund and stake totals by
/// the old path (two full coin-set scans for the funds, one stake-index
/// scan) against the running totals, over a large synthetic coin set in a
/// real RocksDB store. `cargo test --release -p keystead-node --test
/// chain_state -- --ignored --nocapture measure_fund_totals`.
#[test]
#[ignore = "benchmark"]
fn measure_fund_totals() {
    use keystead_consensus::validate::UtxoEntry;
    use keystead_consensus::{OutPoint, OutputKind, TxOut};
    use std::time::Instant;
    const COINS: u32 = 200_000;
    let dir = tempfile::tempdir().unwrap();
    {
        // Genesis first, then the synthetic coins (a store from before the
        // running totals, so opening migrates by one scan).
        let store = RocksStore::open(&dir.path().join("chain")).unwrap();
        drop(Chain::open(Box::new(store), params()).unwrap());
        let mut store = RocksStore::open(&dir.path().join("chain")).unwrap();
        let mut ops = Vec::with_capacity(COINS as usize + 1);
        for i in 0..COINS {
            let lock = match i % 100 {
                0 => params().dev_fund_lock,
                1 => params().lp_lock,
                _ => lock_of(&key(1)),
            };
            let entry = UtxoEntry {
                output: TxOut {
                    amount: Amount::from_units(1_000 + u64::from(i)),
                    lock,
                    kind: OutputKind::Pay,
                },
                height: 1,
                coinbase: false,
            };
            let outpoint = OutPoint {
                txid: keystead_common::Hash256::sha256(&i.to_le_bytes()),
                vout: 0,
            };
            ops.push(WriteOp::Put(
                Column::Utxo,
                outpoint.to_bytes(),
                entry.to_bytes(),
            ));
        }
        ops.push(WriteOp::Delete(Column::Meta, b"fund-totals".to_vec()));
        store.write(ops).unwrap();
    }
    let store = RocksStore::open(&dir.path().join("chain")).unwrap();
    let start = Instant::now();
    let chain = Chain::open(Box::new(store), params()).unwrap();
    let migrate = start.elapsed();

    let rounds = 5;
    let start = Instant::now();
    for _ in 0..rounds {
        let dev = balance(&chain, &params().dev_fund_lock);
        let lp = balance(&chain, &params().lp_lock);
        let staked: u64 = chain
            .stakes()
            .unwrap()
            .iter()
            .map(|s| s.amount.units())
            .sum();
        std::hint::black_box((dev, lp, staked));
    }
    let old = start.elapsed() / rounds;
    let start = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(chain.fund_totals());
    }
    let new = start.elapsed() / rounds;
    let totals = chain.fund_totals();
    assert_eq!(
        totals.dev_fund.units(),
        balance(&chain, &params().dev_fund_lock)
    );
    assert_eq!(totals.lp.units(), balance(&chain, &params().lp_lock));
    println!(
        "{COINS} coins: old path {old:?} per block, running totals {new:?}; \
         one-time migration on open {migrate:?}"
    );
}

/// The running fund totals (ADR 0107) are tied to the tip they were saved
/// at: a store an older build moved on is scanned again (review M2), and if
/// they ever fail to add up, a scan puts them right instead of holding the
/// chain up (review M3).
#[test]
fn drifted_fund_totals_are_worked_out_again() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let store = RocksStore::open(&dir.path().join("chain")).unwrap();
        Chain::open(Box::new(store), params()).unwrap()
    };
    let mut chain = open();
    let blocks = mine_blocks(&mut chain, 101, lock_of(&key(1)));
    let right = chain.fund_totals();
    let tip = chain.tip_hash();
    drop(chain);
    let zero = |at: Hash256| {
        let mut value = at.0.to_vec();
        value.extend_from_slice(&[0u8; 24]);
        let mut store = RocksStore::open(&dir.path().join("chain")).unwrap();
        store
            .write(vec![WriteOp::Put(
                Column::Meta,
                b"fund-totals".to_vec(),
                value,
            )])
            .unwrap();
    };
    // Saved at another tip: scanned again on open.
    zero(Hash256([9; 32]));
    let chain = open();
    assert_eq!(chain.fund_totals(), right);
    drop(chain);
    // Wrong, but at this tip: believed until they fail to add up ...
    zero(tip);
    let mut chain = open();
    assert_eq!(chain.fund_totals().dev_fund, Amount::ZERO);
    // ... which spending a fund coin makes them do: the block is still
    // taken, and a scan sets them right.
    let keys: Vec<_> = (1..=3).map(|i| regtest_fund_key("dev-fund", i)).collect();
    let multisig =
        SpendCondition::multisig(2, keys.iter().map(|k| k.public_key()).collect()).unwrap();
    let dev_coin = keystead_consensus::OutPoint {
        txid: blocks[0].txs[0].txid(),
        vout: 0,
    };
    let tx = spend(
        &chain,
        dev_coin,
        &multisig,
        &[&keys[0], &keys[1]],
        lock_of(&key(7)),
        1_000,
    );
    let mut mempool = Mempool::default();
    mempool.accept(tx, &chain).unwrap();
    let block = next_block(&chain, &mempool, lock_of(&key(1)));
    chain.accept_block(&block, unix_now()).unwrap();
    assert_eq!(chain.tip_hash(), block.id());
    assert_fund_totals(&chain);
}

/// A store from before ADR 0114 (format 25) is rebuilt from its own blocks,
/// neither refused nor reset: the same chain, every block named as before,
/// seeds worked out again, the same coins, and the old store kept beside it.
#[test]
fn an_older_store_is_rebuilt_from_its_own_blocks() {
    use keystead_consensus::Params;
    use keystead_node::chain::{open_rebuilding, write_stored_format, REBUILD_FROM};
    // Every block format 4, as on the testnet before its switch.
    let params: &'static Params = Box::leak(Box::new(Params {
        proof_bound_id_height: u64::MAX,
        ..Network::Regtest.params().clone()
    }));
    let dir = tempfile::tempdir().unwrap();
    let chain_dir = dir.path().join("chain");
    let (tip, height, ids, coins) = {
        let mut chain =
            Chain::open(Box::new(RocksStore::open(&chain_dir).unwrap()), params).unwrap();
        let blocks = mine_blocks(&mut chain, 30, lock_of(&key(1)));
        assert!(blocks.iter().all(|b| b.id() == b.header.commitment()));
        let ids: Vec<Hash256> = (0..=chain.height())
            .map(|h| chain.hash_at(h).unwrap())
            .collect();
        (chain.tip_hash(), chain.height(), ids, utxo_total(&chain))
    };
    {
        let mut store = RocksStore::open(&chain_dir).unwrap();
        write_stored_format(&mut store, REBUILD_FROM).unwrap();
    }
    // As it stands, refused.
    assert!(matches!(
        Chain::open(Box::new(RocksStore::open(&chain_dir).unwrap()), params),
        Err(ChainError::OutdatedData)
    ));
    let mut progress = Vec::new();
    let (chain, kept) = open_rebuilding(&chain_dir, params, &mut |done, total| {
        progress.push((done, total))
    })
    .unwrap();
    let kept = kept.expect("the old store is set aside");
    assert!(kept.is_dir() && chain_dir.is_dir());
    assert_eq!((chain.tip_hash(), chain.height()), (tip, height));
    for (h, id) in ids.iter().enumerate() {
        assert_eq!(chain.hash_at(h as u64), Some(*id), "height {h}");
        // Format 4: its seed is its commitment, which is its id.
        assert_eq!(chain.seed_of(id).unwrap().as_hash(), id, "height {h}");
    }
    assert_eq!(utxo_total(&chain), coins);
    assert_fund_totals(&chain);
    assert_eq!(progress.last(), Some(&(height, height)));
    drop(chain);
    // Opened again: as it is, nothing more set aside.
    let (again, none) = open_rebuilding(&chain_dir, params, &mut |_, _| {}).unwrap();
    assert!(none.is_none());
    assert_eq!(again.tip_hash(), tip);
    drop(again);
    // Any other older format is still refused, with nothing moved.
    let other = dir.path().join("other");
    drop(Chain::open(Box::new(RocksStore::open(&other).unwrap()), params).unwrap());
    {
        let mut store = RocksStore::open(&other).unwrap();
        write_stored_format(&mut store, REBUILD_FROM - 1).unwrap();
    }
    assert!(matches!(
        open_rebuilding(&other, params, &mut |_, _| {}),
        Err(ChainError::OutdatedData)
    ));
    assert!(other.is_dir());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}
