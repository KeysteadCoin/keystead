//! The wallet's side of an atomic swap against a real (in-process) node
//! (ADR 0088, 0090): locking KSTD with a recovery note, the other side
//! watching the lock and claiming it, the secret read back from the claim,
//! a refund once the wait is over, a restore from the recovery phrase
//! alone, and a lock registered after the scan had passed it.

mod common;

use std::sync::Arc;

use common::*;
use keystead_common::{address, Amount};
use keystead_consensus::{LockHash, Network, OutputKind};
use keystead_node::node::{lock, Node};
use keystead_node::source::NodeSource;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::safety::{SafetyError, SafetySettings};
use keystead_wallet_core::swap_note::{NoteCoin, SwapNote, SwapRole, NOTE_LEN};
use keystead_wallet_core::{CoinState, RecoveryPhrase, SendOptions, Wallet, WalletError};
use tempfile::TempDir;

const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const COIN: u64 = 100_000_000;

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

/// A wallet with two spendable mining rewards.
fn funded(
    node: &Arc<Node>,
    source: &NodeSource,
    password: &str,
) -> (TempDir, Wallet, RecoveryPhrase) {
    let (dir, mut wallet, phrase) = ready_wallet(password);
    let to = LockHash(address::decode(params().hrp, &wallet.receive_address().unwrap()).unwrap());
    mine_to(node, 101, to);
    wallet.sync(source).unwrap();
    assert_eq!(
        wallet.balance().unwrap().spendable.units(),
        2 * FINDER_SHARE
    );
    (dir, wallet, phrase)
}

fn elsewhere() -> LockHash {
    lock_of(&key(50))
}

#[test]
fn a_swap_lock_is_claimed_and_a_restore_from_the_phrase_finds_it() {
    let node = Node::new(new_chain()).unwrap();
    let source = NodeSource(node.clone());
    let (_alice_dir, mut alice, alice_phrase) = funded(&node, &source, "alice password");
    let (_bob_dir, mut bob, _) = ready_wallet("bob password");
    bob.sync(&source).unwrap();

    // Alice is the maker: she locks KSTD that Bob claims with his swap key
    // once he has the secret.
    let n = alice.next_swap_counter().unwrap();
    assert_eq!(n, 0);
    let note = SwapNote {
        role: SwapRole::Maker,
        their_coin: NoteCoin::Btc,
        their_key: bob.swap_public_key(7).unwrap(),
        hash: alice.swap_hash(n),
        our_timeout: 30,
        their_timeout: 15,
        their_amount: 30_000,
    };
    let amount = Amount::from_units(2 * COIN);
    let prepared = alice
        .prepare_swap_lock(n, &note, amount, &SendOptions::default())
        .unwrap();
    let swap = alice.swap_lock(n, &note).unwrap();
    // A send to a new address: the lock first, a 75-byte note in the one
    // data output.
    assert!(prepared.new_recipient());
    assert_eq!(prepared.recipient(), swap.lock_hash());
    let tx = prepared.tx();
    assert_eq!(tx.outputs[0].lock, swap.lock_hash());
    assert_eq!(tx.outputs[0].amount, amount);
    let data: Vec<_> = tx
        .outputs
        .iter()
        .filter_map(|o| match &o.kind {
            OutputKind::Data(d) => Some(d.as_slice().len()),
            _ => None,
        })
        .collect();
    assert_eq!(data, vec![NOTE_LEN]);
    let fee = prepared.fee();
    let lock_txid = alice.send(prepared, &source).unwrap();
    assert!(lock(&node.mempool).contains(&lock_txid));
    // Counted against Alice's limit like any send.
    assert_eq!(
        alice.left_today().unwrap(),
        SafetySettings::default()
            .daily_limit
            .unwrap()
            .checked_sub(amount.checked_add(fee).unwrap())
    );

    // Bob watches Alice's lock from the next block.
    let lock_height = alice.synced_height().unwrap() + 1;
    bob.watch_swap_lock(swap.lock_hash(), lock_height).unwrap();
    mine_to(&node, 1, elsewhere());
    alice.sync(&source).unwrap();
    bob.sync(&source).unwrap();
    let seen = bob.swap_coins(&swap.lock_hash(), 0).unwrap();
    assert_eq!(seen.len(), 1);
    let coin = &seen[0];
    assert_eq!(coin.outpoint.txid, lock_txid);
    assert_eq!(coin.output.amount, amount);
    assert_eq!((coin.height, coin.confirmations), (lock_height, 1));
    assert!(!coin.coinbase && coin.spend.is_none() && !coin.is_final);
    // Not final while it is the latest block scanned, whatever height is
    // given (as the app's rule: final below `final_height`, once scanned
    // that far).
    assert!(!bob.swap_coins(&swap.lock_hash(), lock_height + 1).unwrap()[0].is_final);
    assert_eq!(alice.swap_coins(&swap.lock_hash(), 0).unwrap(), seen);

    // Alice restored from her recovery phrase alone finds the swap from
    // the note in her lock transaction, and watches its lock.
    let restored_dir = tempfile::tempdir().unwrap();
    let mut restored = Wallet::restore(
        restored_dir.path(),
        Network::Regtest,
        &alice_phrase,
        "restored password",
        FAST,
    )
    .unwrap();
    restored.sync(&source).unwrap();
    let found = restored.recovered_swaps().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (
            found[0].counter,
            found[0].note,
            found[0].txid,
            found[0].vout,
            found[0].height
        ),
        (n, note, lock_txid, 0, lock_height)
    );
    assert_eq!(found[0].lock, swap);
    assert_eq!(restored.swap_coins(&swap.lock_hash(), 0).unwrap(), seen);
    // A restored wallet starts its own new counters one lookahead past the
    // highest it found (review H1): another device may hold the ones in
    // between.
    assert_eq!(
        restored.next_swap_counter().unwrap(),
        n + 1 + keystead_wallet_core::wallet::SWAP_COUNTER_LOOKAHEAD
    );

    // Carol registers the lock only after her scan has passed it: her next
    // sync reads those blocks again for it.
    let (_carol_dir, mut carol, _) = ready_wallet("carol password");
    carol.sync(&source).unwrap();
    carol
        .watch_swap_lock(swap.lock_hash(), lock_height)
        .unwrap();
    assert!(carol.swap_coins(&swap.lock_hash(), 0).unwrap().is_empty());
    carol.sync(&source).unwrap();
    assert_eq!(carol.swap_coins(&swap.lock_hash(), 0).unwrap(), seen);

    // Alice can't refund before the wait is over.
    assert!(matches!(
        alice.prepare_swap_spend(n, &swap, coin.outpoint, None, None, None, &source),
        Err(WalletError::Swap(_))
    ));
    // The wrong key can't claim.
    let secret = *alice.swap_secret(n);
    assert!(bob
        .prepare_swap_spend(
            8,
            &swap,
            coin.outpoint,
            Some(secret),
            Some(amount),
            None,
            &source
        )
        .is_err());
    // A claim checks the coin against the chain itself, for exactly the
    // agreed amount, before the secret goes out (review M6).
    assert!(matches!(
        bob.prepare_swap_spend(
            7,
            &swap,
            coin.outpoint,
            Some(secret),
            amount.checked_add(Amount::from_units(1)),
            None,
            &source
        ),
        Err(WalletError::Swap(_))
    ));
    assert!(matches!(
        bob.prepare_swap_spend(7, &swap, coin.outpoint, Some(secret), None, None, &source),
        Err(WalletError::Swap(_))
    ));
    // Bob claims (in the real swap the secret comes from Alice's claim on
    // the other chain). It pays his own address and counts against nothing.
    let claim = bob
        .prepare_swap_spend(
            7,
            &swap,
            coin.outpoint,
            Some(secret),
            Some(amount),
            None,
            &source,
        )
        .unwrap();
    assert!(claim.is_claim());
    let back = claim.amount();
    assert_eq!(back.checked_add(claim.fee()), Some(amount));
    let claim_txid = bob.send_swap_spend(claim, &source).unwrap();
    assert!(lock(&node.mempool).contains(&claim_txid));
    let waiting = bob.balance().unwrap();
    assert_eq!(
        (waiting.pending_change, waiting.incoming),
        (back, Amount::ZERO)
    );
    assert_eq!(waiting.spendable, Amount::ZERO);

    // Alice learns the secret from the claim while it still waits.
    assert_eq!(alice.learned_secret(&note.hash).unwrap(), None);
    alice.sync(&source).unwrap();
    assert_eq!(alice.learned_secret(&note.hash).unwrap(), Some(secret));

    mine_to(&node, 1, elsewhere());
    for wallet in [&mut alice, &mut bob, &mut restored, &mut carol] {
        wallet.sync(&source).unwrap();
        let coins = wallet.swap_coins(&swap.lock_hash(), 0).unwrap();
        let spend = coins[0].spend.as_ref().expect("the claim is seen");
        assert_eq!(spend.tx.txid(), claim_txid);
        assert_eq!((spend.input, spend.height), (0, lock_height + 1));
        assert_eq!(spend.secret, Some(secret));
        assert!(!spend.is_final);
        assert!(
            wallet
                .swap_coins(&swap.lock_hash(), lock_height + 1)
                .unwrap()[0]
                .is_final
        );
        assert_eq!(wallet.learned_secret(&note.hash).unwrap(), Some(secret));
    }
    // Bob has the coin; claiming it took nothing off his sending limit.
    let bob_balance = bob.balance().unwrap();
    assert_eq!(bob_balance.spendable, back);
    assert_eq!(bob_balance.pending_change, Amount::ZERO);
    assert_eq!(
        bob.left_today().unwrap(),
        SafetySettings::default().daily_limit
    );
    // A spent coin can't be spent again.
    assert!(matches!(
        bob.prepare_swap_spend(
            7,
            &swap,
            coin.outpoint,
            Some(secret),
            Some(amount),
            None,
            &source
        ),
        Err(WalletError::Swap(_))
    ));
}

#[test]
fn a_refund_once_the_wait_is_over_and_a_large_lock_waits_a_day() {
    let node = Node::new(new_chain()).unwrap();
    let source = NodeSource(node.clone());
    let (_alice_dir, mut alice, _) = funded(&node, &source, "alice password");

    // Alice as taker locks KSTD against a maker's hash.
    let note = SwapNote {
        role: SwapRole::Taker,
        their_coin: NoteCoin::Btc,
        their_key: key(60).public_key(),
        hash: [0x42; 32],
        our_timeout: 5,
        their_timeout: 10,
        their_amount: 30_000,
    };
    let amount = Amount::from_units(COIN);
    let prepared = alice
        .prepare_swap_lock(3, &note, amount, &SendOptions::default())
        .unwrap();
    let swap = alice.swap_lock(3, &note).unwrap();
    alice.send(prepared, &source).unwrap();
    mine_to(&node, 1, elsewhere());
    alice.sync(&source).unwrap();
    let coin = alice.swap_coins(&swap.lock_hash(), 0).unwrap()[0].clone();

    // Not before block `coin.height + 5`.
    mine_to(&node, 3, elsewhere());
    alice.sync(&source).unwrap();
    assert!(matches!(
        alice.prepare_swap_spend(3, &swap, coin.outpoint, None, None, None, &source),
        Err(WalletError::Swap(_))
    ));
    mine_to(&node, 1, elsewhere());
    alice.sync(&source).unwrap();
    let refund = alice
        .prepare_swap_spend(3, &swap, coin.outpoint, None, None, Some(3), &source)
        .unwrap();
    assert!(!refund.is_claim());
    // At the chosen fee rate.
    assert_eq!(refund.fee().units(), 3 * refund.tx().encoded_len() as u64);
    let back = refund.amount();
    let limit_before = alice.left_today().unwrap();
    alice.send_swap_spend(refund, &source).unwrap();
    mine_to(&node, 1, elsewhere());
    alice.sync(&source).unwrap();
    let spent = &alice.swap_coins(&swap.lock_hash(), 0).unwrap()[0];
    assert_eq!(spent.spend.as_ref().unwrap().secret, None);
    // Back in the wallet, spendable at once (no coinbase wait).
    assert!(alice
        .coins()
        .unwrap()
        .iter()
        .any(|c| c.amount == back && c.state == CoinState::Spendable));
    // The refund counted against nothing.
    assert_eq!(alice.left_today().unwrap(), limit_before);

    // A large lock is a large send to a new address: it waits 24 hours,
    // and nothing is counted or signed meanwhile.
    let tight = SafetySettings {
        daily_limit: SafetySettings::default().daily_limit,
        large_send: Some(Amount::from_units(COIN / 2)),
    };
    alice.change_safety(tight, None).unwrap();
    let big = SwapNote {
        hash: [0x43; 32],
        ..note
    };
    let left = alice.left_today().unwrap();
    assert!(matches!(
        alice.prepare_swap_lock(4, &big, amount, &SendOptions::default()),
        Err(WalletError::Safety(SafetyError::NeedsWait))
    ));
    assert_eq!(alice.left_today().unwrap(), left);
    let scheduled = alice
        .schedule_send(&alice.swap_lock_address(4, &big).unwrap(), amount)
        .unwrap();
    assert!(matches!(
        alice.prepare_scheduled_swap_lock(scheduled.id, 4, &big),
        Err(WalletError::Safety(SafetyError::NotReady))
    ));
    // Another swap's note can't take this schedule.
    let other = SwapNote {
        hash: [0x44; 32],
        ..note
    };
    alice.cancel_scheduled(scheduled.id).unwrap();
    let scheduled = alice
        .schedule_send(&alice.swap_lock_address(5, &other).unwrap(), amount)
        .unwrap();
    assert!(alice
        .prepare_scheduled_swap_lock(scheduled.id, 4, &big)
        .is_err());
}
