//! Running a helper node from the app, end to end on one regtest node
//! (owner, 2026-12-09): the self-stake and the register record through the
//! app's own steps, helper mode started for it, a stake from another wallet
//! handed to it, its votes carried and commission paid to its payout
//! address, then retired. Plus the refusals the owner listed.

use std::sync::Arc;
use std::time::Duration;

use keystead_common::address;
use keystead_consensus::{Network, SpendCondition};
use keystead_miner::FixedEnvironment;
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;

use super::helper_run::RunsOn;
use super::*;

const PASSWORD: &str = "correct horse battery";
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

struct Yes;
impl Approver for Yes {
    fn approve(&self, _: &Approval) -> Result<bool, UserError> {
        Ok(true)
    }
}

fn wallet_on(node: &Arc<Node>, dir: &std::path::Path) -> AppCore {
    std::fs::create_dir_all(dir).unwrap();
    let core = AppCore::with_environment(
        Arc::clone(node),
        dir.to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    );
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());
    core
}

/// Mines `n` blocks from `op` once stake votes are on: before each, the
/// other wallet syncs (casting its votes), the helper's thread (a tick
/// every 250 ms) gets time to sign its seats, and a block still waiting
/// for votes is tried again.
fn mine_voting(op: &AppCore, other: &AppCore, n: u32) {
    for _ in 0..n {
        let mut tries = 0;
        loop {
            let _ = other.sync();
            op.helper_tick();
            std::thread::sleep(Duration::from_millis(300));
            match op.dev_mine(1) {
                Ok(_) => break,
                Err(e) if e.contains("waiting for stake votes") && tries < 20 => tries += 1,
                Err(e) => panic!("{e}"),
            }
        }
    }
    let _ = other.sync();
}

#[test]
fn a_helper_is_created_run_delegated_to_paid_and_retired_from_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let op = wallet_on(&node, &dir.path().join("operator"));
    let staker = wallet_on(&node, &dir.path().join("staker"));
    staker.dev_mine(5).unwrap();
    op.dev_mine(160).unwrap();
    staker.sync().unwrap();

    let setup = op.helper_setup().unwrap();
    assert!(setup.available, "{:?}", setup.reason);
    assert_eq!(setup.min_self_stake, "100");
    assert!(setup.mine.is_none());

    // Below the minimum: refused in plain words.
    assert!(op
        .prepare_helper_stake("50", RunsOn::ThisComputer, None, None)
        .unwrap_err()
        .contains("at least 100"));
    // Step 1: the self-stake, voted by the helper's key.
    let preview = op
        .prepare_helper_stake("100", RunsOn::ThisComputer, None, None)
        .unwrap();
    assert_eq!(preview.action, "helper stake");
    op.confirm_staking(&Yes).unwrap();
    op.dev_mine(1).unwrap();
    let mine = op.helper_setup().unwrap().mine.unwrap();
    assert_eq!(mine.stage, "ready to register");
    assert_eq!(mine.self_stake, "100");
    let node_key: [u8; 33] = hex::decode(&mine.key).unwrap().try_into().unwrap();

    // Step 2's refusals: commission left empty, over 10%, and commission
    // paid to the helper's own key (ADR 0109 #75).
    assert!(op
        .prepare_helper_record("register", Some("op"), Some(""), None, None)
        .unwrap_err()
        .contains("Choose a commission"));
    assert!(op
        .prepare_helper_record("register", Some("op"), Some("10.5"), None, None)
        .unwrap_err()
        .contains("0 to 10"));
    let own_key_address = address::encode(
        Network::Regtest.params().hrp,
        &SpendCondition::single(node_key).lock_hash().0,
    )
    .unwrap();
    assert!(op
        .prepare_helper_record(
            "register",
            Some("op"),
            Some("5"),
            Some(&own_key_address),
            None
        )
        .unwrap_err()
        .contains("own key"));

    // Registered at 5%, paid to an address of the wallet the operator
    // typed (not the form's default), so an update can be seen keeping it.
    let typed = op.new_address("helper commission").unwrap().address;
    let preview = op
        .prepare_helper_record("register", Some("op helper"), Some("5"), Some(&typed), None)
        .unwrap();
    assert_eq!(preview.commission_percent.as_deref(), Some("5.00"));
    op.confirm_helper_record(&Yes).unwrap();
    op.dev_mine(1).unwrap();
    let mine = op.helper_setup().unwrap().mine.unwrap();
    assert!(mine.registered);
    assert_eq!(mine.commission_percent.as_deref(), Some("5.00"));
    assert_eq!(mine.next_seq, 2);

    // Helper mode starts for it on this computer.
    op.helper_tick();
    assert!(node.service_info().is_some(), "helper mode didn't start");

    // Another wallet's stake, and the operator's own ordinary stake, so
    // enough stake votes; then the stake is handed to the helper.
    staker.prepare_stake("10").unwrap();
    staker.confirm_staking(&Yes).unwrap();
    op.prepare_stake("10").unwrap();
    op.confirm_staking(&Yes).unwrap();
    mine_voting(&op, &staker, 36);
    let view = staker.helper_nodes().unwrap();
    let stake_id = view.stakes[0].id.clone();
    staker
        .prepare_delegation(std::slice::from_ref(&stake_id), Some(&mine.key))
        .unwrap();
    staker.confirm_delegation(&Yes).unwrap();
    mine_voting(&op, &staker, 1);
    let blocks = staker.helper_nodes().unwrap().blocks_until_boundary;
    mine_voting(&op, &staker, u32::try_from(blocks).unwrap() + 1);
    let mine = op.helper_setup().unwrap().mine.unwrap();
    assert_eq!(mine.delegations, 1, "{mine:?}");
    assert_eq!(mine.delegated, "10");

    // Its votes are carried, and commission arrives at the payout address.
    mine_voting(&op, &staker, 60);
    let mine = op.helper_setup().unwrap().mine.unwrap();
    assert!(mine.votes_signed.unwrap_or(0) > 0, "{mine:?}");
    assert!(
        mine.commission_earned.as_deref().is_some_and(|c| c != "0"),
        "{mine:?}"
    );

    // A commission rise is previewed with when it applies (ADR 0057).
    let height = lock(&node.chain).height();
    let rise = op
        .prepare_helper_record("update", Some("op helper"), Some("7"), None, None)
        .unwrap();
    let p = Network::Regtest.params();
    assert_eq!(
        rise.commission_from,
        Some(helper_run::commission_from(
            height + 1,
            500,
            700,
            p.epoch_length,
            p.unbonding_delay
        ))
    );
    op.confirm_helper_record(&Yes).unwrap();
    mine_voting(&op, &staker, 1);
    let mine = op.helper_setup().unwrap().mine.unwrap();
    // What consensus decided is what the preview said.
    assert_eq!(mine.pending_commission_from, rise.commission_from);
    // The update kept the registered name and payout (review M2).
    let registered = lock(&node.chain).delegation_state().unwrap().nodes[&node_key].clone();
    assert_eq!(registered.address, b"op helper".to_vec());
    assert_eq!(
        registered.reward_lock.0,
        address::decode(Network::Regtest.params().hrp, &typed).unwrap()
    );

    // Locking the wallet stops helper mode and forgets its key (review
    // H1); unlocking starts it again.
    op.lock_wallet();
    assert!(
        node.service_info().is_none(),
        "helper ran on with the wallet locked"
    );
    op.helper_tick();
    assert!(node.service_info().is_none());
    op.unlock(PASSWORD).unwrap();
    op.helper_tick();
    assert!(
        node.service_info().is_some(),
        "helper didn't start again on unlock"
    );

    // Retire: helper mode keeps running while its key still has votes to
    // sign (delegators until the boundary, the self-stake until unstaked).
    op.prepare_helper_record("retire", None, None, None, None)
        .unwrap();
    op.confirm_helper_record(&Yes).unwrap();
    mine_voting(&op, &staker, 1);
    assert_eq!(op.helper_setup().unwrap().mine.unwrap().stage, "retiring");
    op.helper_tick();
    assert!(
        node.service_info().is_some(),
        "helper mode stopped while its key still had votes to sign"
    );

    // Registering again once it has left: the record number follows the
    // tombstone (review M3).
    let blocks = staker.helper_nodes().unwrap().blocks_until_boundary;
    mine_voting(&op, &staker, u32::try_from(blocks).unwrap() + 1);
    assert!(!op.helper_setup().unwrap().mine.unwrap().registered);
    op.prepare_helper_record("register", Some("op again"), Some("3"), None, None)
        .unwrap();
    op.confirm_helper_record(&Yes).unwrap();
    mine_voting(&op, &staker, 1);
    let mine = op.helper_setup().unwrap().mine.unwrap();
    assert!(mine.registered, "{mine:?}");
    assert_eq!(mine.commission_percent.as_deref(), Some("3.00"));
}

/// A self-stake review the user cancels leaves no helper behind (review
/// M4); a wallet that doesn't hold the registered key says so, runs
/// nothing and makes no new key (review M1).
#[test]
fn a_cancelled_stake_leaves_nothing_and_a_lost_key_is_said() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let op = wallet_on(&node, &dir.path().join("operator"));
    op.dev_mine(160).unwrap();
    op.prepare_helper_stake("100", RunsOn::ThisComputer, None, None)
        .unwrap();
    op.cancel_staking();
    assert!(op.helper_setup().unwrap().mine.is_none());
    assert!(!dir.path().join("operator").join("helper.json").exists());

    // Staked for real; then the settings land beside a wallet without the
    // key (as after a restore in the same folder).
    op.prepare_helper_stake("100", RunsOn::ThisComputer, None, None)
        .unwrap();
    op.confirm_staking(&Yes).unwrap();
    let helper_json = dir.path().join("operator").join("helper.json");
    assert!(helper_json.exists());
    let other = wallet_on(&node, &dir.path().join("other"));
    std::fs::copy(&helper_json, dir.path().join("other").join("helper.json")).unwrap();
    let mine = other.helper_setup().unwrap().mine.unwrap();
    assert_eq!(mine.stage, "key missing");
    other.helper_tick();
    assert!(node.service_info().is_none());
    let err = other
        .prepare_helper_record("register", Some("x"), Some("5"), None, None)
        .unwrap_err();
    assert!(err.contains("doesn't hold the key"), "{err}");
}

/// What the screen gets holds the helper's public key and nothing that
/// could be its secret.
#[test]
fn the_helper_key_never_reaches_the_page() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let op = wallet_on(&node, &dir.path().join("operator"));
    op.dev_mine(160).unwrap();
    op.prepare_helper_stake("100", RunsOn::ThisComputer, None, None)
        .unwrap();
    op.confirm_staking(&Yes).unwrap();
    let json = serde_json::to_string(&op.helper_setup().unwrap()).unwrap();
    let key = op.helper_setup().unwrap().mine.unwrap().key;
    assert_eq!(key.len(), 66);
    // No 64-hex run (a secret's size) outside the 66-hex public key.
    let without_key = json.replace(&key, "");
    let hex_run = without_key
        .as_bytes()
        .split(|b| !b.is_ascii_hexdigit())
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0);
    assert!(hex_run < 64, "{json}");
    // And the key isn't a file of its own in the wallet's folder.
    for entry in std::fs::read_dir(dir.path().join("operator")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains("helper") || name == "helper.json", "{name}");
    }
    let file = std::fs::read_to_string(dir.path().join("operator").join("helper.json")).unwrap();
    assert!(!file.contains("secret"), "{file}");
}

/// Mainnet: nothing until delegation opens there (ADR 0116), and the
/// screen says at which block.
#[test]
fn on_mainnet_helpers_wait_for_delegation_to_open() {
    let dir = tempfile::tempdir().unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Mainnet.params()).unwrap();
    let node = Node::new(chain).unwrap();
    std::fs::create_dir_all(dir.path().join("w")).unwrap();
    let core = AppCore::with_environment(
        Arc::clone(&node),
        dir.path().join("w"),
        FAST,
        Arc::new(FixedEnvironment::default()),
    );
    let setup = core.helper_setup().unwrap();
    assert!(!setup.available);
    assert_eq!(setup.opens_at, Some(helper_run::MAINNET_HELPERS_PLANNED_AT));
    assert!(setup.reason.unwrap().contains("20160"));
    assert!(core
        .prepare_helper_stake("100", RunsOn::ThisComputer, None, None)
        .unwrap_err()
        .contains("20160"));
}
