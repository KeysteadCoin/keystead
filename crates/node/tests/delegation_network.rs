//! Vote delegation over a real regtest network (`docs/spec/delegation.md`
//! §8, "Multi-node regtest"): three nodes over TCP on localhost, in a line
//! (A–B–C, so A's and C's messages cross B). The service node's key signs
//! on A, the delegator's on B, two other stakers' on C, and C mines unless
//! said otherwise. Records are submitted on the signer's own node and
//! reach the miner by relay.
//!
//! Every node must agree on the registry, on the delegation taking effect
//! at the next epoch boundary (and reaching votes from the period after),
//! on the delegator being paid per vote in the coinbase with the node's
//! commission as its own output, and on the revocation taking effect at
//! the next boundary.
//!
//! Regtest: epochs of 20 blocks, voter periods of 10, stakes eligible 20
//! blocks after they're made, three eligible stakes switch voting on.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::delegation::{
    DelegationEntry, DelegationRecord, MemoryDeleg, NodeAction, NodeRecord, Pending,
    DELEGATION_RECORD, NODE_RECORD,
};
use keystead_consensus::pow::mine;
use keystead_consensus::reward::commission_of;
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::Vote;
use keystead_consensus::Network;
use keystead_consensus::{
    Block, LockHash, OutPoint, Tx, TxExtension, TxIn, TxOut, Witness, TX_VERSION_EXTENSIONS,
};
use keystead_node::miner::build_template_carrying;
use keystead_node::node::{lock, unix_now, Node, VoteError};
use keystead_node::service::ServiceNode;
use keystead_wallet_core::service_key::ServiceKey;
use keystead_wallet_core::sign_input;
use secp256k1::{Message, SECP256K1};

const COIN: u64 = 100_000_000;
/// The service node's key (its own stake's vote key too).
const NODE: u8 = 20;
/// The delegator's vote key.
const DELEGATOR: u8 = 21;
/// Two other stakers.
const OTHERS: [u8; 2] = [22, 23];
/// Where the node's commission goes.
const NODE_REWARD: u8 = 40;
/// Where the delegator's rewards go.
const DELEGATOR_REWARD: u8 = 31;
/// What each record transaction pays: the mempool wants a fee.
const FEE: u64 = 100_000;
/// The nodes: A runs the service node, B the delegator's wallet, C mines.
const A: usize = 0;
const B: usize = 1;
const C: usize = 2;

fn pubkey(n: u8) -> [u8; 33] {
    key(n).public_key()
}

/// Signs `digest` with key `n` (the same bytes as `key(n)`).
fn sign(n: u8, digest: Hash256) -> [u8; 64] {
    let secret = secp256k1::SecretKey::from_slice(&[n; 32]).unwrap();
    SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &secret)
        .serialize_compact()
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn stake_out(kstd: u64, voter: u8, reward: u8) -> TxOut {
    let amount = Amount::from_units(kstd * COIN);
    let lock = lock_of(&key(1));
    TxOut {
        amount,
        lock,
        kind: keystead_consensus::bls::sign::stake_kind(
            params(),
            voter,
            &lock,
            pubkey(voter),
            lock_of(&key(reward)),
            amount,
        ),
    }
}

fn node_ext(seq: u32, expires: u32, anchor: &OutPoint) -> TxExtension {
    let mut record = NodeRecord {
        action: NodeAction::Register,
        node_key: pubkey(NODE),
        seq,
        expires,
        reward_lock: lock_of(&key(NODE_REWARD)),
        commission: 1_000,
        services: 0,
        address: b"127.0.0.1:39333".to_vec(),
        sig: [0; 64],
    };
    record.sig = sign(NODE, record.digest(params().magic, anchor));
    TxExtension {
        kind: NODE_RECORD,
        data: record.to_bytes(),
    }
}

fn delegation_ext(
    stake: OutPoint,
    target: [u8; 33],
    seq: u32,
    expires: u32,
    anchor: &OutPoint,
) -> TxExtension {
    let mut entry = DelegationEntry {
        stake,
        target,
        seq,
        expires,
        sig: [0; 64],
    };
    entry.sig = sign(DELEGATOR, entry.digest(params().magic, anchor));
    TxExtension {
        kind: DELEGATION_RECORD,
        data: DelegationRecord {
            entries: vec![entry],
        }
        .to_bytes(),
    }
}

struct Net {
    nodes: Vec<Arc<Node>>,
    /// A runs as a helper node (ADR 0105): its service thread signs the
    /// node key's votes, not the test.
    service: Option<Arc<ServiceNode>>,
    /// The vote keys each node's staker holds.
    signers: [Vec<u8>; 3],
    /// Key 1's mature finder coins, taken in order.
    coins: Vec<OutPoint>,
}

impl Net {
    /// Three nodes in a line, and 160 blocks mined on C to key 1, synced
    /// to all.
    fn start() -> Self {
        Net::start_with(false)
    }

    /// As [`Net::start`]; with `service`, A runs `kstd-node --service-node`
    /// with the node key in a file, and the test signs nothing for it.
    fn start_with(service: bool) -> Self {
        let nodes: Vec<Arc<Node>> = (0..3).map(|_| Node::new(new_chain()).unwrap()).collect();
        let a_addr = nodes[A].listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let b_addr = nodes[B].listen("127.0.0.1:0".parse().unwrap()).unwrap();
        nodes[B].connect(a_addr).unwrap();
        nodes[C].connect(b_addr).unwrap();
        wait_for("the connections", || {
            [1, 2, 1]
                .iter()
                .zip(&nodes)
                .all(|(want, node)| node.peers().len() == *want)
        });
        let service = service.then(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("node.secret");
            std::fs::write(
                &path,
                format!(
                    "{}
",
                    hex::encode([NODE; 32])
                ),
            )
            .unwrap();
            let key = ServiceKey::load(&path, Network::Regtest).unwrap();
            assert_eq!(key.public_key(), pubkey(NODE));
            nodes[A].start_service(key)
        });
        let a_signs = if service.is_some() {
            vec![]
        } else {
            vec![NODE]
        };
        let mut net = Net {
            nodes,
            service,
            signers: [a_signs, vec![DELEGATOR], OTHERS.to_vec()],
            coins: Vec::new(),
        };
        let mut blocks = Vec::new();
        for _ in 0..160 {
            blocks.push(net.mine_paying(C, lock_of(&key(1)), &[]));
        }
        net.coins = blocks[..100].iter().map(finder_coin).collect();
        net
    }

    fn tip(&self, i: usize) -> Hash256 {
        lock(&self.nodes[i].chain).tip_hash()
    }

    fn height(&self) -> u64 {
        lock(&self.nodes[C].chain).height()
    }

    fn synced(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let heights: Vec<u64> = self.nodes.iter().map(|n| lock(&n.chain).height()).collect();
            let tips: Vec<Hash256> = (0..3).map(|i| self.tip(i)).collect();
            if tips.iter().all(|t| *t == tips[0]) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "nodes never reached one tip: heights {heights:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Each node's staker signs, on its own node, the vote of every voter
    /// on that node's tip whose snapshot leaf names one of its keys as
    /// voter key. Returns the votes and what the node said to each.
    fn sign_votes(&self) -> Vec<(usize, Vote, Result<bool, VoteError>)> {
        let mut out = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            let (tip, ranked) = {
                let chain = lock(&node.chain);
                let tip = chain.tip_hash();
                if !chain.voting_in_force(&tip).unwrap() {
                    return out;
                }
                let voters = chain.voters_for(&tip).unwrap();
                let seed = chain.seed_of(&tip).unwrap();
                (tip, voters.ranking(seed.as_hash(), voters.len()))
            };
            for member in ranked {
                let Some(&signer) = self.signers[i]
                    .iter()
                    .find(|&&n| pubkey(n) == member.voter_key)
                else {
                    continue;
                };
                let digest = Vote::digest(params().magic, &member.outpoint, &tip, true, 0);
                let vote = Vote {
                    stake: member.outpoint,
                    block: tip,
                    approve: true,
                    signals: 0,
                    sig: sign(signer, digest),
                };
                let result = node.submit_vote(vote, None);
                out.push((i, vote, result));
            }
        }
        out
    }

    /// One block: every staker votes on its node, the votes the nodes took
    /// reach `miner` by relay, and `miner` mines a block from its own pool
    /// and mempool, paying `finder`. `carried` votes are added to the
    /// template directly, as if signed on the miner's machine.
    fn mine_paying(&self, miner: usize, finder: LockHash, carried: &[Vote]) -> Block {
        self.synced();
        let node = &self.nodes[miner];
        let mut accepted = BTreeSet::new();
        for (_, vote, result) in self.sign_votes() {
            if result.is_ok() {
                accepted.insert(vote.stake);
            }
        }
        if self.service.is_some() {
            // The helper signs on its own: wait until it has every seat due
            // under its key, then for those votes to reach the miner too.
            let a = &self.nodes[A];
            wait_for("the helper node to sign its seats", || {
                a.voters_wanted()
                    .unwrap()
                    .1
                    .iter()
                    .all(|s| s.voter_key != pubkey(NODE))
            });
            accepted.extend(a.votes_for_tip().iter().map(|v| v.stake));
        }
        wait_for("the votes to reach the miner", || {
            let held: BTreeSet<OutPoint> = node.votes_for_tip().iter().map(|v| v.stake).collect();
            accepted.is_subset(&held)
        });
        let mut votes = node.votes_for_tip();
        for vote in carried {
            if !votes.iter().any(|v| v.stake == vote.stake) {
                votes.push(*vote);
            }
        }
        let mut block = {
            let chain = lock(&node.chain);
            let finality = node.finality_for(&chain);
            let mempool = lock(&node.mempool);
            build_template_carrying(&chain, &mempool, finder, unix_now(), &votes, 0, &finality)
                .unwrap()
        };
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
        self.synced();
        block
    }

    fn mine_on(&self, miner: usize) -> Block {
        self.mine_paying(miner, lock_of(&key(9)), &[])
    }

    fn mine_to(&self, miner: usize, height: u64) {
        while self.height() < height {
            self.mine_on(miner);
        }
    }

    /// The service node's machine mines. Any vote its staker signed that
    /// its own vote pool refused is carried in the template by hand; since
    /// the pool checks the snapshot leaf's `voter_key` (the node's key for
    /// a delegated stake), none is expected, and the list is normally
    /// empty.
    fn mine_on_a(&self) -> Block {
        self.synced();
        let refused: Vec<Vote> = self
            .sign_votes()
            .into_iter()
            .filter(|(i, _, result)| *i == A && result.is_err())
            .map(|(_, vote, _)| vote)
            .collect();
        self.mine_paying(A, lock_of(&key(9)), &refused)
    }

    /// A version 3 transaction spending key 1's next `count` coins into
    /// `outputs` (the rest back to key 1, less the fee), carrying the
    /// extensions built from its anchor; submitted on node `on`, and
    /// waited for until it reaches the miner's mempool.
    fn submit(
        &mut self,
        on: usize,
        miner: usize,
        count: usize,
        mut outputs: Vec<TxOut>,
        extensions: impl FnOnce(&OutPoint) -> Vec<TxExtension>,
    ) -> Tx {
        let coins: Vec<OutPoint> = self.coins.drain(..count).collect();
        let spent: Vec<TxOut> = {
            let chain = lock(&self.nodes[on].chain);
            coins
                .iter()
                .map(|c| chain.utxo(c).unwrap().unwrap().output)
                .collect()
        };
        let total: u64 = spent.iter().map(|o| o.amount.units()).sum();
        let used: u64 = outputs.iter().map(|o| o.amount.units()).sum();
        outputs.push(TxOut::pay(
            Amount::from_units(total - used - FEE),
            lock_of(&key(1)),
        ));
        let mut tx = Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: coins
                .iter()
                .map(|c| TxIn {
                    prevout: *c,
                    witness: Witness::direct(condition(&key(1)), vec![]),
                })
                .collect(),
            outputs,
            lock_time: 0,
            extensions: extensions(&coins[0]),
        };
        for (i, coin) in spent.iter().enumerate() {
            sign_input(&mut tx, i, coin, &condition(&key(1)), &[&key(1)], params()).unwrap();
        }
        let txid = self.nodes[on].submit_tx(tx.clone(), None).unwrap();
        let miner = &self.nodes[miner];
        wait_for("the transaction to reach the miner", || {
            lock(&miner.mempool).fee(&txid).is_some()
        });
        tx
    }

    /// Every node's delegation state, checked equal; node C's.
    fn agreed_state(&self) -> MemoryDeleg {
        let state = lock(&self.nodes[C].chain).delegation_state().unwrap();
        for node in &self.nodes {
            assert_eq!(lock(&node.chain).delegation_state().unwrap(), state);
        }
        state
    }

    /// The stake's leaf in the snapshot governing votes on each node's tip,
    /// checked equal on every node.
    fn agreed_leaf(&self, stake: &OutPoint) -> Stake {
        let leaf_on = |node: &Node| {
            let chain = lock(&node.chain);
            *chain
                .voters_for(&chain.tip_hash())
                .unwrap()
                .stake(stake)
                .expect("the stake is in the draw")
        };
        let leaf = leaf_on(&self.nodes[C]);
        for node in &self.nodes {
            assert_eq!(leaf_on(node), leaf);
        }
        leaf
    }

    /// A block, as each node stored it, checked equal on every node.
    fn agreed_block(&self, hash: &Hash256) -> Block {
        let block = lock(&self.nodes[C].chain).block(hash).unwrap().unwrap();
        for node in &self.nodes {
            assert_eq!(lock(&node.chain).block(hash).unwrap().unwrap(), block);
        }
        block
    }

    fn shut(&self) {
        for node in &self.nodes {
            node.request_shutdown();
        }
    }
}

fn outputs_to(block: &Block, lock: LockHash) -> Vec<(usize, u64)> {
    block.txs[0]
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, o)| o.lock == lock)
        .map(|(i, o)| (i, o.amount.units()))
        .collect()
}

/// Notes on how this test drives the network: a delegated stake's vote is
/// signed by the service node's key, and `Node::submit_vote` checks a vote
/// against the snapshot leaf's `voter_key` (the node's key while the
/// delegation governs votes), so the pool accepts and relays it. The
/// service node's machine still mines while the delegation governs votes
/// (`Net::mine_on_a`, whose by-hand list of refused votes is now normally
/// empty); every other node checks the block by consensus.
#[test]
fn delegation_over_a_three_node_network() {
    let mut net = Net::start();
    let delegator_lock = lock_of(&key(DELEGATOR_REWARD));
    let node_lock = lock_of(&key(NODE_REWARD));

    // 161: four stakes, submitted on B. The node's 100 KSTD under its own
    // key, the delegator's 10, and two others of 10.
    let stakes = net.submit(
        B,
        C,
        45,
        vec![
            stake_out(100, NODE, 30),
            stake_out(10, DELEGATOR, DELEGATOR_REWARD),
            stake_out(10, OTHERS[0], 32),
            stake_out(10, OTHERS[1], 33),
        ],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    net.mine_on(C);
    assert_eq!(net.height(), 161);

    // (a) 162: the node registers at 10%, submitted on A, mined on C.
    // Every node holds the same registry: the node in it, new, not yet
    // active.
    net.submit(A, C, 1, vec![], |a| vec![node_ext(1, 170, a)]);
    net.mine_on(C);
    let state = net.agreed_state();
    let registered = &state.nodes[&pubkey(NODE)];
    assert_eq!((registered.seq, registered.commission), (1, 1_000));
    assert_eq!(registered.reward_lock, node_lock);
    assert!(registered.new && !registered.active);
    // `getservicenodes` shows it as the registry holds it.
    let Ok(listed) = keystead_node::rpc::call_in_process(&net.nodes[A], "getservicenodes", &[])
    else {
        panic!("getservicenodes failed");
    };
    let nodes = listed["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["node_key"], hex::encode(pubkey(NODE)));
    assert_eq!(nodes[0]["commission_bp"], 1_000);
    assert_eq!(nodes[0]["new"], true);
    assert_eq!(nodes[0]["address"], "127.0.0.1:39333");
    assert_eq!(nodes[0]["self_stake_units"], 100 * keystead_common::COIN);

    // Voting is on from 190. At 192 the delegator delegates (submitted on
    // B): pending until the boundary at 200.
    net.mine_to(C, 191);
    assert_eq!(net.agreed_leaf(&delegated).voter_key, pubkey(DELEGATOR));
    net.submit(B, C, 1, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    net.mine_on(C);
    let entry = net.agreed_state().entries[&delegated];
    assert_eq!(
        (entry.seq, entry.current, entry.pending),
        (1, None, Some(Pending::To(pubkey(NODE))))
    );
    net.mine_to(C, 199);
    assert_eq!(net.agreed_state().entries[&delegated].current, None);

    // (b) 200, the boundary: the delegation applies on every node, and
    // the node is active.
    net.mine_on(C);
    let state = net.agreed_state();
    assert_eq!(
        (
            state.entries[&delegated].current,
            state.entries[&delegated].pending
        ),
        (Some(pubkey(NODE)), None)
    );
    let node_state = &state.nodes[&pubkey(NODE)];
    assert!(node_state.active && !node_state.new);
    // It reaches votes from the period after: still the delegator's key
    // through 209's snapshot, the node's from 210.
    net.mine_to(C, 209);
    assert_eq!(net.agreed_leaf(&delegated).voter_key, pubkey(DELEGATOR));
    net.mine_on(C);
    let leaf = net.agreed_leaf(&delegated);
    assert_eq!(leaf.voter_key, pubkey(NODE));
    assert_eq!(leaf.commission, 1_000);
    assert_eq!(leaf.node_reward_lock, node_lock);

    // (c) 211: the node signs the delegated stake's vote; the block pays
    // the delegator its net less 10% and the node the 10%, as the next
    // output, and every node stored the same block.
    let block = net.mine_on_a();
    let block = net.agreed_block(&block.id());
    assert!(block.votes.iter().any(|v| v.stake == delegated));
    let paid = outputs_to(&block, delegator_lock);
    let commission = outputs_to(&block, node_lock);
    assert_eq!((paid.len(), commission.len()), (1, 1));
    assert_eq!(
        commission[0].0,
        paid[0].0 + 1,
        "commission follows its vote"
    );
    let (net_reward, c) = (paid[0].1 + commission[0].1, commission[0].1);
    assert!(c > 0);
    assert_eq!(
        c,
        commission_of(Amount::from_units(net_reward), 1_000).units()
    );

    // 215: the delegator revokes (submitted on B; mined on A, which still
    // carries the node's votes): pending until 220.
    while net.height() < 214 {
        net.mine_on_a();
    }
    net.submit(B, A, 1, vec![], |a| {
        vec![delegation_ext(delegated, [0; 33], 2, 220, a)]
    });
    net.mine_on_a();
    let entry = net.agreed_state().entries[&delegated];
    assert_eq!(
        (entry.seq, entry.current, entry.pending),
        (2, Some(pubkey(NODE)), Some(Pending::Revoke))
    );
    while net.height() < 219 {
        net.mine_on_a();
    }
    assert_eq!(
        net.agreed_state().entries[&delegated].current,
        Some(pubkey(NODE))
    );

    // (d) 220, the boundary: revoked on every node; the node still signs
    // through 229's snapshot, and the delegator from 230.
    net.mine_on_a();
    let entry = net.agreed_state().entries[&delegated];
    assert_eq!((entry.current, entry.pending), (None, None));
    while net.height() < 229 {
        net.mine_on_a();
    }
    assert_eq!(net.agreed_leaf(&delegated).voter_key, pubkey(NODE));
    net.mine_on_a();
    let leaf = net.agreed_leaf(&delegated);
    assert_eq!((leaf.voter_key, leaf.commission), (pubkey(DELEGATOR), 0));
    // 231, mined on C again: the delegator's own vote, signed on B, is
    // relayed and carried, and no commission is paid.
    let block = net.mine_on(C);
    let block = net.agreed_block(&block.id());
    assert!(block.votes.iter().any(|v| v.stake == delegated));
    assert!(outputs_to(&block, node_lock).is_empty());

    // Every node committed the same stake roots (registry included) at
    // each boundary and period start crossed.
    for height in [180, 190, 200, 210, 220, 230] {
        let root = lock(&net.nodes[C].chain).stake_root_at(height).unwrap();
        assert!(root.is_some(), "a stake root at {height}");
        for node in &net.nodes {
            assert_eq!(lock(&node.chain).stake_root_at(height).unwrap(), root);
        }
    }
    net.shut();
}

/// The relay path for a delegated vote: the service node's key signs the
/// delegated stake's vote on A, and it reaches the miner C by relay like
/// any other vote (delegation.md §4: a vote is valid under its leaf's voter
/// key). The pool once checked the stake's own `vote_key`: it refused this
/// vote, and took the delegator's own, which consensus refuses, so a
/// template carrying it was an invalid block. Both are checked here.
#[test]
fn a_delegated_vote_signed_by_the_node_is_relayed() {
    let mut net = Net::start();
    let stakes = net.submit(
        B,
        C,
        45,
        vec![
            stake_out(100, NODE, 30),
            stake_out(10, DELEGATOR, DELEGATOR_REWARD),
            stake_out(10, OTHERS[0], 32),
            stake_out(10, OTHERS[1], 33),
        ],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    net.mine_on(C);
    net.submit(A, C, 1, vec![], |a| vec![node_ext(1, 170, a)]);
    net.mine_on(C);
    net.mine_to(C, 191);
    net.submit(B, C, 1, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    net.mine_to(C, 210);
    assert_eq!(net.agreed_leaf(&delegated).voter_key, pubkey(NODE));
    // The delegator's own key no longer signs this stake's block votes.
    {
        let node = &net.nodes[B];
        let tip = lock(&node.chain).tip_hash();
        let digest = Vote::digest(params().magic, &delegated, &tip, true, 0);
        let own = Vote {
            stake: delegated,
            block: tip,
            approve: true,
            signals: 0,
            sig: sign(DELEGATOR, digest),
        };
        assert!(matches!(
            node.submit_vote(own, None),
            Err(VoteError::BadSignature)
        ));
    }
    let results = net.sign_votes();
    let (_, _, result) = results
        .iter()
        .find(|(i, vote, _)| *i == A && vote.stake == delegated)
        .expect("A signs the delegated stake's vote");
    assert!(
        matches!(result, Ok(true)),
        "A's pool took the node's vote: {result:?}"
    );
    let block = net.mine_on(C);
    assert!(block.votes.iter().any(|v| v.stake == delegated));
    let paid = outputs_to(&block, lock_of(&key(DELEGATOR_REWARD)));
    let commission = outputs_to(&block, lock_of(&key(NODE_REWARD)));
    assert_eq!((paid.len(), commission.len()), (1, 1));
    net.shut();
}

/// A helper node (ADR 0105, plan steps 1–4): A runs `--service-node` with
/// the node key in a file. Its registration and retirement are signed by
/// that key (`ServiceKey::sign_record`), and from the period its delegation
/// governs, A's own thread signs the delegated stake's votes, which C
/// carries and pays commission on; its figures count them. Stopped, it
/// signs nothing more.
#[test]
fn a_helper_node_registers_carries_delegated_votes_and_retires() {
    let mut net = Net::start_with(true);
    let service = net.service.clone().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.secret");
    std::fs::write(
        &path,
        format!(
            "{}
",
            hex::encode([NODE; 32])
        ),
    )
    .unwrap();
    let signer = ServiceKey::load(&path, Network::Regtest).unwrap();
    let record = |action: NodeAction, seq: u32, expires: u32, anchor: &OutPoint| {
        // A retirement carries nothing but the key (delegation.md §2).
        let retire = action == NodeAction::Retire;
        let mut record = NodeRecord {
            action,
            node_key: signer.public_key(),
            seq,
            expires,
            reward_lock: if retire {
                LockHash([0; 32])
            } else {
                lock_of(&key(NODE_REWARD))
            },
            commission: if retire { 0 } else { 1_000 },
            services: 0,
            address: if retire {
                Vec::new()
            } else {
                b"127.0.0.1:39333".to_vec()
            },
            sig: [0; 64],
        };
        signer.sign_record(&mut record, anchor).unwrap();
        TxExtension {
            kind: NODE_RECORD,
            data: record.to_bytes(),
        }
    };
    let stakes = net.submit(
        B,
        C,
        45,
        vec![
            stake_out(100, NODE, 30),
            stake_out(10, DELEGATOR, DELEGATOR_REWARD),
            stake_out(10, OTHERS[0], 32),
            stake_out(10, OTHERS[1], 33),
        ],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    let own = OutPoint {
        txid: stakes.txid(),
        vout: 0,
    };
    net.mine_on(C);
    // Registered with a record its key signed.
    net.submit(A, C, 1, vec![], |a| {
        vec![record(NodeAction::Register, 1, 170, a)]
    });
    net.mine_on(C);
    assert!(net.agreed_state().nodes.contains_key(&pubkey(NODE)));
    net.mine_to(C, 191);
    net.submit(B, C, 1, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    net.mine_to(C, 210);
    assert_eq!(net.agreed_leaf(&delegated).voter_key, pubkey(NODE));
    // From here the helper's thread signs both its own stake's and the
    // delegated stake's votes; C carries them and pays the commission.
    let mut carried_delegated = false;
    for _ in 0..5 {
        let block = net.mine_on(C);
        if block.votes.iter().any(|v| v.stake == delegated) {
            carried_delegated = true;
            assert_eq!(outputs_to(&block, lock_of(&key(NODE_REWARD))).len(), 1);
        }
    }
    assert!(carried_delegated, "the delegated stake's vote was carried");
    // The figures count what it signed and what was carried.
    net.mine_on(C);
    let info = service.info();
    assert_eq!(info.node_key, pubkey(NODE));
    assert!(info.votes_signed >= 5, "{info:?}");
    assert!(info.votes_carried >= 4, "{info:?}");
    assert!(info.carried_bp() > 0 && info.connected_bp() > 0, "{info:?}");
    assert!(lock(&net.nodes[A].chain).utxo(&own).unwrap().is_some());
    // Retired with a record its key signed.
    // Records expire within the epoch they are made in.
    let retire_by = u32::try_from(net.height()).unwrap() + 3;
    net.submit(A, C, 1, vec![], |a| {
        vec![record(NodeAction::Retire, 2, retire_by, a)]
    });
    net.mine_on(C);
    let state = net.agreed_state();
    let node_state = &state.nodes[&pubkey(NODE)];
    assert_eq!(node_state.seq, 2);
    // Stopped: the helper signs nothing more (review M3: the new tip is
    // made after the stop, so a running helper would have signed it).
    service.stop();
    thread::sleep(Duration::from_millis(600));
    let signed = service.info().votes_signed;
    net.service = None;
    net.signers[A] = vec![NODE];
    net.mine_on(C);
    thread::sleep(Duration::from_millis(600));
    assert_eq!(service.info().votes_signed, signed);
    let (_, wanted) = net.nodes[A].voters_wanted().unwrap();
    assert!(wanted.iter().any(|s| s.voter_key == pubkey(NODE)));
    net.shut();
}
