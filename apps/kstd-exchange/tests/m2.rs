//! M2: the scanner and the crediting rule, against a scripted node whose
//! finality, cancellations and reorganisations the test controls.

mod common;

use common::*;
use keystead_common::Amount;
use keystead_consensus::{LockHash, OutPoint, OutputKind, Tx, TxOut};
use kstd_exchange::scanner::scan;
use kstd_exchange::status::Policy;
use serde_json::{json, Value};

#[test]
fn a_deposit_is_credited_only_once_its_block_is_final() {
    let w = World::new();
    let (addr, lock) = w.address("user-1");
    w.scan();
    let tx = payment(lock, 12_345_678_901, 1);
    let txid = tx.txid().to_string();
    let b = w.node.mine(vec![tx]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b - 1));
    let report = w.scan();
    assert_eq!(report.new_txids.len(), 1);

    // Seen, not final: pending, 0 confirmations, not in the balance.
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    assert_eq!(
        units(&w.call("getunconfirmedbalance", json!([]))),
        12_345_678_901
    );
    assert_eq!(w.call("listunspent", json!([])), json!([]));
    let all = w.call("listunspent", json!([0]));
    assert_eq!(all[0]["status"], "pending");
    assert_eq!(all[0]["confirmations"], 0);
    assert_eq!(all[0]["blocks_deep"], 2);
    let t = w.call("gettransaction", json!([txid]));
    assert_eq!(
        (t["confirmations"].as_u64(), t["final"].as_bool()),
        (Some(0), Some(false))
    );
    assert_eq!(t["details"][0]["address"], addr.as_str());
    assert_eq!(t["details"][0]["label"], "user-1");

    // Final at b + 1: credited, with the real count.
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 12_345_678_901);
    assert_eq!(w.call("getbalance", json!([]))["amount_units"], Value::Null);
    let u = w.call("listunspent", json!([]));
    assert_eq!(
        (u[0]["status"].as_str(), u[0]["confirmations"].as_u64()),
        (Some("credited"), Some(2))
    );
    assert_eq!(u[0]["amount_units"], 12_345_678_901u64);
    let l = w.call("listtransactions", json!(["*"]));
    assert_eq!(
        (l[0]["category"].as_str(), l[0]["confirmations"].as_u64()),
        (Some("receive"), Some(2))
    );
    assert_eq!(l[0]["blockheight"], b);
}

#[test]
fn the_rule_is_final_height_at_least_b_plus_one() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    // Final exactly at b: not yet (a block at b is final once a checkpoint
    // above it is).
    w.node.set_final(Some(b));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
}

#[test]
fn a_cancelled_block_never_credits_and_a_remined_deposit_does() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let tx = payment(lock, 5 * COIN, 1);
    let b = w.node.mine(vec![tx.clone()]);
    w.node.mine(vec![]);
    // The next block's votes cancel b's transactions.
    w.node.cancel(b, true);
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    assert_eq!(units(&w.call("getunconfirmedbalance", json!([]))), 0);
    let l = w.call("listtransactions", json!(["*"]));
    assert_eq!(
        (l[0]["status"].as_str(), l[0]["confirmations"].as_i64()),
        (Some("cancelled"), Some(-1))
    );
    // Back in the mempool, it is mined again later: pending, then credited.
    // Not a new deposit to tell of (it was told of when first seen).
    let b2 = w.node.mine(vec![tx]);
    w.node.mine(vec![]);
    assert!(w.scan().new_txids.is_empty());
    assert_eq!(units(&w.call("getunconfirmedbalance", json!([]))), 5 * COIN);
    w.node.set_final(Some(b2 + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 5 * COIN);
    assert_eq!(
        w.call("listtransactions", json!(["*"]))[0]["blockheight"],
        b2
    );
}

#[test]
fn a_cancellation_known_only_later_is_picked_up_before_finality() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.scan();
    // The block after it arrives and cancels it, after the first scan.
    w.node.mine(vec![]);
    w.node.cancel(b, true);
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
}

#[test]
fn a_reorganisation_above_final_drops_the_deposit_until_it_is_mined_again() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let tx = payment(lock, COIN, 1);
    let b = w.node.mine(vec![tx.clone()]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b - 1));
    w.scan();
    assert_eq!(units(&w.call("getunconfirmedbalance", json!([]))), COIN);
    // A branch without it replaces b and b + 1.
    w.node.truncate(b);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    let r = w.scan();
    assert_eq!(r.rolled_back, Some((b, b + 1)));
    assert_eq!(units(&w.call("getunconfirmedbalance", json!([]))), 0);
    assert_eq!(w.call("listtransactions", json!(["*"])), json!([]));
    // Mined again on the new branch.
    let b2 = w.node.mine(vec![tx]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b2 + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
}

#[test]
fn a_node_disagreeing_below_finality_stops_the_scanner() {
    let w = World::new();
    w.address("u");
    w.scan();
    w.node.mine(vec![]);
    let f = w.node.mine(vec![]);
    w.node.mine(vec![]);
    w.node.set_final(Some(f));
    w.scan();
    // History at and below the final height rewritten: refused.
    w.node.truncate(f - 1);
    w.node.mine(vec![payment(LockHash([7; 32]), 1, 9)]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    let err = scan(&w.state, &w.node, NET.name(), w.now, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("final"), "{err}");
}

#[test]
fn a_stall_holds_deposits_and_says_so_and_fallback_only_marks_review() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    w.node.set_final(Some(w.node.tip()));
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    for _ in 0..300 {
        w.node.mine(vec![]);
    }
    w.scan();
    let info = w.call("getblockchaininfo", json!([]));
    assert_eq!(info["finality_stalled"], true);
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    // A fallback depth marks it for review, and still doesn't credit it.
    let fallback = Policy {
        fallback_depth: Some(100),
        ..w.policy()
    };
    let u = w.call_with(fallback, "listunspent", json!([0]));
    assert_eq!(u[0]["status"], "review");
    assert_eq!(units(&w.call_with(fallback, "getbalance", json!([]))), 0);
    // Finality catches up: credited.
    w.node.set_final(Some(b + 200));
    w.scan();
    assert_eq!(
        w.call("getblockchaininfo", json!([]))["finality_stalled"],
        false
    );
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
}

#[test]
fn spends_count_unless_their_block_was_cancelled() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let tx = payment(lock, 3 * COIN, 1);
    let ours = OutPoint {
        txid: tx.txid(),
        vout: 0,
    };
    w.node.mine(vec![tx]);
    w.node.mine(vec![]);
    let s = w.node.mine(vec![spend_of(ours)]);
    w.node.mine(vec![]);
    // The deposit final, its spend not yet.
    w.node.set_final(Some(s - 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    // The spend's block cancelled (known before it is final): the coin is
    // ours again, and stays so once final.
    w.node.cancel(s, true);
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 3 * COIN);
    w.node.set_final(Some(s + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 3 * COIN);
}

#[test]
fn only_plain_payments_to_our_addresses_count() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    // A stake naming our lock is locked, not a deposit; a payment to an
    // address that isn't ours isn't either.
    let mut stake = payment(lock, 50 * COIN, 1);
    stake.outputs[0].kind = OutputKind::Unbonding;
    let b = w
        .node
        .mine(vec![stake, payment(LockHash([8; 32]), COIN, 2)]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 1));
    let r = w.scan();
    assert!(r.new_txids.is_empty());
    assert_eq!(w.call("listtransactions", json!(["*"])), json!([]));
}

#[test]
fn a_mined_coin_waits_for_maturity_as_well() {
    let w = World::new();
    let (_, lock) = w.address("miner");
    w.scan();
    let coinbase = Tx {
        version: 2,
        inputs: vec![],
        outputs: vec![TxOut::pay(Amount::from_units(COIN), lock)],
        lock_time: 0,
        extensions: vec![],
    };
    let b = w.node.mine(vec![coinbase]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    let maturity = NET.params().coinbase_maturity;
    for _ in 0..maturity {
        w.node.mine(vec![]);
    }
    w.node.set_final(Some(w.node.tip() - 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
}

#[test]
fn listsinceblock_keeps_listing_a_deposit_until_it_is_credited() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b - 1));
    w.scan();
    let first = w.call("listsinceblock", json!([]));
    assert_eq!(first["transactions"].as_array().unwrap().len(), 1);
    // lastblock is the final block, below the deposit: the next call from
    // it lists the deposit again, until it is credited.
    let last = first["lastblock"].as_str().unwrap().to_string();
    let again = w.call("listsinceblock", json!([last]));
    assert_eq!(again["transactions"][0]["confirmations"], 0);
    w.node.set_final(Some(b + 1));
    w.scan();
    let after = w.call("listsinceblock", json!([last]));
    assert_eq!(after["transactions"][0]["status"], "credited");
}

#[test]
fn a_node_on_another_network_is_refused() {
    let w = World::new();
    w.node.0.borrow_mut().network = "testnet".into();
    assert!(scan(&w.state, &w.node, NET.name(), w.now, None)
        .unwrap_err()
        .to_string()
        .contains("testnet"));
}

#[test]
fn an_address_given_out_before_the_first_scan_is_found_however_old_its_deposit() {
    let w = World::new();
    let (_, lock) = w.address("early");
    // Paid, then buried well past the first-scan margin, before any scan.
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    for _ in 0..50 {
        w.node.mine(vec![]);
    }
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
}

/// The node changes branch between two reads of one pass: the block read
/// after the switch doesn't follow the one before it. A deposit on the
/// branch left behind must never be credited (review M6, H1).
#[test]
fn a_branch_switch_in_the_middle_of_a_pass_never_credits_the_abandoned_branch() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let base = w.node.tip();
    // The other branch: the same history, then blocks without the deposit.
    let mut alt = Chain {
        blocks: w.node.0.borrow().blocks.clone(),
        ..Chain::default()
    };
    for _ in 0..4 {
        push(&mut alt, vec![payment(LockHash([8; 32]), 1, 50)]);
    }
    // This branch: the deposit, then two more.
    let x = w.node.mine(vec![payment(lock, 4 * COIN, 1)]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    {
        let mut c = w.node.0.borrow_mut();
        c.switch_after = Some(x);
        c.alt = alt.blocks;
    }
    w.scan();
    w.scan();
    w.node.set_final(Some(base + 4));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    assert_eq!(w.call("listtransactions", json!(["*"])), json!([]));
}

/// A pass that fails midway leaves nothing of what it read: a deposit from
/// a block that is replaced before the next pass never survives (review
/// M6, H2).
#[test]
fn a_pass_that_fails_midway_keeps_nothing_it_read() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let x = w.node.mine(vec![payment(lock, 4 * COIN, 1)]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    w.node.0.borrow_mut().fail_at = Some(x + 2);
    assert!(scan(&w.state, &w.node, NET.name(), w.now, None).is_err());
    // Replaced by a branch without the deposit, before the next pass.
    w.node.truncate(x);
    for _ in 0..4 {
        w.node.mine(vec![]);
    }
    w.node.set_final(Some(x + 2));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    assert_eq!(w.call("listtransactions", json!(["*"])), json!([]));
}

/// `listsinceblock`'s `lastblock` never passes a deposit not yet credited:
/// one in the final block itself (credited only once final is past it)
/// and a mined one still maturing are listed again until credited (review
/// M6).
#[test]
fn listsinceblock_lists_a_deposit_at_the_final_height_and_a_maturing_one_until_credited() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b));
    w.scan();
    let first = w.call("listsinceblock", json!([]));
    assert_eq!(first["transactions"][0]["status"], "pending");
    let last = first["lastblock"].as_str().unwrap().to_string();
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 1));
    w.scan();
    let next = w.call("listsinceblock", json!([last]));
    assert_eq!(next["transactions"][0]["status"], "credited");

    // A mined coin: final long before it matures.
    let coinbase = Tx {
        version: 2,
        inputs: vec![],
        outputs: vec![TxOut::pay(Amount::from_units(COIN), lock)],
        lock_time: 0,
        extensions: vec![],
    };
    let m = w.node.mine(vec![coinbase]);
    let mut last = next["lastblock"].as_str().unwrap().to_string();
    let mut credited = false;
    for _ in 0..NET.params().coinbase_maturity + 5 {
        w.node.mine(vec![]);
        w.node.set_final(Some(w.node.tip() - 1));
        w.scan();
        let page = w.call("listsinceblock", json!([last]));
        let mined: Vec<&Value> = page["transactions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["blockheight"] == m)
            .collect();
        assert_eq!(
            mined.len(),
            1,
            "the mined coin dropped out before it was credited"
        );
        if mined[0]["status"] == "credited" {
            credited = true;
            break;
        }
        last = page["lastblock"].as_str().unwrap().to_string();
    }
    assert!(credited);
}

/// The final height never goes down: a node saying a lower one (another
/// node, one still syncing) stops the scanner, and credited deposits stay
/// credited (review M6).
#[test]
fn a_final_height_going_down_stops_the_scanner_and_credits_stand() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 2));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
    for lower in [Some(b - 1), None] {
        w.node.set_final(lower);
        let err = scan(&w.state, &w.node, NET.name(), w.now, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("went down"), "{err}");
        assert_eq!(units(&w.call("getbalance", json!([]))), COIN);
    }
    w.node.set_final(Some(b + 2));
    w.scan();
}

/// A node on another genesis (or something else answering on its port),
/// or one still catching up, is never read (review M6).
#[test]
fn a_node_on_another_genesis_or_still_syncing_is_not_read() {
    let w = World::new();
    w.address("u");
    w.node.0.borrow_mut().unsynced = true;
    let err = scan(&w.state, &w.node, NET.name(), w.now, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("catching up"), "{err}");
    w.node.0.borrow_mut().unsynced = false;
    w.node.0.borrow_mut().blocks[0].hash = keystead_common::Hash256([4; 32]);
    let err = scan(&w.state, &w.node, NET.name(), w.now, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("genesis"), "{err}");
}

/// A seed restored into a new data folder finds its coins from the seed
/// alone: deposits to addresses given out before, and change, which the
/// restored index never gave out (review M6).
#[test]
fn a_restored_seed_finds_its_deposits_and_its_change() {
    use kstd_exchange::addresses::{derive, Chain as Branch};
    use kstd_exchange::scanner::Lookahead;
    let w = World::new();
    // The first data folder gave out addresses 0..=5; 3 was paid, and a
    // withdrawal's change went to change address 2.
    for i in 0..6 {
        w.address(&format!("user-{i}"));
    }
    let deposit = derive(&w.root, Branch::Deposit, 3).unwrap().lock;
    let change = derive(&w.root, Branch::Change, 2).unwrap().lock;
    let b = w.node.mine(vec![
        payment(deposit, 2 * COIN, 1),
        payment(change, 3 * COIN, 2),
    ]);
    for _ in 0..30 {
        w.node.mine(vec![]);
    }
    w.node.set_final(Some(b + 1));

    // The data folder lost; the seed imported into a new one, rescanned.
    let (_dir, state, root) = w.restored();
    let look = Lookahead {
        root: &root,
        deposit: 20,
        change: 20,
    };
    kstd_exchange::scanner::rescan_from(&state, 0).unwrap();
    while !scan(&state, &w.node, NET.name(), w.now, Some(&look))
        .unwrap()
        .caught_up
    {}
    let ctx = w.ctx_for(&state, &root);
    let balance = kstd_exchange::methods::dispatch(&ctx, "getbalance", &json!([])).unwrap();
    assert_eq!(units(&balance), 5 * COIN);
    // The next address given out is past the ones used.
    let next = kstd_exchange::methods::dispatch(&ctx, "getnewaddress", &json!(["new"])).unwrap();
    assert_eq!(
        next,
        json!(derive(&root, Branch::Deposit, 4).unwrap().address)
    );
    // Listed: what the restored index knows was used, the paid address 3
    // and the new 4 (the unpaid 0..=2 and 5 left no trace on chain), not
    // the ones only derived ahead.
    let listed: Vec<u32> = state
        .addresses(Branch::Deposit)
        .unwrap()
        .iter()
        .map(|a| a.index)
        .collect();
    assert_eq!(listed, vec![3, 4]);
}

/// The block at exactly the final height can still be cancelled (its
/// cancellation is decided by the block after it, not final yet): it is
/// read again until that block is final too (re-review N1).
#[test]
fn a_cancellation_of_the_block_at_the_final_height_is_still_picked_up() {
    let w = World::new();
    let (_, lock) = w.address("u");
    w.scan();
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b - 1));
    w.scan();
    w.node.set_final(Some(b));
    w.scan();
    // The block after it replaced by one cancelling it, while b is the
    // final height.
    w.node.cancel(b, true);
    w.scan();
    for _ in 0..5 {
        w.node.mine(vec![]);
    }
    w.node.set_final(Some(b + 5));
    w.scan();
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
}

/// A node whose next block never follows the last one read: an error (so
/// the loop waits), not an endless pass that reads nothing (re-review N4).
#[test]
fn a_node_whose_next_block_never_links_is_an_error_not_a_spin() {
    let w = World::new();
    w.address("u");
    w.scan();
    let n = w.node.mine(vec![]);
    w.node.0.borrow_mut().blocks[n as usize].prev = keystead_common::Hash256([3; 32]);
    let err = scan(&w.state, &w.node, NET.name(), w.now, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("doesn't follow"), "{err}");
}

/// A deposit not yet credited in the first block read (a rescan from its
/// height) isn't skipped by `lastblock` (re-review N5); nor is one
/// cancelled at the final height, which can still change (N3).
#[test]
fn listsinceblock_never_passes_a_deposit_in_the_first_block_or_one_cancelled_at_final() {
    let w = World::new();
    let (_, lock) = w.address("u");
    let b = w.node.mine(vec![payment(lock, COIN, 1)]);
    w.node.mine(vec![]);
    kstd_exchange::scanner::rescan_from(&w.state, b).unwrap();
    w.node.set_final(Some(b - 1));
    w.scan();
    let page = w.call("listsinceblock", json!([]));
    assert_eq!(page["transactions"].as_array().unwrap().len(), 1);
    // No block below it was read: no lastblock to resume from (list all).
    assert_eq!(page["lastblock"], Value::Null);

    // Cancelled while it sits at the final height: still waiting.
    w.node.cancel(b, true);
    w.node.set_final(Some(b));
    w.scan();
    assert_eq!(
        w.call("listsinceblock", json!([]))["lastblock"],
        Value::Null
    );
    // Its cancellation undone (the block after it replaced again), then
    // final: credited, and listed.
    w.node.cancel(b, false);
    w.scan();
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 1));
    w.scan();
    let page = w.call("listsinceblock", json!([]));
    assert_eq!(page["transactions"][0]["status"], "credited");
}
