//! The read-only RPC calls the public API (`kstd-public-api`) reads:
//! `getblockchaininfo`'s `final_height`, `getblocksummaries` and
//! `getmempoolentry`.

mod common;

use std::sync::Arc;

use common::*;
use keystead_common::Encode;
use keystead_node::node::{lock, Node};
use keystead_node::rpc::{call_in_process, MAX_SUMMARIES};
use keystead_wallet_core::address_for;
use serde_json::{json, Value};

fn ok(node: &Arc<Node>, method: &str, params: Value) -> Value {
    let params = params.as_array().cloned().unwrap_or_default();
    match call_in_process(node, method, &params) {
        Ok(v) => v,
        Err(e) => panic!("{method} failed: {}", e.message),
    }
}

fn refused(node: &Arc<Node>, method: &str, params: Value) -> String {
    let params = params.as_array().cloned().unwrap_or_default();
    match call_in_process(node, method, &params) {
        Ok(v) => panic!("{method} {params:?} should fail, gave {v}"),
        Err(e) => e.message,
    }
}

#[test]
fn blockchain_info_carries_the_final_height() {
    let node = Node::new(new_chain()).unwrap();
    let info = ok(&node, "getblockchaininfo", json!([]));
    // Nothing final yet beyond genesis: present, and a number.
    assert_eq!(info["final_height"], json!(0));
    assert_eq!(
        info["final_height"].as_u64(),
        lock(&node.chain).own_final_height().ok()
    );
}

#[test]
fn block_summaries_list_active_blocks_within_bounds() {
    let node = Node::new(new_chain()).unwrap();
    let address = address_for(&lock_of(&key(1)), params()).unwrap();
    let hashes = ok(&node, "generatetoaddress", json!([5, address]));

    let all = ok(&node, "getblocksummaries", json!([0, 10]));
    let all = all.as_array().unwrap();
    // Clamped to the tip: genesis and the 5 mined.
    assert_eq!(all.len(), 6);
    for (i, s) in all.iter().enumerate() {
        assert_eq!(s["height"], json!(i));
        let block = ok(&node, "getblock", json!([s["hash"]]));
        assert_eq!(s["time"], block["time"]);
        assert_eq!(s["bits"], block["bits"]);
        assert_eq!(s["algo"], block["algo"]);
        assert_eq!(s["votes"], block["votes"]);
        assert_eq!(
            s["tx_count"],
            json!(block["txids"].as_array().unwrap().len())
        );
    }
    assert_eq!(all[5]["hash"], hashes[4]);
    assert_eq!(all[1]["tx_count"], json!(1));

    // A window inside the chain, and one starting at the tip.
    let some = ok(&node, "getblocksummaries", json!([2, 2]));
    assert_eq!(some.as_array().unwrap().len(), 2);
    assert_eq!(some[0]["height"], json!(2));
    assert_eq!(some[1]["hash"], hashes[2]);
    let tip = ok(&node, "getblocksummaries", json!([5, MAX_SUMMARIES]));
    assert_eq!(tip.as_array().unwrap().len(), 1);
    // Above the tip: nothing, not an error.
    assert_eq!(ok(&node, "getblocksummaries", json!([6, 1])), json!([]));
    assert_eq!(
        ok(&node, "getblocksummaries", json!([u64::MAX, MAX_SUMMARIES])),
        json!([])
    );

    // The count's bounds.
    assert!(refused(&node, "getblocksummaries", json!([0, 0])).contains("count"));
    assert!(refused(&node, "getblocksummaries", json!([0, MAX_SUMMARIES + 1])).contains("count"));
    refused(&node, "getblocksummaries", json!([0]));
    refused(&node, "getblocksummaries", json!(["0", 1]));
}

#[test]
fn a_mempool_entry_is_found_while_waiting_and_not_after() {
    let node = Node::new(new_chain()).unwrap();
    let miner = key(1);
    let address = address_for(&lock_of(&miner), params()).unwrap();
    ok(&node, "generatetoaddress", json!([101, address]));
    let tx = {
        let chain = lock(&node.chain);
        let first = chain.block(&chain.hash_at(1).unwrap()).unwrap().unwrap();
        spend(
            &chain,
            finder_coin(&first),
            &condition(&miner),
            &[&miner],
            lock_of(&key(2)),
            70_000,
        )
    };
    let txid = ok(
        &node,
        "sendrawtransaction",
        json!([hex::encode(tx.to_bytes())]),
    );

    let entry = ok(&node, "getmempoolentry", json!([txid]));
    assert_eq!(entry["txid"], txid);
    assert_eq!(entry["fee_units"], json!(70_000));
    let to = address_for(&lock_of(&key(2)), params()).unwrap();
    assert_eq!(
        entry["outputs"],
        json!([{ "address": to, "amount_units": FINDER_SHARE - 70_000 }])
    );

    // Unknown: null, not an error. Malformed: refused.
    assert_eq!(
        ok(&node, "getmempoolentry", json!(["00".repeat(32)])),
        Value::Null
    );
    refused(&node, "getmempoolentry", json!(["xyz"]));

    // Mined: no longer waiting.
    ok(&node, "generatetoaddress", json!([1, address]));
    assert_eq!(ok(&node, "getmempoolentry", json!([txid])), Value::Null);
    let tip = ok(&node, "getblocksummaries", json!([102, 1]));
    assert_eq!(tip[0]["tx_count"], json!(2));
}
