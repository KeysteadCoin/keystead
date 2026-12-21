//! The wallet against a real (in-process) node: create, receive, send,
//! history, restore from the recovery phrase, reorgs, and a dishonest source.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use keystead_common::address;
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::block::DigestedHeader;
use keystead_consensus::ffg::{Evidence, IndexedVote, VoteData};
use keystead_consensus::filter::{filter_root, BlockFilter};
use keystead_consensus::pow::mine;
use keystead_consensus::{Block, LockHash, Network, Tx, TxIn, TxOut, Witness};
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template;
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::source::NodeSource;
use keystead_wallet_core::keystore::{KdfParams, KeystoreError};
use keystead_wallet_core::{
    sign_input, ChainSource, RecoveryPhrase, SourceError, Wallet, WalletError,
};
use tempfile::TempDir;

/// Deliberately weak key stretching so tests do not take seconds each.
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const COIN: u64 = 100_000_000;

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

fn mine_to(node: &Node, count: usize, finder: LockHash) {
    for _ in 0..count {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            next_block(&chain, &mempool, finder)
        };
        node.submit_block(&block, None).unwrap();
    }
}

fn lock_of_address(addr: &str) -> LockHash {
    LockHash(address::decode(params().hrp, addr).unwrap())
}

/// A wallet whose owner has already confirmed the recovery phrase.
fn ready_wallet(password: &str) -> (TempDir, Wallet, RecoveryPhrase) {
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, phrase) =
        Wallet::create(dir.path(), Network::Regtest, password, FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    (dir, wallet, phrase)
}

#[test]
fn create_receive_send_history_restore() {
    let node = new_node();
    let source = NodeSource(node.clone());

    // A new wallet cannot receive until the phrase is confirmed.
    let alice_dir = tempfile::tempdir().unwrap();
    let (mut alice, phrase) =
        Wallet::create(alice_dir.path(), Network::Regtest, "alice password", FAST).unwrap();
    assert!(matches!(
        alice.receive_address(),
        Err(WalletError::BackupNotConfirmed)
    ));
    let words = phrase.words();
    assert_eq!(words.len(), 12);
    assert!(phrase.check_words(&[(3, &words[3]), (11, &words[11])]));
    alice.mark_backup_confirmed().unwrap();
    let address = alice.receive_address().unwrap();
    assert!(address.starts_with("rkstd1"));

    // Mine 101 blocks to it.
    mine_to(&node, 101, lock_of_address(&address));
    let report = alice.sync(&source).unwrap();
    assert_eq!(
        (report.height, report.blocks_scanned, report.blocks_fetched),
        (101, 101, 101)
    );
    let balance = alice.balance().unwrap();
    assert_eq!(balance.total.units(), 101 * FINDER_SHARE);
    // Rewards from blocks 1 and 2 are old enough to spend in block 102.
    assert_eq!(balance.spendable.units(), 2 * FINDER_SHARE);
    assert_eq!(balance.immature.units(), 99 * FINDER_SHARE);
    // Once paid, the wallet hands out a fresh address.
    assert_ne!(alice.receive_address().unwrap(), address);

    // Pay Bob 5 KSTD.
    let (_bob_dir, mut bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();
    let amount = Amount::from_units(5 * COIN);
    let prepared = alice.prepare_send(&bob_address, amount).unwrap();
    assert!(prepared.new_recipient());
    assert_eq!(prepared.tx().inputs.len(), 2);
    assert_eq!(prepared.fee().units(), 768); // 384 bytes at 2 units per byte
    assert_eq!(prepared.tx().to_bytes().len(), 384);
    let change = 2 * FINDER_SHARE - 5 * COIN - 768;
    assert_eq!(prepared.change().units(), change);

    let txid = alice.send(prepared, &source).unwrap();
    assert!(lock(&node.mempool).contains(&txid));
    // While unconfirmed: the money is gone, the change is on its way back,
    // and the same coins cannot be spent again.
    let pending = alice.balance().unwrap();
    assert_eq!(pending.total.units(), 101 * FINDER_SHARE - 5 * COIN - 768);
    assert_eq!(pending.pending_change.units(), change);
    assert_eq!(pending.spendable, Amount::ZERO);
    assert!(matches!(
        alice.prepare_send(&bob_address, amount),
        Err(WalletError::InsufficientFunds { .. })
    ));
    let entry = &alice.history(10).unwrap()[0];
    assert_eq!((entry.txid, entry.height), (txid, None));
    assert!(entry.is_outgoing());
    assert_eq!(entry.amount(), amount);
    assert_eq!(entry.fee, Some(Amount::from_units(768)));

    // Bob sees the payment arriving before any block: shown as incoming,
    // not as money he has.
    let first_look = bob.sync(&source).unwrap();
    let arriving = bob.balance().unwrap();
    assert_eq!(arriving.incoming, amount);
    assert_eq!(arriving.total, Amount::ZERO);
    assert_eq!(arriving.spendable, Amount::ZERO);
    let bob_pending = bob.history(10).unwrap();
    assert_eq!(bob_pending.len(), 1);
    assert_eq!((bob_pending[0].txid, bob_pending[0].height), (txid, None));
    assert!(!bob_pending[0].is_outgoing());
    assert_eq!(bob_pending[0].amount(), amount);
    // It cannot be spent yet.
    assert!(matches!(
        bob.prepare_send(&address, Amount::from_units(COIN)),
        Err(WalletError::InsufficientFunds { .. })
    ));
    // Alice's own payment is not listed as incoming to her (its change is
    // already counted as pending change), and her history shows it once.
    alice.sync(&source).unwrap();
    assert_eq!(alice.balance().unwrap().incoming, Amount::ZERO);
    assert_eq!(
        alice
            .history(200)
            .unwrap()
            .iter()
            .filter(|e| e.txid == txid)
            .count(),
        1
    );

    // A block confirms it.
    mine_to(&node, 1, lock_of(&key(9)));
    alice.sync(&source).unwrap();
    let bob_report = bob.sync(&source).unwrap();
    // Bob had already checked the first 101 blocks' filters without
    // downloading them. The new block is the only one that pays him, and
    // the only one he fetches. His keys are random each run, and a filter
    // matches a non-member about once in 784,931 items by design (BIP-158),
    // so now and then one block is fetched for nothing: allowed, rarely.
    assert_eq!(first_look.blocks_scanned, 101);
    assert!(first_look.blocks_fetched <= 1, "{first_look:?}");
    assert_eq!(
        (bob_report.blocks_scanned, bob_report.blocks_fetched),
        (1, 1)
    );
    assert_eq!(bob.balance().unwrap().spendable, amount);
    // Now it is his, and it is listed once, as confirmed.
    assert_eq!(bob.balance().unwrap().incoming, Amount::ZERO);
    assert_eq!(bob.history(10).unwrap().len(), 1);
    let bob_entry = &bob.history(10).unwrap()[0];
    assert_eq!((bob_entry.txid, bob_entry.height), (txid, Some(102)));
    assert!(!bob_entry.is_outgoing());
    assert_eq!(bob_entry.amount(), amount);

    let after = alice.balance().unwrap();
    assert_eq!(after.total.units(), 101 * FINDER_SHARE - 5 * COIN - 768);
    assert_eq!(after.pending_change, Amount::ZERO);
    // The change came back, and block 3's reward matured.
    assert_eq!(after.spendable.units(), change + FINDER_SHARE);
    let entry = &alice.history(200).unwrap()[0];
    assert_eq!((entry.height, entry.amount()), (Some(102), amount));
    assert_eq!(alice.history(200).unwrap().len(), 102);
    // Paying Bob's same address again no longer triggers the warning.
    let again = alice
        .prepare_send(&bob_address, Amount::from_units(COIN))
        .unwrap();
    assert!(!again.new_recipient());

    // Restore from the 12 words alone, in a new folder, with a new password.
    let restored_dir = tempfile::tempdir().unwrap();
    let typed = RecoveryPhrase::parse(&words.join(" ")).unwrap();
    let mut restored = Wallet::restore(
        restored_dir.path(),
        Network::Regtest,
        &typed,
        "a different password",
        FAST,
    )
    .unwrap();
    assert!(restored.backup_confirmed().unwrap());
    restored.sync(&source).unwrap();
    assert_eq!(restored.balance().unwrap(), after);
    let restored_history = restored.history(200).unwrap();
    assert_eq!(restored_history.len(), 102);
    assert_eq!(
        (restored_history[0].amount(), restored_history[0].fee),
        (amount, Some(Amount::from_units(768)))
    );
    assert_eq!(
        restored.receive_address().unwrap(),
        alice.receive_address().unwrap()
    );

    // Closing and reopening needs the password.
    drop(alice);
    assert!(matches!(
        Wallet::open(alice_dir.path(), Network::Regtest, "wrong password"),
        Err(WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt))
    ));
    let reopened = Wallet::open(alice_dir.path(), Network::Regtest, "alice password").unwrap();
    assert_eq!(reopened.balance().unwrap(), after);
    assert_eq!(reopened.synced_height().unwrap(), 102);
    // And a second wallet cannot be created on top of it.
    assert!(matches!(
        Wallet::create(alice_dir.path(), Network::Regtest, "another one", FAST),
        Err(WalletError::Keystore(KeystoreError::AlreadyExists))
    ));
}

#[test]
fn a_reorg_removes_a_payment_from_the_abandoned_block() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();

    mine_to(&node, 1, lock_of_address(&address));
    wallet.sync(&source).unwrap();
    assert_eq!(wallet.balance().unwrap().total.units(), FINDER_SHARE);
    assert_eq!(wallet.history(10).unwrap().len(), 1);

    // A longer chain that never paid the wallet replaces that block.
    let mut other = new_chain();
    for block in mine_blocks(&mut other, 3, lock_of(&key(5))) {
        node.submit_block(&block, None).unwrap();
    }
    let report = wallet.sync(&source).unwrap();
    assert_eq!((report.height, report.blocks_rolled_back), (3, 1));
    assert_eq!(wallet.balance().unwrap(), Default::default());
    assert!(wallet.history(10).unwrap().is_empty());
}

/// Owner report on 0.2.2: a long catch-up held the app's wallet lock for
/// 30 s and more. In slices ([`Wallet::sync_for`]) each pass scans at least
/// one block and stops, and the wallet ends exactly where one long pass
/// leaves it.
#[test]
fn a_sync_in_slices_ends_where_one_pass_does() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut whole, phrase) = ready_wallet("some password");
    let address = whole.receive_address().unwrap();
    mine_to(&node, 5, lock_of_address(&address));
    let one = whole.sync(&source).unwrap();
    assert!(one.complete);

    let sliced_dir = tempfile::tempdir().unwrap();
    let mut sliced = Wallet::restore(
        sliced_dir.path(),
        Network::Regtest,
        &phrase,
        "another password",
        FAST,
    )
    .unwrap();
    let (mut passes, mut scanned) = (0, 0);
    loop {
        let slice = sliced.sync_for(&source, Duration::ZERO).unwrap();
        passes += 1;
        scanned += slice.blocks_scanned;
        // A zero budget still moves on: one block a pass.
        assert_eq!(slice.blocks_scanned, 1, "pass {passes}");
        if slice.complete {
            assert_eq!(slice.height, one.height);
            break;
        }
        assert!(passes < 50, "never reached the tip");
    }
    assert_eq!(passes, one.blocks_scanned);
    assert_eq!(scanned, one.blocks_scanned);
    assert_eq!(sliced.balance().unwrap(), whole.balance().unwrap());
    assert_eq!(
        sliced.history(10).unwrap().len(),
        whole.history(10).unwrap().len()
    );
    // At the tip, a pass is one complete step.
    let again = sliced.sync_for(&source, Duration::ZERO).unwrap();
    assert!(again.complete);
    assert_eq!(again.blocks_scanned, 0);
}

/// A reorganisation found by an early slice still lets the safety clock go
/// down on the slice that reaches the tip (pentest F-21): otherwise a
/// branch stamped ahead that lost would leave the clock ahead, ending
/// waits early. Even when the wallet is closed and opened again between
/// the two (review L1).
#[test]
fn a_reorg_in_an_early_slice_still_lowers_the_safety_clock() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (dir, mut wallet, _) = ready_wallet("some password");
    // Branch A: three blocks stamped five minutes ahead.
    let ahead = unix_now() + 300;
    let mempool = Mempool::default();
    for i in 0..3 {
        let block = {
            let chain = lock(&node.chain);
            let mut block =
                build_template(&chain, &mempool, lock_of(&key(4)), ahead + i, &[]).unwrap();
            mine(&mut block.header, params()).unwrap();
            block
        };
        node.submit_block(&block, None).unwrap();
    }
    wallet.sync(&source).unwrap();
    assert!(wallet.safety_state().unwrap().chain_time() >= ahead);

    // Branch B, longer and stamped now, replaces it.
    let mut other = new_chain();
    for block in mine_blocks(&mut other, 6, lock_of(&key(5))) {
        node.submit_block(&block, None).unwrap();
    }
    let first = wallet.sync_for(&source, Duration::ZERO).unwrap();
    assert!(first.blocks_rolled_back > 0);
    assert!(!first.complete);
    drop(wallet);
    let mut wallet = Wallet::open(dir.path(), Network::Regtest, "some password").unwrap();
    let mut passes = 0;
    while !wallet.sync_for(&source, Duration::ZERO).unwrap().complete {
        passes += 1;
        assert!(passes < 50, "never reached the tip");
    }
    let clock = wallet.safety_state().unwrap().chain_time();
    assert!(
        clock < ahead,
        "the clock stayed at the lost branch's time: {clock} >= {ahead}"
    );
}

/// A block mined while the wallet follows the chain is dated when the
/// wallet got it, not by its stamp, which can trail real time by an hour on
/// a slow chain (testnet, 2026-11-09). Catching up keeps the stamps, and so
/// does following a source that is itself catching up: old blocks stay
/// dated by their stamps, however often the wallet syncs.
#[test]
fn a_block_found_while_following_shows_when_it_arrived() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let finder = lock_of_address(&wallet.receive_address().unwrap());
    let stamp_of = |height: u64| {
        let chain = lock(&node.chain);
        let hash = chain.hash_at(height).unwrap();
        chain.entry(&hash).unwrap().header.time
    };
    let clock = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    // A block stamped `time` (None: a minute after its parent, from
    // genesis, so long past).
    let mine_at = |time: Option<u64>| {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let tip = chain.entry(&chain.tip_hash()).unwrap().header.time;
            let stamp = time.unwrap_or(tip + 60);
            let mut block =
                keystead_node::miner::build_template(&chain, &mempool, finder, stamp, &[]).unwrap();
            mine(&mut block.header, params()).unwrap();
            block
        };
        node.submit_block(&block, None).unwrap();
    };
    // Caught up from nothing: the stamp.
    mine_at(None);
    wallet.sync(&source).unwrap();
    let first = wallet.history(10).unwrap()[0].clone();
    assert_eq!(first.time, stamp_of(1));
    assert!(
        clock() - first.time > 3_600 * 24,
        "the test needs old stamps"
    );
    // Following, but the block is days old (the source is catching up, as
    // a node does after being offline): still its stamp (0.1.2's gate, the
    // light test absent_and_returning_stakes_are_derived_from_genesis).
    mine_at(None);
    wallet.sync(&source).unwrap();
    let old = wallet.history(10).unwrap()[0].clone();
    assert_eq!(old.height, Some(2));
    assert_eq!(old.time, stamp_of(2));
    // Then one stamped half an hour behind the clock, as a slow chain's
    // are, while following: this computer's clock.
    mine_at(Some(clock() - 1_800));
    let before = clock();
    wallet.sync(&source).unwrap();
    let latest = wallet.history(10).unwrap()[0].clone();
    assert_eq!(latest.height, Some(3));
    assert!(
        latest.time >= before && latest.time <= clock(),
        "{}",
        latest.time
    );
    assert_ne!(latest.time, stamp_of(3));
    // The earlier ones keep their stamps.
    assert_eq!(wallet.history(10).unwrap()[1].time, stamp_of(2));
    assert_eq!(wallet.history(10).unwrap()[2].time, stamp_of(1));
}

/// A test network reset from the same genesis (ADR 0109: the wallet's
/// chain set aside by `TESTNET_RESET_FROM`, a fresh chain started): every
/// coin and payment the wallet saw on the old chain must go, not only those
/// in the last blocks whose hashes it remembers (REORG_MEMORY, 1,000).
/// Before the fix the rollback stepped back through the remembered blocks
/// to genesis, which matches, and kept everything below them: old confirmed
/// coins stayed in the balance.
#[test]
fn a_reset_to_the_same_genesis_leaves_none_of_the_old_chains_coins() {
    let old = new_node();
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    // Coins in the first blocks, then more than REORG_MEMORY blocks, so the
    // wallet no longer remembers the blocks its coins are in.
    mine_to(&old, 30, lock_of_address(&address));
    mine_to(&old, 1_000, lock_of(&key(5)));
    wallet.sync(&NodeSource(old.clone())).unwrap();
    assert!(wallet.balance().unwrap().total.units() > 0);
    assert_eq!(wallet.history(100).unwrap().len(), 30);

    // The reset: a fresh chain from the same genesis, a few blocks long,
    // that never paid the wallet.
    let new = new_node();
    assert_eq!(
        NodeSource(new.clone()).block_hash(0).unwrap(),
        NodeSource(old.clone()).block_hash(0).unwrap(),
        "the same genesis"
    );
    mine_to(&new, 5, lock_of(&key(6)));
    let report = wallet.sync(&NodeSource(new.clone())).unwrap();
    assert_eq!(report.height, 5);
    assert_eq!(wallet.balance().unwrap(), Default::default());
    assert!(wallet.history(100).unwrap().is_empty());

    // And it keeps working on the new chain.
    let again = wallet.receive_address().unwrap();
    mine_to(&new, 1, lock_of_address(&again));
    wallet.sync(&NodeSource(new)).unwrap();
    assert_eq!(wallet.history(100).unwrap().len(), 1);
}

/// A source that serves an empty filter for every block, as a server trying
/// to hide payments from a light wallet would.
struct HidingSource(NodeSource);

impl ChainSource for HidingSource {
    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        self.0.tip()
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        self.0.block_hash(height)
    }
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        self.0.header(hash)
    }
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        Ok(self
            .0
            .header(hash)?
            .map(|h| BlockFilter::build(&h.header.prev_hash, &BTreeSet::new())))
    }
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        self.0.block(hash)
    }
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        self.0.body_voided(hash)
    }
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        self.0.pending_transactions()
    }
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.0.broadcast(tx)
    }
}

#[test]
fn a_source_that_hides_payments_is_caught() {
    let node = new_node();
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    mine_to(&node, 2, lock_of_address(&address));

    let liar = HidingSource(NodeSource(node.clone()));
    assert!(matches!(
        wallet.sync(&liar),
        Err(WalletError::SourceMismatch(_))
    ));
    // Nothing was recorded from the bad data, and an honest source works.
    assert_eq!(wallet.synced_height().unwrap(), 0);
    wallet.sync(&NodeSource(node)).unwrap();
    assert_eq!(wallet.balance().unwrap().total.units(), 2 * FINDER_SHARE);
}

#[test]
fn send_errors_are_plain() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let (_other_dir, other, _) = ready_wallet("other password");
    let to = other.receive_address().unwrap();
    wallet.sync(&source).unwrap();

    assert!(matches!(
        wallet.prepare_send(&to, Amount::ZERO),
        Err(WalletError::ZeroAmount)
    ));
    let err = wallet
        .prepare_send(&to, Amount::from_units(COIN))
        .unwrap_err();
    assert!(matches!(err, WalletError::InsufficientFunds { .. }));
    assert!(err.to_string().contains("not enough money"));
    // A mainnet address typed into a regtest wallet.
    assert!(matches!(
        wallet.prepare_send(
            "kstd1qzlqtmc449nec4mx8pvkcq90r4rza0fyen6zdw0we60cze6vkww7cyg8ank",
            Amount::from_units(COIN)
        ),
        Err(WalletError::Address(_))
    ));
    assert!(matches!(
        wallet.prepare_send("not an address", Amount::from_units(COIN)),
        Err(WalletError::Address(_))
    ));
}

/// `finality.md` §2 (D2): a stake that activated leaves through the exit
/// queue and then `withdrawal_delay` epochs, later than the height rule;
/// the wallet shows the node's date, and only then calls it spendable.
#[test]
fn an_activated_stakes_coins_wait_for_their_withdrawable_epoch() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    mine_to(&node, 110, lock_of_address(&address));
    wallet.sync(&source).unwrap();
    let prepared = wallet.prepare_stake(Amount::from_units(20 * COIN)).unwrap();
    wallet.send_staking(&prepared, &source).unwrap();
    // Made at 111; eligible at epoch 28 ((E − 1)·5 ≥ 131), active from 29.
    mine_to(&node, 40, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let stake = wallet.stakes().unwrap()[0].outpoint;
    let unstake = wallet.prepare_unstake(&stake).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    let unstaked_at = lock(&node.chain).height();
    let l = params().ffg.checkpoint_interval;
    // Mine until the node has a date: the exit leaves the queue.
    let date = loop {
        wallet.sync(&source).unwrap();
        let state = lock(&node.chain).finality_state().unwrap();
        let at = state.unbonding.values().next().unwrap().withdrawable_epoch;
        if at != u64::MAX {
            break at * l;
        }
        // Meanwhile the wallet shows the earliest it could be.
        let shown = wallet.unlocking().unwrap()[0].spendable_from;
        assert!(shown >= unstaked_at + params().unbonding_delay, "{shown}");
        mine_to(&node, 1, lock_of(&key(9)));
    };
    assert!(
        date > unstaked_at + params().unbonding_delay,
        "finality decides"
    );
    assert_eq!(wallet.unlocking().unwrap()[0].spendable_from, date);
    // Locked to the block before; spendable at it.
    let tip = lock(&node.chain).height();
    mine_to(&node, (date - 2 - tip) as usize, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    assert!(wallet.balance().unwrap().unlocking.units() > 0);
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    assert_eq!(wallet.balance().unwrap().unlocking, Amount::ZERO);
    let send = wallet
        .prepare_send(&address, Amount::from_units(15 * COIN))
        .unwrap();
    wallet.send(send, &source).unwrap();
}

/// The wallet and the others, as `mine_voted` takes them.
fn voters<'a>(wallet: &'a Wallet, others: &'a [(TempDir, Wallet)]) -> Vec<&'a Wallet> {
    std::iter::once(wallet)
        .chain(others.iter().map(|(_, w)| w))
        .collect()
}

/// Has each wallet vote on the node's tip with every stake due to.
fn cast_votes(node: &Node, wallets: &[&Wallet]) {
    let (tip, wanted) = node.voters_wanted().unwrap();
    for stake in &wanted {
        for wallet in wallets {
            if let Some(vote) = wallet.sign_vote(stake, &tip, true).unwrap() {
                let _ = node.submit_vote(vote, None);
            }
        }
    }
}

/// `count` blocks from the node's template, each after the wallets' votes.
fn mine_voted(node: &Node, wallets: &[&Wallet], count: usize) {
    for _ in 0..count {
        cast_votes(node, wallets);
        let mut block = keystead_node::work::template(node, lock_of(&key(9))).unwrap();
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
}

/// Evidence that the wallet's finality key signed two conflicting votes
/// burns its stake and its unlocking coins (`finality.md` §8, §12): the
/// wallet reads the block's evidence, drops them from its stakes and every
/// total, and counts them as burned. Burns wait for finality (ADR 0109), so
/// two more wallets stake beside it, finality switches on, and only then
/// does it unstake and double-vote.
#[test]
fn a_burned_stake_and_its_unlocking_coins_leave_the_wallet() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, phrase) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    let mut others: Vec<(TempDir, Wallet)> = (0..4)
        .map(|i| {
            let (dir, other, _) = ready_wallet(&format!("other password {i}"));
            (dir, other)
        })
        .collect();
    for (_, other) in &mut others {
        let to = lock_of_address(&other.receive_address().unwrap());
        mine_to(&node, 6, to);
    }
    mine_to(&node, 110, lock_of_address(&address));
    wallet.sync(&source).unwrap();
    for (_, other) in &mut others {
        other.sync(&source).unwrap();
        let prepared = other.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        other.send_staking(&prepared, &source).unwrap();
    }
    for kstd in [20, 10] {
        let prepared = wallet
            .prepare_stake(Amount::from_units(kstd * COIN))
            .unwrap();
        wallet.send_staking(&prepared, &source).unwrap();
        mine_voted(&node, &voters(&wallet, &others), 1);
        wallet.sync(&source).unwrap();
    }
    // Five validators and 70 KSTD, above regtest's bars. Four others, so
    // a committee of five distinct stakes always has three that can vote
    // after the burn (a burned stake keeps its seat, but not its vote). Mine until finality
    // has switched on.
    for _ in 0..400 {
        if lock(&node.chain).next_evidence_state().unwrap().0.ever_on() {
            break;
        }
        mine_voted(&node, &voters(&wallet, &others), 1);
    }
    assert!(lock(&node.chain).next_evidence_state().unwrap().0.ever_on());
    wallet.sync(&source).unwrap();
    let ten = wallet
        .stakes()
        .unwrap()
        .into_iter()
        .find(|s| s.amount.units() == 10 * COIN)
        .unwrap();
    let unstake = wallet.prepare_unstake(&ten.outpoint).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    mine_voted(&node, &voters(&wallet, &others), 1);
    wallet.sync(&source).unwrap();
    let before = wallet.balance().unwrap();
    assert_eq!(before.staked.units(), 20 * COIN);
    assert!(before.unlocking.units() > 9 * COIN);
    assert_eq!(before.burned, Amount::ZERO);

    // A double vote by the wallet's own finality key for this epoch, in
    // the next block.
    let finality = keystead_wallet_core::HdRoot::new(&phrase, Network::Regtest).finality_key(0);
    let l = params().ffg.checkpoint_interval;
    let epoch = (lock(&node.chain).height() + 1) / l;
    let vote = |target: u8| {
        let data = VoteData {
            slot_height: epoch * l + 1,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        IndexedVote {
            keys: vec![finality.public_key()],
            data,
            sig: finality.sign(&params().ffg_root("vote", &data.to_bytes())),
        }
    };
    cast_votes(&node, &voters(&wallet, &others));
    let mut block = {
        let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
        let chain = lock(&node.chain);
        block.evidence = vec![Evidence {
            first: vote(1),
            second: vote(2),
            pops: Vec::new(),
        }];
        block.header.merkle_root = block.compute_merkle_root();
        block.header.filter_root = filter_root(&block, &chain.tip_filter_root());
        block
    };
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    wallet.sync(&source).unwrap();

    let after = wallet.balance().unwrap();
    assert_eq!(after.staked, Amount::ZERO);
    assert_eq!(after.unlocking, Amount::ZERO);
    assert_eq!(
        after.burned.units(),
        before.staked.units() + before.unlocking.units()
    );
    // Less the burn, plus what its votes carried in the evidence block
    // earned (now that it votes, it is paid for them).
    let left = before.total.units() - after.burned.units();
    assert!(
        (left..left + COIN / 100).contains(&after.total.units()),
        "{} {left}",
        after.total.units()
    );
    assert!(wallet.stakes().unwrap().is_empty());
    assert!(wallet.unlocking().unwrap().is_empty());

    // The source answers burns at the point asked, not at its tip (f7
    // review H1): before the evidence block, nothing is burned.
    let burn_height = lock(&node.chain).height();
    let before_burn = lock(&node.chain).hash_at(burn_height - 1).unwrap();
    assert_eq!(source.burned_keys(&before_burn).unwrap(), Some(Vec::new()));
    let tip = lock(&node.chain).tip_hash();
    assert_eq!(
        source.burned_keys(&tip).unwrap(),
        Some(vec![finality.public_key()])
    );
    // Blocks on top, synced: the burn stays recorded at its own block.
    mine_voted(&node, &voters(&wallet, &others), 3);
    wallet.sync(&source).unwrap();
    assert_eq!(wallet.balance().unwrap().staked, Amount::ZERO);
    // A heavier branch without the evidence block replaces it: the burn
    // goes with it, and the stake and unlocking coins come back.
    let other = new_node();
    {
        let ours = lock(&node.chain);
        for height in 1..burn_height {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            other.submit_block(&block, None).unwrap();
        }
    }
    mine_voted(&other, &voters(&wallet, &others), 6);
    {
        let theirs = lock(&other.chain);
        for height in burn_height..=theirs.height() {
            let block = theirs
                .block(&theirs.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            node.submit_block(&block, None).unwrap();
        }
    }
    assert_eq!(lock(&node.chain).tip_hash(), lock(&other.chain).tip_hash());
    wallet.sync(&source).unwrap();
    let restored = wallet.balance().unwrap();
    assert_eq!(restored.burned, Amount::ZERO);
    assert_eq!(restored.staked.units(), 20 * COIN);
    assert!(restored.unlocking.units() > 9 * COIN);
}

#[test]
fn stake_unstake_and_the_unlock_delay() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, phrase) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    // 110 blocks: the rewards from blocks 1 to 11 are spendable (38 KSTD).
    mine_to(&node, 110, lock_of_address(&address));
    wallet.sync(&source).unwrap();
    let before = wallet.balance().unwrap();
    assert_eq!(before.spendable.units(), 11 * FINDER_SHARE);
    assert_eq!(before.staked, Amount::ZERO);

    // Below the minimum: refused before anything is built.
    assert!(matches!(
        wallet.prepare_stake(Amount::from_units(10 * COIN - 1)),
        Err(WalletError::StakeTooSmall { .. })
    ));
    // More than can be spent: staked coins must come from spendable ones.
    assert!(matches!(
        wallet.prepare_stake(Amount::from_units(100 * COIN)),
        Err(WalletError::InsufficientFunds { .. })
    ));

    let stake_amount = Amount::from_units(20 * COIN);
    let prepared = wallet.prepare_stake(stake_amount).unwrap();
    assert_eq!(
        prepared.action,
        keystead_wallet_core::StakingMove::Staked(stake_amount)
    );
    let stake_txid = wallet.send_staking(&prepared, &source).unwrap();
    let fee = prepared.fee;

    // Waiting for a block: nothing is lost, nothing is staked yet.
    let pending = wallet.balance().unwrap();
    assert_eq!(pending.staked, Amount::ZERO);
    assert_eq!(pending.total.units(), before.total.units() - fee.units());
    let entry = &wallet.history(5).unwrap()[0];
    assert_eq!((entry.txid, entry.height), (stake_txid, None));
    assert_eq!(
        entry.staking,
        Some(keystead_wallet_core::StakingMove::Staked(stake_amount))
    );

    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let staked = wallet.balance().unwrap();
    assert_eq!(staked.staked, stake_amount);
    assert_eq!(staked.pending_change, Amount::ZERO);
    assert_eq!(staked.total.units(), before.total.units() - fee.units());
    // Staked coins are owned but not spendable: block 12's reward matured,
    // and the stake plus its fee left the spendable pile.
    assert_eq!(
        staked.spendable.units(),
        12 * FINDER_SHARE - stake_amount.units() - fee.units()
    );
    let stakes = wallet.stakes().unwrap();
    assert_eq!(stakes.len(), 1);
    assert_eq!((stakes[0].amount, stakes[0].height), (stake_amount, 111));
    assert_eq!(stakes[0].eligible_from, 111 + params().stake_age);
    // It is a payment to nobody: history shows a staking move of amount 0.
    let entry = &wallet.history(5).unwrap()[0];
    assert_eq!(
        entry.staking,
        Some(keystead_wallet_core::StakingMove::Staked(stake_amount))
    );
    assert_eq!(entry.amount(), Amount::ZERO);

    // The node sees the same stake, with a voting key that is not the
    // key controlling the coins.
    let chain_stakes = lock(&node.chain).stakes().unwrap();
    assert_eq!(chain_stakes.len(), 1);
    assert_eq!(chain_stakes[0].amount, stake_amount);
    assert_eq!(chain_stakes[0].outpoint, stakes[0].outpoint);
    assert!(!chain_stakes[0].is_eligible(130, params()));
    assert!(chain_stakes[0].is_eligible(131, params()));

    // Spending cannot dip into the stake.
    let too_much = Amount::from_units(staked.spendable.units() + COIN);
    assert!(matches!(
        wallet.prepare_send(&address, too_much),
        Err(WalletError::InsufficientFunds { .. })
    ));

    // A wallet restored from the words finds the stake and labels it.
    let restored_dir = tempfile::tempdir().unwrap();
    let typed = RecoveryPhrase::parse(&phrase.words().join(" ")).unwrap();
    let mut restored = Wallet::restore(
        restored_dir.path(),
        Network::Regtest,
        &typed,
        "another password",
        FAST,
    )
    .unwrap();
    restored.sync(&source).unwrap();
    assert_eq!(restored.balance().unwrap(), staked);
    assert_eq!(restored.stakes().unwrap(), stakes);
    assert_eq!(
        restored.history(5).unwrap()[0].staking,
        Some(keystead_wallet_core::StakingMove::Staked(stake_amount))
    );

    // Unstake: the coins move to "unlocking", not to spendable.
    assert!(matches!(
        wallet.prepare_unstake(&finder_coin(&params().genesis_block())),
        Err(WalletError::NoSuchStake)
    ));
    let unstake = wallet.prepare_unstake(&stakes[0].outpoint).unwrap();
    let unlocking_amount = Amount::from_units(stake_amount.units() - unstake.fee.units());
    assert_eq!(
        unstake.action,
        keystead_wallet_core::StakingMove::Unstaked(unlocking_amount)
    );
    wallet.send_staking(&unstake, &source).unwrap();
    // Already on its way out: it cannot be unstaked twice.
    assert!(matches!(
        wallet.prepare_unstake(&stakes[0].outpoint),
        Err(WalletError::NoSuchStake)
    ));
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let unlocking = wallet.balance().unwrap();
    assert_eq!(unlocking.staked, Amount::ZERO);
    assert_eq!(unlocking.unlocking, unlocking_amount);
    assert!(wallet.stakes().unwrap().is_empty());
    let waiting = wallet.unlocking().unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].spendable_from, 112 + params().unbonding_delay);
    assert!(lock(&node.chain).stakes().unwrap().is_empty());
    let spendable_before = unlocking.spendable;

    // One block short of the delay it is still locked...
    mine_to(
        &node,
        params().unbonding_delay as usize - 2,
        lock_of(&key(9)),
    );
    wallet.sync(&source).unwrap();
    assert_eq!(wallet.balance().unwrap().unlocking, unlocking_amount);
    // ...and then it is ordinary money again.
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let freed = wallet.balance().unwrap();
    assert_eq!(freed.unlocking, Amount::ZERO);
    assert!(freed.spendable.units() >= spendable_before.units() + unlocking_amount.units());
    assert!(wallet.unlocking().unwrap().is_empty());
    // And it really can be spent: a payment made from that very coin
    // (coin control), under the large-send line (100 KSTD) so it needn't
    // wait. (Payments to new addresses add up toward that line across
    // addresses since Block 2 A2-b, so one payment, not many.)
    let freed_coin = wallet
        .coins()
        .unwrap()
        .into_iter()
        .find(|c| c.amount == unlocking_amount)
        .expect("the unstaked coin, now an ordinary one");
    let part = Amount::from_units((99 * COIN).min(unlocking_amount.units() - COIN));
    let to = address::encode(params().hrp, &lock_of(&key(100)).0).unwrap();
    let options = keystead_wallet_core::SendOptions {
        coins: vec![freed_coin.outpoint],
        ..Default::default()
    };
    let pay = wallet.prepare_send_with(&to, part, &options).unwrap();
    wallet.send(pay, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    assert!(lock(&node.mempool).is_empty());
    assert!(!wallet
        .coins()
        .unwrap()
        .iter()
        .any(|c| c.outpoint == freed_coin.outpoint));
}

/// A wallet with spendable coins: 110 blocks mined to it on `node`.
fn funded_wallet(node: &Arc<Node>) -> (TempDir, Wallet, RecoveryPhrase, String) {
    let (dir, mut wallet, phrase) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    mine_to(node, 110, lock_of_address(&address));
    wallet.sync(&NodeSource(node.clone())).unwrap();
    (dir, wallet, phrase, address)
}

#[test]
fn a_restored_wallet_never_reuses_a_voting_key() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, phrase, _) = funded_wallet(&node);
    let ten = Amount::from_units(10 * COIN);

    let first = wallet.prepare_stake(ten).unwrap();
    wallet.send_staking(&first, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    // The same recovery words on another device, with no memory of having
    // staked. It finds the stake on the chain and moves past its key.
    let other_dir = tempfile::tempdir().unwrap();
    let typed = RecoveryPhrase::parse(&phrase.words().join(" ")).unwrap();
    let mut other = Wallet::restore(
        other_dir.path(),
        Network::Regtest,
        &typed,
        "another password",
        FAST,
    )
    .unwrap();
    other.sync(&source).unwrap();
    let second = other.prepare_stake(ten).unwrap();
    other.send_staking(&second, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));

    let stakes = lock(&node.chain).stakes().unwrap();
    assert_eq!(stakes.len(), 2);
    assert_ne!(stakes[0].vote_key, stakes[1].vote_key);
    // Nor is a voting key ever the key that controls the coins.
    for tx in [first.tx(), second.tx()] {
        let spender = tx.inputs[0].witness.condition.pubkeys[0];
        assert!(stakes.iter().all(|s| s.vote_key != spender));
    }
}

/// A source whose mempool has forgotten everything, as after a node restart.
struct ForgetfulSource(NodeSource);

impl ChainSource for ForgetfulSource {
    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        self.0.tip()
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        self.0.block_hash(height)
    }
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        self.0.header(hash)
    }
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        self.0.filter(hash)
    }
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        self.0.block(hash)
    }
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        self.0.body_voided(hash)
    }
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        Ok(Vec::new())
    }
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.0.broadcast(tx)
    }
}

/// A source that still lists one transaction as waiting after it
/// confirmed, as a lagging or lying server might (ADR 0034).
struct StaleQueueSource(NodeSource, Tx);

impl ChainSource for StaleQueueSource {
    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        self.0.tip()
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        self.0.block_hash(height)
    }
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        self.0.header(hash)
    }
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        self.0.filter(hash)
    }
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        self.0.block(hash)
    }
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        self.0.body_voided(hash)
    }
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        Ok(vec![self.1.clone()])
    }
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.0.broadcast(tx)
    }
}

#[test]
fn a_confirmed_payment_still_listed_as_waiting_counts_once() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut payer, _, _) = funded_wallet(&node);
    let (_payee_dir, mut payee, _) = ready_wallet("payee password");
    let amount = Amount::from_units(COIN);
    let pay = payer
        .prepare_send(&payee.receive_address().unwrap(), amount)
        .unwrap();
    let tx = pay.tx().clone();
    payer.send(pay, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    payee.sync(&source).unwrap();
    let settled = payee.balance().unwrap();
    assert_eq!(
        (settled.spendable, settled.incoming),
        (amount, Amount::ZERO)
    );
    // A server still lists it as waiting: it is not counted again.
    payee
        .sync(&StaleQueueSource(NodeSource(node.clone()), tx))
        .unwrap();
    assert_eq!(payee.balance().unwrap(), settled);
}

#[test]
fn a_transaction_that_is_dropped_does_not_leave_coins_stuck() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, address) = funded_wallet(&node);
    let before = wallet.balance().unwrap();

    // Stake, confirm, then send an unstake that will never be mined.
    let stake = wallet.prepare_stake(Amount::from_units(20 * COIN)).unwrap();
    wallet.send_staking(&stake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let staked = wallet.balance().unwrap();
    let stake_id = wallet.stakes().unwrap()[0].outpoint;
    let unstake = wallet.prepare_unstake(&stake_id).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    assert!(wallet.stakes().unwrap().is_empty());
    assert!(wallet.history(5).unwrap()[0].height.is_none());

    // The network has forgotten it. After the next sync the stake is back,
    // nothing is "pending", and it can be unstaked again.
    wallet
        .sync(&ForgetfulSource(NodeSource(node.clone())))
        .unwrap();
    assert_eq!(wallet.balance().unwrap(), staked);
    assert_eq!(wallet.stakes().unwrap().len(), 1);
    assert!(wallet
        .history(5)
        .unwrap()
        .iter()
        .all(|e| e.height.is_some()));
    assert!(wallet.prepare_unstake(&stake_id).is_ok());

    // The same for an ordinary payment.
    let pay = wallet
        .prepare_send(&address, Amount::from_units(COIN))
        .unwrap();
    wallet.send(pay, &source).unwrap();
    assert_ne!(wallet.balance().unwrap().spendable, staked.spendable);
    wallet
        .sync(&ForgetfulSource(NodeSource(node.clone())))
        .unwrap();
    assert_eq!(wallet.balance().unwrap(), staked);
    assert!(before.total.units() > staked.total.units()); // only the stake's fee was ever spent
}

#[test]
fn a_reorg_under_a_pending_unstake_does_not_double_count() {
    // Two nodes share 110 blocks, then diverge.
    let (node, other) = (new_node(), new_node());
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, _) = funded_wallet(&node);
    for height in 1..=110 {
        let hash = lock(&node.chain).hash_at(height).unwrap();
        let block = lock(&node.chain).block(&hash).unwrap().unwrap();
        other.submit_block(&block, None).unwrap();
    }

    let stake_amount = Amount::from_units(20 * COIN);
    let stake = wallet.prepare_stake(stake_amount).unwrap();
    wallet.send_staking(&stake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let staked = wallet.balance().unwrap();
    assert_eq!(staked.staked, stake_amount);
    let unstake = wallet
        .prepare_unstake(&wallet.stakes().unwrap()[0].outpoint)
        .unwrap();
    wallet.send_staking(&unstake, &source).unwrap();

    // A longer branch without the stake replaces block 111. The stake goes
    // back to waiting; the unstake, which spent it, is no longer valid.
    mine_to(&other, 2, lock_of(&key(8)));
    for height in 111..=112 {
        let hash = lock(&other.chain).hash_at(height).unwrap();
        let block = lock(&other.chain).block(&hash).unwrap().unwrap();
        node.submit_block(&block, None).unwrap();
    }
    assert_eq!(lock(&node.chain).tip_hash(), lock(&other.chain).tip_hash());
    let report = wallet.sync(&source).unwrap();
    assert_eq!(report.blocks_rolled_back, 1);

    // Every coin is counted exactly once: the total is what it was while
    // staked, whichever buckets the coins are in right now.
    let after = wallet.balance().unwrap();
    assert_eq!(after.total, staked.total);
    assert_eq!(after.staked, Amount::ZERO);
    assert!(wallet.stakes().unwrap().is_empty());

    // The stake confirms again in the new chain and can then be unstaked.
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let again = wallet.balance().unwrap();
    assert_eq!((again.staked, again.total), (stake_amount, staked.total));
    assert_eq!(again.pending_change, Amount::ZERO);
    assert!(wallet
        .prepare_unstake(&wallet.stakes().unwrap()[0].outpoint)
        .is_ok());
}

#[test]
fn details_of_a_payment_to_yourself_never_show_zero_after_a_reorg() {
    // Two nodes share 110 blocks, then diverge.
    let (node, other) = (new_node(), new_node());
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, _) = funded_wallet(&node);
    for height in 1..=110 {
        let hash = lock(&node.chain).hash_at(height).unwrap();
        let block = lock(&node.chain).block(&hash).unwrap().unwrap();
        other.submit_block(&block, None).unwrap();
    }

    let own = wallet.receive_address().unwrap();
    let two = Amount::from_units(2 * COIN);
    let pay = wallet.prepare_send(&own, two).unwrap();
    let txid = wallet.send(pay, &source).unwrap();
    let waiting = wallet.history_detail(&txid).unwrap().unwrap();
    assert!(waiting.to_self);
    assert_eq!(waiting.amount, Some(two));
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let confirmed = wallet.history_detail(&txid).unwrap().unwrap();
    assert_eq!((confirmed.to_self, confirmed.amount), (true, Some(two)));
    assert_eq!(confirmed.entry.height, Some(111));

    // A longer branch without it replaces block 111: the payment waits
    // again. Its record now counts every coin it made as coming back, so
    // the split between payment and change is unknown: no figure is shown
    // rather than "0".
    mine_to(&other, 2, lock_of(&key(8)));
    for height in 111..=112 {
        let hash = lock(&other.chain).hash_at(height).unwrap();
        let block = lock(&other.chain).block(&hash).unwrap().unwrap();
        node.submit_block(&block, None).unwrap();
    }
    assert_eq!(wallet.sync(&source).unwrap().blocks_rolled_back, 1);
    let again = wallet.history_detail(&txid).unwrap().unwrap();
    assert_eq!(again.entry.height, None);
    assert!(again.to_self);
    assert_eq!(again.amount, None);

    // Back in a block, the amount is known again.
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let settled = wallet.history_detail(&txid).unwrap().unwrap();
    assert_eq!((settled.to_self, settled.amount), (true, Some(two)));
    assert!(settled.entry.height.is_some());
}

#[test]
fn fee_and_coin_choices_are_checked_by_the_wallet() {
    use keystead_consensus::OutPoint;
    use keystead_wallet_core::safety::{SafetyError, SafetySettings};
    use keystead_wallet_core::{CoinState, SendOptions, MAX_CHOSEN_COINS, MAX_FEE_PER_BYTE};

    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, _) = funded_wallet(&node);
    let (_bob_dir, bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();
    let one = Amount::from_units(COIN);
    let at = |rate: u64| SendOptions {
        fee_per_byte: Some(rate),
        coins: Vec::new(),
    };
    let only = |coins: Vec<OutPoint>| SendOptions {
        fee_per_byte: None,
        coins,
    };

    // The fee is the rate times the transaction's actual size.
    let normal = wallet.prepare_send(&bob_address, one).unwrap();
    let size = normal.tx().to_bytes().len() as u64;
    assert_eq!(normal.fee().units(), size * 2);
    wallet.cancel_prepared(normal).unwrap();
    let highest = wallet
        .prepare_send_with(&bob_address, one, &at(MAX_FEE_PER_BYTE))
        .unwrap();
    assert_eq!(highest.fee().units(), size * MAX_FEE_PER_BYTE);
    wallet.cancel_prepared(highest).unwrap();
    for rate in [0, MAX_FEE_PER_BYTE + 1] {
        assert!(matches!(
            wallet.prepare_send_with(&bob_address, one, &at(rate)),
            Err(WalletError::FeeRateOutOfRange)
        ));
    }
    // The lowest rate is still passed on by the network.
    let lowest = wallet.prepare_send_with(&bob_address, one, &at(1)).unwrap();
    assert_eq!(lowest.fee().units(), size);
    let used = lowest.tx().inputs[0].prevout;
    let txid = wallet.send(lowest, &source).unwrap();
    assert!(lock(&node.mempool).contains(&txid));

    // The coins on offer: spendable ones and rewards still maturing, but
    // not the coin the waiting payment uses.
    let coins = wallet.coins().unwrap();
    assert!(!coins.iter().any(|c| c.outpoint == used));
    let spendable: Vec<_> = coins
        .iter()
        .filter(|c| c.state == CoinState::Spendable)
        .collect();
    // The newest: still maturing after the block mined below (the oldest
    // matures with it, and coins of one amount are listed in txid order).
    let maturing = coins
        .iter()
        .filter(|c| c.state == CoinState::Maturing)
        .max_by_key(|c| c.height)
        .unwrap();
    assert!(spendable.len() >= 2);

    // Exactly the chosen coins are spent, with the rest coming back.
    let pick = vec![spendable[1].outpoint, spendable[0].outpoint];
    let chosen = wallet
        .prepare_send_with(&bob_address, one, &only(pick.clone()))
        .unwrap();
    let inputs: Vec<_> = chosen.tx().inputs.iter().map(|i| i.prevout).collect();
    assert_eq!(inputs, pick);
    let held = spendable[0].amount.units() + spendable[1].amount.units();
    assert_eq!(chosen.change().units(), held - COIN - chosen.fee().units());
    wallet.cancel_prepared(chosen).unwrap();

    // Refused: a coin a waiting payment uses, a maturing reward, a coin
    // that is not this wallet's, a stake, the same coin twice, too many
    // coins, and too little money in the chosen ones.
    let mut one_coin = SendOptions::default();
    let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    wallet.send_staking(&stake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let staked = wallet.stakes().unwrap()[0].outpoint;
    let spendable = wallet
        .coins()
        .unwrap()
        .into_iter()
        .find(|c| c.state == CoinState::Spendable)
        .unwrap();
    for outpoint in [
        used,
        maturing.outpoint,
        OutPoint {
            txid: Hash256([7; 32]),
            vout: 0,
        },
        staked,
    ] {
        one_coin.coins = vec![outpoint];
        let refused = wallet.prepare_send_with(&bob_address, one, &one_coin);
        assert!(
            matches!(refused, Err(WalletError::CoinNotAvailable)),
            "{outpoint:?}: {refused:?}"
        );
    }
    assert!(matches!(
        wallet.prepare_send_with(
            &bob_address,
            one,
            &only(vec![spendable.outpoint, spendable.outpoint])
        ),
        Err(WalletError::CoinChosenTwice)
    ));
    assert!(matches!(
        wallet.prepare_send_with(
            &bob_address,
            one,
            &only(vec![spendable.outpoint; MAX_CHOSEN_COINS + 1])
        ),
        Err(WalletError::TooManyCoins)
    ));
    match wallet.prepare_send_with(
        &bob_address,
        Amount::from_units(100 * COIN),
        &only(vec![spendable.outpoint]),
    ) {
        Err(WalletError::InsufficientFunds { available, .. }) => {
            assert_eq!(available, spendable.amount)
        }
        other => panic!("expected not enough money, got {other:?}"),
    }

    // Coins just unstaked are still unlocking: refused too.
    let unstake = wallet.prepare_unstake(&staked).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let unlocking = wallet
        .coins()
        .unwrap()
        .into_iter()
        .find(|c| c.state == CoinState::Unlocking)
        .unwrap();
    assert!(matches!(
        wallet.prepare_send_with(&bob_address, one, &only(vec![unlocking.outpoint])),
        Err(WalletError::CoinNotAvailable)
    ));

    // Many inputs at the minimum rate, with leftover too small for change
    // joining the fee: the size estimate holds and the network takes it.
    // (The largest coin is kept for the limit check below.)
    let many: Vec<_> = wallet
        .coins()
        .unwrap()
        .into_iter()
        .filter(|c| c.state == CoinState::Spendable)
        .skip(1)
        .collect();
    assert!(many.len() >= 5, "{}", many.len());
    let held: u64 = many.iter().map(|c| c.amount.units()).sum();
    let bare_size = 16 + 143 * many.len() as u64 + 41;
    let leftover = 500; // under DUST
    let options = SendOptions {
        fee_per_byte: Some(1),
        coins: many.iter().map(|c| c.outpoint).collect(),
    };
    let sweep = wallet
        .prepare_send_with(
            &bob_address,
            Amount::from_units(held - bare_size - leftover),
            &options,
        )
        .unwrap();
    assert_eq!(sweep.change(), Amount::ZERO);
    assert_eq!(sweep.tx().to_bytes().len() as u64, bare_size);
    assert_eq!(sweep.fee().units(), bare_size + leftover);
    let swept = wallet.send(sweep, &source).unwrap();
    assert!(lock(&node.mempool).contains(&swept));
    // The chosen fee counts against the sending limit like any other. The
    // limit is tightened to leave 2 KSTD for today.
    let defaults = SafetySettings::default();
    let spent = defaults
        .daily_limit
        .unwrap()
        .checked_sub(wallet.left_today().unwrap().unwrap())
        .unwrap();
    let limit = SafetySettings {
        daily_limit: spent.checked_add(Amount::from_units(2 * COIN)),
        large_send: defaults.large_send,
    };
    wallet.change_safety(limit, None).unwrap();
    let left = wallet.left_today().unwrap().unwrap();
    let almost = Amount::from_units(left.units() - 100_000);
    let fits = wallet.prepare_send(&bob_address, almost).unwrap();
    wallet.cancel_prepared(fits).unwrap();
    assert!(matches!(
        wallet.prepare_send_with(&bob_address, almost, &at(MAX_FEE_PER_BYTE)),
        Err(WalletError::Safety(SafetyError::OverLimit { .. }))
    ));
}

#[test]
fn a_payment_sent_again_after_a_drop_can_never_pay_twice() {
    use keystead_wallet_core::{CoinState, SendOptions};

    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, _) = funded_wallet(&node);
    let (_bob_dir, mut bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();
    let one = Amount::from_units(COIN);

    let first = wallet.prepare_send(&bob_address, one).unwrap();
    let first_inputs: Vec<_> = first.tx().inputs.iter().map(|i| i.prevout).collect();
    let first_txid = wallet.send(first, &source).unwrap();
    // The wallet loses sight of it and takes its coins back, but the
    // network still has it: it can still confirm.
    wallet
        .sync(&ForgetfulSource(NodeSource(node.clone())))
        .unwrap();
    assert!(wallet
        .history(5)
        .unwrap()
        .iter()
        .all(|e| e.txid != first_txid));
    assert!(lock(&node.mempool).contains(&first_txid));

    // Sent again, from coins picked by hand that avoid the first payment's:
    // the wallet adds one of the first payment's coins, so the two
    // conflict and at most one can ever confirm.
    let other = wallet
        .coins()
        .unwrap()
        .into_iter()
        .find(|c| c.state == CoinState::Spendable && !first_inputs.contains(&c.outpoint))
        .unwrap();
    let again = wallet
        .prepare_send_with(
            &bob_address,
            one,
            &SendOptions {
                fee_per_byte: None,
                coins: vec![other.outpoint],
            },
        )
        .unwrap();
    let again_inputs: Vec<_> = again.tx().inputs.iter().map(|i| i.prevout).collect();
    assert!(again_inputs.contains(&other.outpoint));
    assert!(again_inputs.iter().any(|o| first_inputs.contains(o)));
    assert_eq!(again.cancels_dropped(), 1);
    // The network still has the first, so this one is refused as a
    // conflict instead of paying a second time.
    assert!(wallet.send(again, &source).is_err());
    // Automatic coin choice does the same.
    let auto = wallet.prepare_send(&bob_address, one).unwrap();
    assert!(auto
        .tx()
        .inputs
        .iter()
        .any(|i| first_inputs.contains(&i.prevout)));
    wallet.cancel_prepared(auto).unwrap();

    // The first confirms: Bob is paid once, and the dropped payment is
    // settled, so nothing more is added to later payments.
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    bob.sync(&source).unwrap();
    assert_eq!(bob.balance().unwrap().total, one);
    let later = wallet.prepare_send(&bob_address, one).unwrap();
    assert_eq!(later.cancels_dropped(), 0);
    wallet.cancel_prepared(later).unwrap();
}

/// A source whose broadcasts never reach the network, as when a payment
/// is lost on the way.
struct BlackHoleSource(NodeSource);

impl ChainSource for BlackHoleSource {
    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        self.0.tip()
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        self.0.block_hash(height)
    }
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        self.0.header(hash)
    }
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        self.0.filter(hash)
    }
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        self.0.block(hash)
    }
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        self.0.body_voided(hash)
    }
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        self.0.pending_transactions()
    }
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        Ok(tx.txid())
    }
}

#[test]
fn a_reorg_cannot_undo_the_protection_against_paying_twice() {
    use keystead_wallet_core::{CoinState, SendOptions};

    // Two nodes share 110 blocks, then diverge.
    let (node, other) = (new_node(), new_node());
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _, _) = funded_wallet(&node);
    for height in 1..=110 {
        let hash = lock(&node.chain).hash_at(height).unwrap();
        let block = lock(&node.chain).block(&hash).unwrap().unwrap();
        other.submit_block(&block, None).unwrap();
    }
    let (_bob_dir, bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();
    let one = Amount::from_units(COIN);

    // A is lost on the way; the wallet sees it gone and records it.
    let a = wallet.prepare_send(&bob_address, one).unwrap();
    let a_inputs: Vec<_> = a.tx().inputs.iter().map(|i| i.prevout).collect();
    wallet
        .send(a, &BlackHoleSource(NodeSource(node.clone())))
        .unwrap();
    wallet.sync(&source).unwrap();

    // C replaces it from another coin, gets one of A's added, and confirms.
    let c1 = wallet
        .coins()
        .unwrap()
        .into_iter()
        .find(|c| c.state == CoinState::Spendable && !a_inputs.contains(&c.outpoint))
        .unwrap();
    let c = wallet
        .prepare_send_with(
            &bob_address,
            one,
            &SendOptions {
                fee_per_byte: None,
                coins: vec![c1.outpoint],
            },
        )
        .unwrap();
    assert_eq!(c.cancels_dropped(), 1);
    wallet.send(c, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    // A longer branch without C replaces its block, and C is then dropped
    // too. A must still be covered, not just C.
    mine_to(&other, 2, lock_of(&key(8)));
    for height in 111..=112 {
        let hash = lock(&other.chain).hash_at(height).unwrap();
        let block = lock(&other.chain).block(&hash).unwrap().unwrap();
        node.submit_block(&block, None).unwrap();
    }
    assert_eq!(
        wallet
            .sync(&ForgetfulSource(NodeSource(node.clone())))
            .unwrap()
            .blocks_rolled_back,
        1
    );
    let d = wallet.prepare_send(&bob_address, one).unwrap();
    assert_eq!(d.cancels_dropped(), 2);
    assert!(d.tx().inputs.iter().any(|i| a_inputs.contains(&i.prevout)));
    wallet.cancel_prepared(d).unwrap();

    // Staking spends a dropped transaction's coin again too.
    let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    assert!(stake
        .tx()
        .inputs
        .iter()
        .any(|i| a_inputs.contains(&i.prevout)));
}

#[test]
fn spending_safety_is_enforced_before_signing() {
    use keystead_wallet_core::safety::{SafetyError, SafetySettings};

    let node = new_node();
    let source = NodeSource(node.clone());
    let (dir, mut alice, _) = ready_wallet("alice password");
    let home = lock_of_address(&alice.receive_address().unwrap());
    mine_to(&node, 110, home);
    alice.sync(&source).unwrap();
    let (_bob_dir, bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();

    // The defaults: 1,000 KSTD in any 24 hours; 100 KSTD or more is large.
    assert_eq!(
        alice.safety_state().unwrap().settings,
        SafetySettings::default()
    );

    // Tightening applies at once, without the password.
    let tight = SafetySettings {
        daily_limit: Some(Amount::from_units(5 * COIN)),
        large_send: Some(Amount::from_units(2 * COIN)),
    };
    assert_eq!(alice.change_safety(tight, None).unwrap(), None);

    // A large payment to a new address is refused before anything is
    // signed, and counts for nothing.
    assert!(matches!(
        alice.prepare_send(&bob_address, Amount::from_units(2 * COIN)),
        Err(WalletError::Safety(SafetyError::NeedsWait))
    ));
    assert_eq!(
        alice.left_today().unwrap(),
        Some(Amount::from_units(5 * COIN))
    );

    // A small one is counted as soon as it is signed; cancelling gives it
    // back; sending keeps it counted.
    let small = alice
        .prepare_send(&bob_address, Amount::from_units(COIN))
        .unwrap();
    let left = alice.left_today().unwrap().unwrap();
    assert!(left < Amount::from_units(4 * COIN));
    alice.cancel_prepared(small).unwrap();
    assert_eq!(
        alice.left_today().unwrap(),
        Some(Amount::from_units(5 * COIN))
    );
    let small = alice
        .prepare_send(&bob_address, Amount::from_units(COIN))
        .unwrap();
    alice.send(small, &source).unwrap();
    assert_eq!(alice.left_today().unwrap(), Some(left));

    // Once confirmed, the payment still does not make Bob "known" for a
    // day: a scammer's small test payment does not unlock a large one.
    mine_to(&node, 1, home);
    alice.sync(&source).unwrap();
    let second = alice.prepare_send(&bob_address, Amount::from_units(2 * COIN));
    assert!(
        matches!(second, Err(WalletError::Safety(SafetyError::NeedsWait))),
        "{second:?}"
    );
    // Going over the limit is refused before signing, whatever the
    // recipient.
    assert!(matches!(
        alice.prepare_send(&bob_address, Amount::from_units(45 * COIN / 10)),
        Err(WalletError::Safety(SafetyError::OverLimit { .. }))
    ));
    // Scheduling stores an intent and holds its amount; it cannot be
    // signed before the wait; cancelling gives the hold back.
    let (_carol_dir, carol_wallet, _) = ready_wallet("carol password");
    let carol = carol_wallet.receive_address().unwrap();
    let before = alice.left_today().unwrap().unwrap();
    let scheduled = alice
        .schedule_send(&carol, Amount::from_units(COIN / 10))
        .unwrap();
    assert!(matches!(
        alice.prepare_scheduled(scheduled.id),
        Err(WalletError::Safety(SafetyError::NotReady))
    ));
    assert!(alice.left_today().unwrap().unwrap() < before);
    alice.cancel_scheduled(scheduled.id).unwrap();
    assert_eq!(alice.left_today().unwrap().unwrap(), before);

    // Loosening needs the password and waits; nothing changes now.
    let loose = SafetySettings::default();
    assert!(alice.change_safety(loose, None).is_err());
    assert!(alice.change_safety(loose, Some("wrong password")).is_err());
    let effective = alice
        .change_safety(loose, Some("alice password"))
        .unwrap()
        .unwrap();
    let state = alice.safety_state().unwrap();
    assert_eq!(state.settings, tight);
    assert_eq!(state.pending.unwrap().effective_at, effective);

    // The state survives reopening, and nobody can read it without the
    // recovery phrase.
    let path = dir.path().join("safety.json");
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains("daily_limit"));
    drop(alice);
    let reopened = Wallet::open(dir.path(), Network::Regtest, "alice password").unwrap();
    assert_eq!(reopened.safety_state().unwrap().settings, tight);
    drop(reopened);

    // Deleting the file does not loosen anything: sending pauses instead.
    std::fs::remove_file(&path).unwrap();
    let reopened = Wallet::open(dir.path(), Network::Regtest, "alice password").unwrap();
    assert!(matches!(
        reopened.prepare_send(&bob_address, Amount::from_units(COIN / 10)),
        Err(WalletError::Safety(SafetyError::Paused { .. }))
    ));
    drop(reopened);

    // A damaged file is treated the same way, and never stops syncing.
    std::fs::write(&path, b"{ not a safety file").unwrap();
    let mut reopened = Wallet::open(dir.path(), Network::Regtest, "alice password").unwrap();
    reopened.sync(&source).unwrap();
    assert!(matches!(
        reopened.prepare_send(&bob_address, Amount::from_units(COIN / 10)),
        Err(WalletError::Safety(SafetyError::Paused { .. }))
    ));
    drop(reopened);

    // Deleting the database with it, so that nothing there remembers the
    // file, still pauses: the wallet file itself promises one (ADR 0052).
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(dir.path().join("wallet.db")).unwrap();
    for file in ["wallet.db-wal", "wallet.db-shm"] {
        let _ = std::fs::remove_file(dir.path().join(file));
    }
    let mut reopened = Wallet::open(dir.path(), Network::Regtest, "alice password").unwrap();
    reopened.sync(&source).unwrap();
    assert!(matches!(
        reopened.prepare_send(&bob_address, Amount::from_units(COIN / 10)),
        Err(WalletError::Safety(SafetyError::Paused { .. }))
    ));
}

#[test]
fn a_known_address_is_not_its_own_lookalike() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut alice, _) = ready_wallet("alice password");
    let home = alice.receive_address().unwrap();
    mine_to(&node, 102, lock_of_address(&home));
    alice.sync(&source).unwrap();
    let (_bob_dir, bob, _) = ready_wallet("bob password");
    let bob_address = bob.receive_address().unwrap();
    let first = alice
        .prepare_send(&bob_address, Amount::from_units(COIN))
        .unwrap();
    alice.send(first, &source).unwrap();
    // Paying the same address again is not flagged as a look-alike.
    let again = alice
        .prepare_send(&bob_address, Amount::from_units(COIN / 2))
        .unwrap();
    assert_eq!(again.lookalike_of(), None);
}

/// A home miner's wallet: one coin per reward, hundreds of them. A payment
/// never needs more coins than fit in one transaction; when the money is
/// there but too scattered, the wallet says how much fits now, and
/// combining small coins makes the rest sendable. Combining moves nothing
/// out of the wallet, so only its fee counts against the sending limit.
#[test]
fn a_wallet_with_many_small_coins_can_combine_them_and_pay() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, phrase) = ready_wallet("some password");
    let address = wallet.receive_address().unwrap();
    // 620 rewards, 521 of them past the 100-block wait.
    mine_to(&node, 620, lock_of_address(&address));
    wallet.sync(&source).unwrap();
    let (coins, worth_combining) = wallet.coin_spread().unwrap();
    assert_eq!(coins, 521);
    assert!(worth_combining);
    let spendable = wallet.balance().unwrap().spendable;
    let total_before = wallet.balance().unwrap().total;
    let reward = spendable.units() / 521;
    let other = address::encode(params().hrp, &lock_of(&key(7)).0).unwrap();

    // More than 500 coins' worth: refused before anything is signed or
    // counted, with what does fit.
    // (Rewards differ a little by height, so the amount is nearly all of
    // it: the 21 coins left out of a 500-coin payment hold far more than 1.)
    let too_much = spendable.checked_sub(Amount::from_units(COIN)).unwrap();
    let Err(WalletError::TooManySmallCoins { can_send }) = wallet.prepare_send(&other, too_much)
    else {
        panic!(
            "expected TooManySmallCoins, got {:?}",
            wallet.prepare_send(&other, too_much).err()
        );
    };
    assert!(can_send < too_much && can_send.units() > 490 * reward);

    // Combine: the 500 smallest into one coin of our own, in one
    // transaction the node accepts (inside the 100 KB limit).
    let combine = wallet.prepare_combine().unwrap();
    assert_eq!(combine.tx().inputs.len(), 500);
    assert!(combine.tx().encoded_len() <= keystead_consensus::tx::MAX_TX_SIZE);
    assert_eq!(combine.tx().outputs.len(), 1);
    assert!(wallet.is_own_lock(&combine.tx().outputs[0].lock).unwrap());
    let fee = combine.fee();
    let combined = combine.amount();
    let txid = wallet.send(combine, &source).unwrap();

    // While it waits for a block: the money is still counted as the
    // wallet's (not as gone), and only the fee is counted against the limit.
    assert_eq!(
        wallet.balance().unwrap().total,
        total_before.checked_sub(fee).unwrap()
    );
    let waiting = wallet.history_detail(&txid).unwrap().unwrap();
    assert!(waiting.to_self);
    assert_eq!(waiting.amount, Some(combined));
    // (Its coins are not spendable until it confirms, so a small payment:
    // had the ~1,730 KSTD counted against the 1,000 limit, none would fit.)
    let ahead = wallet
        .prepare_send(&other, Amount::from_units(50 * COIN))
        .unwrap();
    wallet.cancel_prepared(ahead).unwrap();

    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    // 21 left, the combined one, and one more reward past its wait.
    assert_eq!(wallet.coin_spread().unwrap(), (23, false));
    // Only the fee left the wallet.
    assert_eq!(
        wallet.balance().unwrap().total,
        total_before.checked_sub(fee).unwrap()
    );
    // And only the fee counted against the 1,000 KSTD daily limit: had the
    // ~1,730 KSTD combined counted, nothing would be left today. (Read from
    // the limit itself: payments to new addresses now add up toward the
    // 100 KSTD wait across addresses, Block 2 A2-b, so a row of 99 KSTD
    // payments can no longer show it.)
    let left = wallet
        .left_today()
        .unwrap()
        .expect("the default daily limit");
    assert!(
        left.units() + fee.units() >= 1_000 * COIN && left.units() > 990 * COIN,
        "{left:?}"
    );
    let to = address::encode(params().hrp, &lock_of(&key(100)).0).unwrap();
    wallet
        .prepare_send(&to, Amount::from_units(99 * COIN))
        .unwrap();

    // The same words on another computer find the combine and what moved,
    // though it paid a change address and the recipient was never recorded.
    let restored_dir = tempfile::tempdir().unwrap();
    let mut restored = Wallet::restore(
        restored_dir.path(),
        Network::Regtest,
        &phrase,
        "another password",
        FAST,
    )
    .unwrap();
    restored.sync(&source).unwrap();
    let found = restored.history_detail(&txid).unwrap().unwrap();
    assert!(found.to_self);
    assert_eq!(found.amount, Some(combined));
}

/// Coins too small to be worth spending (possibly sent on purpose to crowd
/// the wallet) neither keep the combine offer showing nor get combined.
#[test]
fn dust_is_never_offered_for_combining() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_dir, mut wallet, _) = ready_wallet("some password");
    let home = lock_of_address(&wallet.receive_address().unwrap());
    // Three rewards of the wallet's own, then one for the sender, all
    // spendable once 101 more blocks are on top.
    mine_to(&node, 3, home);
    mine_to(&node, 1, lock_of(&key(9)));
    let funding = {
        let chain = lock(&node.chain);
        let block = chain.block(&chain.hash_at(4).unwrap()).unwrap().unwrap();
        finder_coin(&block)
    };
    mine_to(&node, 100, lock_of(&key(9)));
    // 600 coins of 1,000 units each to the wallet: dust.
    let coin = lock(&node.chain).utxo(&funding).unwrap().unwrap().output;
    let dust = 600u64;
    let fee = 200_000;
    let mut outputs: Vec<TxOut> = (0..dust)
        .map(|_| TxOut::pay(Amount::from_units(1_000), home))
        .collect();
    outputs.push(TxOut::pay(
        Amount::from_units(coin.amount.units() - dust * 1_000 - fee),
        lock_of(&key(9)),
    ));
    let spender = condition(&key(9));
    let mut tx = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: funding,
            witness: Witness {
                condition: spender.clone(),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs,
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_input(&mut tx, 0, &coin, &spender, &[&key(9)], params()).unwrap();
    source.broadcast(&tx).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    // Three coins worth combining; the 600 are not counted.
    assert_eq!(wallet.coin_spread().unwrap(), (3, false));
    let combine = wallet.prepare_combine().unwrap();
    assert_eq!(combine.tx().inputs.len(), 3);
    assert!(combine
        .tx()
        .inputs
        .iter()
        .all(|input| input.prevout.txid != tx.txid()));
}

fn vote_data(source: u64, target: u64, hash: u8) -> VoteData {
    VoteData {
        slot_height: target * 5 + 2,
        source_epoch: source,
        source_hash: Hash256([source as u8; 32]),
        target_epoch: target,
        target_hash: Hash256([hash; 32]),
    }
}

/// Notes a vote due in each epoch of `wallet`'s watch begun at `from`
/// (ADR 0112), and returns the first epoch it signs in.
fn watch_through(wallet: &Wallet, from: u64) -> u64 {
    let len = wallet.finality_watch_epochs().unwrap();
    for epoch in from..from + len {
        wallet.note_finality_duty(epoch).unwrap();
    }
    from + len
}

/// The finality signer's protection (`finality.md` §12): it signs nothing
/// while watching, then never two votes for one target, never a target at
/// or below one signed, never a source below one used; the same vote again
/// gets the same signature. Off means off.
#[test]
fn the_finality_signer_never_double_or_surround_votes() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir, wallet, _) = ready_wallet("some password");
    wallet.begin_finality_watch(10, 8).unwrap();
    assert_eq!(
        wallet.finality_signing(10).unwrap(),
        FinalitySigning::Watching(10 + wallet.finality_watch_epochs().unwrap())
    );
    assert_eq!(
        wallet.sign_finality_vote(&vote_data(8, 10, 1), 11).unwrap(),
        None
    );
    let epoch = watch_through(&wallet, 10);
    assert_eq!(wallet.finality_signing(epoch).unwrap(), FinalitySigning::On);
    let first = wallet
        .sign_finality_vote(&vote_data(8, 12, 1), epoch)
        .unwrap();
    assert!(first.is_some());
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(8, 12, 1), epoch)
            .unwrap(),
        first,
        "the same vote again"
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(8, 12, 2), epoch)
            .unwrap(),
        None,
        "a double vote"
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(9, 11, 1), epoch)
            .unwrap(),
        None,
        "an older target"
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(7, 13, 1), epoch)
            .unwrap(),
        None,
        "a lower source: would surround"
    );
    assert!(wallet
        .sign_finality_vote(&vote_data(9, 13, 1), epoch)
        .unwrap()
        .is_some());
    // Off on this computer: nothing is signed.
    wallet.set_finality_signing(false).unwrap();
    assert_eq!(
        wallet.finality_signing(epoch + 5).unwrap(),
        FinalitySigning::Off
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(9, 14, 1), epoch + 5)
            .unwrap(),
        None
    );
}

/// One signer per key (§12): a vote by this wallet's key that it didn't
/// sign, from the watch on, stops signing for good until the user turns it
/// on again; older votes it didn't sign (its own from before a restore)
/// only join the protection.
#[test]
fn the_finality_signer_stops_when_its_key_signs_elsewhere() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir, wallet, _) = ready_wallet("some password");
    wallet.begin_finality_watch(20, 14).unwrap();
    // Before a restore, this key voted for 15: protection, not a stop.
    assert!(!wallet
        .observe_finality_votes(&[vote_data(14, 15, 1)])
        .unwrap());
    let on = watch_through(&wallet, 20);
    assert_eq!(wallet.finality_signing(on).unwrap(), FinalitySigning::On);
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(13, 22, 1), on)
            .unwrap(),
        None,
        "a source below the old vote's"
    );
    let ours = vote_data(14, 22, 1);
    assert!(wallet.sign_finality_vote(&ours, on).unwrap().is_some());
    // Seeing its own vote changes nothing; another for 23 stops it.
    assert!(!wallet.observe_finality_votes(&[ours]).unwrap());
    assert!(wallet
        .observe_finality_votes(&[ours, vote_data(14, 23, 9)])
        .unwrap());
    assert_eq!(
        wallet.finality_signing(on + 1).unwrap(),
        FinalitySigning::Stopped
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(14, 24, 1), on + 2)
            .unwrap(),
        None
    );
    // Stopped survives a restart's watch; the user turning it on clears it.
    wallet.begin_finality_watch(30, 14).unwrap();
    assert_eq!(
        wallet.finality_signing(40).unwrap(),
        FinalitySigning::Stopped
    );
    wallet.set_finality_signing(true).unwrap();
    wallet.begin_finality_watch(30, 14).unwrap();
    assert_eq!(
        wallet.finality_signing(30).unwrap(),
        FinalitySigning::Watching(30 + wallet.finality_watch_epochs().unwrap())
    );
}

/// After a restore (no signing record), the watch's start puts a floor in:
/// a vote needs a later target than the live epoch then and a source no
/// lower than its justified epoch, so it can't surround one this key
/// signed before that the node never showed (f6 review M1).
#[test]
fn a_restored_finality_signer_starts_above_a_floor() {
    let (_dir, wallet, _) = ready_wallet("some password");
    wallet.begin_finality_watch(20, 18).unwrap();
    let on = watch_through(&wallet, 20);
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(17, 22, 1), on)
            .unwrap(),
        None
    );
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(18, 20, 1), on)
            .unwrap(),
        None
    );
    assert!(wallet
        .sign_finality_vote(&vote_data(18, 21, 1), on)
        .unwrap()
        .is_some());
}

/// ADR 0112 (replacing ADR 0079 #1): a restore signs by default, but only
/// once its watch is over; during the watch it signs nothing.
#[test]
fn a_restore_signs_after_its_watch() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir_a, _a, phrase) = ready_wallet("some password");
    let dir_b = tempfile::tempdir().unwrap();
    let b = Wallet::restore(
        dir_b.path(),
        Network::Regtest,
        &phrase,
        "other password",
        FAST,
    )
    .unwrap();
    assert!(b.is_restored().unwrap());
    // Not off, and nothing signed before a watch has even begun.
    assert_ne!(b.finality_signing(10).unwrap(), FinalitySigning::Off);
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, 11, 1), 10).unwrap(),
        None
    );
    b.begin_finality_watch(10, 8).unwrap();
    let on = watch_through(&b, 10);
    assert_eq!(
        b.finality_signing(10).unwrap(),
        FinalitySigning::Watching(on)
    );
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, on - 1, 1), on - 1)
            .unwrap(),
        None
    );
    assert_eq!(b.finality_signing(on).unwrap(), FinalitySigning::On);
    assert!(b
        .sign_finality_vote(&vote_data(8, on + 1, 1), on)
        .unwrap()
        .is_some());
}

/// ADR 0112 (review M1): the watch counts only epochs in which the key had
/// a vote due, each once, so a twin with nothing to sign yet can't be
/// missed: with none due, it never ends.
#[test]
fn a_watch_ends_only_after_votes_due() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir, wallet, _) = ready_wallet("some password");
    wallet.begin_finality_watch(10, 8).unwrap();
    let len = wallet.finality_watch_epochs().unwrap();
    assert!(matches!(
        wallet.finality_signing(500).unwrap(),
        FinalitySigning::Watching(_)
    ));
    assert_eq!(
        wallet
            .sign_finality_vote(&vote_data(8, 501, 1), 500)
            .unwrap(),
        None
    );
    // The same epoch again, and one before the watch, count nothing.
    for _ in 0..5 {
        wallet.note_finality_duty(40).unwrap();
    }
    wallet.note_finality_duty(9).unwrap();
    for epoch in 41..40 + len - 1 {
        wallet.note_finality_duty(epoch).unwrap();
    }
    assert!(matches!(
        wallet.finality_signing(500).unwrap(),
        FinalitySigning::Watching(_)
    ));
    wallet.note_finality_duty(40 + len - 1).unwrap();
    assert_eq!(wallet.finality_signing(500).unwrap(), FinalitySigning::On);
    // A new watch starts its count again.
    wallet.begin_finality_watch(500, 8).unwrap();
    assert!(matches!(
        wallet.finality_signing(900).unwrap(),
        FinalitySigning::Watching(_)
    ));
}

/// ADR 0112 (review M2): wallet-core itself keeps a restored wallet from
/// signing until its chain is confirmed (ADR 0079 #3), off regtest.
#[test]
fn an_unconfirmed_restore_never_signs() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir_a, _a, phrase) = ready_wallet("some password");
    let dir_b = tempfile::tempdir().unwrap();
    let mut b = Wallet::restore(
        dir_b.path(),
        Network::Testnet,
        &phrase,
        "other password",
        FAST,
    )
    .unwrap();
    b.begin_finality_watch(10, 8).unwrap();
    let on = watch_through(&b, 10);
    assert!(matches!(
        b.finality_signing(on + 50).unwrap(),
        FinalitySigning::Watching(_)
    ));
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, on + 51, 1), on + 50)
            .unwrap(),
        None
    );
    b.mark_restore_confirmed().unwrap();
    assert_eq!(b.finality_signing(on).unwrap(), FinalitySigning::On);
}

/// ADR 0112: each watch lasts 2 epochs plus a random 0 to 2, chosen afresh
/// at every start, so two computers started together rarely finish theirs
/// at once.
#[test]
fn the_finality_watch_length_is_random_within_bounds() {
    use keystead_wallet_core::{DOPPELGANGER_EPOCHS, DOPPELGANGER_EXTRA_MAX};
    let (_dir, wallet, _) = ready_wallet("some password");
    let mut seen = std::collections::BTreeSet::new();
    for start in 0..60u64 {
        wallet.begin_finality_watch(10 + start, 8).unwrap();
        let len = wallet.finality_watch_epochs().unwrap();
        assert!(
            (DOPPELGANGER_EPOCHS..=DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX).contains(&len)
        );
        seen.insert(len);
    }
    assert!(seen.len() > 1, "always {seen:?}");
}

/// ADR 0112: two wallets from one phrase never both sign. The original
/// signs; the restored copy's watch sees its vote and stops for good; only
/// its user turning it on again starts a new watch.
#[test]
fn two_wallets_from_one_phrase_never_both_sign() {
    use keystead_wallet_core::FinalitySigning;
    let (_dir_a, a, phrase) = ready_wallet("some password");
    let dir_b = tempfile::tempdir().unwrap();
    let b = Wallet::restore(
        dir_b.path(),
        Network::Regtest,
        &phrase,
        "other password",
        FAST,
    )
    .unwrap();
    a.begin_finality_watch(10, 8).unwrap();
    let on = watch_through(&a, 10);
    let vote = vote_data(8, on, 1);
    assert!(a.sign_finality_vote(&vote, on).unwrap().is_some());
    // B starts (signing on by default) and watches: it sees A's vote.
    b.begin_finality_watch(on, 8).unwrap();
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, on, 2), on).unwrap(),
        None
    );
    assert!(b.observe_finality_votes(&[vote]).unwrap());
    let later = on + 10;
    assert_eq!(b.finality_signing(later).unwrap(), FinalitySigning::Stopped);
    // Stopped survives B's next start.
    b.begin_finality_watch(later, 8).unwrap();
    assert_eq!(
        b.finality_signing(later + 10).unwrap(),
        FinalitySigning::Stopped
    );
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, later + 10, 3), later + 10)
            .unwrap(),
        None
    );
    // B's user turns it on again: a new watch, not signing at once.
    b.set_finality_signing(true).unwrap();
    b.begin_finality_watch(later, 8).unwrap();
    assert!(matches!(
        b.finality_signing(later).unwrap(),
        FinalitySigning::Watching(_)
    ));
}

/// ADR 0079: the signing history moves between wallets in the EIP-3076
/// interchange format, and the importer then refuses any vote that would
/// contradict it; another network's history is refused.
#[test]
fn the_signing_history_exports_and_imports_as_eip_3076() {
    let (_dir_a, a, phrase) = ready_wallet("some password");
    a.begin_finality_watch(10, 8).unwrap();
    let on = watch_through(&a, 10);
    assert!(a
        .sign_finality_vote(&vote_data(9, 15, 1), on)
        .unwrap()
        .is_some());
    let json = a.export_signing_history().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["metadata"]["interchange_format_version"], "5");
    let attestations = parsed["data"][0]["signed_attestations"].as_array().unwrap();
    assert!(attestations.iter().any(|v| v["target_epoch"] == "15"
        && v["source_epoch"] == "9"
        && v["signing_root"].is_string()));

    let dir_b = tempfile::tempdir().unwrap();
    let b = Wallet::restore(
        dir_b.path(),
        Network::Regtest,
        &phrase,
        "other password",
        FAST,
    )
    .unwrap();
    // Refused: a source after its target, and an epoch the chain hasn't
    // reached (either would stop B signing for good); all or nothing.
    let backwards = json.replace("\"source_epoch\": \"9\"", "\"source_epoch\": \"99\"");
    assert!(b.import_signing_history(&backwards, 30).is_err());
    assert!(
        b.import_signing_history(&json, 10).is_err(),
        "target 15 is past epoch 11"
    );
    let (taken, highest) = b.import_signing_history(&json, 30).unwrap();
    assert!(taken >= 2);
    assert_eq!(highest, 15);
    // A file with nothing for this key: an error, not a silent nothing.
    let stranger = json.replace(
        &format!("0x{}", hex::encode(a.finality_public_key())),
        "0x00",
    );
    assert!(b.import_signing_history(&stranger, 30).is_err());
    b.set_finality_signing(true).unwrap();
    b.begin_finality_watch(on, 9).unwrap();
    let later = watch_through(&b, on);
    assert_eq!(
        b.sign_finality_vote(&vote_data(9, 15, 7), later).unwrap(),
        None
    );
    assert_eq!(
        b.sign_finality_vote(&vote_data(8, 16, 7), later).unwrap(),
        None
    );
    assert!(b
        .sign_finality_vote(&vote_data(9, 17, 7), later)
        .unwrap()
        .is_some());
    let other = json.replace(
        parsed["metadata"]["genesis_validators_root"]
            .as_str()
            .unwrap(),
        "0x00",
    );
    assert!(b.import_signing_history(&other, 30).is_err());
}
