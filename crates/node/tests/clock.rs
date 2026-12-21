//! Clock-lag monitoring (ADR 0070's addendum): a node that keeps receiving
//! new tips stamped far behind real time says so in `getblockchaininfo`,
//! and stops once blocks are back in step.

mod common;

use common::*;
use keystead_consensus::pow::mine;
use keystead_node::clock::{LAG_LIMIT_SECS, WINDOW};
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template;
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::rpc::call_in_process;
use serde_json::Value;

/// Mines a block on `node`'s tip stamped `behind` seconds before now (and
/// after its parent), and submits it.
fn mine_behind(node: &Node, behind: u64) {
    let mut block = {
        let chain = lock(&node.chain);
        let mut block = build_template(
            &chain,
            &Mempool::default(),
            lock_of(&key(1)),
            unix_now(),
            &[],
        )
        .unwrap();
        let parent = chain.entry(&chain.tip_hash()).unwrap().header.time;
        block.header.time = (unix_now() - behind).max(parent + 1);
        block
    };
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
}

fn info(node: &std::sync::Arc<Node>) -> Value {
    let Ok(info) = call_in_process(node, "getblockchaininfo", &[]) else {
        panic!("getblockchaininfo failed");
    };
    info
}

#[test]
fn blocks_stamped_far_behind_real_time_raise_the_warning_until_back_in_step() {
    let node = Node::new(new_chain()).unwrap();
    let behind = LAG_LIMIT_SECS + 200;
    // Fewer than a window's worth: not judged yet.
    for _ in 0..WINDOW - 1 {
        mine_behind(&node, behind);
    }
    assert_eq!(info(&node)["clock_lag_secs"], Value::Null);
    // A window's worth, steadily behind: the warning.
    mine_behind(&node, behind);
    let shown = info(&node);
    let lag = shown["clock_lag_secs"].as_u64().unwrap();
    assert!(lag > LAG_LIMIT_SECS && lag <= behind, "{lag}");
    let warnings = shown["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap().contains("trail real time")),
        "{warnings:?}"
    );
    // One block on time: cleared.
    mine_behind(&node, 0);
    let shown = info(&node);
    assert_eq!(shown["clock_lag_secs"], Value::Null);
    assert!(shown["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn a_lag_under_the_limit_raises_nothing() {
    let node = Node::new(new_chain()).unwrap();
    for _ in 0..2 * WINDOW {
        mine_behind(&node, LAG_LIMIT_SECS - 300);
    }
    let shown = info(&node);
    assert_eq!(shown["clock_lag_secs"], Value::Null);
    assert!(shown["warnings"].as_array().unwrap().is_empty());
}
