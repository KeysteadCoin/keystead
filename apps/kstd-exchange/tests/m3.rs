//! M3: withdrawals against the scripted node: what may be spent, the caps,
//! idempotency, refusals, the node's check of each input, and following a
//! withdrawal to finality. (That the signatures are valid is checked by a
//! real node, in `node_rpc.rs`.)

mod common;

use common::*;
use keystead_consensus::{LockHash, Tx};
use kstd_exchange::withdraw::Limits;
use serde_json::json;

/// A world with `n` credited deposits of `each` KSTD.
fn funded(n: u8, each: u64) -> World {
    let w = World::new();
    let (_, lock) = w.address("hot");
    w.scan();
    let mut txs = Vec::new();
    for i in 0..n {
        txs.push(payment(lock, each * COIN, 100 + i));
    }
    let b = w.node.mine(txs);
    w.node.mine(vec![]);
    w.node.set_final(Some(b + 1));
    w.scan();
    assert_eq!(
        units(&w.call("getbalance", json!([]))),
        n as u64 * each * COIN
    );
    w
}

/// Somebody else's address on this network.
fn outside(tag: u8) -> String {
    keystead_common::address::encode(NET.params().hrp, &[tag; 32]).unwrap()
}

fn sent(w: &World) -> Tx {
    w.node
        .0
        .borrow()
        .sent
        .last()
        .cloned()
        .expect("something was sent")
}

#[test]
fn a_withdrawal_pays_exactly_the_amount_with_change_back_and_the_fee_to_the_miner() {
    let w = funded(1, 10);
    let to = outside(1);
    let txid = w.call("sendtoaddress", json!([to, 2.5]));
    let tx = sent(&w);
    assert_eq!(tx.txid().to_string(), txid.as_str().unwrap());
    // One input (the 10 KSTD deposit), the payment, and change.
    assert_eq!(tx.inputs.len(), 1);
    assert_eq!(tx.outputs.len(), 2);
    let paid = &tx.outputs[0];
    assert_eq!(paid.amount.units(), 250_000_000);
    assert_eq!(paid.lock, LockHash([1; 32]));
    let change = tx.outputs[1].amount.units();
    let fee = 10 * COIN - 250_000_000 - change;
    // The default rate: 2 base units a byte of the signed transaction.
    assert_eq!(fee, 2 * keystead_common::Encode::to_bytes(&tx).len() as u64);
    // The change is ours (a change address).
    let v = w.call(
        "validateaddress",
        json!([keystead_common::address::encode(NET.params().hrp, &tx.outputs[1].lock.0).unwrap()]),
    );
    assert_eq!(
        (v["ismine"].as_bool(), v["ischange"].as_bool()),
        (Some(true), Some(true))
    );

    // Followed: sent, then mined, then final; the change becomes credited.
    let entry = &w.call("gettransaction", json!([txid]));
    assert_eq!(
        (entry["category"].as_str(), entry["status"].as_str()),
        (Some("send"), Some("sent"))
    );
    assert_eq!(entry["amount_units"], -250_000_000i64);
    let b = w.mine_mempool();
    w.scan();
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "mined");
    assert_eq!(units(&w.call("getbalance", json!([]))), 0);
    w.node.set_final(Some(b + 1));
    w.scan();
    let entry = w.call("gettransaction", json!([txid]));
    assert_eq!(
        (entry["status"].as_str(), entry["confirmations"].as_u64()),
        (Some("final"), Some(2))
    );
    assert_eq!(units(&w.call("getbalance", json!([]))), change);
    // Listed as a send, not as money received.
    let list = w.call("listtransactions", json!(["*"]));
    let kinds: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["category"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["receive", "send"]);
}

#[test]
fn only_credited_coins_are_spent() {
    let w = World::new();
    let (_, lock) = w.address("hot");
    w.scan();
    let b = w.node.mine(vec![payment(lock, 10 * COIN, 1)]);
    w.node.mine(vec![]);
    w.node.set_final(Some(b - 1));
    w.scan();
    let err = w
        .try_call("sendtoaddress", json!([outside(1), 1]))
        .unwrap_err();
    assert_eq!(err.code, -6);
    assert!(
        err.message.contains("deposits count once final"),
        "{}",
        err.message
    );
    assert!(w.node.0.borrow().sent.is_empty());
}

#[test]
fn the_caps_refuse_before_anything_is_signed() {
    let mut w = funded(3, 600);
    w.limits = Limits {
        max_withdrawal_units: 500 * COIN,
        max_daily_units: 800 * COIN,
        ..Limits::default()
    };
    let err = w
        .try_call("sendtoaddress", json!([outside(1), 501]))
        .unwrap_err();
    assert!(
        err.message.contains("most one withdrawal"),
        "{}",
        err.message
    );
    w.call("sendtoaddress", json!([outside(1), 500]));
    let err = w
        .try_call("sendtoaddress", json!([outside(2), 301]))
        .unwrap_err();
    assert!(err.message.contains("24 hours"), "{}", err.message);
    w.call("sendtoaddress", json!([outside(2), 299.99]));
    // A day later the window has moved on.
    w.now += 24 * 60 * 60 + 1;
    w.call("sendtoaddress", json!([outside(3), 500]));
    assert_eq!(w.node.0.borrow().sent.len(), 3);
}

#[test]
fn an_idempotency_key_never_pays_twice() {
    let w = funded(2, 10);
    let first = w.call(
        "sendtoaddress",
        json!({"address": outside(1), "amount": 1, "idempotency_key": "wd-42"}),
    );
    let again = w.call(
        "sendtoaddress",
        json!({"address": outside(1), "amount": 1, "idempotency_key": "wd-42"}),
    );
    assert_eq!(first, again);
    assert_eq!(w.node.0.borrow().sent.len(), 1);
    // The same key for something else is refused.
    let err = w
        .try_call(
            "sendtoaddress",
            json!({"address": outside(1), "amount": 2, "idempotency_key": "wd-42"}),
        )
        .unwrap_err();
    assert!(
        err.message.contains("different withdrawal"),
        "{}",
        err.message
    );
    // An unknown named parameter is refused, not ignored.
    assert!(w
        .try_call(
            "sendtoaddress",
            json!({"address": outside(1), "amount": 1, "idem": "x"})
        )
        .is_err());
}

#[test]
fn coins_of_a_withdrawal_in_flight_are_not_spent_again() {
    let w = funded(2, 10);
    let first = w.call("sendtoaddress", json!([outside(1), 9]));
    let second = w.call("sendtoaddress", json!([outside(2), 9]));
    assert_ne!(first, second);
    let sent = w.node.0.borrow().sent.clone();
    assert_ne!(sent[0].inputs[0].prevout, sent[1].inputs[0].prevout);
    // Both deposits are now held: a third has nothing to spend.
    assert_eq!(
        w.try_call("sendtoaddress", json!([outside(3), 1]))
            .unwrap_err()
            .code,
        -6
    );
}

#[test]
fn a_refused_withdrawal_frees_its_coins_and_its_key() {
    let w = funded(1, 10);
    w.node.0.borrow_mut().refuse = true;
    let err = w
        .try_call(
            "sendtoaddress",
            json!({"address": outside(1), "amount": 1, "idempotency_key": "k"}),
        )
        .unwrap_err();
    assert!(err.message.contains("nothing was sent"), "{}", err.message);
    w.node.0.borrow_mut().refuse = false;
    // The coin and the key can be used again.
    w.call(
        "sendtoaddress",
        json!({"address": outside(1), "amount": 1, "idempotency_key": "k"}),
    );
    assert_eq!(w.node.0.borrow().sent.len(), 1);
}

#[test]
fn a_coin_the_node_sees_differently_is_never_signed() {
    let w = funded(1, 10);
    // The node's chain no longer has the deposit (its block's
    // transactions cancelled after we credited it would be one way).
    let b = w
        .node
        .0
        .borrow()
        .blocks
        .iter()
        .find(|b| !b.txs.is_empty())
        .unwrap()
        .height;
    w.node.0.borrow_mut().blocks[b as usize].txs.clear();
    let err = w
        .try_call("sendtoaddress", json!([outside(1), 1]))
        .unwrap_err();
    assert!(err.message.contains("not signing"), "{}", err.message);
    assert!(w.node.0.borrow().sent.is_empty());
}

#[test]
fn the_fee_can_come_out_of_the_amount() {
    let w = funded(1, 10);
    w.call("sendtoaddress", json!([outside(1), 10, "", "", true]));
    let tx = sent(&w);
    // All of the coin goes: the payee gets 10 KSTD less the fee, no change.
    assert_eq!(tx.outputs.len(), 1);
    let fee = 10 * COIN - tx.outputs[0].amount.units();
    assert_eq!(fee, 2 * keystead_common::Encode::to_bytes(&tx).len() as u64);
}

#[test]
fn sendmany_pays_several_and_refuses_mistakes() {
    let w = funded(1, 10);
    let mut amounts = serde_json::Map::new();
    amounts.insert(outside(1), json!(1));
    amounts.insert(outside(2), json!("2.00000001"));
    w.call("sendmany", json!(["", amounts]));
    let tx = sent(&w);
    let paid: Vec<u64> = tx
        .outputs
        .iter()
        .map(|o| o.amount.units())
        .take(2)
        .collect();
    assert!(paid.contains(&COIN) && paid.contains(&200_000_001));
    // Another network's address, nine decimals, zero, garbage: refused.
    let testnet = keystead_common::address::encode("tkstd", &[1; 32]).unwrap();
    assert!(w.try_call("sendtoaddress", json!([testnet, 1])).is_err());
    assert!(w
        .try_call("sendtoaddress", json!([outside(1), "0.000000001"]))
        .is_err());
    assert!(w.try_call("sendtoaddress", json!([outside(1), 0])).is_err());
    assert!(w.try_call("sendtoaddress", json!(["nonsense", 1])).is_err());
}

#[test]
fn a_withdrawal_not_seen_in_a_block_is_sent_again() {
    let w = funded(1, 10);
    w.call("sendtoaddress", json!([outside(1), 1]));
    // The node dropped it.
    w.node.0.borrow_mut().mempool.clear();
    let again = kstd_exchange::withdraw::rebroadcast(&w.state, &w.node, w.now + 600, 300).unwrap();
    assert_eq!(again, 1);
    assert_eq!(w.node.0.borrow().mempool.len(), 1);
    // Once mined, it isn't.
    w.mine_mempool();
    w.scan();
    assert_eq!(
        kstd_exchange::withdraw::rebroadcast(&w.state, &w.node, w.now + 1200, 300).unwrap(),
        0
    );
}

#[test]
fn settxfee_changes_the_rate_within_bounds() {
    let w = funded(1, 10);
    assert!(w.try_call("settxfee", json!([0])).is_err());
    assert!(w.try_call("settxfee", json!([1001])).is_err());
    w.call("settxfee", json!([5]));
    w.call("sendtoaddress", json!([outside(1), 1]));
    let tx = sent(&w);
    let out: u64 = tx.outputs.iter().map(|o| o.amount.units()).sum();
    assert_eq!(
        10 * COIN - out,
        5 * keystead_common::Encode::to_bytes(&tx).len() as u64
    );
}

#[test]
fn a_withdrawal_whose_block_is_replaced_goes_back_to_sent_with_its_coins_held() {
    let w = funded(1, 10);
    let txid = w.call("sendtoaddress", json!([outside(1), 1]));
    let b = w.mine_mempool();
    w.scan();
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "mined");
    // A branch without it replaces its block.
    w.node.truncate(b);
    for _ in 0..3 {
        w.node.mine(vec![]);
    }
    w.scan();
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "sent");
    // Its coin is still held: nothing else can spend it.
    assert_eq!(
        w.try_call("sendtoaddress", json!([outside(2), 1]))
            .unwrap_err()
            .code,
        -6
    );
    // Sent again, and mined on the new branch.
    assert_eq!(
        kstd_exchange::withdraw::rebroadcast(&w.state, &w.node, w.now + 601, 600).unwrap(),
        1
    );
    w.mine_mempool();
    w.scan();
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "mined");
}

#[test]
fn an_idempotency_key_can_be_required_and_covers_who_pays_the_fee() {
    let mut w = funded(1, 10);
    w.limits.require_idempotency_key = true;
    let err = w
        .try_call("sendtoaddress", json!([outside(1), 1]))
        .unwrap_err();
    assert!(
        err.message.contains("idempotency_key is required"),
        "{}",
        err.message
    );
    w.call(
        "sendtoaddress",
        json!({"address": outside(1), "amount": 1, "idempotency_key": "a"}),
    );
    // The same key with the fee taken from the amount instead: refused.
    let err = w
        .try_call(
            "sendtoaddress",
            json!({"address": outside(1), "amount": 1, "subtractfeefromamount": true, "idempotency_key": "a"}),
        )
        .unwrap_err();
    assert!(
        err.message.contains("different withdrawal"),
        "{}",
        err.message
    );
}

#[test]
fn a_failed_attempt_uses_no_change_address() {
    let w = funded(1, 10);
    for _ in 0..3 {
        assert!(w
            .try_call("sendtoaddress", json!([outside(1), 50]))
            .is_err());
    }
    assert!(w
        .state
        .addresses(kstd_exchange::addresses::Chain::Change)
        .unwrap()
        .is_empty());
    w.call("sendtoaddress", json!([outside(1), 1]));
    assert_eq!(
        w.state
            .addresses(kstd_exchange::addresses::Chain::Change)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_fee_counts_toward_the_daily_cap_and_the_fee_rate_has_a_ceiling() {
    let mut w = funded(2, 600);
    w.limits = Limits {
        max_daily_units: 800 * COIN,
        ..Limits::default()
    };
    w.call("sendtoaddress", json!([outside(1), 500]));
    // Exactly the cap left in amounts, but not the fee on top.
    let err = w
        .try_call("sendtoaddress", json!([outside(2), 300]))
        .unwrap_err();
    assert!(err.message.contains("24 hours"), "{}", err.message);
    // settxfee only up to --max-fee-rate (10 by default).
    assert!(w.try_call("settxfee", json!([11])).is_err());
    w.call("settxfee", json!([10]));
}

#[test]
fn a_withdrawal_whose_coin_another_spend_took_is_failed_and_its_coins_freed() {
    let w = funded(2, 10);
    w.call("sendtoaddress", json!([outside(1), 15]));
    let ours = sent(&w);
    assert_eq!(ours.inputs.len(), 2);
    // Something else (the same seed elsewhere) spends one of its coins.
    w.node.0.borrow_mut().mempool.clear();
    w.node.mine(vec![spend_of(ours.inputs[0].prevout)]);
    w.node.mine(vec![]);
    w.scan();
    assert_eq!(
        kstd_exchange::withdraw::fail_conflicted(&w.state).unwrap(),
        vec![ours.txid()]
    );
    let t = w.call("gettransaction", json!([ours.txid().to_string()]));
    assert_eq!(t["status"], "failed");
    // Its other coin is free again.
    w.call("sendtoaddress", json!([outside(2), 5]));
    assert_eq!(sent(&w).inputs[0].prevout, ours.inputs[1].prevout);
}

#[test]
fn abandontransaction_frees_a_withdrawal_only_once_nothing_holds_it() {
    let w = funded(2, 10);
    let txid = w.call("sendtoaddress", json!([outside(1), 1]));
    // Still waiting in the node's mempool: refused.
    assert!(w.try_call("abandontransaction", json!([txid])).is_err());
    w.node.0.borrow_mut().mempool.clear();
    w.call("abandontransaction", json!([txid]));
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "failed");
    // Not sent again, and its coin can be spent.
    assert_eq!(
        kstd_exchange::withdraw::rebroadcast(&w.state, &w.node, w.now + 10_000, 600).unwrap(),
        0
    );
    w.call("sendtoaddress", json!([outside(2), 1]));
    // A mined one can't be abandoned.
    w.call("sendtoaddress", json!([outside(3), 1]));
    let last = sent(&w).txid().to_string();
    w.mine_mempool();
    w.scan();
    assert!(w.try_call("abandontransaction", json!([last])).is_err());
}

/// An abandoned withdrawal keeps its idempotency key (only a node's refusal
/// frees one): a copy still waiting elsewhere could be mined, and a retry
/// under the same key would then pay twice. One mined after all shows as
/// mined (re-review N2).
#[test]
fn an_abandoned_withdrawal_keeps_its_key_and_shows_mined_if_it_was() {
    let w = funded(2, 10);
    let send = json!({"address": outside(1), "amount": 1, "idempotency_key": "k"});
    let txid = w.call("sendtoaddress", send.clone());
    let tx = sent(&w);
    w.node.0.borrow_mut().mempool.clear();
    w.call("abandontransaction", json!([txid]));
    let err = w.try_call("sendtoaddress", send).unwrap_err();
    assert!(err.message.contains("abandoned"), "{}", err.message);
    // A copy elsewhere is mined after all.
    w.node.mine(vec![tx]);
    w.node.mine(vec![]);
    w.scan();
    assert_eq!(w.call("gettransaction", json!([txid]))["status"], "mined");
}

/// The caps `run` started with hold for every process using the same data
/// folder: a `call` with looser (or default) ones gets the stricter
/// (re-review N6).
#[test]
fn the_running_services_caps_hold_for_a_call_beside_it() {
    let w = funded(1, 10);
    kstd_exchange::withdraw::record_run_limits(
        &w.state,
        &Limits {
            max_withdrawal_units: COIN,
            ..Limits::default()
        },
    )
    .unwrap();
    let err = w
        .try_call("sendtoaddress", json!([outside(1), 2]))
        .unwrap_err();
    assert!(
        err.message.contains("most one withdrawal"),
        "{}",
        err.message
    );
    w.call("sendtoaddress", json!([outside(1), 1]));
}
