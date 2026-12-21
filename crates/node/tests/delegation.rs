//! Vote delegation on a real chain (`docs/spec/delegation.md`): a service
//! node registers, a stake delegates to it, the node signs that stake's
//! votes from the period after the next epoch boundary and takes its
//! commission in the coinbase, and a revocation hands the votes back.
//!
//! Regtest: epochs of 20 blocks, voter periods of 10, stakes eligible 20
//! blocks after they're made, three eligible stakes switch voting on.

mod common;

use std::collections::BTreeMap;

use common::*;
use keystead_common::{Amount, Encode};
use keystead_consensus::delegation::{
    DelegationEntry, DelegationRecord, NodeAction, NodeRecord, DELEGATION_RECORD, NODE_RECORD,
};
use keystead_consensus::filter::filter_root;
use keystead_consensus::pow::mine;
use keystead_consensus::reward::commission_of;
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::{Vote, COMMITTEE_SIZE};
use keystead_consensus::{
    Block, BlockError, LockHash, OutPoint, Tx, TxError, TxExtension, TxIn, TxOut, Witness,
    TX_VERSION_EXTENSIONS,
};
use keystead_node::chain::{Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template;
use keystead_node::node::unix_now;
use keystead_wallet_core::sign_input;
use secp256k1::{Message, SECP256K1};

const COIN: u64 = 100_000_000;
/// The service node's key (its stake's vote key too).
const NODE: u8 = 20;
/// The delegator's vote key.
const DELEGATOR: u8 = 21;

fn pubkey(n: u8) -> [u8; 33] {
    key(n).public_key()
}

/// Signs `digest` with key `n` (the same bytes as `key(n)`).
fn sign(n: u8, digest: keystead_common::Hash256) -> [u8; 64] {
    let secret = secp256k1::SecretKey::from_slice(&[n; 32]).unwrap();
    SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &secret)
        .serialize_compact()
}

/// A chain of 160 blocks mined to key 1, and the finder coins of blocks
/// 1 to 60 (mature by then), in order.
struct World {
    chain: Chain,
    coins: Vec<OutPoint>,
    /// Vote key → its key number, for every stake made here.
    signers: BTreeMap<[u8; 33], u8>,
    /// What each transaction built here pays (0 for those added to blocks
    /// by hand; the mempool wants a fee).
    fee: u64,
    /// Who the blocks mined here pay: two worlds on one parent mine
    /// different blocks only if this differs.
    finder: LockHash,
}

impl World {
    fn new() -> Self {
        let mut chain = new_chain();
        let blocks = mine_blocks(&mut chain, 160, lock_of(&key(1)));
        // Blocks 1 to 100's finder coins: each is mature by the time a test
        // reaches it, taken in order.
        let coins = blocks[..100].iter().map(finder_coin).collect();
        let signers = [NODE, DELEGATOR, 22, 23, 24, 25]
            .into_iter()
            .map(|n| (pubkey(n), n))
            .collect();
        World {
            chain,
            coins,
            signers,
            fee: 0,
            finder: lock_of(&key(9)),
        }
    }

    fn take_coins(&mut self, n: usize) -> Vec<OutPoint> {
        self.coins.drain(..n).collect()
    }

    /// A version 3 transaction spending key 1's `coins` into `outputs`
    /// (the rest back to key 1, less `fee`), carrying `extensions`, which are
    /// built from the anchor (its first input).
    fn tx(
        &self,
        coins: Vec<OutPoint>,
        mut outputs: Vec<TxOut>,
        extensions: impl FnOnce(&OutPoint) -> Vec<TxExtension>,
    ) -> Tx {
        let spent: Vec<TxOut> = coins
            .iter()
            .map(|c| self.chain.utxo(c).unwrap().unwrap().output)
            .collect();
        let total: u64 = spent.iter().map(|o| o.amount.units()).sum();
        let used: u64 = outputs.iter().map(|o| o.amount.units()).sum();
        outputs.push(TxOut::pay(
            Amount::from_units(total - used - self.fee),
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
        tx
    }

    /// The votes on the tip from every committee member, each signed by
    /// whoever its snapshot leaf names as voter; `override_key` signs the
    /// given stake's vote instead.
    fn votes(&self, override_key: Option<(OutPoint, u8)>) -> Vec<Vote> {
        self.votes_approving(override_key, true)
    }

    fn votes_approving(&self, override_key: Option<(OutPoint, u8)>, approve: bool) -> Vec<Vote> {
        let tip = self.chain.tip_hash();
        if !self.chain.voting_in_force(&tip).unwrap() {
            return Vec::new();
        }
        let voters = self.chain.voters_for(&tip).unwrap();
        voters
            .ranking(self.chain.seed_of(&tip).unwrap().as_hash(), COMMITTEE_SIZE)
            .iter()
            .map(|member| {
                let signer = match override_key {
                    Some((stake, n)) if stake == member.outpoint => n,
                    _ => self.signers[&member.voter_key],
                };
                let digest = Vote::digest(params().magic, &member.outpoint, &tip, approve, 0);
                Vote {
                    stake: member.outpoint,
                    block: tip,
                    approve,
                    signals: 0,
                    sig: sign(signer, digest),
                }
            })
            .collect()
    }

    /// The next block, voted, with `extra` added (no fee, so the template's
    /// coinbase stays right).
    fn block(&self, votes: &[Vote], extra: Vec<Tx>) -> Block {
        let mut block = build_template(
            &self.chain,
            &Mempool::default(),
            self.finder,
            unix_now(),
            votes,
        )
        .unwrap();
        block.txs.extend(extra);
        block.header.merkle_root = block.compute_merkle_root();
        block.header.filter_root = filter_root(&block, &self.chain.tip_filter_root());
        mine(&mut block.header, params()).unwrap();
        block
    }

    fn mine(&mut self, extra: Vec<Tx>) -> Block {
        let votes = self.votes(None);
        let block = self.block(&votes, extra);
        self.chain.accept_block(&block, unix_now()).unwrap();
        block
    }

    fn mine_to(&mut self, height: u64) {
        while self.chain.height() < height {
            self.mine(Vec::new());
        }
    }

    /// The stake voting under `vote_key` in the snapshot governing the tip.
    fn leaf(&self, outpoint: &OutPoint) -> Stake {
        let tip = self.chain.tip_hash();
        *self
            .chain
            .voters_for(&tip)
            .unwrap()
            .stake(outpoint)
            .unwrap()
    }
}

fn stake_out(kstd: u64, voter: u8, reward: u8) -> TxOut {
    let amount = Amount::from_units(kstd * COIN);
    let lock = lock_of(&key(1));
    TxOut {
        amount,
        lock,
        // A finality key per stake owner, with a valid deposit signature.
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

fn node_ext(action: NodeAction, seq: u32, expires: u32, anchor: &OutPoint) -> TxExtension {
    let mut record = NodeRecord {
        action,
        node_key: pubkey(NODE),
        seq,
        expires,
        reward_lock: lock_of(&key(40)),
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
    delegation_by(DELEGATOR, stake, target, seq, expires, anchor)
}

/// A delegation signed by vote key `signer`.
fn delegation_by(
    signer: u8,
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
    entry.sig = sign(signer, entry.digest(params().magic, anchor));
    TxExtension {
        kind: DELEGATION_RECORD,
        data: DelegationRecord {
            entries: vec![entry],
        }
        .to_bytes(),
    }
}

#[test]
fn a_service_node_votes_for_its_delegator_takes_its_commission_and_hands_back() {
    let mut w = World::new();
    // 161: four stakes. The node's 100 KSTD under its own key; the
    // delegator's 10; two others of 10.
    let coins = w.take_coins(45);
    let stakes = w.tx(
        coins,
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
    // 162: the node registers at 10%.
    let coin = w.take_coins(1);
    let register = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 170, a)]
    });
    w.mine(vec![register]);

    // Voting is on from 190 (the stakes are eligible at 181, the snapshot
    // for 190 is fixed at 180). At 192 the delegator delegates; the node is
    // active from 200, where the change applies and fixes the snapshot for
    // 210's period.
    w.mine_to(191);
    assert_eq!(w.leaf(&delegated).voter_key, pubkey(DELEGATOR));
    let coin = w.take_coins(1);
    let delegate = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    w.mine(vec![delegate]);
    w.mine_to(209);
    assert_eq!(w.leaf(&delegated).voter_key, pubkey(DELEGATOR));
    w.mine_to(210);
    let leaf = w.leaf(&delegated);
    assert_eq!(leaf.voter_key, pubkey(NODE));
    assert_eq!(leaf.commission, 1_000);
    assert_eq!(leaf.node_reward_lock, lock_of(&key(40)));

    // Its own key no longer signs for it.
    let own = w.votes(Some((delegated, DELEGATOR)));
    let refused = w.block(&own, Vec::new());
    assert!(matches!(
        w.chain.accept_block(&refused, unix_now()),
        Err(ChainError::Invalid(BlockError::BadVoteSignature))
    ));

    // The node's vote is carried and paid: the delegator its net less 10%,
    // the node the 10%, the funds as ever.
    let block = w.mine(Vec::new());
    let outputs = &block.txs[0].outputs;
    let paid_to = |lock: LockHash| -> Vec<u64> {
        outputs
            .iter()
            .filter(|o| o.lock == lock)
            .map(|o| o.amount.units())
            .collect()
    };
    let delegator = paid_to(lock_of(&key(31)));
    let commission = paid_to(lock_of(&key(40)));
    assert_eq!((delegator.len(), commission.len()), (1, 1));
    let (net, c) = (delegator[0] + commission[0], commission[0]);
    assert!(c > 0);
    assert_eq!(c, commission_of(Amount::from_units(net), 1_000).units());
    // The node's own stake isn't delegated, and no one here signs finality
    // votes: once finality is on, its block votes go unpaid (`finality.md`
    // §7). The delegated stake is paid all the same (owner decision E1).
    assert!(w.chain.finality_state().unwrap().on);
    assert!(
        paid_to(lock_of(&key(30))).is_empty(),
        "an undelegated stake that missed finality is unpaid"
    );

    // 215: the delegator revokes; it takes effect at 220, so the delegator
    // signs again from 230's period.
    w.mine_to(214);
    let coin = w.take_coins(1);
    let revoke = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, [0; 33], 2, 220, a)]
    });
    w.mine(vec![revoke]);
    w.mine_to(229);
    assert_eq!(w.leaf(&delegated).voter_key, pubkey(NODE));
    w.mine_to(230);
    let leaf = w.leaf(&delegated);
    assert_eq!((leaf.voter_key, leaf.commission), (pubkey(DELEGATOR), 0));
    let block = w.mine(Vec::new());
    assert!(paid_to_lock(&block, lock_of(&key(40))).is_empty());
}

fn paid_to_lock(block: &Block, lock: LockHash) -> Vec<u64> {
    block.txs[0]
        .outputs
        .iter()
        .filter(|o| o.lock == lock)
        .map(|o| o.amount.units())
        .collect()
}

#[test]
fn records_are_checked_in_blocks() {
    let mut w = World::new();
    let coins = w.take_coins(45);
    let stakes = w.tx(
        coins,
        vec![stake_out(100, NODE, 30), stake_out(10, DELEGATOR, 31)],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    w.mine(vec![stakes]);
    // A delegation to a node that isn't registered: the block is invalid.
    let coin = w.take_coins(1);
    let early = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 170, a)]
    });
    let bad = w.block(&[], vec![early]);
    match w.chain.accept_block(&bad, unix_now()) {
        Err(ChainError::Invalid(BlockError::Tx { source, .. })) => assert_eq!(
            source,
            TxError::Record(keystead_consensus::delegation::RecordError::UnknownNode)
        ),
        other => panic!("{other:?}"),
    }
    // Registered, then the same record mined twice: the second is out of
    // sequence.
    let coin = w.take_coins(1);
    let register = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 170, a)]
    });
    w.mine(vec![register.clone()]);
    let coin = w.take_coins(1);
    let again = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 170, a)]
    });
    let bad = w.block(&[], vec![again]);
    assert!(matches!(
        w.chain.accept_block(&bad, unix_now()),
        Err(ChainError::Invalid(BlockError::Tx { .. }))
    ));
}

/// Node policy (d5): records are relayed once they hold on the tip; two
/// that can't both hold (the same stake's sequence number, from different
/// transactions) can both wait, but a template carries only one, and the
/// other leaves the pool once the first is mined.
#[test]
fn records_are_relayed_and_a_template_carries_only_ones_that_hold() {
    let mut w = World::new();
    let coins = w.take_coins(45);
    let stakes = w.tx(
        coins,
        vec![stake_out(100, NODE, 30), stake_out(10, DELEGATOR, 31)],
        |_| Vec::new(),
    );
    let delegated = OutPoint {
        txid: stakes.txid(),
        vout: 1,
    };
    w.mine(vec![stakes]);
    w.fee = 100_000;
    let mut mempool = Mempool::default();
    let coin = w.take_coins(1);
    let register = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 170, a)]
    });
    mempool.accept(register.clone(), &w.chain).unwrap();
    // Another extension type is still refused.
    let coin = w.take_coins(1);
    let other = w.tx(coin, vec![], |_| {
        vec![TxExtension {
            kind: 9,
            data: vec![1],
        }]
    });
    assert!(mempool.accept(other, &w.chain).is_err());
    // A delegation to a node not yet registered on the tip is refused.
    let coin = w.take_coins(1);
    let early = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 170, a)]
    });
    assert!(mempool.accept(early, &w.chain).is_err());
    let block = build_template(&w.chain, &mempool, lock_of(&key(9)), unix_now(), &[]).unwrap();
    assert!(block.txs.iter().any(|tx| tx.txid() == register.txid()));
    let mut block = block;
    mine(&mut block.header, params()).unwrap();
    w.chain.accept_block(&block, unix_now()).unwrap();
    mempool.chain_changed(&[block], &[], &w.chain);

    // Once the stakes are eligible (the cap's base is the governing
    // snapshot's eligible total, zero before): two delegations of the same
    // stake, both seq 1, from two transactions. Only one can ever be mined,
    // so the second is refused as a conflict, as a double spend is.
    w.fee = 0;
    w.mine_to(191);
    w.fee = 100_000;
    let coin = w.take_coins(1);
    let first = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    mempool.accept(first.clone(), &w.chain).unwrap();
    let coin = w.take_coins(1);
    let second = w.tx(coin, vec![], |a| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, a)]
    });
    assert!(matches!(
        mempool.accept(second, &w.chain),
        Err(keystead_node::mempool::MempoolError::Conflict)
    ));
    let votes = w.votes(None);
    let mut block =
        build_template(&w.chain, &mempool, lock_of(&key(9)), unix_now(), &votes).unwrap();
    assert!(block.txs.iter().any(|tx| tx.txid() == first.txid()));
    mine(&mut block.header, params()).unwrap();
    w.chain.accept_block(&block, unix_now()).unwrap();
    mempool.chain_changed(&[block], &[], &w.chain);
    assert!(mempool.fee(&first.txid()).is_none());
}

/// Two delegations of different stakes to one node, each under the
/// concentration cap alone but over it together: both wait, a template
/// carries only one (a block holding both would be invalid), and the other
/// leaves the pool once the first is mined.
#[test]
fn a_template_carries_only_the_records_its_block_can_hold() {
    let mut w = World::new();
    // The node's 100 KSTD and a 10 KSTD stake: the eligible total at 191's
    // period is 110 KSTD, so the cap (twice it, with no node active yet) is
    // 220.
    let coins = w.take_coins(33);
    let stakes = w.tx(
        coins,
        vec![stake_out(100, NODE, 30), stake_out(10, 22, 32)],
        |_| Vec::new(),
    );
    w.mine(vec![stakes]);
    let coin = w.take_coins(1);
    let register = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 170, a)]
    });
    w.mine(vec![register]);
    // Two young stakes of 61 KSTD: each delegation alone makes 161, both
    // 222.
    w.mine_to(185);
    let coins = w.take_coins(36);
    let young = w.tx(
        coins,
        vec![stake_out(61, 24, 34), stake_out(61, 25, 35)],
        |_| Vec::new(),
    );
    let txid = young.txid();
    w.mine(vec![young]);
    w.mine_to(191);
    w.fee = 100_000;
    let mut mempool = Mempool::default();
    let mut both = Vec::new();
    for (vout, signer) in [(0, 24), (1, 25)] {
        let coin = w.take_coins(1);
        let tx = w.tx(coin, vec![], |a| {
            vec![delegation_by(
                signer,
                OutPoint { txid, vout },
                pubkey(NODE),
                1,
                200,
                a,
            )]
        });
        mempool.accept(tx.clone(), &w.chain).unwrap();
        both.push(tx.txid());
    }
    let votes = w.votes(None);
    let mut block =
        build_template(&w.chain, &mempool, lock_of(&key(9)), unix_now(), &votes).unwrap();
    let carried = both
        .iter()
        .filter(|id| block.txs.iter().any(|tx| tx.txid() == **id))
        .count();
    assert_eq!(carried, 1, "only one fits under the cap");
    mine(&mut block.header, params()).unwrap();
    w.chain.accept_block(&block, unix_now()).unwrap();
    mempool.chain_changed(&[block], &[], &w.chain);
    assert!(
        both.iter().all(|id| mempool.fee(id).is_none()),
        "the other left"
    );
}

/// Four stakes (the node's 100 KSTD and three of 10, the second the
/// delegator's), mined at 161; voting is on from 190.
fn staked_world() -> (World, OutPoint) {
    let mut w = World::new();
    let coins = w.take_coins(45);
    let stakes = w.tx(
        coins,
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
    (w, delegated)
}

/// Spec §8: a cancelled block's records are undone, and the same
/// transaction can be mined again.
#[test]
fn a_cancelled_blocks_records_are_undone_and_can_be_mined_again() {
    let (mut w, _) = staked_world();
    w.mine_to(195);
    let before = w.chain.delegation_state().unwrap();
    let coin = w.take_coins(1);
    let register = w.tx(coin, vec![], |a| {
        vec![node_ext(NodeAction::Register, 1, 210, a)]
    });
    w.mine(vec![register.clone()]);
    assert!(w
        .chain
        .delegation_state()
        .unwrap()
        .nodes
        .contains_key(&pubkey(NODE)));
    // The whole committee rejects it: cancelled, and the state is as before.
    let rejects = w.votes_approving(None, false);
    let cancelling = w.block(&rejects, Vec::new());
    w.chain.accept_block(&cancelling, unix_now()).unwrap();
    assert_eq!(w.chain.delegation_state().unwrap(), before);
    // Its anchor is unspent again: mined again, it registers the node.
    w.mine(vec![register]);
    let after = w.chain.delegation_state().unwrap();
    assert_eq!(after.nodes[&pubkey(NODE)].seq, 1);
}

/// Spec §8: a reorganisation across an epoch boundary restores the
/// registry, the delegations, the seat counts and every sequence number
/// exactly, and the new branch's roots are a fresh node's.
#[test]
fn a_reorganisation_across_an_epoch_boundary_restores_the_delegation_state() {
    let (mut a, delegated) = staked_world();
    let coin = a.take_coins(1);
    let register = a.tx(coin, vec![], |x| {
        vec![node_ext(NodeAction::Register, 1, 170, x)]
    });
    a.mine(vec![register]);
    a.mine_to(195);
    // B: the same chain to 195, then a longer branch without records.
    let mut b = World {
        chain: new_chain(),
        coins: a.coins.clone(),
        signers: a.signers.clone(),
        fee: 0,
        finder: lock_of(&key(9)),
    };
    for height in 1..=195 {
        let block = a
            .chain
            .block(&a.chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        b.chain.accept_block(&block, unix_now()).unwrap();
    }
    // A: a delegation at 196, then across the boundary at 200 to 205.
    let coin = a.take_coins(1);
    let delegate = a.tx(coin, vec![], |x| {
        vec![delegation_ext(delegated, pubkey(NODE), 1, 200, x)]
    });
    a.mine(vec![delegate]);
    a.mine_to(205);
    assert_eq!(
        a.chain.delegation_state().unwrap().entries[&delegated].current,
        Some(pubkey(NODE))
    );
    b.mine_to(210);
    // B's blocks reach A: it reorganises onto them.
    for height in 196..=210 {
        let block = b
            .chain
            .block(&b.chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        a.chain.accept_block(&block, unix_now()).unwrap();
    }
    assert_eq!(a.chain.tip_hash(), b.chain.tip_hash());
    assert_eq!(
        a.chain.delegation_state().unwrap(),
        b.chain.delegation_state().unwrap()
    );
    for height in [200, 210] {
        assert_eq!(
            a.chain.stake_root_at(height).unwrap(),
            b.chain.stake_root_at(height).unwrap()
        );
    }
    // Within an epoch, where no boundary resets the seat counts: A mines
    // 211 and 212 (the node's seats counted; its blocks pay another finder,
    // so they aren't B's), B mines 211 to 213, and A takes B's branch with
    // exactly B's counts.
    a.finder = lock_of(&key(8));
    a.mine_to(212);
    b.mine_to(213);
    assert_ne!(
        a.chain.delegation_state().unwrap(),
        b.chain.delegation_state().unwrap()
    );
    for height in 211..=213 {
        let block = b
            .chain
            .block(&b.chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        a.chain.accept_block(&block, unix_now()).unwrap();
    }
    assert_eq!(a.chain.tip_hash(), b.chain.tip_hash());
    assert_eq!(
        a.chain.delegation_state().unwrap(),
        b.chain.delegation_state().unwrap()
    );
}
