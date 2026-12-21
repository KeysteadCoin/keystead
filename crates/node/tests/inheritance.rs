//! Inheritance plans in the wallet (ADR 0051), against a real in-process
//! node: setting one up, finding it again from the recovery phrase, the
//! heir's view and claim, "I'm still here", and ending the plan.

mod common;

use std::sync::Arc;

use common::*;
use keystead_common::{address, Encode, Hash256};
use keystead_consensus::block::DigestedHeader;
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::{Block, LockHash, Network, OutputKind, Tx};
use keystead_node::node::{lock, Node};
use keystead_node::source::NodeSource;
use keystead_wallet_core::inheritance::min_wait;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{ChainSource, RecoveryPhrase, SourceError, Wallet, WalletError};
use tempfile::TempDir;

const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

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

fn ready_wallet(password: &str) -> (TempDir, Wallet, RecoveryPhrase) {
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, phrase) =
        Wallet::create(dir.path(), Network::Regtest, password, FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    (dir, wallet, phrase)
}

fn lock_of_address(addr: &str) -> LockHash {
    LockHash(address::decode(params().hrp, addr).unwrap())
}

#[test]
fn a_plan_is_set_up_found_again_claimed_refreshed_and_ended() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let elsewhere = lock_of(&key(9));
    let (_owner_dir, mut owner, phrase) = ready_wallet("owner password");
    let (_heir_dir, mut heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let spendable = owner.balance().unwrap().spendable;
    assert!(owner.plan_status().unwrap().is_none());

    // The heir shares a code; the owner can't name themselves.
    let code = heir.heir_code().unwrap();
    assert_ne!(heir.heir_code().unwrap(), code, "a fresh key each time");
    let own = owner.heir_code().unwrap();
    assert!(matches!(
        owner.prepare_plan(&own, min_wait(params())),
        Err(WalletError::Inheritance(_))
    ));
    // Too short a wait is refused.
    assert!(matches!(
        owner.prepare_plan(&code, min_wait(params()) - 1),
        Err(WalletError::Inheritance(_))
    ));

    // Setting up: every spendable coin moves to the plan, with a note.
    let after = min_wait(params());
    let prepared = owner.prepare_plan(&code, after).unwrap();
    let size = prepared.tx().to_bytes().len() as u64;
    assert_eq!(prepared.fee().units(), size * 2, "the fee is exact");
    // Ordinary coins in: version 2 (a data output needs no more).
    assert_eq!(prepared.tx().version, 2);
    assert!(prepared
        .tx()
        .outputs
        .iter()
        .any(|o| matches!(o.kind, OutputKind::Data(_))));
    assert_eq!(
        prepared.amount().checked_add(prepared.fee()),
        Some(spendable)
    );
    owner.send(prepared, &source).unwrap();
    // Until its start is in a block, the plan takes no money.
    let status = owner.plan_status().unwrap().unwrap();
    assert!(!status.confirmed);
    assert_ne!(owner.receive_address().unwrap(), status.address);
    assert!(owner.prepare_plan(&code, after).is_err(), "one at a time");
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    let status = owner.plan_status().unwrap().unwrap();
    assert!(status.confirmed);
    assert_eq!(owner.receive_address().unwrap(), status.address);
    let made_at = owner.synced_height().unwrap();
    assert_eq!(
        status.covered,
        spendable.checked_sub(fee_of(&owner)).unwrap()
    );
    assert_eq!(status.claimable_from, Some(made_at + u64::from(after)));
    assert!(!status.refresh_due);
    // Plan coins are still the owner's to spend.
    // (A mining reward matured meanwhile, outside the plan until a refresh.)
    assert!(owner.balance().unwrap().spendable >= status.covered);
    assert!(!status.uncovered.is_zero());
    // Rewards still maturing can't be moved in yet, and are said apart.
    assert!(!status.uncovered_later.is_zero());
    assert!(status.staked_outside.is_zero());

    // Restored from the words alone, the wallet finds the plan again.
    let restored_dir = tempfile::tempdir().unwrap();
    let mut restored = Wallet::restore(
        restored_dir.path(),
        Network::Regtest,
        &phrase,
        "restored",
        FAST,
    )
    .unwrap();
    restored.sync(&source).unwrap();
    assert_eq!(restored.plan_status().unwrap(), Some(status.clone()));

    // The heir adds the claim code and sees the coins, not yet theirs.
    heir.sync(&source).unwrap();
    heir.add_claim(&status.claim_code, &source).unwrap();
    assert!(matches!(
        heir.add_claim(&status.claim_code, &source),
        Err(WalletError::Inheritance(_))
    ));
    heir.sync(&source).unwrap();
    let claim = &heir.claims().unwrap()[0];
    assert_eq!(claim.waiting, status.covered);
    assert_eq!(claim.claimable_from, status.claimable_from);
    let balance = heir.balance().unwrap();
    assert_eq!(balance.waiting, status.covered);
    assert!(balance.total.is_zero() && balance.spendable.is_zero());
    assert!(heir.prepare_claim(0).is_err());
    // In the heir's history it is an inheritance, not a payment, and it
    // uses none of the heir's sending limit.
    let entry = &heir.history(1).unwrap()[0];
    assert!(entry.inheritance && entry.fee.is_none());

    // Near the end of the wait the owner is reminded, and "I'm still
    // here" starts the wait over.
    let remind = status.remind_from.unwrap();
    mine_to(&node, (remind - made_at) as usize, elsewhere);
    owner.sync(&source).unwrap();
    assert!(owner.plan_status().unwrap().unwrap().refresh_due);
    let refresh = owner.prepare_plan_refresh().unwrap();
    // Plan coins and a matured reward together: version 3, mixed inputs,
    // and the fee still exact.
    assert_eq!(refresh.tx().version, 3);
    assert_eq!(
        refresh.fee().units(),
        refresh.tx().to_bytes().len() as u64 * 2
    );
    owner.send(refresh, &source).unwrap();
    // While the refresh waits for a block, it isn't asked for again.
    assert!(!owner.plan_status().unwrap().unwrap().refresh_due);
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    let refreshed = owner.plan_status().unwrap().unwrap();
    let refreshed_at = owner.synced_height().unwrap();
    assert!(!refreshed.refresh_due);
    assert_eq!(
        refreshed.claimable_from,
        Some(refreshed_at + u64::from(after))
    );

    // The heir waits out the new wait: one block early, nothing; then the
    // coins are theirs to claim.
    let claimable_from = refreshed.claimable_from.unwrap();
    // The heir's spend goes in the block after their tip.
    let tip = owner.synced_height().unwrap();
    mine_to(&node, (claimable_from - 2 - tip) as usize, elsewhere);
    heir.sync(&source).unwrap();
    assert!(heir.prepare_claim(0).is_err());
    assert!(heir.claims().unwrap()[0].claimable.is_zero());
    mine_to(&node, 1, elsewhere);
    heir.sync(&source).unwrap();
    let claim = heir.claims().unwrap()[0].clone();
    assert_eq!(claim.claimable, refreshed.covered);
    // Claimable, but not the heir's money until claimed: the owner could
    // still take it back.
    let balance = heir.balance().unwrap();
    assert_eq!(balance.claimable, refreshed.covered);
    assert!(balance.spendable.is_zero() && balance.total.is_zero());
    let take = heir.prepare_claim(0).unwrap();
    assert_eq!(take.fee().units(), take.tx().to_bytes().len() as u64 * 2);
    let claim_fee = take.fee();
    heir.send(take, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    heir.sync(&source).unwrap();
    assert!(heir.claims().unwrap()[0].claimable.is_zero());
    assert!(!heir.balance().unwrap().spendable.is_zero());
    // The heir's own claim is theirs, not "the owner moving coins": it
    // shows as money received.
    let claimed = &heir.history(1).unwrap()[0];
    assert!(!claimed.inheritance);
    assert_eq!(
        claimed.received,
        refreshed.covered.checked_sub(claim_fee).unwrap()
    );

    // The owner pays the heir a gift, with change back to the plan: the
    // heir sees the gift, not the owner's coins or fee.
    owner.sync(&source).unwrap();
    let gift = keystead_common::Amount::from_units(100_000_000);
    let to_heir = heir.receive_address().unwrap();
    let pay = owner.prepare_send(&to_heir, gift).unwrap();
    owner.send(pay, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    heir.sync(&source).unwrap();
    let entry = &heir.history(1).unwrap()[0];
    assert_eq!(
        (entry.received, entry.sent, entry.fee),
        (gift, keystead_common::Amount::ZERO, None)
    );

    // The owner's other coins (rewards that matured meanwhile) can still
    // end the plan: ordinary addresses again.
    owner.sync(&source).unwrap();
    let end = owner.prepare_end_plan().unwrap();
    owner.send(end, &source).unwrap();
    assert!(owner.plan_status().unwrap().is_none());
    assert_ne!(owner.receive_address().unwrap(), status.address);
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    assert!(owner.plan_status().unwrap().is_none());
    // A restore sees it ended too.
    restored.sync(&source).unwrap();
    assert!(restored.plan_status().unwrap().is_none());
}

/// While a plan is on, stakes and their rewards are the plan's; an heir's
/// unstake keeps the coins at the plan's address.
#[test]
fn staking_under_a_plan_stays_in_the_plan() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (_heir_dir, mut heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let code = heir.heir_code().unwrap();
    let plan = owner.prepare_plan(&code, min_wait(params())).unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    let status = owner.plan_status().unwrap().unwrap();
    let plan_lock = lock_of_address(&status.address);

    let stake = owner.prepare_stake(owner.min_stake()).unwrap();
    let out = &stake.tx().outputs[0];
    assert_eq!(out.lock, plan_lock);
    assert!(matches!(out.kind, OutputKind::Stake { reward_lock, .. } if reward_lock == plan_lock));
    owner.send_staking(&stake, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    assert_eq!(
        owner.plan_status().unwrap().unwrap().staked,
        owner.min_stake()
    );

    // A plan holding a stake can't end: its rewards would keep coming.
    assert!(matches!(
        owner.prepare_end_plan(),
        Err(WalletError::Inheritance(_))
    ));

    // The heir, once the stake is old enough, unstakes it back to the plan;
    // not before.
    heir.sync(&source).unwrap();
    heir.add_claim(&status.claim_code, &source).unwrap();
    let stake_coin = owner.stakes().unwrap()[0].outpoint;
    assert!(matches!(
        heir.prepare_unstake(&stake_coin),
        Err(WalletError::Inheritance(_))
    ));
    // The owner's stake is no part of the heir's totals.
    assert!(heir.balance().unwrap().staked.is_zero());
    assert!(heir.claims().unwrap()[0].unstakable.is_empty());
    mine_to(&node, min_wait(params()) as usize, lock_of(&key(9)));
    heir.sync(&source).unwrap();
    assert_eq!(heir.claims().unwrap()[0].unstakable, vec![stake_coin]);
    // A stake is never what keeps the owner's reminder on.
    owner.sync(&source).unwrap();
    let owner_view = owner.plan_status().unwrap().unwrap();
    assert!(owner_view.stakes_claimable_from.is_some());
    let unstake = heir.prepare_unstake(&stake_coin).unwrap();
    assert_eq!(unstake.tx().outputs[0].lock, plan_lock);
    let before = heir.balance().unwrap();
    heir.send_staking(&unstake, &source).unwrap();
    // While it waits for a block, the owner's coins are no part of the
    // heir's money, and it is shown as an inheritance, not the heir's own.
    let pending = heir.balance().unwrap();
    assert!(pending.pending_change.is_zero());
    assert_eq!(pending.total, before.total);
    let entry = &heir.history(1).unwrap()[0];
    assert!(entry.inheritance && entry.fee.is_none() && entry.height.is_none());
    assert!(entry.sent.is_zero() && entry.received.is_zero());
    mine_to(&node, 1, lock_of(&key(9)));
    heir.sync(&source).unwrap();
    // A new coin at the plan: the heir's wait starts over.
    let claim = &heir.claims().unwrap()[0];
    assert!(claim.staked.is_zero() && claim.unstakable.is_empty());
    assert!(!claim.waiting.is_zero());
}

/// Adding an inheritance reads the chain without holding the wallet: the
/// blocks the wallet syncs meanwhile are read when the search finishes,
/// and two searches for one code keep it once.
#[test]
fn an_inheritance_is_found_while_the_wallet_keeps_syncing() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (_heir_dir, mut heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), min_wait(params()))
        .unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    let code = owner.plan_status().unwrap().unwrap().claim_code;
    heir.sync(&source).unwrap();

    let mut search = heir.start_claim(&code).unwrap();
    let mut twin = heir.start_claim(&code).unwrap();
    search.search(&source).unwrap();
    // While it looked, the plan was paid twice, and the wallet synced.
    let plan_lock = lock_of_address(&owner.plan_status().unwrap().unwrap().address);
    mine_to(&node, 2, plan_lock);
    heir.sync(&source).unwrap();
    heir.finish_claim(search, &source).unwrap();
    owner.sync(&source).unwrap();
    let status = owner.plan_status().unwrap().unwrap();
    let claim = &heir.claims().unwrap()[0];
    assert_eq!(claim.waiting, status.covered);
    assert_eq!(claim.claimable_from, status.claimable_from);

    // The second search for the same code keeps nothing more.
    twin.search(&source).unwrap();
    assert!(matches!(
        heir.finish_claim(twin, &source),
        Err(WalletError::Inheritance(_))
    ));
    assert_eq!(heir.claims().unwrap().len(), 1);
    assert_eq!(heir.balance().unwrap().waiting, status.covered);
    // A sync afterwards neither counts them twice nor misses any.
    mine_to(&node, 1, plan_lock);
    heir.sync(&source).unwrap();
    owner.sync(&source).unwrap();
    let status = owner.plan_status().unwrap().unwrap();
    assert_eq!(heir.claims().unwrap()[0].waiting, status.covered);
}

/// The search judges whether stakers cancelled its last block by the block
/// on top of it then. If the answer has changed by the finish (that block
/// was replaced), nothing is kept, and the code can be added again.
#[test]
fn a_search_whose_last_block_changed_keeps_nothing() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (_heir_dir, mut heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), min_wait(params()))
        .unwrap();
    owner.send(plan, &source).unwrap();
    // The plan starts in the block before the heir's tip: the search's
    // last block, and a match.
    mine_to(&node, 2, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    let code = owner.plan_status().unwrap().unwrap().claim_code;
    heir.sync(&source).unwrap();
    let last = node.chain.lock().unwrap().height() - 1;
    let started_in = source.block_hash(last).unwrap().unwrap();

    let mut search = heir.start_claim(&code).unwrap();
    search.search(&source).unwrap();
    let changed = Cancels {
        inner: NodeSource(node.clone()),
        block: started_in,
    };
    assert!(matches!(
        heir.finish_claim(search, &changed),
        Err(WalletError::SourceMismatch(_))
    ));
    assert!(heir.claims().unwrap().is_empty());
    assert!(heir.balance().unwrap().waiting.is_zero());
    assert!(heir.history(10).unwrap().iter().all(|e| !e.inheritance));
    heir.add_claim(&code, &source).unwrap();
    assert!(!heir.claims().unwrap()[0].waiting.is_zero());
}

/// A source whose stakers have now cancelled `block`.
struct Cancels {
    inner: NodeSource,
    block: Hash256,
}

impl ChainSource for Cancels {
    fn tip(&self) -> Result<(u64, Hash256), SourceError> {
        self.inner.tip()
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, SourceError> {
        self.inner.block_hash(height)
    }
    fn header(&self, hash: &Hash256) -> Result<Option<DigestedHeader>, SourceError> {
        self.inner.header(hash)
    }
    fn filter(&self, hash: &Hash256) -> Result<Option<BlockFilter>, SourceError> {
        self.inner.filter(hash)
    }
    fn block(&self, hash: &Hash256) -> Result<Option<Block>, SourceError> {
        self.inner.block(hash)
    }
    fn body_voided(&self, hash: &Hash256) -> Result<bool, SourceError> {
        Ok(*hash == self.block || self.inner.body_voided(hash)?)
    }
    fn pending_transactions(&self) -> Result<Vec<Tx>, SourceError> {
        self.inner.pending_transactions()
    }
    fn broadcast(&self, tx: &Tx) -> Result<Hash256, SourceError> {
        self.inner.broadcast(tx)
    }
}

/// Coins left at an ended plan's address are its leftovers and nothing
/// else: the next plan's view doesn't also count them as outside it,
/// before or after they mature.
#[test]
fn an_ended_plans_leftovers_are_counted_once() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let elsewhere = lock_of(&key(9));
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (_heir_dir, heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let after = min_wait(params());
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), after)
        .unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    let first = owner.plan_status().unwrap().unwrap();

    // Rewards found at the plan's address are still maturing when the
    // plan ends, so the end can't move them: they are left over.
    mine_to(&node, 3, lock_of_address(&first.address));
    owner.sync(&source).unwrap();
    let end = owner.prepare_end_plan().unwrap();
    owner.send(end, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    assert!(owner.plan_status().unwrap().is_none());
    let leftovers = owner.plan_leftovers().unwrap();
    assert!(!leftovers.is_zero());
    assert!(leftovers <= owner.balance().unwrap().immature);

    // A second plan: the first one's leftovers are not "outside the plan".
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), after)
        .unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    let second = owner.plan_status().unwrap().unwrap();
    assert_ne!(second.address, first.address);
    assert_eq!(owner.plan_leftovers().unwrap(), leftovers);
    assert_counted_once(&owner);

    // Matured, they are still only leftovers, and moving them clears them.
    mine_to(&node, 100, elsewhere);
    owner.sync(&source).unwrap();
    assert_eq!(owner.plan_leftovers().unwrap(), leftovers);
    assert_counted_once(&owner);
    let moved = owner.prepare_move_leftovers().unwrap();
    owner.send(moved, &source).unwrap();
    mine_to(&node, 1, elsewhere);
    owner.sync(&source).unwrap();
    assert!(owner.plan_leftovers().unwrap().is_zero());
    assert_counted_once(&owner);
}

/// With nothing pending, the plan view's parts and an ended plan's
/// leftovers add up to exactly what the wallet owns.
fn assert_counted_once(wallet: &Wallet) {
    let status = wallet.plan_status().unwrap().unwrap();
    let parts = [
        status.covered,
        status.staked,
        status.uncovered,
        status.uncovered_later,
        status.staked_outside,
        wallet.plan_leftovers().unwrap(),
    ];
    let sum = keystead_common::Amount::checked_sum(parts).unwrap();
    assert_eq!(sum, wallet.balance().unwrap().total);
}

/// A plan whose start never reaches a block starts nothing: the wallet
/// forgets it once the network does, and money keeps going to ordinary
/// addresses.
#[test]
fn a_plan_whose_start_is_dropped_never_takes_money() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (_heir_dir, heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let balance = owner.balance().unwrap();
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), min_wait(params()))
        .unwrap();
    owner
        .send(plan, &Unreachable(NodeSource(node.clone())))
        .unwrap();
    assert!(!owner.plan_status().unwrap().unwrap().confirmed);
    owner.sync(&Unreachable(NodeSource(node.clone()))).unwrap();
    assert!(owner.plan_status().unwrap().is_none());
    assert_eq!(owner.balance().unwrap().total, balance.total);
    let address = owner.receive_address().unwrap();
    assert!(address.starts_with("rkstd1"));
    // A new plan can be set up (the same plan number, another heir key),
    // and this one starts, with its coins counted and spendable.
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), min_wait(params()))
        .unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    let status = owner.plan_status().unwrap().unwrap();
    assert!(status.confirmed);
    assert!(!status.covered.is_zero());
    assert!(owner.balance().unwrap().spendable >= status.covered);
    assert!(owner.prepare_plan_refresh().is_ok());
}

/// The heir's claims live in the safety record. If it is reset, the
/// wallet says so, rather than silently forgetting the inheritance.
#[test]
fn a_reset_safety_record_asks_for_claim_codes_again() {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (_owner_dir, mut owner, _) = ready_wallet("owner password");
    let (heir_dir, mut heir, _) = ready_wallet("heir password");
    let first_address = owner.receive_address().unwrap();
    mine_to(&node, 101, lock_of_address(&first_address));
    owner.sync(&source).unwrap();
    let plan = owner
        .prepare_plan(&heir.heir_code().unwrap(), min_wait(params()))
        .unwrap();
    owner.send(plan, &source).unwrap();
    mine_to(&node, 1, lock_of(&key(9)));
    owner.sync(&source).unwrap();
    let code = owner.plan_status().unwrap().unwrap().claim_code;
    heir.sync(&source).unwrap();
    heir.add_claim(&code, &source).unwrap();
    assert!(!heir.balance().unwrap().waiting.is_zero());
    assert!(!heir.claims_lost().unwrap());
    drop(heir);
    std::fs::remove_file(heir_dir.path().join("safety.json")).unwrap();
    let mut heir = Wallet::open(heir_dir.path(), Network::Regtest, "heir password").unwrap();
    assert!(heir.claims().unwrap().is_empty());
    assert!(heir.claims_lost().unwrap());
    assert!(heir.balance().unwrap().waiting.is_zero());
    heir.add_claim(&code, &source).unwrap();
    assert!(!heir.claims_lost().unwrap());
    assert!(!heir.balance().unwrap().waiting.is_zero());
}

/// Accepts broadcasts and forgets them: the network never sees them.
struct Unreachable(NodeSource);

impl ChainSource for Unreachable {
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
        Ok(tx.txid())
    }
}

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

/// The fee of the plan transaction just confirmed: what left the wallet.
fn fee_of(wallet: &Wallet) -> keystead_common::Amount {
    wallet.history(1).unwrap()[0].fee.unwrap()
}
