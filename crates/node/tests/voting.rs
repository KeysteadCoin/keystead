//! Stake voting against a real node: switching on, the 3-vote requirement,
//! the timeout, cancelling a rejected block, reorganising across one, and
//! relaying votes between peers.

mod common;

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::address;
use keystead_common::{Amount, Hash256};
use keystead_consensus::filter::filter_root;
use keystead_consensus::pow::mine;
use keystead_consensus::reward::{staking_pool, vote_pay};
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::Vote;
use keystead_consensus::{Block, BlockError, LockHash, Network, Params};
use keystead_node::chain::{Accepted, Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::miner::{build_template, TemplateError, STALL_SECS};
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::source::NodeSource;
use keystead_node::store::MemoryStore;
use keystead_node::work;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::Wallet;
use tempfile::TempDir;

const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const COIN: u64 = 100_000_000;
/// The first block whose votes are required: stakes confirmed at 111 are
/// eligible from 131, so the voter period starting at 140 is the first to use them.
const FIRST_VOTED_BLOCK: u64 = 140;

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

fn mine_plain(node: &Node, count: u64, finder: LockHash) {
    for _ in 0..count {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            next_block(&chain, &mempool, finder)
        };
        node.submit_block(&block, None).unwrap();
        assert_fund_totals(&lock(&node.chain));
    }
}

/// Has the wallet vote on the node's tip with every stake due to.
fn cast(node: &Node, wallet: &Wallet, approve: bool) -> usize {
    let (tip, wanted) = node.voters_wanted().unwrap();
    let mut cast = 0;
    for stake in &wanted {
        if let Some(vote) = wallet.sign_vote(stake, &tip, approve).unwrap() {
            assert_eq!(node.submit_vote(vote, None), Ok(true));
            cast += 1;
        }
    }
    cast
}

/// Mines the next block using whatever votes the node holds.
fn mine_next(node: &Node, finder: LockHash) -> Block {
    let mut block = work::template(node, finder).unwrap();
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    assert_fund_totals(&lock(&node.chain));
    block
}

fn mine_voted(node: &Node, wallet: &Wallet, finder: LockHash) -> Block {
    cast(node, wallet, true);
    mine_next(node, finder)
}

/// A node at height 140 (voting just switched on) and a wallet holding the
/// three stakes that make up the whole voter set.
fn voting_world() -> (Arc<Node>, TempDir, Wallet) {
    let node = new_node();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let address = wallet.receive_address().unwrap();
    let home = LockHash(address::decode(params().hrp, &address).unwrap());
    mine_plain(&node, 110, home);
    wallet.sync(&source).unwrap();
    for _ in 0..3 {
        let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        wallet.send_staking(&stake, &source).unwrap();
    }
    mine_plain(&node, 1, lock_of(&key(9)));
    assert_eq!(lock(&node.chain).stakes().unwrap().len(), 3);
    // Up to and including block 140 no votes are needed: block 140 carries
    // the votes on 139, which belongs to the period before.
    mine_plain(&node, FIRST_VOTED_BLOCK - 111, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    assert_eq!(lock(&node.chain).height(), FIRST_VOTED_BLOCK);
    (node, dir, wallet)
}

/// The stake index must always equal what a scan of every coin would find.
fn assert_stake_index_is_exact(node: &Node) {
    let chain = lock(&node.chain);
    let from_coins: Vec<Stake> = chain
        .utxos()
        .unwrap()
        .iter()
        .filter_map(|(outpoint, entry)| Stake::from_utxo(*outpoint, entry))
        .collect();
    assert_eq!(chain.stakes().unwrap(), from_coins);
    assert_fund_totals(&chain);
}

fn balance_of(node: &Node, lock_hash: &LockHash) -> u64 {
    balance(&lock(&node.chain), lock_hash)
}

#[test]
fn voting_switches_on_once_enough_stakes_have_matured() {
    let (node, _dir, wallet) = voting_world();
    let tip = lock(&node.chain).tip_hash();
    {
        let chain = lock(&node.chain);
        // The block before was not subject to voting; the tip is.
        let before = chain.hash_at(FIRST_VOTED_BLOCK - 1).unwrap();
        assert!(!chain.voters_for(&before).unwrap().voting_active());
        let voters = chain.voters_for(&tip).unwrap();
        assert!(voters.voting_active());
        assert_eq!(voters.len(), 3);
        assert_eq!(voters.total().units(), 30 * COIN);
    }

    // Without votes there is nothing valid to mine...
    let no_votes = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        // A minute after the tip (ADR 0070 stamps blocks built from an old
        // genesis at most 599 s apart, so the tip trails the wall clock).
        let tip_time = chain.entry(&tip).unwrap().header.time;
        build_template(&chain, &mempool, lock_of(&key(9)), tip_time + 60, &[])
    };
    assert!(matches!(
        no_votes,
        Err(TemplateError::WaitingForVotes { have: 0, need: 3 })
    ));
    // ...and a block mined anyway is rejected by consensus.
    let tip_time = lock(&node.chain).entry(&tip).unwrap().header.time;
    let mut cheat = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        // Built as if the timeout had passed, then re-stamped as on time.
        build_template(
            &chain,
            &mempool,
            lock_of(&key(9)),
            tip_time + params().vote_timeout_secs,
            &[],
        )
        .unwrap()
    };
    cheat.header.time = tip_time + 1;
    mine(&mut cheat.header, params()).unwrap();
    assert!(matches!(
        node.submit_block(&cheat, None),
        Err(ChainError::Invalid(BlockError::NotEnoughVotes))
    ));
    assert_eq!(lock(&node.chain).height(), FIRST_VOTED_BLOCK);

    // Two votes are still not enough.
    let (_, wanted) = node.voters_wanted().unwrap();
    assert_eq!(wanted.len(), 3);
    for stake in &wanted[..2] {
        let vote = wallet.sign_vote(stake, &tip, true).unwrap().unwrap();
        assert_eq!(node.submit_vote(vote, None), Ok(true));
        // The same vote again is not new.
        assert_eq!(node.submit_vote(vote, None), Ok(false));
        // Nor is another one from the same stake: the first is kept.
        let other = wallet.sign_vote(stake, &tip, false).unwrap().unwrap();
        assert_eq!(node.submit_vote(other, None), Ok(false));
        assert!(node.votes_for_tip().contains(&vote));
    }
    // Two of three, a minute after the tip: still waiting (ADR 0070 keeps
    // this test chain's tip behind the wall clock, where the timeout has passed).
    {
        // Fetched before the chain lock: it takes that lock itself.
        let votes = node.votes_for_tip();
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        let tip_time = chain.entry(&tip).unwrap().header.time;
        assert!(build_template(&chain, &mempool, lock_of(&key(9)), tip_time + 60, &votes).is_err());
    }
    assert_eq!(node.voters_wanted().unwrap().1.len(), 1);

    // With the third, the block can be mined, and it carries all three.
    assert_eq!(cast(&node, &wallet, true), 1);
    let block = mine_next(&node, lock_of(&key(9)));
    assert_eq!(block.votes.len(), 3);
    assert!(block.votes.iter().all(|v| v.approve && v.block == tip));
    assert_eq!(lock(&node.chain).height(), FIRST_VOTED_BLOCK + 1);
    assert!(!lock(&node.chain).body_voided(&tip).unwrap());
    // The pool has moved on to the new tip.
    assert!(node.votes_for_tip().is_empty());

    // And the chain keeps going, one voted block after another.
    for _ in 0..5 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    assert_eq!(lock(&node.chain).height(), FIRST_VOTED_BLOCK + 6);
    assert_stake_index_is_exact(&node);
    let chain = lock(&node.chain);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn two_committee_rejects_do_not_cancel_and_a_cancelling_block_must_be_empty() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    mine_voted(&node, &wallet, lock_of(&key(9)));
    wallet.sync(&source).unwrap();
    let payee = lock_of(&key(7));
    let payee_address = address::encode(params().hrp, &payee.0).unwrap();

    // Block N holds a payment. Two of the three voters reject it: not
    // enough. The next miner cannot turn that into a cancellation.
    let pay = wallet
        .prepare_send(&payee_address, Amount::from_units(COIN))
        .unwrap();
    wallet.send(pay, &source).unwrap();
    let n = mine_voted(&node, &wallet, lock_of(&key(5))).id();
    let (tip, wanted) = node.voters_wanted().unwrap();
    for (i, stake) in wanted.iter().enumerate() {
        let vote = wallet.sign_vote(stake, &tip, i == 0).unwrap().unwrap();
        node.submit_vote(vote, None).unwrap();
    }
    let next = mine_next(&node, lock_of(&key(9)));
    assert_eq!(next.votes.iter().filter(|v| !v.approve).count(), 2);
    assert!(!lock(&node.chain).body_voided(&n).unwrap());
    assert_eq!(balance_of(&node, &payee), COIN);

    // Now all three reject the new tip. A block that carries those votes
    // and also a transaction is invalid: the cancellation takes effect
    // first, and nothing may ride along with it.
    wallet.sync(&source).unwrap();
    let another = wallet
        .prepare_send(&payee_address, Amount::from_units(COIN))
        .unwrap();
    let another_tx = another.tx().clone();
    wallet.send(another, &source).unwrap();
    assert_eq!(cast(&node, &wallet, false), 3);
    let mut loaded = work::template(&node, lock_of(&key(9))).unwrap();
    assert_eq!(loaded.txs.len(), 1, "the template leaves the queue alone");
    loaded.txs.push(another_tx);
    loaded.header.merkle_root = loaded.compute_merkle_root();
    loaded.header.filter_root = filter_root(&loaded, &lock(&node.chain).tip_filter_root());
    mine(&mut loaded.header, params()).unwrap();
    assert!(matches!(
        node.submit_block(&loaded, None),
        Err(ChainError::Invalid(
            BlockError::CancellingBlockHasTransactions
        ))
    ));
}

#[test]
fn cancelling_a_block_that_cancelled_its_parent_leaves_both_cancelled() {
    let (node, _dir, wallet) = voting_world();
    mine_voted(&node, &wallet, lock_of(&key(9)));
    let before = lock(&node.chain).totals();
    let coins_before = lock(&node.chain).utxos().unwrap();

    // N, then N+1 cancels N, then N+2 cancels N+1.
    let n = mine_voted(&node, &wallet, lock_of(&key(5))).id();
    cast(&node, &wallet, false);
    let n1 = mine_next(&node, lock_of(&key(6))).id();
    cast(&node, &wallet, false);
    let n2 = mine_next(&node, lock_of(&key(4)));
    {
        let chain = lock(&node.chain);
        // The verdict N+1 carried about N still stands, although N+1's own
        // transactions are gone.
        assert!(chain.body_voided(&n).unwrap());
        assert!(chain.body_voided(&n1).unwrap());
        assert_eq!(balance(&chain, &lock_of(&key(5))), 0);
        assert_eq!(balance(&chain, &lock_of(&key(6))), 0);
        assert_eq!(balance(&chain, &lock_of(&key(4))), FINDER_SHARE);
        // Only N+2 issued anything (its PoW reward and the rewards of the
        // voters it carried); everything else went to the reserve, so the
        // two totals together still follow the emission schedule.
        let totals = chain.totals();
        let paid = staking_issued(&n2);
        assert!(paid > 0, "N+2's voters are paid");
        assert_eq!(
            totals.minted.units(),
            before.minted.units() + POW_REWARD + paid
        );
        assert_eq!(
            totals.reserved.units(),
            before.reserved.units() + 3 * STAKING_BUDGET + 2 * POW_REWARD - paid
        );
        assert_eq!(utxo_total(&chain), totals.minted);
    }

    // A heavier branch from before N replaces all three. Unwinding them
    // (restoring N+1, cancelling... and so on, in reverse) must land exactly
    // on the state before N.
    let other = new_node();
    let top = lock(&node.chain).height() - 3;
    for height in 1..=top {
        let hash = lock(&node.chain).hash_at(height).unwrap();
        let block = lock(&node.chain).block(&hash).unwrap().unwrap();
        other.submit_block(&block, None).unwrap();
    }
    assert_eq!(lock(&other.chain).utxos().unwrap(), coins_before);
    let branch: Vec<Block> = (0..4)
        .map(|_| mine_voted(&other, &wallet, lock_of(&key(8))))
        .collect();
    for block in &branch {
        node.submit_block(block, None).unwrap();
    }
    assert!(!lock(&node.chain).is_active(&n2.id()));
    let (ours, theirs) = (lock(&node.chain), lock(&other.chain));
    assert_eq!(ours.tip_hash(), theirs.tip_hash());
    assert_eq!(ours.utxos().unwrap(), theirs.utxos().unwrap());
    assert_eq!(ours.totals(), theirs.totals());
    assert_eq!(ours.stakes().unwrap(), theirs.stakes().unwrap());
}

#[test]
fn replacing_the_cancelling_block_with_an_approving_one_restores_the_block() {
    let (a, _dir, wallet) = voting_world();
    mine_voted(&a, &wallet, lock_of(&key(9)));
    // B follows A up to and including block N.
    let n = mine_voted(&a, &wallet, lock_of(&key(5)));
    let b = new_node();
    let top = lock(&a.chain).height();
    for height in 1..=top {
        let hash = lock(&a.chain).hash_at(height).unwrap();
        let block = lock(&a.chain).block(&hash).unwrap().unwrap();
        b.submit_block(&block, None).unwrap();
    }

    // On A, N+1 cancels N. On B, N+1' approves it and N+2' follows.
    cast(&a, &wallet, false);
    let cancelling = mine_next(&a, lock_of(&key(6)));
    assert!(lock(&a.chain).body_voided(&n.id()).unwrap());
    assert_eq!(
        lock(&a.chain).cancelled_parent(&cancelling.id()).unwrap(),
        Some(true)
    );
    assert_eq!(balance_of(&a, &lock_of(&key(5))), 0);
    let approving: Vec<Block> = (0..2)
        .map(|_| mine_voted(&b, &wallet, lock_of(&key(8))))
        .collect();
    for block in &approving {
        a.submit_block(block, None).unwrap();
    }

    // A switched: N stands again, reward and all, exactly as on B.
    let (chain_a, chain_b) = (lock(&a.chain), lock(&b.chain));
    assert_eq!(chain_a.tip_hash(), chain_b.tip_hash());
    assert!(!chain_a.body_voided(&n.id()).unwrap());
    // The abandoned block's recorded verdict is no longer given out.
    assert_eq!(chain_a.cancelled_parent(&cancelling.id()).unwrap(), None);
    assert_eq!(
        chain_a.cancelled_parent(&approving[0].id()).unwrap(),
        Some(false)
    );
    assert_eq!(balance(&chain_a, &lock_of(&key(5))), FINDER_SHARE);
    assert_eq!(chain_a.utxos().unwrap(), chain_b.utxos().unwrap());
    assert_eq!(chain_a.totals(), chain_b.totals());
    assert_eq!(utxo_total(&chain_a), chain_a.totals().minted);
}

#[test]
fn votes_the_node_cannot_use_are_refused() {
    let (node, _dir, wallet) = voting_world();
    let (tip, wanted) = node.voters_wanted().unwrap();
    let good = wallet.sign_vote(&wanted[0], &tip, true).unwrap().unwrap();

    // For a block that is not the tip.
    let parent = lock(&node.chain).hash_at(FIRST_VOTED_BLOCK - 1).unwrap();
    let stale = wallet
        .sign_vote(&wanted[0], &parent, true)
        .unwrap()
        .unwrap();
    assert!(node.submit_vote(stale, None).is_err());
    // With a signature that does not match.
    let mut forged = good;
    forged.approve = false;
    assert!(node.submit_vote(forged, None).is_err());
    // From a stake that does not exist.
    let mut stranger = good;
    stranger.stake.vout = 77;
    assert!(node.submit_vote(stranger, None).is_err());
    assert!(node.votes_for_tip().is_empty());
    assert_eq!(node.submit_vote(good, None), Ok(true));

    // A wallet with no stakes cannot produce votes at all.
    let other_dir = tempfile::tempdir().unwrap();
    let (outsider, _) =
        Wallet::create(other_dir.path(), Network::Regtest, "a password", FAST).unwrap();
    assert!(outsider
        .sign_vote(&wanted[1], &tip, true)
        .unwrap()
        .is_none());
}

#[test]
fn after_the_timeout_the_chain_moves_on_without_votes() {
    let (node, _dir, _wallet) = voting_world();
    let tip = lock(&node.chain).tip_hash();
    let tip_time = lock(&node.chain).entry(&tip).unwrap().header.time;
    let mut late = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        build_template(
            &chain,
            &mempool,
            lock_of(&key(9)),
            tip_time + params().vote_timeout_secs,
            &[],
        )
        .unwrap()
    };
    assert!(late.votes.is_empty());
    mine(&mut late.header, params()).unwrap();
    assert!(matches!(
        node.submit_block(&late, None).unwrap(),
        Accepted::NewTip { .. }
    ));
    // Not voted on is not the same as rejected.
    assert!(!lock(&node.chain).body_voided(&tip).unwrap());
}

#[test]
fn a_rejected_block_loses_its_transactions_and_its_reward() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    // Get past the first voted block so every block here is under voting.
    mine_voted(&node, &wallet, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    // Block N: found by key 5, containing a payment to key 7.
    let payee = lock_of(&key(7));
    let payee_address = address::encode(params().hrp, &payee.0).unwrap();
    let pay = wallet
        .prepare_send(&payee_address, Amount::from_units(2 * COIN))
        .unwrap();
    let txid = wallet.send(pay, &source).unwrap();
    let totals_before = lock(&node.chain).totals();
    let dev_before = balance_of(&node, &params().dev_fund_lock);
    let block_n = mine_voted(&node, &wallet, lock_of(&key(5)));
    let n = block_n.id();
    assert_eq!(block_n.txs.len(), 2);
    assert_eq!(balance_of(&node, &payee), 2 * COIN);
    assert!(balance_of(&node, &lock_of(&key(5))) > 0);
    wallet.sync(&source).unwrap();
    assert!(wallet.history(3).unwrap()[0].height.is_some());

    // The stakes vote to reject N. The next block carries that verdict.
    assert_eq!(cast(&node, &wallet, false), 3);
    let block_n1 = mine_next(&node, lock_of(&key(9)));
    assert_eq!(block_n1.votes.iter().filter(|v| !v.approve).count(), 3);
    // A block that cancels its parent carries no transactions of its own.
    assert_eq!(block_n1.txs.len(), 1);

    {
        let chain = lock(&node.chain);
        assert!(chain.body_voided(&n).unwrap());
        // The verdict recorded when N+1 was connected, which light wallets
        // are told (ADR 0034), agrees; N itself cancelled nothing.
        assert_eq!(chain.cancelled_parent(&block_n1.id()).unwrap(), Some(true));
        assert_eq!(chain.cancelled_parent(&n).unwrap(), Some(false));
        // N is still in the chain...
        assert!(chain.is_active(&n));
        // ...but nothing in it happened: no payment, no finder's reward, no
        // fund shares.
        assert_eq!(balance(&chain, &payee), 0);
        assert_eq!(balance(&chain, &lock_of(&key(5))), 0);
        // Only N+1's coinbase counts: its fund share plus the funds' fee on
        // the rewards of the three voters it carried (who are paid even
        // though they voted to reject).
        let n1_dev = block_n1.txs[0].outputs[0].amount.units();
        assert!(n1_dev > FUND_SHARE);
        assert_eq!(
            balance(&chain, &params().dev_fund_lock),
            dev_before + n1_dev
        );
        assert!(rewards_paid(&block_n1) > 0);
        // N's unissued reward went to the Staking Reserve, so the two
        // totals together still follow the emission schedule exactly.
        let totals = chain.totals();
        let paid = staking_issued(&block_n1);
        assert_eq!(
            totals.minted.units(),
            totals_before.minted.units() + POW_REWARD + paid
        );
        assert_eq!(
            totals.reserved.units(),
            totals_before.reserved.units() + 2 * STAKING_BUDGET + POW_REWARD - paid
        );
        assert_eq!(utxo_total(&chain), totals.minted);
    }
    // The payment is back in the queue, and the wallet shows it as waiting.
    assert!(lock(&node.mempool).contains(&txid));
    wallet.sync(&source).unwrap();
    let entry = wallet
        .history(50)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == txid)
        .unwrap();
    assert_eq!(entry.height, None);

    // The next (approved) block confirms it for real.
    let block_n2 = mine_voted(&node, &wallet, lock_of(&key(9)));
    assert!(block_n2.txs.iter().any(|t| t.txid() == txid));
    assert_eq!(balance_of(&node, &payee), 2 * COIN);
    wallet.sync(&source).unwrap();
    let entry = wallet
        .history(50)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == txid)
        .unwrap();
    assert!(entry.height.is_some());
    let chain = lock(&node.chain);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn reorganising_across_a_cancelled_block_matches_a_node_that_never_saw_it() {
    let (a, _dir, mut wallet) = voting_world();
    let source = NodeSource(a.clone());
    mine_voted(&a, &wallet, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    // B has the same history so far.
    let b = new_node();
    // Read first: a lock taken inside the loop's range expression would be
    // held for the whole loop.
    let top = lock(&a.chain).height();
    for height in 1..=top {
        let hash = lock(&a.chain).hash_at(height).unwrap();
        let block = lock(&a.chain).block(&hash).unwrap().unwrap();
        b.submit_block(&block, None).unwrap();
    }
    assert_eq!(lock(&a.chain).tip_hash(), lock(&b.chain).tip_hash());

    // On A: a block with a payment, then a block that cancels it.
    let payee_address = address::encode(params().hrp, &lock_of(&key(7)).0).unwrap();
    let pay = wallet
        .prepare_send(&payee_address, Amount::from_units(COIN))
        .unwrap();
    let before_paying = wallet.balance().unwrap();
    let (pay_txid, pay_fee) = (pay.tx().txid(), pay.fee());
    wallet.send(pay, &source).unwrap();
    mine_voted(&a, &wallet, lock_of(&key(5)));
    cast(&a, &wallet, false);
    mine_next(&a, lock_of(&key(6)));

    // On B: three ordinary voted blocks, a heavier chain.
    let theirs: Vec<Block> = (0..3)
        .map(|_| mine_voted(&b, &wallet, lock_of(&key(8))))
        .collect();
    for block in &theirs {
        a.submit_block(block, None).unwrap();
    }

    // A undid the cancelling block (restoring the cancelled one), undid
    // that too, and now agrees with B coin for coin.
    let (chain_a, chain_b) = (lock(&a.chain), lock(&b.chain));
    assert_eq!(chain_a.tip_hash(), chain_b.tip_hash());
    assert_eq!(chain_a.utxos().unwrap(), chain_b.utxos().unwrap());
    assert_eq!(chain_a.totals(), chain_b.totals());
    assert_eq!(utxo_total(&chain_a), chain_a.totals().minted);
    drop((chain_a, chain_b));

    assert_stake_index_is_exact(&a);
    assert_stake_index_is_exact(&b);

    // The wallet follows: the payment is waiting again, not lost.
    wallet.sync(&source).unwrap();
    assert!(lock(&a.mempool).contains(&pay_txid));
    // B's blocks paid the wallet's stakes for the votes they carried.
    let after = wallet.balance().unwrap();
    let earned: u64 = theirs.iter().map(rewards_paid).sum();
    assert!(earned > 0);
    assert_eq!(
        after.total.units(),
        before_paying.total.units() - COIN - pay_fee.units() + earned
    );
    let entry = wallet
        .history(50)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == pay_txid)
        .unwrap();
    assert_eq!(entry.height, None);
}

#[test]
fn votes_travel_between_peers() {
    let (a, _dir, wallet) = voting_world();
    let b = new_node();
    let addr = a.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    b.connect(addr).unwrap();
    let wait = |what: &str, condition: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(25));
        }
    };
    wait("B to sync", &|| {
        lock(&b.chain).tip_hash() == lock(&a.chain).tip_hash()
    });

    // Votes given to A reach B, which can then mine the next block itself.
    assert_eq!(cast(&a, &wallet, true), 3);
    wait("the votes to reach B", &|| b.votes_for_tip().len() == 3);
    let block = mine_next(&b, lock_of(&key(4)));
    assert_eq!(block.votes.len(), 3);
    wait("B's block to reach A", &|| {
        lock(&a.chain).tip_hash() == block.id()
    });
    a.request_shutdown();
    b.request_shutdown();
}

#[test]
fn each_carried_vote_is_paid_and_the_funds_take_their_cut() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let reserve = lock(&node.chain).totals().reserved;
    let block = mine_voted(&node, &wallet, lock_of(&key(9)));
    assert_eq!(block.votes.len(), 3);

    // 30 KSTD staked is far too little to use the whole budget, so the
    // pool is held to the 35% ceiling; each vote earns a fifth of it.
    let staked = Amount::from_units(30 * COIN);
    let pay = vote_pay(staking_pool(
        Amount::from_units(STAKING_BUDGET),
        staked,
        reserve,
        params(),
    ));
    assert!(!pay.net.is_zero() && !pay.fund_fee.is_zero());
    let coinbase = &block.txs[0];
    let stakes = lock(&node.chain).stakes().unwrap();
    // Dev, LP, one reward per vote in the votes' order, then the finder.
    assert_eq!(coinbase.outputs.len(), 6);
    for (vote, output) in block.votes.iter().zip(&coinbase.outputs[2..5]) {
        let stake = stakes.iter().find(|s| s.outpoint == vote.stake).unwrap();
        assert_eq!(output.lock, stake.reward_lock);
        assert_eq!(output.amount, pay.net);
    }
    let cut = 3 * pay.fund_fee.units();
    assert_eq!(coinbase.outputs[0].amount.units(), FUND_SHARE + cut);
    assert_eq!(coinbase.outputs[1].amount.units(), FUND_SHARE + cut);
    assert_eq!(coinbase.outputs[5].amount.units(), FINDER_SHARE);
    let chain = lock(&node.chain);
    assert_eq!(utxo_total(&chain), chain.totals().minted);
    let (basis_points, counted) = chain.staking_rate().unwrap();
    assert_eq!(counted, staked);
    assert!((3490..=3500).contains(&basis_points), "{basis_points}");
    drop(chain);

    // The wallet sees the payment as a staking reward, not a mined block.
    wallet.sync(&source).unwrap();
    assert_eq!(
        wallet.staking_rewards_earned().unwrap().units(),
        3 * pay.net.units()
    );
    let entry = wallet
        .history(10)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == coinbase.txid())
        .unwrap();
    assert!(entry.staking_reward && entry.mined);
}

#[test]
fn a_block_that_waited_out_the_timeout_pays_the_miner_nothing_of_the_subsidy() {
    let (node, _dir, _wallet) = voting_world();
    let chain = lock(&node.chain);
    let tip = chain.tip_hash();
    let tip_time = chain.entry(&tip).unwrap().header.time;
    let mempool = Mempool::default();
    let late = build_template(
        &chain,
        &mempool,
        lock_of(&key(9)),
        tip_time + params().vote_timeout_secs,
        &[],
    )
    .unwrap();
    // No votes carried on a voted parent: none of the PoW subsidy, and no
    // fees here, so the coinbase pays nothing at all.
    assert!(late.votes.is_empty());
    let paid: u64 = late.txs[0].outputs.iter().map(|o| o.amount.units()).sum();
    assert_eq!(paid, 0);
}

#[test]
fn hashrate_without_stake_cannot_outweigh_one_voted_block() {
    let (node, _dir, wallet) = voting_world();
    // An attacker with the same history but no votes.
    let attacker = new_node();
    {
        let honest = lock(&node.chain);
        let mut theirs = lock(&attacker.chain);
        for height in 1..=honest.height() {
            let block = honest
                .block(&honest.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    // The honest chain adds one voted block.
    let voted = mine_voted(&node, &wallet, lock_of(&key(9)));
    assert_eq!(voted.votes.len(), 3);
    let honest_tip = lock(&node.chain).tip_hash();

    // The attacker builds five blocks on 140, each waiting out the vote
    // timeout. Its clock is simulated; so is the honest node's below.
    let mempool = Mempool::default();
    let mut time = {
        let theirs = lock(&attacker.chain);
        theirs.entry(&theirs.tip_hash()).unwrap().header.time
    };
    let mut private = Vec::new();
    for _ in 0..5 {
        time += params().vote_timeout_secs;
        let mut theirs = lock(&attacker.chain);
        let mut block = build_template(&theirs, &mempool, lock_of(&key(8)), time, &[]).unwrap();
        mine(&mut block.header, params()).unwrap();
        assert!(matches!(
            theirs.accept_block(&block, time).unwrap(),
            Accepted::NewTip { .. }
        ));
        private.push(block);
    }

    // Shown to the honest node, the longer branch is not heavier: blocks
    // that skipped voting add no work.
    let mut honest = lock(&node.chain);
    for block in &private {
        assert!(matches!(
            honest.accept_block(block, time).unwrap(),
            Accepted::SideChain
        ));
    }
    assert_eq!(honest.tip_hash(), honest_tip);
}

#[test]
fn competing_timed_out_blocks_converge_on_the_longer_branch() {
    let (node, _dir, _wallet) = voting_world();
    let other = new_node();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    let mempool = Mempool::default();
    let tip_time = {
        let chain = lock(&node.chain);
        chain.entry(&chain.tip_hash()).unwrap().header.time
    };
    // Two miners each wait out the timeout on 140 with no votes: two
    // siblings of equal (unchanged) work.
    let late = |chain: &keystead_node::chain::Chain, time: u64, finder: LockHash| {
        let mut block = build_template(chain, &mempool, finder, time, &[]).unwrap();
        mine(&mut block.header, params()).unwrap();
        block
    };
    // A timed-out block with no fees pays nothing, so its coinbase does not
    // name the finder; the two differ by timestamp instead.
    let time = tip_time + params().vote_timeout_secs;
    let a = late(&lock(&node.chain), time, lock_of(&key(8)));
    let b = late(&lock(&other.chain), time + 1, lock_of(&key(7)));
    assert_ne!(a.id(), b.id());
    let time = time + 1;
    let mut ours = lock(&node.chain);
    assert!(matches!(
        ours.accept_block(&a, time).unwrap(),
        Accepted::NewTip { .. }
    ));
    // Seen second, the equal sibling stays aside.
    assert!(matches!(
        ours.accept_block(&b, time).unwrap(),
        Accepted::SideChain
    ));
    // The other branch grows by one more timed-out block. Equal work, but
    // longer: every node now agrees on it.
    let mut theirs = lock(&other.chain);
    theirs.accept_block(&b, time).unwrap();
    let time = time + params().vote_timeout_secs;
    let b2 = late(&theirs, time, lock_of(&key(7)));
    assert!(matches!(
        ours.accept_block(&b2, time).unwrap(),
        Accepted::NewTip { .. }
    ));
    assert_eq!(ours.tip_hash(), b2.id());
}

/// ADR 0054: a whole period without a vote (as on a private branch, or an
/// outage) never switches voting off. With only regtest's minimum of 3
/// stakes, none can sit out: an active period always keeps enough stakes
/// to vote.
#[test]
fn a_silent_period_never_switches_voting_off() {
    let (node, _dir, _wallet) = voting_world();
    let mut chain = lock(&node.chain);
    let mempool = Mempool::default();
    let finder = lock_of(&key(9));
    let mut time = chain.entry(&chain.tip_hash()).unwrap().header.time;
    // The clock is simulated: these blocks run hours ahead of real time.
    let add = |chain: &mut keystead_node::chain::Chain, time: u64| {
        let mut block = build_template(chain, &mempool, finder, time, &[]).unwrap();
        assert!(block.votes.is_empty());
        mine(&mut block.header, params()).unwrap();
        assert!(matches!(
            chain.accept_block(&block, time).unwrap(),
            Accepted::NewTip { .. }
        ));
    };

    // Nobody votes for the rest of the period: every block waits out the
    // hour, because voting stays in force (there is no suspension).
    while chain.height() < FIRST_VOTED_BLOCK + params().voter_period {
        assert!(chain.voting_in_force(&chain.tip_hash()).unwrap());
        assert!(matches!(
            build_template(&chain, &mempool, finder, time + 60, &[]),
            Err(TemplateError::WaitingForVotes { .. })
        ));
        time += params().vote_timeout_secs;
        add(&mut chain, time);
    }

    // Every stake sat on committees and never voted, so every one is
    // absent. Before ADR 0054 all three sat out and voting switched off,
    // letting the next period's blocks count full work with no stake. Now
    // voting stays active, and leaving any out would drop the snapshot
    // below the 3 stakes regtest needs, so none sits out.
    let second = FIRST_VOTED_BLOCK + params().voter_period;
    assert_eq!(chain.height(), second);
    assert_eq!(chain.voters_for(&chain.tip_hash()).unwrap().len(), 3);
    assert!(chain.voting_in_force(&chain.tip_hash()).unwrap());
    // On time, a block still needs votes: hashrate alone gets nothing.
    assert!(matches!(
        build_template(&chain, &mempool, finder, time + 60, &[]),
        Err(TemplateError::WaitingForVotes { .. })
    ));
}

/// ADR 0054: absence leaves out at most a third of the eligible weight. Ten
/// equal stakes, one voting: after a period where nine stayed silent, three
/// of them sit out, and the one that voted holds 1 in 7 of the snapshot
/// (not the whole of it, as before, when every silent stake went).
#[test]
fn absence_leaves_out_at_most_a_third_of_the_stake() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let home = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    mine_plain(&node, 250, home);
    wallet.sync(&source).unwrap();
    for _ in 0..10 {
        let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        wallet.send_staking(&stake, &source).unwrap();
    }
    mine_plain(&node, 1, lock_of(&key(9)));
    // Confirmed at 251, eligible from 271: the period starting at 280 uses
    // them.
    let start = 280;
    mine_plain(&node, start - 251, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    let mut chain = lock(&node.chain);
    let stakes = chain.stakes().unwrap();
    assert_eq!(stakes.len(), 10);
    let voter = stakes[0];
    let mempool = Mempool::default();
    let finder = lock_of(&key(9));
    let mut time = chain.entry(&chain.tip_hash()).unwrap().header.time;
    // Absence judged at the end of the silent period takes effect a period
    // later (header-v4 §2): the snapshot fixed at 290 is for the period
    // starting at 300.
    while chain.height() < start + 2 * params().voter_period {
        let tip = chain.tip_hash();
        assert!(chain.voting_in_force(&tip).unwrap());
        if chain.height() == start + params().voter_period {
            assert_eq!(
                chain.voters_for(&tip).unwrap().len(),
                10,
                "the period after the silent one still has everyone"
            );
        }
        let vote = wallet.sign_vote(&voter, &tip, true).unwrap().unwrap();
        time += params().vote_timeout_secs;
        let mut block = build_template(&chain, &mempool, finder, time, &[vote]).unwrap();
        mine(&mut block.header, params()).unwrap();
        assert!(matches!(
            chain.accept_block(&block, time).unwrap(),
            Accepted::NewTip { .. }
        ));
    }
    let voters = chain.voters_for(&chain.tip_hash()).unwrap();
    assert!(chain.voting_in_force(&chain.tip_hash()).unwrap());
    // 3 of 10 equal stakes are 30%: a fourth would pass a third.
    assert_eq!(voters.len(), 7);
    assert!(voters.stake(&voter.outpoint).is_some(), "the voter stays");
    assert_eq!(
        voters.total(),
        Amount::from_units(70 * COIN),
        "the voter holds 1 in 7"
    );
    // The stake root fixed at 290 (spec §4.10): the 7 voters drawn, the 3
    // sitting out in the rest, and voting active (decided before absence).
    let root = chain
        .stake_root_at(start + params().voter_period)
        .unwrap()
        .unwrap();
    assert_eq!((root.count, root.rest_count, root.active), (7, 3, true));
}

/// header-v4 §2: a period's voters are fixed at the first block of the
/// period before, from the UTXO set before that block's own transactions.
/// The worst case: a stake unstaked in that very block. It is still drawn
/// for the period after, keeps voting and being paid to the end of it, and
/// its coins stay locked past its last paid vote. Supply stays on schedule
/// throughout.
#[test]
fn a_stake_unstaked_at_the_snapshot_point_votes_and_is_paid_to_the_end() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let vp = params().voter_period;
    let e = FIRST_VOTED_BLOCK + vp; // 150: fixes the voters of 160..169
    while lock(&node.chain).height() < e - 1 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    // The unstake goes into block E itself, and stays (E is approved).
    wallet.sync(&source).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = wallet.prepare_unstake(&leaving.outpoint).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    let block_e = mine_voted(&node, &wallet, lock_of(&key(9)));
    assert_eq!(lock(&node.chain).height(), e);
    assert!(block_e.txs.len() > 1, "the unstake is in E");
    // The stake root fixed at E (spec §4.10) is taken from the same UTXO
    // set: the unstaked stake is still drawn.
    let root_at_e = lock(&node.chain).stake_root_at(e).unwrap().unwrap();
    assert_eq!(
        (root_at_e.count, root_at_e.rest_count, root_at_e.active),
        (3, 0, true)
    );
    let voter_at = |node: &Node, height: u64| {
        let chain = lock(&node.chain);
        let hash = chain.hash_at(height).unwrap();
        chain
            .voters_for(&hash)
            .unwrap()
            .stake(&leaving.outpoint)
            .is_some()
    };
    // Through 150..169 the stake is still a voter: 150..159 by the set
    // fixed at 140, 160..169 by the one fixed at 150, which was taken
    // before E's own transactions. Its votes are carried and paid.
    while lock(&node.chain).height() < e + 2 * vp {
        let block = mine_voted(&node, &wallet, lock_of(&key(9)));
        let voted = lock(&node.chain).height() - 1;
        assert!(voter_at(&node, voted), "a voter for {voted}");
        assert!(
            block.votes.iter().any(|v| v.stake == leaving.outpoint),
            "its vote on {voted} is carried"
        );
        assert!(
            block.txs[0]
                .outputs
                .iter()
                .any(|o| o.lock == leaving.reward_lock && o.amount.units() > 0),
            "its vote on {voted} is paid"
        );
        assert!(!lock(&node.chain)
            .body_voided(&block.header.prev_hash)
            .unwrap());
    }
    // From 170 on it's gone: the set fixed at 160 came after the unstake
    // (two stakes left, below regtest's 3, so voting is off).
    let last_paid = e + 2 * vp; // the votes on 169 ride in 170
    assert_eq!(lock(&node.chain).height(), last_paid);
    assert!(!voter_at(&node, last_paid));
    let chain = lock(&node.chain);
    // Its coins stay locked past its last paid vote: created at E, spendable
    // only after regtest's 31 blocks.
    let unbonding: Vec<_> = chain
        .utxos()
        .unwrap()
        .into_iter()
        .map(|(_, entry)| entry)
        .filter(|entry| entry.output.kind == keystead_consensus::OutputKind::Unbonding)
        .collect();
    assert!(!unbonding.is_empty());
    for entry in unbonding {
        assert_eq!(entry.height, e);
        assert!(!entry.spendable_at(last_paid, params()));
        assert!(!entry.spendable_at(e + params().unbonding_delay - 1, params()));
        assert!(entry.spendable_at(e + params().unbonding_delay, params()));
    }
    // Supply: every coin minted is in the UTXO set, and minted plus the
    // Staking Reserve is exactly the schedule so far.
    let totals = chain.totals();
    assert_eq!(utxo_total(&chain), totals.minted);
    let scheduled = (1..=chain.height())
        .map(|h| keystead_consensus::subsidy::block_subsidy(h, params()).units())
        .sum::<u64>();
    assert_eq!(totals.minted.units() + totals.reserved.units(), scheduled);
}

/// Spec §4.10: every period's first block fixes a stake root over the next
/// period's drawn set and every other unspent stake, and it matches the
/// voters the node actually uses.
#[test]
fn every_period_fixes_a_stake_root_matching_its_voters() {
    use keystead_consensus::stake_root::StakeRoot;
    let (node, _dir, wallet) = voting_world();
    let chain = lock(&node.chain);
    // The first period's first block is genesis: the empty root.
    let empty = chain.stake_root_at(5).unwrap().unwrap();
    assert_eq!((empty.count, empty.rest_count, empty.active), (0, 0, false));
    // At 120 (for 130..139) the three stakes, created at 111, aren't old
    // enough yet: all in the rest, nothing drawn, not active.
    let young = chain.stake_root_at(120).unwrap().unwrap();
    assert_eq!((young.count, young.rest_count, young.active), (0, 3, false));
    // At 130 (for 140..149) they are eligible: drawn, active, and exactly
    // the voters the node uses for 140.
    let root = chain.stake_root_at(135).unwrap().unwrap();
    assert_eq!((root.count, root.rest_count, root.active), (3, 0, true));
    let voters = chain.voters_for(&chain.hash_at(140).unwrap()).unwrap();
    assert_eq!(
        StakeRoot::compute(voters.stakes(), &[], true, root.extras()),
        Some(root)
    );
    // Above the tip there is none.
    assert!(chain.stake_root_at(chain.height() + 1).unwrap().is_none());
    drop(chain);
    // The root for 150's period is fixed at 140, from the same stakes; only
    // the minted total it also commits has grown.
    mine_voted(&node, &wallet, lock_of(&key(9)));
    let chain = lock(&node.chain);
    let next = chain.stake_root_at(140).unwrap().unwrap();
    assert_eq!(
        (next.top, next.total, next.count, next.rest, next.registry),
        (root.top, root.total, root.count, root.rest, root.registry)
    );
    assert!(next.minted > root.minted);
}

/// Spec §4.3: every header carries the stake root fixed at its period's
/// first block (that block's own, when it opens the period), and a block
/// with any other root is refused, whether mid-period or opening one.
#[test]
fn a_block_with_the_wrong_stake_root_is_refused() {
    use keystead_common::Hash256;
    use keystead_consensus::stake_root::StakeRoot;
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let refused = |block: &mut Block| {
        mine(&mut block.header, params()).unwrap();
        matches!(
            node.submit_block(block, None),
            Err(ChainError::Invalid(BlockError::BadStakeRoot))
        )
    };
    // Mid-period (141): the root fixed at 140.
    cast(&node, &wallet, true);
    let mut wrong = work::template(&node, lock_of(&key(9))).unwrap();
    let fixed = lock(&node.chain).stake_root_at(140).unwrap().unwrap();
    assert_eq!(wrong.header.stake_root, fixed.hash());
    wrong.header.stake_root = Hash256::sha256(b"another root");
    assert!(refused(&mut wrong));
    // Nor is the empty root, or an earlier period's, accepted.
    wrong.header.stake_root = StakeRoot::empty().hash();
    assert!(refused(&mut wrong));
    let earlier = lock(&node.chain).stake_root_at(120).unwrap().unwrap();
    assert_ne!(earlier.hash(), fixed.hash());
    wrong.header.stake_root = earlier.hash();
    assert!(refused(&mut wrong));
    mine_next(&node, lock_of(&key(9)));
    // A fourth stake, too young to vote: the next root holds it in the rest.
    wallet.sync(&source).unwrap();
    let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    wallet.send_staking(&stake, &source).unwrap();
    // Opening a period (150): its own new root, not the one before.
    while lock(&node.chain).height() < FIRST_VOTED_BLOCK + params().voter_period - 1 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    cast(&node, &wallet, true);
    let mut stale = work::template(&node, lock_of(&key(9))).unwrap();
    stale.header.stake_root = fixed.hash();
    assert!(refused(&mut stale));
    let opening = mine_next(&node, lock_of(&key(9)));
    let own = lock(&node.chain)
        .stake_root_at(FIRST_VOTED_BLOCK + params().voter_period)
        .unwrap()
        .unwrap();
    assert_eq!(opening.header.stake_root, own.hash());
    assert_eq!((own.count, own.rest_count), (3, 1));
}

/// A period's first block that cancels its parent fixes the stake root
/// after the cancellation: an unstake in the cancelled parent is undone, so
/// the stake is drawn again. The miner's template computes the same root
/// the node checks.
#[test]
fn a_period_start_that_cancels_its_parent_roots_the_restored_stakes() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let start = FIRST_VOTED_BLOCK + params().voter_period; // 150
    while lock(&node.chain).height() < start - 2 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    // The unstake goes into 149.
    wallet.sync(&source).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = wallet.prepare_unstake(&leaving.outpoint).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    let parent = mine_voted(&node, &wallet, lock_of(&key(9)));
    assert_eq!(lock(&node.chain).height(), start - 1);
    assert!(parent.txs.len() > 1);
    // 150 rejects 149: the unstake is cancelled before the root is fixed.
    cast(&node, &wallet, false);
    let opening = mine_next(&node, lock_of(&key(9)));
    let chain = lock(&node.chain);
    assert_eq!(chain.height(), start);
    let root = chain.stake_root_at(start).unwrap().unwrap();
    assert_eq!(opening.header.stake_root, root.hash());
    assert_eq!((root.count, root.rest_count, root.active), (3, 0, true));
}

/// header-v4 §2 across a reorganisation: two branches from below E fix
/// different voter sets at their own E (a stake spent before E on one of
/// them only), and switching branches switches the voters with them.
#[test]
fn a_reorganisation_across_the_snapshot_point_takes_the_new_branchs_voters() {
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let vp = params().voter_period;
    let e = FIRST_VOTED_BLOCK + vp; // 150
    while lock(&node.chain).height() < e - 2 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    // The other node shares history up to E - 2.
    let other = new_node();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    // Ours: the unstake at E - 1, so the set fixed at E leaves it out.
    wallet.sync(&source).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = wallet.prepare_unstake(&leaving.outpoint).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    while lock(&node.chain).height() < e + vp {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    let ours_at_e = lock(&node.chain).hash_at(e).unwrap();
    let voters_at_tip = |node: &Node| {
        let chain = lock(&node.chain);
        chain.voters_for(&chain.tip_hash()).unwrap()
    };
    // Two stakes left at 150: below regtest's 3, so the period from 160
    // has no voters on our branch.
    assert!(voters_at_tip(&node).stake(&leaving.outpoint).is_none());
    // Theirs: no unstake, one block longer.
    while lock(&other.chain).height() < e + vp + 1 {
        mine_voted(&other, &wallet, lock_of(&key(8)));
    }
    assert!(voters_at_tip(&other).stake(&leaving.outpoint).is_some());
    // Shown their branch, we switch to it, and with it to its voters.
    {
        let theirs = lock(&other.chain);
        let mut ours = lock(&node.chain);
        for height in e - 1..=theirs.height() {
            let block = theirs
                .block(&theirs.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            ours.accept_block(&block, unix_now()).unwrap();
        }
        assert_eq!(ours.tip_hash(), theirs.tip_hash());
    }
    assert_eq!(voters_at_tip(&node), voters_at_tip(&other));
    assert!(voters_at_tip(&node).stake(&leaving.outpoint).is_some());
    // The stake root follows the active branch too, and so does what light
    // clients are served: our unstake at E - 1 is gone from E's window.
    assert_eq!(
        lock(&node.chain).stake_root_at(e).unwrap(),
        lock(&other.chain).stake_root_at(e).unwrap()
    );
    let served = |node: &Node| {
        let chain = lock(&node.chain);
        let hash = chain.hash_at(e).unwrap();
        (
            chain.stake_diff_page(&hash, 0).unwrap(),
            chain.votes_reply(&chain.tip_hash()).unwrap(),
        )
    };
    assert_eq!(served(&node), served(&other));
    assert!(served(&node).0.unwrap().entries.is_empty());
    // The abandoned branch's period start at E kept nothing: its pages and
    // counts went when it was disconnected.
    let counts = lock(&node.chain).served_page_counts(&ours_at_e).unwrap();
    assert_eq!(counts.diff + counts.set, 0);
    assert!(lock(&node.chain)
        .stored_stake_set_page(&ours_at_e, 0)
        .unwrap()
        .is_none());
}

/// ADR 0054 (2B), node policy: on a tip more than an hour old, a miner that
/// holds enough votes stamps its block just under the timeout, so the block
/// keeps its work instead of losing it for being late.
#[test]
fn a_voted_block_on_a_stale_tip_is_stamped_on_time() {
    let (node, _dir, wallet) = voting_world();
    let mut chain = lock(&node.chain);
    let tip = chain.tip_hash();
    let tip_time = chain.entry(&tip).unwrap().header.time;
    let votes: Vec<Vote> = chain
        .stakes()
        .unwrap()
        .iter()
        .filter_map(|stake| wallet.sign_vote(stake, &tip, true).unwrap())
        .collect();
    let now = tip_time + 2 * params().vote_timeout_secs;
    let mut block =
        build_template(&chain, &Mempool::default(), lock_of(&key(8)), now, &votes).unwrap();
    // Just under the cap escape (ADR 0070), with its votes.
    assert_eq!(block.header.time, tip_time + params().cap_escape_secs - 1);
    assert_eq!(block.votes.len(), 3);
    mine(&mut block.header, params()).unwrap();
    chain.accept_block(&block, now).unwrap();
    let entry = chain.entry(&block.id()).unwrap();
    let parent = chain.entry(&tip).unwrap();
    // Stamped just under the cap escape (ADR 0070), it keeps its work.
    assert!(
        entry.chain_work > parent.chain_work,
        "the block keeps its work"
    );
}

/// ADR 0054 (2B): a block stamped an hour or more after its parent adds no
/// work even with three votes, so it can't outweigh an on-time sibling
/// carrying the same votes.
#[test]
fn a_late_block_with_votes_does_not_outweigh_an_on_time_sibling() {
    let (node, _dir, wallet) = voting_world();
    let mut chain = lock(&node.chain);
    let tip = chain.tip_hash();
    let tip_time = chain.entry(&tip).unwrap().header.time;
    let votes: Vec<Vote> = chain
        .stakes()
        .unwrap()
        .iter()
        .filter_map(|stake| wallet.sign_vote(stake, &tip, true).unwrap())
        .collect();
    assert_eq!(votes.len(), 3);
    let mempool = Mempool::default();
    // The template would stamp a voted block just under the timeout (node
    // policy), so the late one is stamped by hand: a miner may.
    let sibling = |chain: &Chain, time: u64, finder: LockHash| {
        let mut block = build_template(chain, &mempool, finder, tip_time + 60, &votes).unwrap();
        block.header.time = time;
        mine(&mut block.header, params()).unwrap();
        block
    };
    let late = sibling(
        &chain,
        tip_time + params().vote_timeout_secs,
        lock_of(&key(8)),
    );
    let on_time = sibling(&chain, tip_time + 60, lock_of(&key(7)));
    assert_eq!(late.votes.len(), 3, "the late block carries every vote");
    let now = late.header.time;
    // Seen first, the late block is followed for its length alone.
    assert!(matches!(
        chain.accept_block(&late, now).unwrap(),
        Accepted::NewTip { .. }
    ));
    // The on-time sibling has real work, and takes over. (Before ADR 0054,
    // three votes gave the late block full work, and the first seen stayed.)
    assert!(matches!(
        chain.accept_block(&on_time, now).unwrap(),
        Accepted::NewTip { .. }
    ));
    assert_eq!(chain.tip_hash(), on_time.id());
}

/// The near-total outage (ADR 0017, as changed by ADR 0054): 97% of the
/// staked coins go silent. The chain keeps moving, one block per vote
/// timeout. Absence can't switch voting off and removes at most a third of
/// the weight, so most of the silent stake stays in: the chain crawls on
/// until stakers return, with no proof-of-work-only period. (The
/// owner accepted this with ADR 0054: before, absence switched voting off
/// for a period, and hashrate alone could use the same path.)
#[test]
fn a_near_total_staker_outage_keeps_the_chain_moving_one_block_per_timeout() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let home = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    // 250 blocks: the 150 before the first regtest halving are mature,
    // about 500 KSTD.
    mine_plain(&node, 250, home);
    wallet.sync(&source).unwrap();
    // One 10 KSTD stake stays online; three hold 323 KSTD and go silent.
    // 323 / 333 = 97.0% of the stake offline.
    for kstd in [10, 108, 108, 107] {
        let stake = wallet
            .prepare_stake(Amount::from_units(kstd * COIN))
            .unwrap();
        wallet.send_staking(&stake, &source).unwrap();
    }
    mine_plain(&node, 1, lock_of(&key(9)));
    // Confirmed at 251, eligible from 271: the period starting at 280 is the
    // first to use them.
    let start = 280;
    mine_plain(&node, start - 251, lock_of(&key(9)));
    wallet.sync(&source).unwrap();

    let mut chain = lock(&node.chain);
    assert_eq!(chain.height(), start);
    let stakes = chain.stakes().unwrap();
    assert_eq!(stakes.len(), 4);
    let online = *stakes
        .iter()
        .find(|s| s.amount == Amount::from_units(10 * COIN))
        .unwrap();
    let mempool = Mempool::default();
    let finder = lock_of(&key(9));
    let mut time = chain.entry(&chain.tip_hash()).unwrap().header.time;
    // The clock is simulated: the outage runs hours ahead of real time.
    let add = |chain: &mut keystead_node::chain::Chain, time: u64, votes: &[Vote]| {
        let mut block = build_template(chain, &mempool, finder, time, votes).unwrap();
        mine(&mut block.header, params()).unwrap();
        assert!(matches!(
            chain.accept_block(&block, time).unwrap(),
            Accepted::NewTip { .. }
        ));
        block
    };

    // The outage period: only the online stake votes. One vote is never
    // enough, so every block waits out the timeout, but every block comes.
    // Two periods: absence judged on the first takes effect a period later
    // (header-v4 §2), so the second still has all four stakes.
    while chain.height() < start + 2 * params().voter_period {
        let tip = chain.tip_hash();
        assert!(chain.voting_in_force(&tip).unwrap());
        if chain.height() == start + params().voter_period {
            assert_eq!(chain.voters_for(&tip).unwrap().len(), 4);
        }
        let vote = wallet.sign_vote(&online, &tip, true).unwrap().unwrap();
        assert!(matches!(
            build_template(&chain, &mempool, finder, time + 60, &[vote]),
            Err(TemplateError::WaitingForVotes { have: 1, .. })
        ));
        time += params().vote_timeout_secs;
        let block = add(&mut chain, time, &[vote]);
        assert_eq!(
            block.votes,
            vec![vote],
            "the online stake's vote is carried"
        );
    }

    // The silent stakes sat on committees and never voted. Each holds just
    // under a third of the 333 KSTD, so one of them is left out and no
    // second fits beside it (ADR 0054). Voting stays on with 97% of what is
    // left still silent, and the crawl goes on into the next period.
    let second = start + 2 * params().voter_period;
    assert_eq!(chain.height(), second);
    let voters = chain.voters_for(&chain.tip_hash()).unwrap();
    assert_eq!(voters.len(), 3);
    assert!(voters.stake(&online.outpoint).is_some());
    assert!(chain.voting_in_force(&chain.tip_hash()).unwrap());
    let tip = chain.tip_hash();
    let vote = wallet.sign_vote(&online, &tip, true).unwrap().unwrap();
    assert!(matches!(
        build_template(&chain, &mempool, finder, time + 60, &[vote]),
        Err(TemplateError::WaitingForVotes { have: 1, .. })
    ));
    time += params().vote_timeout_secs;
    add(&mut chain, time, &[vote]);
    assert_eq!(chain.height(), second + 1);
}

/// ADR 0036: no voter period starting below the network's
/// `voting_start_height` has voters, however many stakes are eligible.
/// Voting starts at the first period boundary at or after it. Stakes made
/// earlier count from then on.
#[test]
fn voting_waits_for_the_networks_start_height() {
    // Regtest, but with voting starting at 175: periods are 10 blocks, so
    // the first voting period starts at 180 (instead of 140).
    let late: &'static Params = Box::leak(Box::new(Params {
        voting_start_height: 175,
        ..params().clone()
    }));
    assert_eq!(keystead_consensus::stake::first_voting_height(late), 180);
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), late).unwrap()).unwrap();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let home = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    mine_plain(&node, 110, home);
    wallet.sync(&source).unwrap();
    // Three stakes, staked early: they mature long before the start.
    for _ in 0..3 {
        let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        wallet.send_staking(&stake, &source).unwrap();
    }
    mine_plain(&node, 1, lock_of(&key(9)));
    assert_eq!(lock(&node.chain).stakes().unwrap().len(), 3);

    // Up to 179, blocks need no votes: these vote-less blocks are accepted
    // although three eligible stakes exist (on plain regtest, voting would
    // be on from 140).
    mine_plain(&node, 179 - 111, lock_of(&key(9)));
    {
        let chain = lock(&node.chain);
        assert_eq!(chain.height(), 179);
        assert!(!chain.voting_in_force(&chain.tip_hash()).unwrap());
        assert_eq!(chain.staking_rate().unwrap().0, 0);
    }

    // Block 180 opens the first voting period: it is voted on.
    mine_plain(&node, 1, lock_of(&key(9)));
    {
        let chain = lock(&node.chain);
        assert_eq!(chain.height(), 180);
        assert!(chain.voting_in_force(&chain.tip_hash()).unwrap());
    }
    // So its child needs votes: none can be built on time without them...
    {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        assert!(matches!(
            build_template(
                &chain,
                &mempool,
                lock_of(&key(9)),
                chain.entry(&chain.tip_hash()).unwrap().header.time + 60,
                &[]
            ),
            Err(TemplateError::WaitingForVotes { have: 0, need: 3 })
        ));
    }
    // ...and with the stakes' votes it is accepted, and pays them.
    wallet.sync(&source).unwrap();
    assert_eq!(cast(&node, &wallet, true), 3);
    let voted = mine_next(&node, lock_of(&key(9)));
    assert_eq!(voted.votes.len(), 3);
    assert!(rewards_paid(&voted) > 0);
}

/// ADR 0042: mainnet's start, 20,160, on a regtest chain with mainnet's
/// staking numbers (epochs of 1,440, voter periods of 144, a stake age of
/// 1,440, at least 16 stakes) and mainnet's halving. Mining alone up to
/// 20,160, with every block's staking budget going to the Staking Reserve
/// and none of it to miners; stakes made during the window count from
/// 20,160 if they are 1,440 blocks old by then (confirmed by 18,720), and
/// one confirmed at 18,721 doesn't;
/// from 20,160 blocks are voted on and the voters paid.
///
/// (Service nodes and finality checkpoints don't exist yet, ADR 0018 and
/// Open Decision #8: ordinary stakes are made during the window.)
#[test]
fn voting_starts_at_20160_with_mainnet_staking_numbers() {
    let mainnet = Network::Mainnet.params();
    let shaped: &'static Params = Box::leak(Box::new(Params {
        epoch_length: mainnet.epoch_length,
        voter_period: mainnet.voter_period,
        stake_age: mainnet.stake_age,
        unbonding_delay: mainnet.unbonding_delay,
        min_voting_stakes: mainnet.min_voting_stakes,
        voting_start_height: mainnet.voting_start_height,
        halving_interval: mainnet.halving_interval,
        // Regtest mines faster than the clock: twenty thousand blocks run
        // hours ahead of it.
        max_future_secs: 40 * 24 * 60 * 60,
        ..params().clone()
    }));
    let start = keystead_consensus::stake::first_voting_height(shaped);
    assert_eq!(start, 20_160);
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), shaped).unwrap()).unwrap();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let home = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    let finder = lock_of(&key(9));
    let mine_to = |height: u64, to: LockHash| {
        let now = lock(&node.chain).height();
        mine_plain(&node, height - now, to);
    };

    // Coins to stake, then 18 stakes early in the window (two more than
    // the 16 that switch voting on).
    mine_to(300, home);
    wallet.sync(&source).unwrap();
    for _ in 0..18 {
        let stake = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        wallet.send_staking(&stake, &source).unwrap();
    }
    mine_to(301, finder);
    assert_eq!(lock(&node.chain).stakes().unwrap().len(), 18);
    // At the edge of the stake age (1,440): one confirmed in block 18,720
    // counts from 20,160; one confirmed in 18,721 doesn't.
    mine_to(18_719, finder);
    wallet.sync(&source).unwrap();
    let just_in = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    wallet.send_staking(&just_in, &source).unwrap();
    mine_to(18_720, finder);
    wallet.sync(&source).unwrap();
    let just_late = wallet.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    wallet.send_staking(&just_late, &source).unwrap();
    mine_to(18_721, finder);
    {
        let chain = lock(&node.chain);
        let mut heights: Vec<u64> = chain.stakes().unwrap().iter().map(|s| s.height).collect();
        heights.sort_unstable();
        assert_eq!(heights.len(), 20);
        assert_eq!(&heights[18..], &[18_720, 18_721]);
    }

    // Mining alone up to 20,159: no votes needed or paid, no staking rate,
    // and every block's staking budget in the reserve.
    mine_to(start - 1, finder);
    {
        let chain = lock(&node.chain);
        let tip = chain.tip_hash();
        assert!(!chain.voting_in_force(&tip).unwrap());
        assert!(chain.voters_for(&tip).unwrap().is_empty());
        assert_eq!(chain.staking_rate().unwrap().0, 0);
        let budget: u64 = (1..start)
            .map(|h| {
                keystead_consensus::subsidy::subsidy_parts(h, shaped)
                    .staking
                    .units()
            })
            .sum();
        assert_eq!(chain.totals().reserved.units(), budget);
        // And miners were paid their 70% share, nothing more (the stakes'
        // fees move coins, they mint none).
        let pow: u64 = (1..start)
            .map(|h| {
                keystead_consensus::subsidy::subsidy_parts(h, shaped)
                    .pow
                    .units()
            })
            .sum();
        assert_eq!(chain.totals().minted.units(), pow);
    }

    // 20,160 opens the first voting period: in force, with the 19 stakes
    // old enough (not the one confirmed at 18,721). Block 20,160 itself
    // carries no votes (its parent's period had none) and pays no staking
    // reward: its budget too goes to the reserve.
    mine_to(start, finder);
    {
        let chain = lock(&node.chain);
        let tip = chain.tip_hash();
        assert_eq!(chain.height(), start);
        assert!(chain.voting_in_force(&tip).unwrap());
        let voters = chain.voters_for(&tip).unwrap();
        assert_eq!(voters.len(), 19);
        assert_eq!(voters.total().units(), 190 * COIN);
        assert!(chain.staking_rate().unwrap().0 > 0);
        let parts = |h| keystead_consensus::subsidy::subsidy_parts(h, shaped);
        let budget: u64 = (1..=start).map(|h| parts(h).staking.units()).sum();
        assert_eq!(chain.totals().reserved.units(), budget);
    }
    // Its child (20,161) can't be built without votes...
    {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        assert!(matches!(
            build_template(&chain, &mempool, finder, unix_now(), &[]),
            Err(TemplateError::WaitingForVotes { .. })
        ));
    }
    // ...and with the stakes' votes it is accepted and pays them.
    wallet.sync(&source).unwrap();
    assert!(cast(&node, &wallet, true) >= 3);
    let reserve_before = lock(&node.chain).totals().reserved;
    let voted = mine_next(&node, finder);
    assert_eq!(lock(&node.chain).height(), start + 1);
    assert!(voted.votes.len() >= 3);
    assert!(rewards_paid(&voted) > 0);
    // Now the budget is paid out: the reserve grows by less than a block's
    // budget (if at all).
    let budget = keystead_consensus::subsidy::subsidy_parts(start + 1, shaped).staking;
    let grown = lock(&node.chain).totals().reserved.units() - reserve_before.units();
    assert!(grown < budget.units(), "{grown} of {}", budget.units());
}

/// ADR 0070: a block stamped `cap_escape_secs` or more after its parent
/// adds no work in every period (multi-algo §7), so the template stamps a
/// late block just under the escape, before voting can start and after,
/// and it keeps its work.
#[test]
fn late_blocks_are_stamped_under_the_escape_and_keep_their_work() {
    let late: &'static Params = Box::leak(Box::new(Params {
        voting_start_height: 175,
        ..params().clone()
    }));
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), late).unwrap()).unwrap();
    let finder = lock_of(&key(9));
    let work_of_next = |at: u64| {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
            let mut block = build_template(&chain, &mempool, finder, tip_time + at, &[]).unwrap();
            mine(&mut block.header, late).unwrap();
            (block, tip_time)
        };
        let (block, tip_time) = block;
        let before = {
            let chain = lock(&node.chain);
            chain.entry(&chain.tip_hash()).unwrap().chain_work
        };
        node.submit_block(&block, None).unwrap();
        let chain = lock(&node.chain);
        let entry = chain.entry(&block.id()).unwrap();
        (
            entry.chain_work - before,
            block.header.time - tip_time,
            block.header.bits,
        )
    };
    mine_plain(&node, 178, finder);
    // Parent 178: its period can't have voters. An hour late on the clock,
    // stamped just under the escape: full work.
    let (added, gap, _bits) = work_of_next(3_600);
    assert_eq!(gap, late.cap_escape_secs - 1);
    assert!(added > primitive_types::U512::zero());
    // Up to 180, then parent 180: voting possible but not in force (no
    // stakes). The same.
    mine_plain(&node, 1, finder);
    assert_eq!(lock(&node.chain).height(), 180);
    let (added, gap, _bits) = work_of_next(STALL_SECS);
    assert_eq!(gap, late.cap_escape_secs - 1);
    assert!(added > primitive_types::U512::zero());
}

/// ADR 0070 addendum 2: after a stall (the tip over [`STALL_SECS`] old) the
/// block is stamped at real time, so the chain's clock catches up in one
/// block instead of 599 s a block. It adds no work, yet becomes the tip on
/// length, and the next block, on time, adds work again.
#[test]
fn after_a_stall_the_block_is_stamped_at_real_time() {
    let node = Node::new(Chain::open(Box::new(MemoryStore::default()), params()).unwrap()).unwrap();
    let finder = lock_of(&key(9));
    mine_plain(&node, 20, finder);
    let next = |now: u64| {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let mut block = build_template(&chain, &mempool, finder, now, &[]).unwrap();
            mine(&mut block.header, params()).unwrap();
            block
        };
        let before = {
            let chain = lock(&node.chain);
            chain.entry(&chain.tip_hash()).unwrap().chain_work
        };
        node.submit_block(&block, None).unwrap();
        let chain = lock(&node.chain);
        assert_eq!(chain.tip_hash(), block.id(), "the block becomes the tip");
        (
            chain.entry(&block.id()).unwrap().chain_work - before,
            block.header.time,
        )
    };
    let tip_time = {
        let chain = lock(&node.chain);
        chain.entry(&chain.tip_hash()).unwrap().header.time
    };
    // Quiet for just over the stall limit (no further: blocks may not be
    // stamped far past the node's own clock).
    let now = tip_time + STALL_SECS + 1;
    let (added, time) = next(now);
    assert_eq!(time, now);
    assert_eq!(added, primitive_types::U512::zero());
    // The next one is on time and adds work.
    let (added, time) = next(now + 60);
    assert_eq!(time, now + 60);
    assert!(added > primitive_types::U512::zero());
}

/// header-v4 §5: every block's served `Votes` reply proves its votes and
/// stake changes against its header, and a block that cancels its parent
/// says so.
#[test]
fn served_votes_prove_each_blocks_votes_and_stake_changes() {
    use keystead_consensus::block::tail_matches_header;
    let (node, _dir, wallet) = voting_world();
    mine_voted(&node, &wallet, lock_of(&key(9)));
    cast(&node, &wallet, false);
    let cancelling = mine_next(&node, lock_of(&key(9))).id();
    let chain = lock(&node.chain);
    for height in 0..=chain.height() {
        let hash = chain.hash_at(height).unwrap();
        let block = chain.block(&hash).unwrap().unwrap();
        let reply = chain.votes_reply(&hash).unwrap().unwrap();
        assert_eq!(reply.votes, block.votes);
        assert_eq!(reply.tail.changes, block.stake_changes());
        assert!(tail_matches_header(
            &block.header,
            &reply.votes,
            &reply.tail
        ));
        assert_eq!(
            reply.parent_cancelled,
            hash == cancelling,
            "height {height}"
        );
    }
    // Block 111 created the three stakes; its reply lists them.
    let created = chain
        .votes_reply(&chain.hash_at(111).unwrap())
        .unwrap()
        .unwrap()
        .tail
        .changes
        .created;
    assert_eq!(created.len(), 3);
    // An abandoned or unknown block has none.
    assert!(chain
        .votes_reply(&Hash256::sha256(b"none"))
        .unwrap()
        .is_none());
}

/// header-v4 §5: a period's `StakeDiff` holds exactly the transactions its
/// window's stake-change leaves point to, cancelled blocks included, in
/// ascending (height, index), each proven in its block.
#[test]
fn stake_diff_pages_hold_the_windows_stake_transactions() {
    use keystead_consensus::block::merkle_root_from_branch;
    let (node, _dir, mut wallet) = voting_world();
    let source = NodeSource(node.clone());
    let start = FIRST_VOTED_BLOCK + params().voter_period; // 150
    while lock(&node.chain).height() < start - 2 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    // An unstake in 149, which 150 then cancels.
    wallet.sync(&source).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = wallet.prepare_unstake(&leaving.outpoint).unwrap();
    wallet.send_staking(&unstake, &source).unwrap();
    mine_voted(&node, &wallet, lock_of(&key(9)));
    cast(&node, &wallet, false);
    mine_next(&node, lock_of(&key(9)));

    let chain = lock(&node.chain);
    let check = |period_start: u64| {
        let hash = chain.hash_at(period_start).unwrap();
        let page = chain.stake_diff_page(&hash, 0).unwrap().unwrap();
        assert!(page.last);
        assert!(chain.stake_diff_page(&hash, 1).unwrap().is_none());
        // What the window's leaves name, block by block.
        let mut named = Vec::new();
        for height in period_start - params().voter_period..period_start {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            let changes = block.stake_changes();
            for (index, tx) in block.txs.iter().enumerate() {
                let txid = tx.txid();
                let spends = tx.inputs.iter().any(|i| changes.spent.contains(&i.prevout));
                let creates = changes.created.iter().any(|o| o.txid == txid);
                if spends || creates {
                    named.push((height, index as u32, txid));
                }
            }
        }
        let served: Vec<(u64, u32, Hash256)> = page
            .entries
            .iter()
            .map(|e| (e.height, e.index, e.tx.txid()))
            .collect();
        assert_eq!(served, named, "period starting at {period_start}");
        for entry in &page.entries {
            let block = chain
                .block(&chain.hash_at(entry.height).unwrap())
                .unwrap()
                .unwrap();
            let (_, leaves) = block.tx_branch(entry.index as usize).unwrap();
            assert_eq!(
                merkle_root_from_branch(
                    &entry.tx.wtxid(),
                    entry.index as usize,
                    leaves as usize,
                    &entry.branch
                ),
                Some(block.header.merkle_root)
            );
        }
        page.entries.len()
    };
    // 120's window (110..119) holds the three stakings in 111.
    assert_eq!(check(120), 3);
    // 150's window holds 149's unstake, though 150 cancelled it.
    assert!(chain
        .body_voided(&chain.hash_at(start - 1).unwrap())
        .unwrap());
    assert_eq!(check(start), 1);
    // Only a period's first block has pages.
    assert!(chain
        .stake_diff_page(&chain.hash_at(start - 1).unwrap(), 0)
        .unwrap()
        .is_none());
}

/// header-v4 §5: a recent period's `StakeSet` rebuilds its root exactly,
/// the empty root is one empty page, and a period that has left
/// `light_max_reorg` is no longer served.
#[test]
fn stake_sets_rebuild_their_root_and_are_dropped_when_old() {
    use keystead_consensus::stake_root::StakeRoot;
    let (node, _dir, _wallet) = voting_world();
    let chain = lock(&node.chain);
    let served = |height: u64| {
        let root = chain.stake_root_at(height).unwrap().unwrap();
        chain
            .stake_set_page(&root.hash(), 0)
            .unwrap()
            .map(|page| (root, page))
    };
    // At 140, 130 and 140 are recent (light_max_reorg 10 on regtest).
    for height in [130, 140] {
        let (root, page) = served(height).unwrap();
        assert!(page.last);
        assert_eq!(
            StakeRoot::compute(&page.drawn, &page.rest, root.active, root.extras()),
            Some(root)
        );
        assert!(page.drawn.windows(2).all(|w| w[0].outpoint < w[1].outpoint));
    }
    // 120's root (the three stakes, still too young) is not, and its pages
    // are gone from the store, while its StakeDiff stays.
    let young = chain.stake_root_at(120).unwrap().unwrap();
    assert_eq!((young.count, young.rest_count), (0, 3));
    assert!(served(120).is_none());
    let counts = |height: u64| {
        chain
            .served_page_counts(&chain.hash_at(height).unwrap())
            .unwrap()
    };
    assert_eq!((counts(120).diff, counts(120).set), (1, 0));
    let stored = |height: u64| {
        chain
            .stored_stake_set_page(&chain.hash_at(height).unwrap(), 0)
            .unwrap()
    };
    assert!(stored(120).is_none());
    assert!(stored(130).is_some());
    assert_eq!((counts(130).diff, counts(130).set), (1, 1));
    assert!(chain
        .stake_diff_page(&chain.hash_at(120).unwrap(), 0)
        .unwrap()
        .is_some());
    // A block that doesn't open a period has none.
    assert_eq!(counts(131).diff + counts(131).set, 0);
    // The empty root: one page, empty, the last.
    let empty = chain
        .stake_set_page(&StakeRoot::empty().hash(), 0)
        .unwrap()
        .unwrap();
    assert!(empty.last && empty.drawn.is_empty() && empty.rest.is_empty());
    assert!(chain
        .stake_set_page(&StakeRoot::empty().hash(), 1)
        .unwrap()
        .is_none());
}

/// header-v4 §8's measurements for what a node serves light clients, on a
/// regtest run: a window spammed with stakings, then periods of churn.
/// Prints the sizes; run by hand with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_light_client_serving_sizes() {
    use keystead_node::message::Message;
    let node = new_node();
    let source = NodeSource(node.clone());
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    let home = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    mine_plain(&node, 400, home);
    wallet.sync(&source).unwrap();
    // The spammed window: as many stakings as the wallet's coins allow.
    let mut staked = 0;
    while let Ok(stake) = wallet.prepare_stake(Amount::from_units(10 * COIN)) {
        if wallet.send_staking(&stake, &source).is_err() || staked == 80 {
            break;
        }
        staked += 1;
    }
    mine_plain(&node, 1, lock_of(&key(9)));
    eprintln!("staked {staked} in one window");
    // Until the stakes are old enough to vote, then churn: two unstakes a
    // period.
    let vp = params().voter_period;
    while lock(&node.chain).height() < 440 {
        mine_voted(&node, &wallet, lock_of(&key(9)));
    }
    for _ in 0..4 {
        wallet.sync(&source).unwrap();
        // Collected first: the chain lock must not be held while sending.
        let leaving: Vec<Stake> = lock(&node.chain)
            .stakes()
            .unwrap()
            .into_iter()
            .take(2)
            .collect();
        for stake in &leaving {
            if let Ok(unstake) = wallet.prepare_unstake(&stake.outpoint) {
                let _ = wallet.send_staking(&unstake, &source);
            }
        }
        for _ in 0..vp {
            mine_voted(&node, &wallet, lock_of(&key(9)));
        }
    }

    let chain = lock(&node.chain);
    let mut votes = Vec::new();
    let mut leaves = Vec::new();
    let mut filters = Vec::new();
    for h in 1..=chain.height() {
        let hash = chain.hash_at(h).unwrap();
        let r = chain.votes_reply(&hash).unwrap().unwrap();
        // The stake-change leaf's preimage on its own (header-v4 §1).
        leaves.push(keystead_common::Encode::to_bytes(&r.tail.changes).len());
        votes.push(
            Message::Votes {
                block: hash,
                votes: r.votes,
                tail: r.tail,
                parent_cancelled: r.parent_cancelled,
            }
            .payload_len(),
        );
        let block = chain.block(&hash).unwrap().unwrap();
        filters.push(
            keystead_common::Encode::to_bytes(&keystead_consensus::filter::BlockFilter::for_block(
                &block,
            ))
            .len(),
        );
    }
    let avg = |v: &[usize]| v.iter().sum::<usize>() / v.len();
    eprintln!(
        "Votes reply: avg {} B, max {} B over {} blocks",
        avg(&votes),
        votes.iter().max().unwrap(),
        votes.len()
    );
    eprintln!(
        "stake-change leaf preimage: avg {} B, max {} B",
        avg(&leaves),
        leaves.iter().max().unwrap()
    );
    // What a light client takes per block it doesn't download: the header,
    // the block's filter and its Votes reply (one block's worth of each).
    let header =
        keystead_common::Encode::to_bytes(&chain.block(&chain.tip_hash()).unwrap().unwrap().header)
            .len();
    eprintln!(
        "per block: header {header} B + filter avg {} B + Votes avg {} B = {} B",
        avg(&filters),
        avg(&votes),
        header + avg(&filters) + avg(&votes)
    );
    for start in (vp..=chain.height()).step_by(vp as usize) {
        let hash = chain.hash_at(start).unwrap();
        let page = chain.stake_diff_page(&hash, 0).unwrap().unwrap();
        if page.entries.is_empty() {
            continue;
        }
        let bytes = Message::StakeDiff {
            period_start: hash,
            page: 0,
            last: page.last,
            ffg: page.ffg,
            entries: page.entries.clone(),
        }
        .payload_len();
        eprintln!(
            "StakeDiff at {start}: {} entries, {bytes} B ({} B per entry)",
            page.entries.len(),
            bytes / page.entries.len()
        );
    }
    let root = chain.stake_root_at(chain.height()).unwrap().unwrap();
    // Bootstrap: the stake set's index, then every page of the set behind
    // the newest root.
    let index = chain.stake_set_index(&root.hash()).unwrap().unwrap();
    let mut bytes = Message::StakeSetIndex {
        root: root.hash(),
        index: Some(Box::new(index)),
    }
    .payload_len();
    let (mut stakes, mut pages) = (0, 0);
    for page in 0.. {
        let set = chain.stake_set_page(&root.hash(), page).unwrap().unwrap();
        bytes += Message::StakeSet {
            root: root.hash(),
            page,
            last: set.last,
            drawn: set.drawn.clone(),
            rest: set.rest.clone(),
            registry: set.registry.clone(),
            finality: Box::new(set.finality.clone()),
        }
        .payload_len();
        stakes += set.drawn.len() + set.rest.len();
        pages += 1;
        if set.last {
            break;
        }
    }
    eprintln!(
        "StakeSet bootstrap: {stakes} stakes in {pages} pages, {bytes} B ({} B per stake)",
        bytes / stakes.max(1)
    );
    // Memory: the client holds each kept period's stakes in memory while it
    // derives (two periods' states at most at once).
    eprintln!(
        "held stake set: {} B per stake in memory, {} B for this set",
        std::mem::size_of::<Stake>(),
        std::mem::size_of::<Stake>() * stakes
    );
}
