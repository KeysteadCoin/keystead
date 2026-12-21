//! The light client derives delegation (`docs/spec/delegation.md` §5): a
//! chain where a service node registers, a stake delegates to it, the node
//! votes for it and takes its commission, and the delegation is revoked.
//! From genesis, and from a checkpoint taken while the delegation stands,
//! the client derives exactly the roots the full node fixed (voter keys,
//! commissions, the registry and the minted total all committed), and
//! fails no derivation.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::delegation::{
    DelegationEntry, DelegationRecord, NodeAction, NodeRecord, DELEGATION_RECORD, NODE_RECORD,
};
use keystead_consensus::filter::filter_root;
use keystead_consensus::params::AssumedCheckpoint;
use keystead_consensus::pow::mine;
use keystead_consensus::tx::{SpendCondition, TxIn, TxOut, Witness};
use keystead_consensus::vote::{Vote, COMMITTEE_SIZE};
use keystead_consensus::{
    Block, LockHash, Network, OutPoint, Params, Tx, TxExtension, TX_VERSION_EXTENSIONS,
};
use keystead_light::{HeaderChain, LightSource};
use keystead_node::chain::Chain;
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template;
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{sign_input, SecretKey, Wallet};
use secp256k1::{Message, SECP256K1};

const COIN: u64 = 100_000_000;
const NODE: u8 = 20;
const DELEGATOR: u8 = 21;
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

fn params() -> &'static Params {
    Network::Regtest.params()
}

fn key(n: u8) -> SecretKey {
    SecretKey::from_bytes(&[n; 32]).unwrap()
}

fn pubkey(n: u8) -> [u8; 33] {
    key(n).public_key()
}

fn condition(n: u8) -> SpendCondition {
    SpendCondition::single(pubkey(n))
}

fn lock_of(n: u8) -> LockHash {
    condition(n).lock_hash()
}

fn sign(n: u8, digest: Hash256) -> [u8; 64] {
    let secret = secp256k1::SecretKey::from_slice(&[n; 32]).unwrap();
    SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &secret)
        .serialize_compact()
}

/// The finder output of a block mined without votes: after the two fund
/// outputs.
fn finder_coin(block: &Block) -> OutPoint {
    OutPoint {
        txid: block.txs[0].txid(),
        vout: 2,
    }
}

struct World {
    chain: Chain,
    coins: Vec<OutPoint>,
    signers: BTreeMap<[u8; 33], u8>,
}

impl World {
    fn new() -> Self {
        let mut chain = Chain::open(Box::new(MemoryStore::default()), params()).unwrap();
        let mut coins = Vec::new();
        for _ in 0..160 {
            let mut block =
                build_template(&chain, &Mempool::default(), lock_of(1), unix_now(), &[]).unwrap();
            mine(&mut block.header, params()).unwrap();
            chain.accept_block(&block, unix_now()).unwrap();
            coins.push(finder_coin(&block));
        }
        coins.truncate(60);
        let signers = [NODE, DELEGATOR, 22, 23]
            .into_iter()
            .map(|n| (pubkey(n), n))
            .collect();
        World {
            chain,
            coins,
            signers,
        }
    }

    fn tx(
        &mut self,
        count: usize,
        mut outputs: Vec<TxOut>,
        extensions: impl FnOnce(&OutPoint) -> Vec<TxExtension>,
    ) -> Tx {
        let coins: Vec<OutPoint> = self.coins.drain(..count).collect();
        let spent: Vec<TxOut> = coins
            .iter()
            .map(|c| self.chain.utxo(c).unwrap().unwrap().output)
            .collect();
        let total: u64 = spent.iter().map(|o| o.amount.units()).sum();
        let used: u64 = outputs.iter().map(|o| o.amount.units()).sum();
        outputs.push(TxOut::pay(Amount::from_units(total - used), lock_of(1)));
        let mut tx = Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: coins
                .iter()
                .map(|c| TxIn {
                    prevout: *c,
                    witness: Witness::direct(condition(1), vec![]),
                })
                .collect(),
            outputs,
            lock_time: 0,
            extensions: extensions(&coins[0]),
        };
        for (i, coin) in spent.iter().enumerate() {
            sign_input(&mut tx, i, coin, &condition(1), &[&key(1)], params()).unwrap();
        }
        tx
    }

    fn mine(&mut self, extra: Vec<Tx>) {
        self.mine_voting(extra, true);
    }

    /// The next block, its votes on the tip all `approve` (all rejecting
    /// cancels the tip; then `extra` must be empty).
    fn mine_voting(&mut self, extra: Vec<Tx>, approve: bool) {
        let tip = self.chain.tip_hash();
        let votes: Vec<Vote> = if self.chain.voting_in_force(&tip).unwrap() {
            let voters = self.chain.voters_for(&tip).unwrap();
            voters
                // Drawn by the tip's seed; the votes sign its id (ADR 0114).
                .ranking(self.chain.seed_of(&tip).unwrap().as_hash(), COMMITTEE_SIZE)
                .iter()
                .map(|member| Vote {
                    stake: member.outpoint,
                    block: tip,
                    approve,
                    signals: 0,
                    sig: sign(
                        self.signers[&member.voter_key],
                        Vote::digest(params().magic, &member.outpoint, &tip, approve, 0),
                    ),
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut block = build_template(
            &self.chain,
            &Mempool::default(),
            LockHash([9; 32]),
            unix_now(),
            &votes,
        )
        .unwrap();
        block.txs.extend(extra);
        block.header.merkle_root = block.compute_merkle_root();
        block.header.filter_root = filter_root(&block, &self.chain.tip_filter_root());
        mine(&mut block.header, params()).unwrap();
        self.chain.accept_block(&block, unix_now()).unwrap();
    }

    fn mine_to(&mut self, height: u64) {
        while self.chain.height() < height {
            self.mine(Vec::new());
        }
    }
}

fn stake_out(kstd: u64, voter: u8, reward: u8) -> TxOut {
    let amount = Amount::from_units(kstd * COIN);
    let lock = lock_of(1);
    TxOut {
        amount,
        lock,
        // A finality key per stake owner, with a valid deposit signature.
        kind: keystead_consensus::bls::sign::stake_kind(
            params(),
            voter,
            &lock,
            pubkey(voter),
            lock_of(reward),
            amount,
        ),
    }
}

fn register(anchor: &OutPoint) -> Vec<TxExtension> {
    node_record(NodeAction::Register, 1, 170, 1_000, anchor)
}

fn node_record(
    action: NodeAction,
    seq: u32,
    expires: u32,
    commission: u16,
    anchor: &OutPoint,
) -> Vec<TxExtension> {
    let retire = action == NodeAction::Retire;
    let mut record = NodeRecord {
        action,
        node_key: pubkey(NODE),
        seq,
        expires,
        reward_lock: if retire {
            LockHash([0; 32])
        } else {
            lock_of(40)
        },
        commission,
        services: 0,
        address: Vec::new(),
        sig: [0; 64],
    };
    record.sig = sign(NODE, record.digest(params().magic, anchor));
    vec![TxExtension {
        kind: NODE_RECORD,
        data: record.to_bytes(),
    }]
}

fn delegate(
    stake: OutPoint,
    target: [u8; 33],
    seq: u32,
    expires: u32,
    anchor: &OutPoint,
) -> Vec<TxExtension> {
    let mut entry = DelegationEntry {
        stake,
        target,
        seq,
        expires,
        sig: [0; 64],
    };
    entry.sig = sign(DELEGATOR, entry.digest(params().magic, anchor));
    vec![TxExtension {
        kind: DELEGATION_RECORD,
        data: DelegationRecord {
            entries: vec![entry],
        }
        .to_bytes(),
    }]
}

/// The chain of the node test: stakes at 161, registration at 162,
/// delegation at 192 (in effect from 210's period), revocation at 215
/// (back from 230's), a commission update at 225 that 226's votes cancel,
/// the node retiring at 232 (gone at the boundary at 240, leaving a
/// tombstone), then on to 260.
fn delegation_chain() -> Chain {
    let mut w = World::new();
    let stakes = w.tx(
        45,
        vec![
            stake_out(100, NODE, 30),
            stake_out(10, DELEGATOR, 31),
            stake_out(10, 22, 32),
            stake_out(10, 23, 33),
        ],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    w.mine(vec![stakes]);
    let reg = w.tx(1, vec![], register);
    w.mine(vec![reg]);
    w.mine_to(191);
    let d = w.tx(1, vec![], |a| delegate(delegated, pubkey(NODE), 1, 200, a));
    w.mine(vec![d]);
    w.mine_to(214);
    let r = w.tx(1, vec![], |a| delegate(delegated, [0; 33], 2, 220, a));
    w.mine(vec![r]);
    w.mine_to(224);
    let update = w.tx(1, vec![], |a| {
        node_record(NodeAction::Update, 2, 230, 500, a)
    });
    w.mine(vec![update]);
    w.mine_voting(Vec::new(), false);
    w.mine_to(231);
    let retire = w.tx(1, vec![], |a| node_record(NodeAction::Retire, 2, 240, 0, a));
    w.mine(vec![retire]);
    w.mine_to(260);
    let state = w.chain.delegation_state().unwrap();
    assert!(state.nodes.is_empty());
    assert_eq!(
        state.tombs.get(&pubkey(NODE)),
        None,
        "cleared a boundary later"
    );
    // The node did vote for the delegator in between.
    let leaf = w
        .chain
        .voters_for(&w.chain.hash_at(215).unwrap())
        .unwrap()
        .stake(&delegated)
        .copied()
        .unwrap();
    assert_eq!((leaf.voter_key, leaf.commission), (pubkey(NODE), 1_000));
    w.chain
}

fn serve(chain: Chain) -> (Arc<Node>, SocketAddr) {
    let node = Node::new(chain).unwrap();
    let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    (node, addr)
}

fn sync(source: &LightSource) {
    let dir = tempfile::tempdir().unwrap();
    let (mut view, _) = Wallet::create(dir.path(), Network::Regtest, "password", FAST).unwrap();
    view.mark_backup_confirmed().unwrap();
    view.sync(source).unwrap();
}

/// Every period root from `from` to the tip that the client still holds
/// equals the node's; none failed.
fn roots_match(source: &LightSource, node: &Node, from: u64) -> usize {
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    let mut compared = 0;
    for height in (from..=chain.height()).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
        if let Some(root) = source.derived_root(&hash).unwrap() {
            assert_eq!(Some(root), chain.stake_root_at(height).unwrap(), "{height}");
            compared += 1;
        }
    }
    compared
}

#[test]
fn a_light_client_derives_delegation_from_genesis() {
    let (node, addr) = serve(delegation_chain());
    let source = LightSource::new(HeaderChain::in_memory(params()).unwrap(), vec![addr]);
    sync(&source);
    assert_eq!(source.started_from().unwrap(), None);
    // Recent states are kept; every one matches, and the newest is derived.
    assert!(roots_match(&source, &node, params().voter_period) >= 3);
    let chain = lock(&node.chain);
    let newest = chain.hash_at(260).unwrap();
    assert_eq!(
        source.derived_root(&newest).unwrap(),
        chain.stake_root_at(260).unwrap()
    );
    assert!(source.banned().is_empty());
}

#[test]
fn a_light_client_bootstraps_with_a_registry_from_a_checkpoint() {
    // Checkpoint at 220: the delegation stands, the registry holds the
    // node, and the revocation is pending.
    let chain = delegation_chain();
    let c = 220u64;
    let vp = params().voter_period;
    let checkpoint = AssumedCheckpoint {
        height: c,
        hash: chain.hash_at(c).unwrap(),
        root: chain.stake_root_at(c - vp).unwrap().unwrap(),
        issued: chain.block_issued(&chain.hash_at(c).unwrap()).unwrap(),
    };
    assert_eq!(chain.stake_root_at(c).unwrap().unwrap().registry_count, 1);
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(checkpoint),
        ..params().clone()
    }));
    let mut other = Chain::open(Box::new(MemoryStore::default()), with_checkpoint).unwrap();
    for height in 1..=chain.height() {
        let block = chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        other.accept_block(&block, unix_now()).unwrap();
    }
    let (node, addr) = serve(other);
    let source = LightSource::new(HeaderChain::in_memory(with_checkpoint).unwrap(), vec![addr]);
    sync(&source);
    assert_eq!(source.started_from().unwrap(), Some(c));
    assert!(roots_match(&source, &node, c) >= 3);
    let chain = lock(&node.chain);
    assert_eq!(
        source.derived_root(&chain.hash_at(260).unwrap()).unwrap(),
        chain.stake_root_at(260).unwrap()
    );
    assert!(source.banned().is_empty());
}
