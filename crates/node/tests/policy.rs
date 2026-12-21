//! Policies (ADR 0050): a coin locked to an inheritance policy is relayed
//! and mined; the heir's branch is refused, by relay and in a block, until
//! the coin is old enough; reserved witness versions are valid in a block
//! but never relayed.

mod common;

use common::*;
use keystead_common::{Amount, Hash256};
use keystead_consensus::filter::filter_root;
use keystead_consensus::pow::mine;
use keystead_consensus::{
    Block, LockHash, OutPoint, Policy, SpendCondition, SpendPath, Tx, TxError, TxIn, TxOut,
    Witness, TX_VERSION_EXTENSIONS,
};
use keystead_node::chain::{Accepted, Chain};
use keystead_node::mempool::{Mempool, MempoolError};
use keystead_node::node::{lock, unix_now, Node};
use keystead_wallet_core::{inheritance_policy, sign_policy_input};

const FEE: u64 = 400_000;
const WAIT: u32 = 5;

/// The next block, with `extra` added by hand (as a miner with other
/// policy would), its roots recomputed, mined. `extra` pays no fee.
fn block_with(chain: &Chain, extra: Vec<Tx>) -> Block {
    let mut block = next_block(chain, &Mempool::default(), lock_of(&key(1)));
    block.txs.extend(extra);
    block.header.merkle_root = block.compute_merkle_root();
    block.header.filter_root = filter_root(&block, &chain.tip_filter_root());
    mine(&mut block.header, params()).unwrap();
    block
}

/// Owner key 1, heir key 2, after `WAIT` blocks.
fn will() -> Policy {
    inheritance_policy(condition(&key(1)), condition(&key(2)), WAIT).unwrap()
}

/// Mines a matured coin of key 1's, then a block moving it to `lock`
/// through relay. Returns the new coin and the height it was made at.
fn coin_at(chain: &mut Chain, lock: LockHash) -> (OutPoint, u64) {
    let blocks = mine_blocks(chain, 101, lock_of(&key(1)));
    let owner = key(1);
    let tx = spend(
        chain,
        finder_coin(&blocks[0]),
        &condition(&owner),
        &[&owner],
        lock,
        FEE,
    );
    let mut mempool = Mempool::default();
    let txid = mempool.accept(tx, chain).unwrap();
    let block = next_block(chain, &mempool, lock_of(&owner));
    chain.accept_block(&block, unix_now()).unwrap();
    (OutPoint { txid, vout: 0 }, chain.height())
}

/// A version 3 transaction moving `coin` to `to` through `branch`, signed.
fn spend_branch(chain: &Chain, coin: OutPoint, branch: usize, to: LockHash, fee: u64) -> Tx {
    let policy = will();
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    let signer = key(branch as u8 + 1);
    let mut tx = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness::direct(SpendCondition::single([2; 33]), vec![]),
        }],
        outputs: vec![TxOut::pay(
            Amount::from_units(spent.amount.units() - fee),
            to,
        )],
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_policy_input(&mut tx, 0, &spent, &policy, branch, &[&signer], params()).unwrap();
    tx
}

#[test]
fn the_owner_spends_at_once_and_the_heir_only_after_the_wait() {
    let mut chain = new_chain();
    let (coin, made) = coin_at(&mut chain, will().lock_hash());
    let heir = key(2);
    // The owner's spend relays at once (not mined: kept for the heir's test).
    let owners = spend_branch(&chain, coin, 0, lock_of(&key(1)), FEE);
    assert!(Mempool::default().accept(owners, &chain).is_ok());
    // The heir's, while the next block would be too soon: refused by relay
    // and in a block.
    while chain.height() + 1 < made + u64::from(WAIT) {
        let early = spend_branch(&chain, coin, 1, lock_of(&heir), FEE);
        assert!(matches!(
            Mempool::default().accept(early.clone(), &chain),
            Err(MempoolError::Invalid(TxError::TooSoon(0)))
        ));
        let zero_fee = spend_branch(&chain, coin, 1, lock_of(&heir), 0);
        assert!(chain
            .accept_block(&block_with(&chain, vec![zero_fee]), unix_now())
            .is_err());
        mine_blocks(&mut chain, 1, lock_of(&key(1)));
    }
    // On time: relayed and mined.
    let theirs = spend_branch(&chain, coin, 1, lock_of(&heir), FEE);
    let mut mempool = Mempool::default();
    let txid = mempool.accept(theirs, &chain).unwrap();
    let block = next_block(&chain, &mempool, lock_of(&key(1)));
    assert_eq!(block.txs.len(), 2);
    chain.accept_block(&block, unix_now()).unwrap();
    assert!(chain.utxo(&coin).unwrap().is_none());
    assert!(chain.utxo(&OutPoint { txid, vout: 0 }).unwrap().is_some());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn a_reserved_witness_version_is_valid_in_a_block_but_never_relayed() {
    let mut chain = new_chain();
    let body = b"a later rule's".to_vec();
    let lock = LockHash(Hash256::tagged("KSTD/lock/v9", &body).0);
    let (coin, _) = coin_at(&mut chain, lock);
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    let take = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness {
                condition: SpendCondition {
                    threshold: 0,
                    pubkeys: Vec::new(),
                },
                sigs: Vec::new(),
                path: SpendPath::Reserved {
                    version: 9,
                    program: body,
                    data: vec![b"a later rule's proof".to_vec()],
                },
            },
        }],
        outputs: vec![TxOut::pay(spent.amount, lock_of(&key(7)))],
        lock_time: 0,
        extensions: Vec::new(),
    };
    assert!(matches!(
        Mempool::default().accept(take.clone(), &chain),
        Err(MempoolError::NonStandard(_))
    ));
    chain
        .accept_block(&block_with(&chain, vec![take]), unix_now())
        .unwrap();
    assert!(chain.utxo(&coin).unwrap().is_none());
    assert_eq!(balance(&chain, &lock_of(&key(7))), spent.amount.units());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

/// Hash-locked coins (ADR 0088), live on regtest from genesis: the claim
/// with the secret relays and is mined; a wrong secret is refused; and the
/// old anyone-can-spend reading of version 2 is now invalid in a block.
#[test]
fn a_hash_locked_coin_is_claimed_through_relay_with_its_secret() {
    use keystead_consensus::hashlock::HashLock;
    let mut chain = new_chain();
    let secret = [9u8; 32];
    let swap = HashLock {
        hash: Hash256::sha256(&secret).0,
        claim: condition(&key(3)),
        refund_after: WAIT,
        refund: condition(&key(1)),
    };
    let (coin, _) = coin_at(&mut chain, swap.lock_hash());
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    let claim = |secret: [u8; 32]| {
        let mut tx = Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: vec![TxIn {
                prevout: coin,
                witness: Witness::direct(SpendCondition::single([2; 33]), vec![]),
            }],
            outputs: vec![TxOut::pay(
                Amount::from_units(spent.amount.units() - FEE),
                lock_of(&key(3)),
            )],
            lock_time: 0,
            extensions: Vec::new(),
        };
        keystead_wallet_core::sign_hashlock_input(
            &mut tx,
            0,
            &spent,
            &swap,
            Some(secret),
            &[&key(3)],
            params(),
        )
        .unwrap();
        tx
    };
    // The wallet won't sign a wrong secret; put one in by hand.
    let mut wrong = claim(secret);
    if let SpendPath::Reserved { data, .. } = &mut wrong.inputs[0].witness.path {
        data[1] = vec![8; 32];
    }
    assert!(matches!(
        Mempool::default().accept(wrong, &chain),
        Err(MempoolError::Invalid(TxError::WrongSecret(0)))
    ));
    // Version 2 with no proof: anyone's before the rule, invalid after.
    let mut bare = claim(secret);
    if let SpendPath::Reserved { data, .. } = &mut bare.inputs[0].witness.path {
        data.clear();
    }
    assert!(chain
        .accept_block(&block_with(&chain, vec![bare]), unix_now())
        .is_err());
    let mut mempool = Mempool::default();
    let txid = mempool.accept(claim(secret), &chain).unwrap();
    let block = next_block(&chain, &mempool, lock_of(&key(1)));
    assert_eq!(block.txs.len(), 2);
    chain.accept_block(&block, unix_now()).unwrap();
    assert!(chain.utxo(&coin).unwrap().is_none());
    assert!(chain.utxo(&OutPoint { txid, vout: 0 }).unwrap().is_some());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

/// A reorganisation that takes away the block making a policy coin and the
/// one spending it: the coin set is as before, and both transactions are
/// still valid on the new chain.
#[test]
fn a_reorganisation_takes_policy_coins_away_cleanly() {
    let mut chain = new_chain();
    let mut other = new_chain();
    let owner = key(1);
    // A shared start, then on `chain` the policy coin and the owner's spend.
    let shared = mine_blocks(&mut chain, 101, lock_of(&owner));
    for block in &shared {
        other.accept_block(block, unix_now()).unwrap();
    }
    let make = spend(
        &chain,
        finder_coin(&shared[0]),
        &condition(&owner),
        &[&owner],
        will().lock_hash(),
        FEE,
    );
    let mut mempool = Mempool::default();
    let made = mempool.accept(make, &chain).unwrap();
    chain
        .accept_block(&next_block(&chain, &mempool, lock_of(&owner)), unix_now())
        .unwrap();
    let coin = OutPoint {
        txid: made,
        vout: 0,
    };
    let owners = spend_branch(&chain, coin, 0, lock_of(&owner), FEE);
    let mut mempool = Mempool::default();
    let txid = mempool.accept(owners.clone(), &chain).unwrap();
    chain
        .accept_block(&next_block(&chain, &mempool, lock_of(&owner)), unix_now())
        .unwrap();
    assert!(chain.utxo(&coin).unwrap().is_none());
    // A longer branch from the shared start, without them.
    let longer = mine_blocks(&mut other, 3, lock_of(&key(5)));
    let mut mempool = Mempool::default();
    for block in &longer {
        if let Accepted::NewTip {
            connected,
            disconnected,
        } = chain.accept_block(block, unix_now()).unwrap()
        {
            mempool.chain_changed(&connected, &disconnected, &chain);
        }
    }
    assert_eq!(chain.tip_hash(), other.tip_hash());
    // The policy coin's maker comes back; the owner's spend can't yet (the
    // mempool takes spends of confirmed coins only).
    assert!(mempool.contains(&made) && !mempool.contains(&txid));
    assert!(chain.utxo(&coin).unwrap().is_none());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
    // Mined again on the new chain; the owner's signed spend is still good.
    chain
        .accept_block(&next_block(&chain, &mempool, lock_of(&owner)), unix_now())
        .unwrap();
    assert!(chain.utxo(&coin).unwrap().is_some());
    let mut mempool = Mempool::default();
    assert_eq!(mempool.accept(owners, &chain).unwrap(), txid);
    chain
        .accept_block(&next_block(&chain, &mempool, lock_of(&owner)), unix_now())
        .unwrap();
    assert!(chain.utxo(&OutPoint { txid, vout: 0 }).unwrap().is_some());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

/// The heir's spend waits in the mempool once on time; a reorganisation
/// that mines the policy coin again later makes it too early, and the
/// mempool drops it rather than mine an invalid block.
#[test]
fn a_reorganisation_that_makes_the_heir_too_early_drops_their_spend() {
    let mut chain = new_chain();
    let mut other = new_chain();
    let owner = key(1);
    let shared = mine_blocks(&mut chain, 101, lock_of(&owner));
    for block in &shared {
        other.accept_block(block, unix_now()).unwrap();
    }
    let make = spend(
        &chain,
        finder_coin(&shared[0]),
        &condition(&owner),
        &[&owner],
        will().lock_hash(),
        FEE,
    );
    let made = make.txid();
    let coin = OutPoint {
        txid: made,
        vout: 0,
    };
    // On `chain`: the coin is made at once, then the wait passes.
    let mut mempool = Mempool::default();
    mempool.accept(make.clone(), &chain).unwrap();
    chain
        .accept_block(&next_block(&chain, &mempool, lock_of(&owner)), unix_now())
        .unwrap();
    mine_blocks(&mut chain, WAIT as usize - 1, lock_of(&owner));
    let theirs = spend_branch(&chain, coin, 1, lock_of(&key(2)), FEE);
    let mut mempool = Mempool::default();
    let txid = mempool.accept(theirs, &chain).unwrap();
    // On `other`: empty blocks first, so the coin is made later there, in
    // the block that makes `other` the longer chain.
    mine_blocks(&mut other, WAIT as usize, lock_of(&key(5)));
    let mut later = Mempool::default();
    later.accept(make, &other).unwrap();
    let block = next_block(&other, &later, lock_of(&key(5)));
    other.accept_block(&block, unix_now()).unwrap();
    for block in other_blocks(&other, &shared) {
        if let Accepted::NewTip {
            connected,
            disconnected,
        } = chain.accept_block(&block, unix_now()).unwrap()
        {
            mempool.chain_changed(&connected, &disconnected, &chain);
        }
    }
    assert_eq!(chain.tip_hash(), other.tip_hash());
    assert!(chain.utxo(&coin).unwrap().is_some());
    assert!(!mempool.contains(&txid));
    // The next block leaves it out, and is valid.
    let block = next_block(&chain, &mempool, lock_of(&owner));
    assert_eq!(block.txs.len(), 1);
    chain.accept_block(&block, unix_now()).unwrap();
}

/// The blocks of `chain` after the shared start, in order.
fn other_blocks(chain: &Chain, shared: &[Block]) -> Vec<Block> {
    let start = shared.len() as u64 + 1;
    (start..=chain.height())
        .map(|h| {
            let hash = chain.hash_at(h).unwrap();
            chain.block(&hash).unwrap().unwrap()
        })
        .collect()
}

/// `finality.md` §12d: a transaction creating more new stakes than half a
/// block's BLS checks is never relayed, whatever else it holds. Turned away
/// before its inputs are looked up, so this one needs none that exist.
#[test]
fn a_transaction_with_too_many_new_stakes_is_never_relayed() {
    let chain = new_chain();
    let half = chain.params().ffg.max_bls_per_block / 2;
    let stake = TxOut {
        amount: Amount::from_units(10 * keystead_common::COIN),
        lock: lock_of(&key(1)),
        kind: keystead_consensus::OutputKind::Stake {
            vote_key: [2; 33],
            reward_lock: lock_of(&key(1)),
            ffg_key: [3; 48],
            deposit_sig: [4; 96],
        },
    };
    let tx = |stakes| Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: OutPoint {
                txid: Hash256([9; 32]),
                vout: 0,
            },
            witness: Witness {
                condition: condition(&key(1)),
                sigs: Vec::new(),
                path: SpendPath::Direct,
            },
        }],
        outputs: vec![stake; stakes],
        lock_time: 0,
        extensions: Vec::new(),
    };
    assert!(matches!(
        Mempool::default().accept(tx(half + 1), &chain),
        Err(MempoolError::NonStandard(_))
    ));
    // At the limit, it goes on to the usual checks (here: no such coin).
    assert!(matches!(
        Mempool::default().accept(tx(half), &chain),
        Err(MempoolError::Invalid(TxError::MissingInput(0)))
    ));
}

/// Pentest F-11: the fee and size policy is checked before any signature,
/// so a transaction paying too little costs no signature check: one with a
/// broken signature and no fee is refused for its fee, not its signature
/// (before, every signature was checked first). With the fee paid, the
/// broken signature is still caught.
#[test]
fn the_fee_is_checked_before_any_signature() {
    let mut chain = new_chain();
    let blocks = mine_blocks(&mut chain, 101, lock_of(&key(1)));
    let owner = key(1);
    let coin = finder_coin(&blocks[0]);
    let forge = |fee: u64| {
        let mut tx = spend(
            &chain,
            coin,
            &condition(&owner),
            &[&owner],
            lock_of(&key(2)),
            fee,
        );
        tx.inputs[0].witness.sigs[0].sig[0] ^= 1;
        tx
    };
    let mut mempool = Mempool::default();
    assert!(matches!(
        mempool.accept(forge(0), &chain),
        Err(MempoolError::FeeTooLow { .. })
    ));
    assert!(matches!(
        mempool.accept(forge(FEE), &chain),
        Err(MempoolError::Invalid(TxError::BadSignature(0)))
    ));
    assert!(mempool.is_empty());
}

/// A chain with a matured coin of key 1's, and two signed spends of it
/// paying different keys, so each is a double spend of the other.
fn two_spends() -> (Chain, Tx, Tx) {
    let mut chain = new_chain();
    let blocks = mine_blocks(&mut chain, 101, lock_of(&key(1)));
    let owner = key(1);
    let coin = finder_coin(&blocks[0]);
    let pay = |to: u8| {
        spend(
            &chain,
            coin,
            &condition(&owner),
            &[&owner],
            lock_of(&key(to)),
            FEE,
        )
    };
    let (first, second) = (pay(2), pay(3));
    (chain, first, second)
}

/// ADR 0086 item 15 (pentest F-11): a transaction's signatures are checked
/// with neither the chain's lock nor the mempool's held, and it is still
/// accepted as before.
#[test]
fn signatures_are_checked_without_the_chain_lock() {
    let (chain, tx, _) = two_spends();
    let node = Node::new(chain).unwrap();
    let mut paused = false;
    let txid = node
        .submit_tx_pausing(tx.clone(), None, || {
            assert!(node.chain.try_lock().is_ok(), "the chain lock is held");
            assert!(node.mempool.try_lock().is_ok(), "the mempool lock is held");
            paused = true;
        })
        .unwrap();
    assert!(paused);
    assert_eq!(txid, tx.txid());
    assert!(lock(&node.mempool).contains(&txid));
}

/// ADR 0086 item 15: a coin spent by a block while the signatures are
/// checked is noticed when the inputs are checked again, and the
/// transaction refused, as it would be had it come after the block.
#[test]
fn a_coin_spent_by_a_block_between_the_checks_is_refused() {
    let (chain, tx, other) = two_spends();
    let node = Node::new(chain).unwrap();
    let result = node.submit_tx_pausing(tx, None, || {
        let mut chain = lock(&node.chain);
        let mut mempool = Mempool::default();
        mempool.accept(other.clone(), &chain).unwrap();
        let block = next_block(&chain, &mempool, lock_of(&key(1)));
        chain.accept_block(&block, unix_now()).unwrap();
    });
    assert!(
        matches!(result, Err(MempoolError::Invalid(TxError::MissingInput(0)))),
        "{result:?}"
    );
    assert!(lock(&node.mempool).is_empty());
}

/// ADR 0086 item 15: a coin another waiting transaction took while the
/// signatures were checked is refused as a double spend.
#[test]
fn a_coin_spent_in_the_mempool_between_the_checks_is_refused() {
    let (chain, tx, other) = two_spends();
    let node = Node::new(chain).unwrap();
    let result = node.submit_tx_pausing(tx, None, || {
        node.submit_tx(other.clone(), None).unwrap();
    });
    assert!(matches!(result, Err(MempoolError::Conflict)), "{result:?}");
    assert_eq!(lock(&node.mempool).txids(), vec![other.txid()]);
}

/// ADR 0086 item 15: the three steps give what `accept` gives, a broken
/// signature included; a result worked out on another tip is not used.
#[test]
fn the_checks_in_steps_agree_with_accept() {
    let (mut chain, tx, _) = two_spends();
    let mut forged = tx.clone();
    forged.inputs[0].witness.sigs[0].sig[0] ^= 1;
    let mempool = Mempool::default();
    let checked = mempool.snapshot(&forged, &chain).unwrap().check(&forged);
    assert!(checked.holds(&forged, &chain).unwrap());
    assert!(matches!(
        Mempool::default().accept_checked(forged.clone(), &chain, checked),
        Err(MempoolError::Invalid(TxError::BadSignature(0)))
    ));

    // Checked on one tip, accepted on the next: the stale result isn't
    // taken, the signatures are checked again, and the outcome is accept's.
    let checked = mempool.snapshot(&tx, &chain).unwrap().check(&tx);
    mine_blocks(&mut chain, 1, lock_of(&key(1)));
    assert!(!checked.holds(&tx, &chain).unwrap());
    let mut pool = Mempool::default();
    assert_eq!(
        pool.accept_checked(tx.clone(), &chain, checked).unwrap(),
        tx.txid()
    );
    // A result for one transaction is never taken for another, even one
    // with the same txid and forged signatures (the txid leaves them out).
    assert_eq!(tx.txid(), forged.txid());
    let checked = Mempool::default().snapshot(&tx, &chain).unwrap().check(&tx);
    assert!(!checked.holds(&forged, &chain).unwrap());
}

/// Review of ADR 0086 item 15: a snapshot checked against another
/// transaction than the one it copied the coins for records the
/// transaction actually checked, and the result holds for neither; the
/// outcome is then worked out afresh, as `accept` would.
#[test]
fn a_snapshot_checked_against_another_transaction_is_never_taken() {
    let (chain, tx, _) = two_spends();
    let mut forged = tx.clone();
    forged.inputs[0].witness.sigs[0].sig[0] ^= 1;
    let checked = Mempool::default()
        .snapshot(&tx, &chain)
        .unwrap()
        .check(&forged);
    assert!(!checked.holds(&forged, &chain).unwrap());
    assert!(!checked.holds(&tx, &chain).unwrap());
    assert!(matches!(
        Mempool::default().accept_checked(forged, &chain, checked),
        Err(MempoolError::Invalid(TxError::BadSignature(0)))
    ));
    let checked = Mempool::default().snapshot(&tx, &chain).unwrap();
    let wrong = checked.check(&two_spends().2);
    let mut pool = Mempool::default();
    assert_eq!(
        pool.accept_checked(tx.clone(), &chain, wrong).unwrap(),
        tx.txid()
    );
}
