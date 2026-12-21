//! `getreleasecheckpoint` (ADR 0066 #5): the values a
//! release's `assumed_checkpoint` and `min_chain_work` need, read from the
//! chain, and its refusals.

mod common;

use std::sync::Arc;

use common::*;
use keystead_node::node::{lock, Node};
use keystead_node::rpc::call_in_process;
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

fn node_with(blocks: u64) -> Arc<Node> {
    let node = Node::new(new_chain()).unwrap();
    let address = address_for(&lock_of(&key(1)), params()).unwrap();
    ok(&node, "generatetoaddress", json!([blocks, address]));
    node
}

#[test]
fn the_checkpoint_matches_what_the_chain_reports() {
    let period = params().voter_period;
    let node = node_with(130);
    // Nothing final on a mining-only regtest chain: the latest period
    // start at least 100 below the tip.
    let cp = ok(&node, "getreleasecheckpoint", json!([]));
    let height = (130 - 100) / period * period;
    assert_eq!(cp["height"], json!(height));
    assert_eq!(cp["final"], json!(false));
    assert_eq!(cp["depth"], json!(130 - height));
    assert_eq!(cp["network"], json!("regtest"));

    let chain = lock(&node.chain);
    let hash = chain.hash_at(height).unwrap();
    assert_eq!(cp["hash"], json!(hash.to_string()));
    let issued = chain.block_issued(&hash).unwrap().units();
    assert!(issued > 0);
    assert_eq!(cp["issued_units"], json!(issued));
    let mut work = [0u8; 64];
    chain
        .entry(&hash)
        .unwrap()
        .chain_work
        .to_big_endian(&mut work);
    assert_eq!(cp["chain_work"], json!(hex::encode(work)));
    let root = chain.stake_root_at(height - period).unwrap().unwrap();
    drop(chain);
    assert_eq!(cp["stake_root"]["root"], json!(root.hash().to_string()));
    assert_eq!(cp["stake_root"]["minted_units"], json!(root.minted));
    // The root getstakeroot gives for the period before.
    let by_rpc = ok(&node, "getstakeroot", json!([height - period]));
    assert_eq!(cp["stake_root"]["root"], by_rpc["root"]);

    // The snippet carries the same values in params.rs's syntax.
    let snippet = cp["rust_snippet"].as_str().unwrap();
    assert!(snippet.contains("assumed_checkpoint: Some(AssumedCheckpoint {"));
    assert!(snippet.contains(&format!("height: {height},")));
    assert!(snippet.contains(&format!("hash: Hash256(hex32(\"{hash}\")),")));
    assert!(snippet.contains(&format!("top: Hash256(hex32(\"{}\")),", root.top)));
    assert!(snippet.contains(&format!("minted: {},", root.minted)));
    assert!(snippet.contains(&format!("issued: Amount::from_units({issued}),")));
    assert!(snippet.contains("min_chain_work: U512([0x"));
    assert!(snippet.contains("not final"));

    // An explicit deep enough height gives the same answer.
    assert_eq!(ok(&node, "getreleasecheckpoint", json!([height])), cp);
    assert_eq!(ok(&node, "getreleasecheckpoint", json!([null])), cp);
}

#[test]
fn heights_off_a_period_start_too_shallow_or_too_high_are_refused() {
    let period = params().voter_period;
    let node = node_with(130);
    let off = refused(&node, "getreleasecheckpoint", json!([period + 1]));
    assert!(off.contains("voter period"), "{off}");
    let zero = refused(&node, "getreleasecheckpoint", json!([0]));
    assert!(zero.contains("voter period"), "{zero}");
    let high = refused(&node, "getreleasecheckpoint", json!([140]));
    assert!(high.contains("beyond the chain tip"), "{high}");
    // 40 is a period start but only 90 below the tip.
    let shallow = refused(&node, "getreleasecheckpoint", json!([40]));
    assert!(shallow.contains("isn't final"), "{shallow}");
    let text = refused(&node, "getreleasecheckpoint", json!(["twenty"]));
    assert!(text.contains("must be a number"), "{text}");
}

#[test]
fn a_young_chain_has_no_checkpoint_yet() {
    let node = node_with(50);
    let young = refused(&node, "getreleasecheckpoint", json!([]));
    assert!(young.contains("at least 100"), "{young}");
}
