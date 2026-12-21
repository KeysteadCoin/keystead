//! Delegating a stake to a helper node from the app, end to end on one
//! regtest node (ADR 0075, owner 2026-11-26): an operator's stake under a
//! node key and its registration, built and signed as `kstd-keytool
//! register-node` does; then the wallet hands its stake's votes over,
//! takes them back, and is alerted to a record it didn't send.

use std::sync::Arc;

use keystead_common::Amount;
use keystead_consensus::delegation::{NodeAction, NodeRecord, NODE_RECORD};
use keystead_consensus::pow::mine;
use keystead_consensus::{
    Block, LockHash, Network, OutPoint, SpendCondition, SpendPath, Tx, TxExtension, TxIn, TxOut,
    Witness,
};
use keystead_miner::FixedEnvironment;
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::service_key::ServiceKey;
use keystead_wallet_core::{sign_input, SecretKey};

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

fn params() -> &'static keystead_consensus::Params {
    Network::Regtest.params()
}

fn operator() -> SecretKey {
    SecretKey::from_bytes(&[5; 32]).unwrap()
}

fn op_condition() -> SpendCondition {
    SpendCondition::single(operator().public_key())
}

fn op_lock() -> LockHash {
    op_condition().lock_hash()
}

/// Mines one block paying `finder` (votes are off throughout: two stakes,
/// below regtest's three).
fn mine_to(node: &Arc<Node>, finder: LockHash) -> Block {
    let mut block = keystead_node::work::template(node, finder).unwrap();
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    block
}

/// A version 3 transaction spending the operator's `coins` to `outputs`
/// (the last one takes what is left, less the fee), with `extensions`
/// built for its first input.
fn op_tx(
    node: &Arc<Node>,
    coins: &[OutPoint],
    mut outputs: Vec<TxOut>,
    extensions: impl FnOnce(&OutPoint) -> Vec<TxExtension>,
) -> Tx {
    let spent: Vec<TxOut> = {
        let chain = lock(&node.chain);
        coins
            .iter()
            .map(|c| chain.utxo(c).unwrap().unwrap().output)
            .collect()
    };
    let total: u64 = spent.iter().map(|o| o.amount.units()).sum();
    let paid: u64 = outputs.iter().map(|o| o.amount.units()).sum();
    outputs.push(TxOut::pay(
        Amount::from_units(total - paid - 100_000),
        op_lock(),
    ));
    let mut tx = Tx {
        version: keystead_consensus::TX_VERSION_EXTENSIONS,
        inputs: coins
            .iter()
            .map(|c| TxIn {
                prevout: *c,
                witness: Witness {
                    condition: op_condition(),
                    sigs: vec![],
                    path: SpendPath::Direct,
                },
            })
            .collect(),
        outputs,
        lock_time: 0,
        extensions: extensions(&coins[0]),
    };
    for (i, coin) in spent.iter().enumerate() {
        sign_input(&mut tx, i, coin, &op_condition(), &[&operator()], params()).unwrap();
    }
    tx
}

#[test]
fn a_stake_is_handed_to_a_helper_node_and_taken_back_from_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let key_file = dir.path().join("node.secret");
    std::fs::write(&key_file, format!("{}\n", hex::encode([7u8; 32]))).unwrap();
    let service = ServiceKey::load(&key_file, Network::Regtest).unwrap();
    let node_key = service.public_key();
    let wallet_dir = dir.path().join("wallet");
    std::fs::create_dir_all(&wallet_dir).unwrap();
    let chain = Chain::open(Box::new(MemoryStore::default()), params()).unwrap();
    let node = Node::new(chain).unwrap();
    let core = AppCore::with_environment(
        Arc::clone(&node),
        wallet_dir.clone(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    );
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());

    // The operator's coins (32 blocks), matured under the wallet's blocks.
    let op_coins: Vec<OutPoint> = (0..32)
        .map(|_| OutPoint {
            txid: mine_to(&node, op_lock()).txs[0].txid(),
            vout: 2,
        })
        .collect();
    core.dev_mine(110).unwrap();

    // No helper registered yet: the list is empty, and naming one is refused.
    let view = core.helper_nodes().unwrap();
    assert!(view.available, "{:?}", view.reason);
    assert!(view.helpers.is_empty());

    // The operator's 100 KSTD self-stake under the node key, then the
    // registration, signed by the key file (5%, as the seeds).
    let amount = Amount::from_units(100 * keystead_common::COIN);
    let stake = TxOut {
        amount,
        lock: op_lock(),
        kind: keystead_consensus::bls::sign::stake_kind(
            params(),
            9,
            &op_lock(),
            node_key,
            op_lock(),
            amount,
        ),
    };
    let stake_tx = op_tx(&node, &op_coins, vec![stake], |_| Vec::new());
    let change = OutPoint {
        txid: stake_tx.txid(),
        vout: 1,
    };
    node.submit_tx(stake_tx, None).unwrap();
    core.dev_mine(1).unwrap();
    let height = lock(&node.chain).height();
    let register = op_tx(&node, &[change], vec![], |anchor| {
        let mut record = NodeRecord {
            action: NodeAction::Register,
            node_key,
            seq: 1,
            expires: u32::try_from(height + 5).unwrap(),
            reward_lock: op_lock(),
            commission: 500,
            services: 0,
            address: b"test helper".to_vec(),
            sig: [0; 64],
        };
        service.sign_record(&mut record, anchor).unwrap();
        vec![TxExtension {
            kind: NODE_RECORD,
            data: keystead_common::Encode::to_bytes(&record),
        }]
    });
    node.submit_tx(register, None).unwrap();

    // The wallet's own stake, mined with the registration.
    core.prepare_stake("10").unwrap();
    core.confirm_staking(&Yes).unwrap();
    core.dev_mine(1).unwrap();

    let view = core.helper_nodes().unwrap();
    assert_eq!(view.helpers.len(), 1);
    let helper = &view.helpers[0];
    assert_eq!(helper.key, hex::encode(node_key));
    assert_eq!(helper.name, "test helper");
    assert!(!helper.founder_run);
    assert_eq!(helper.commission_percent, "5.00");
    assert_eq!(helper.status, "starting");
    assert_eq!(helper.self_stake, "100");
    assert_eq!(view.stakes.len(), 1);
    let stake_id = view.stakes[0].id.clone();
    assert!(view.stakes[0].delegable);
    assert_eq!(view.stakes[0].current, None);

    // The cap needs a governing snapshot with eligible stake: wait for the
    // node's stake to count, then a period.
    core.dev_mine(35).unwrap();

    // Refused: an unknown helper; taking back votes the wallet still holds.
    let unknown = hex::encode(SecretKey::from_bytes(&[8; 32]).unwrap().public_key());
    assert!(core
        .prepare_delegation(std::slice::from_ref(&stake_id), Some(&unknown))
        .unwrap_err()
        .contains("isn't registered"));
    assert!(core
        .prepare_delegation(std::slice::from_ref(&stake_id), None)
        .unwrap_err()
        .contains("already votes from this wallet"));

    // Hand it over.
    let preview = core
        .prepare_delegation(std::slice::from_ref(&stake_id), Some(&helper.key))
        .unwrap();
    assert_eq!(preview.action, "delegate");
    // Named with its key beside it (review L2).
    assert!(preview
        .helper
        .as_deref()
        .unwrap()
        .starts_with("test helper · "));
    assert_eq!(preview.commission_percent.as_deref(), Some("5.00"));
    assert_eq!(preview.amount, "10");
    core.confirm_delegation(&Yes).unwrap();
    // While it waits for a block, another change for the stake is refused
    // in plain words (review L3).
    assert!(core
        .prepare_delegation(std::slice::from_ref(&stake_id), None)
        .unwrap_err()
        .contains("still waiting for a block"));
    core.dev_mine(1).unwrap();
    let view = core.helper_nodes().unwrap();
    assert_eq!(view.stakes[0].pending.as_deref(), Some(helper.key.as_str()));
    // This wallet sent it: no alert.
    assert!(core.delegation_tick().is_empty());
    // Asking again for the same helper is refused.
    assert!(core
        .prepare_delegation(std::slice::from_ref(&stake_id), Some(&helper.key))
        .unwrap_err()
        .contains("already goes to"));

    // At the next epoch boundary it applies.
    let blocks = view.blocks_until_boundary;
    core.dev_mine(u32::try_from(blocks).unwrap() + 1).unwrap();
    let view = core.helper_nodes().unwrap();
    assert_eq!(view.stakes[0].current.as_deref(), Some(helper.key.as_str()));
    assert_eq!(view.stakes[0].pending, None);
    assert_eq!(view.helpers[0].claimed, "110");

    // Take it back.
    let preview = core
        .prepare_delegation(std::slice::from_ref(&stake_id), None)
        .unwrap();
    assert_eq!(preview.action, "revoke");
    core.confirm_delegation(&Yes).unwrap();
    core.dev_mine(1).unwrap();
    assert_eq!(
        core.helper_nodes().unwrap().stakes[0].pending.as_deref(),
        Some("revoke")
    );
    assert!(core.delegation_tick().is_empty());

    // The same `seq` as this wallet's record but another target (someone
    // with the vote key won the race, review M1): told.
    let raced = format!(r#"{{"signed":{{"{stake_id}":[2,"{}"]}}}}"#, helper.key);
    std::fs::write(wallet_dir.join("delegations.json"), raced).unwrap();
    let told = core.delegation_tick();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(core.delegation_tick().is_empty());

    // A record this wallet didn't send (as its own record of what it
    // signed being behind the chain shows): told once, as a security
    // notice with the way out.
    std::fs::write(wallet_dir.join("delegations.json"), br#"{"signed":{}}"#).unwrap();
    let told = core.delegation_tick();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].kind, NoticeKind::Security);
    assert!(told[0].body.contains("unstake it"), "{}", told[0].body);
    assert!(core.delegation_tick().is_empty());
}
