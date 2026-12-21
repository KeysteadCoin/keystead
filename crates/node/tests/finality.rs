//! Finality on a real chain (`docs/spec/finality.md`): stakes with finality
//! keys register, finality switches on, attestations carried in blocks
//! justify and finalise checkpoints in the node's own state, an unstaked
//! coin waits for its withdrawable epoch, in the mempool and in a block,
//! and evidence of a double vote burns the signer's coins, through
//! cancellations and reorganisations.
//!
//! Regtest: finality epochs of 5 blocks, `vote_delay` 2 (three committees
//! an epoch), activation one epoch on, the bars at 3 validators and
//! 30 KSTD, held for 2 epoch starts.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::bls::sign::{self, SecretKey};
use keystead_consensus::ffg::{Attestation, Evidence, IndexedVote, VoteData};
use keystead_consensus::ffg_state::{bits_for, honest_vote, Ancestors, FfgState};
use keystead_consensus::filter::filter_root;
use keystead_consensus::pow::mine;
use keystead_consensus::vote::{Vote, COMMITTEE_SIZE};
use keystead_consensus::{Block, OutPoint, OutputKind, Tx, TxError, TxIn, TxOut, Witness};
use keystead_node::chain::{Chain, ChainError};
use keystead_node::mempool::{Mempool, MempoolError};
use keystead_node::miner::build_template;
use keystead_node::node::unix_now;
use keystead_node::store::{Column, KeyValue, MemoryStore, Store, StoreError, WriteOp};
use keystead_wallet_core::sign_input;
use secp256k1::{Message, SECP256K1};
use std::sync::{Arc, Mutex};

const COIN: u64 = 100_000_000;
/// The stakers' key numbers: each stake's vote key and finality key. Five,
/// so every stake sits on every block's committee and four can still
/// reject a block once one is burned.
const STAKERS: [u8; 5] = [22, 23, 24, 25, 26];

/// Signs `digest` with secp256k1 key `n` (the same bytes as `key(n)`).
fn sign_vote(n: u8, digest: Hash256) -> [u8; 64] {
    let secret = secp256k1::SecretKey::from_slice(&[n; 32]).unwrap();
    SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &secret)
        .serialize_compact()
}

/// The finality key `stake_kind` makes from seed `n`.
fn ffg_secret(n: u8) -> SecretKey {
    sign::key_from(&[n; 32]).unwrap()
}

/// A store two chains can open, as a node restarting on its disk does.
#[derive(Clone, Default)]
struct Shared(Arc<Mutex<MemoryStore>>);

impl Store for Shared {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.0.lock().unwrap().get(column, key)
    }
    fn write(&mut self, ops: Vec<WriteOp>) -> Result<(), StoreError> {
        self.0.lock().unwrap().write(ops)
    }
    fn scan(&self, column: Column) -> Result<Vec<KeyValue>, StoreError> {
        self.0.lock().unwrap().scan(column)
    }
}

struct Active<'a>(&'a Chain);
impl Ancestors for Active<'_> {
    fn hash_at(&self, height: u64) -> Option<Hash256> {
        self.0.hash_at(height)
    }
    fn seed_at(&self, height: u64) -> Option<keystead_consensus::vote::DrawSeed> {
        self.0.seed_of(&self.0.hash_at(height)?).ok()
    }
}

/// A chain of 160 blocks mined to key 1, its first 100 finder coins, and
/// the attestations already carried (target epoch, committee).
struct World {
    chain: Chain,
    /// The chain's store, shared, so a test can reopen it.
    store: Shared,
    coins: Vec<OutPoint>,
    carried: BTreeSet<(u64, u32)>,
    /// Who its blocks pay: a fork pays another key, so its blocks differ
    /// from the original's even when mined in the same second.
    finder: u8,
}

impl World {
    fn new() -> Self {
        let store = Shared::default();
        let mut chain = Chain::open(Box::new(store.clone()), params()).unwrap();
        let blocks = mine_blocks(&mut chain, 160, lock_of(&key(1)));
        let coins = blocks[..100].iter().map(finder_coin).collect();
        World {
            chain,
            store,
            coins,
            carried: BTreeSet::new(),
            finder: 9,
        }
    }

    /// Key 1's `coins` into `outputs`, the rest back to key 1, no fee.
    fn tx(&mut self, n: usize, mut outputs: Vec<TxOut>) -> Tx {
        let coins: Vec<OutPoint> = self.coins.drain(..n).collect();
        let spent: Vec<TxOut> = coins
            .iter()
            .map(|c| self.chain.utxo(c).unwrap().unwrap().output)
            .collect();
        let total: u64 = spent.iter().map(|o| o.amount.units()).sum();
        let used: u64 = outputs.iter().map(|o| o.amount.units()).sum();
        outputs.push(TxOut::pay(
            Amount::from_units(total - used),
            lock_of(&key(1)),
        ));
        signed(coins, &spent, outputs)
    }

    /// Approving votes on the tip from its whole committee.
    fn votes(&self) -> Vec<Vote> {
        self.votes_with(true, false)
    }

    /// Votes on the tip from its whole committee, burned stakes left out
    /// unless `burned` (their votes are invalid, §8).
    fn votes_with(&self, approve: bool, burned: bool) -> Vec<Vote> {
        let tip = self.chain.tip_hash();
        if !self.chain.voting_in_force(&tip).unwrap() {
            return Vec::new();
        }
        let banned = self.chain.finality_state().unwrap().banned;
        let voters = self.chain.voters_for(&tip).unwrap();
        let signer: BTreeMap<[u8; 33], u8> =
            STAKERS.iter().map(|&n| (key(n).public_key(), n)).collect();
        voters
            .ranking(self.chain.seed_of(&tip).unwrap().as_hash(), COMMITTEE_SIZE)
            .iter()
            .filter(|member| burned || !banned.contains(&member.ffg_key))
            .map(|member| Vote {
                stake: member.outpoint,
                block: tip,
                approve,
                signals: 0,
                sig: sign_vote(
                    signer[&member.voter_key],
                    Vote::digest(params().magic, &member.outpoint, &tip, approve, 0),
                ),
            })
            .collect()
    }

    /// Every committee's honest attestation that the next block may carry
    /// and hasn't yet (§3, §4), signed by all of its members. Only for a
    /// block that doesn't open an epoch, so the tip's state is the
    /// post-transition one the block is checked against.
    fn attestations(&mut self) -> Vec<Attestation> {
        let p = params();
        let l = p.ffg.checkpoint_interval;
        let h = self.chain.height() + 1;
        if h.is_multiple_of(l) {
            return Vec::new();
        }
        let state = self.chain.finality_state().unwrap();
        let epoch = h / l;
        let mut out = Vec::new();
        for e in [epoch.checked_sub(1), Some(epoch)].into_iter().flatten() {
            let Some(seed) = FfgState::seed(p, e, &Active(&self.chain)) else {
                continue;
            };
            for (j, committee) in state.committees(p, e, &seed).iter().enumerate() {
                let j = j as u32;
                let slot = FfgState::slot_height(p, e, j);
                if committee.is_empty()
                    || !(slot < h && h <= slot + l)
                    || self.carried.contains(&(e, j))
                {
                    continue;
                }
                let mut data = honest_vote(p, &state, e, j, &Active(&self.chain)).unwrap();
                if e < epoch {
                    data.source_epoch = state.previous_justified.epoch;
                    data.source_hash = state.previous_justified.hash;
                }
                let root = p.ffg_root("vote", &data.to_bytes());
                let sigs: Vec<_> = committee
                    .iter()
                    .map(|&v| {
                        let key = state.validators[v as usize].key;
                        let n = STAKERS
                            .into_iter()
                            .find(|&n| sign::public(&ffg_secret(n)) == key)
                            .unwrap();
                        sign::sign(&ffg_secret(n), &root)
                    })
                    .collect();
                out.push(Attestation {
                    committee: j,
                    data,
                    bits: bits_for(committee.len(), &(0..committee.len()).collect::<Vec<_>>()),
                    sig: sign::aggregate(&sigs).unwrap(),
                });
                self.carried.insert((e, j));
            }
        }
        out.sort_by(|a, b| {
            (a.data.target_epoch, a.committee, a.data).cmp(&(
                b.data.target_epoch,
                b.committee,
                b.data,
            ))
        });
        out
    }

    fn block(&self, extra: Vec<Tx>, attestations: Vec<Attestation>) -> Block {
        self.block_with(extra, attestations, Vec::new(), &self.votes())
    }

    fn block_with(
        &self,
        extra: Vec<Tx>,
        attestations: Vec<Attestation>,
        evidence: Vec<Evidence>,
        votes: &[Vote],
    ) -> Block {
        let mut block = build_template(
            &self.chain,
            &Mempool::default(),
            lock_of(&key(self.finder)),
            unix_now(),
            votes,
        )
        .unwrap();
        block.txs.extend(extra);
        block.attestations = attestations;
        block.evidence = evidence;
        block.header.merkle_root = block.compute_merkle_root();
        block.header.filter_root = filter_root(&block, &self.chain.tip_filter_root());
        mine(&mut block.header, params()).unwrap();
        block
    }

    /// The next block, carrying every attestation it can.
    fn mine(&mut self, extra: Vec<Tx>) -> Result<Block, ChainError> {
        let attestations = self.attestations();
        let block = self.block(extra, attestations);
        self.chain.accept_block(&block, unix_now())?;
        assert_fund_totals(&self.chain);
        Ok(block)
    }

    fn mine_to(&mut self, height: u64) {
        while self.chain.height() < height {
            self.mine(Vec::new()).unwrap();
        }
    }

    /// A second node with this chain up to `height`, mining on its own.
    fn fork(&self, height: u64) -> World {
        let store = Shared::default();
        let mut chain = Chain::open(Box::new(store.clone()), params()).unwrap();
        for h in 1..=height {
            let hash = self.chain.hash_at(h).unwrap();
            let block = self.chain.block(&hash).unwrap().unwrap();
            chain.accept_block(&block, unix_now()).unwrap();
        }
        World {
            chain,
            store,
            coins: Vec::new(),
            carried: self.carried.clone(),
            finder: self.finder + 1,
        }
    }
}

/// Evidence that staker `n` signed two votes for epoch `epoch`'s
/// checkpoint (§8, a double vote).
fn double_vote(n: u8, epoch: u64) -> Evidence {
    let vote = |target: u8| {
        let data = VoteData {
            slot_height: epoch * params().ffg.checkpoint_interval + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        IndexedVote {
            keys: vec![sign::public(&ffg_secret(n))],
            data,
            sig: sign::sign(&ffg_secret(n), &params().ffg_root("vote", &data.to_bytes())),
        }
    };
    Evidence {
        first: vote(1),
        second: vote(2),
        pops: Vec::new(),
    }
}

fn signed(coins: Vec<OutPoint>, spent: &[TxOut], outputs: Vec<TxOut>) -> Tx {
    let mut tx = Tx {
        version: 2,
        inputs: coins
            .iter()
            .map(|c| TxIn {
                prevout: *c,
                witness: Witness::direct(condition(&key(1)), vec![]),
            })
            .collect(),
        outputs,
        lock_time: 0,
        extensions: Vec::new(),
    };
    for (i, coin) in spent.iter().enumerate() {
        sign_input(&mut tx, i, coin, &condition(&key(1)), &[&key(1)], params()).unwrap();
    }
    tx
}

fn stake_out(n: u8) -> TxOut {
    let amount = Amount::from_units(10 * COIN);
    let lock = lock_of(&key(1));
    TxOut {
        amount,
        lock,
        kind: keystead_consensus::bls::sign::stake_kind(
            params(),
            n,
            &lock,
            key(n).public_key(),
            lock_of(&key(30)),
            amount,
        ),
    }
}

/// Five stakes of 10 KSTD, one per finality key, mined at 161.
fn staked() -> (World, Tx) {
    let mut w = World::new();
    let stakes = w.tx(20, STAKERS.iter().map(|&n| stake_out(n)).collect());
    w.mine(vec![stakes.clone()]).unwrap();
    (w, stakes)
}

#[test]
fn checkpoints_are_justified_and_finalised_by_attestations_in_blocks() {
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    // 161 + stake_age 20 = 181, so eligible at the start of epoch 38
    // ((E − 1)·5 ≥ 181, below the bootstrap boundary); active from 39;
    // on after the bars hold two epoch starts.
    w.mine_to(40 * l);
    let state = w.chain.finality_state().unwrap();
    assert_eq!(state.validators.len(), STAKERS.len());
    assert!(state.on, "finality switched on");
    assert_eq!(state.finalized.epoch, 0);
    w.mine_to(52 * l);
    let state = w.chain.finality_state().unwrap();
    assert!(
        state.finalized.epoch >= 45,
        "finalised: {:?}",
        state.finalized
    );
    assert_eq!(
        Some(state.finalized.hash),
        w.chain.hash_at(state.finalized.epoch * l)
    );
    assert!(state.current_justified.epoch > state.finalized.epoch);
    // Everyone voted: no score, nobody dormant.
    assert!(state
        .validators
        .iter()
        .all(|v| v.score == 0 && v.flags & 8 == 0));
    // Epoch states are thinned past 64 epochs: from epoch 81, epochs 17 to
    // 80 are kept, and none older (none of 1 to 16 is a multiple of 64).
    w.mine_to(80 * l + 3);
    let kept = w
        .store
        .scan(Column::Meta)
        .unwrap()
        .into_iter()
        .filter(|(key, _)| key.starts_with(b"ffg:"))
        .count();
    assert_eq!(kept, 64);
    // A restarted node rebuilds the same state from the epoch's stored one
    // and the blocks since, mid-epoch too.
    let reopened = Chain::open(Box::new(w.store.clone()), params()).unwrap();
    assert_eq!(
        reopened.finality_state().unwrap(),
        w.chain.finality_state().unwrap()
    );
}

#[test]
fn an_attestation_a_block_cant_carry_makes_it_invalid() {
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(42 * l + 2);
    let mut good = w.attestations();
    assert!(!good.is_empty());
    // A wrong target: refused, and the chain stays where it was.
    let tip = w.chain.tip_hash();
    good[0].data.target_hash = Hash256([7; 32]);
    let block = w.block(Vec::new(), good);
    let error = w.chain.accept_block(&block, unix_now()).unwrap_err();
    assert!(error.to_string().contains("finality data"), "{error}");
    assert_eq!(w.chain.tip_hash(), tip);
}

#[test]
fn an_unstaked_coin_waits_for_its_withdrawable_epoch() {
    let (mut w, stakes) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(42 * l);
    // Unstake the first stake into one Unbonding output.
    let stake = OutPoint {
        txid: stakes.txid(),
        vout: 0,
    };
    let spent = w.chain.utxo(&stake).unwrap().unwrap().output;
    let unstake = signed(
        vec![stake],
        &[spent],
        vec![TxOut {
            amount: spent.amount,
            lock: lock_of(&key(1)),
            kind: OutputKind::Unbonding,
        }],
    );
    w.mine(vec![unstake.clone()]).unwrap();
    let unbonding = OutPoint {
        txid: unstake.txid(),
        vout: 0,
    };
    let entry = w.chain.finality_state().unwrap().unbonding[&unbonding];
    // With a fee for the mempool; without one when added to a block by
    // hand, so the template's coinbase stays right.
    let take = |w: &World, fee: u64| {
        let coin = w.chain.utxo(&unbonding).unwrap().unwrap().output;
        signed(
            vec![unbonding],
            &[coin],
            vec![TxOut::pay(
                Amount::from_units(coin.amount.units() - fee),
                lock_of(&key(2)),
            )],
        )
    };
    // Past the old height rule (31 blocks) but not the withdrawable epoch.
    w.mine_to(w.chain.height() + params().unbonding_delay + 1);
    let mut epoch = (w.chain.height() + 1) / l;
    let withdrawable = loop {
        let state = w.chain.finality_state().unwrap();
        let at = state.unbonding[&unbonding].withdrawable_epoch;
        if at != u64::MAX {
            break at;
        }
        w.mine(Vec::new()).unwrap();
        epoch = (w.chain.height() + 1) / l;
    };
    assert!(entry.withdrawable_epoch == u64::MAX);
    assert!(withdrawable > epoch, "still ahead");
    assert!(matches!(
        Mempool::default().accept(take(&w, 10_000), &w.chain),
        Err(MempoolError::Invalid(TxError::StillUnbonding(0)))
    ));
    let tip = w.chain.tip_hash();
    let early = w.block(vec![take(&w, 0)], Vec::new());
    assert!(w.chain.accept_block(&early, unix_now()).is_err());
    assert_eq!(w.chain.tip_hash(), tip);
    // Once its epoch has come, both take it.
    while (w.chain.height() + 1) / l < withdrawable {
        w.mine(Vec::new()).unwrap();
    }
    Mempool::default()
        .accept(take(&w, 10_000), &w.chain)
        .unwrap();
    w.mine(vec![take(&w, 0)]).unwrap();
    assert!(w.chain.utxo(&unbonding).unwrap().is_none());
}

/// Evidence of a double vote in a block burns the signer's stake (§8): the
/// coin leaves the coin set, the key is banned, its votes are refused from
/// the next block on, and a reorganisation away from the block brings the
/// coin back, matching a node that never saw it.
#[test]
fn evidence_burns_a_double_voters_stake_and_a_reorg_brings_it_back() {
    let (mut w, stakes) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(42 * l + 1);
    let fork_at = w.chain.height();
    // Another node at the same point.
    let mut other = w.fork(fork_at);
    let burned_staker = STAKERS[4];
    let stake = OutPoint {
        txid: stakes.txid(),
        vout: 4,
    };
    assert!(w.chain.utxo(&stake).unwrap().is_some());
    // Its owner's unstake waits in the mempool.
    let coin = w.chain.utxo(&stake).unwrap().unwrap().output;
    let unstake = signed(
        vec![stake],
        &[coin],
        vec![TxOut {
            amount: Amount::from_units(coin.amount.units() - 10_000),
            lock: lock_of(&key(1)),
            kind: OutputKind::Unbonding,
        }],
    );
    let mut mempool = Mempool::default();
    mempool.accept(unstake.clone(), &w.chain).unwrap();
    // And a new stake with the same key, from a coin of key 1 (review H1).
    let restake = |w: &mut World| {
        let mut tx = w.tx(3, vec![stake_out(burned_staker)]);
        // A fee for the mempool: take it from the change.
        let change = tx.outputs.len() - 1;
        tx.outputs[change].amount = Amount::from_units(tx.outputs[change].amount.units() - 10_000);
        let coins: Vec<OutPoint> = tx.inputs.iter().map(|i| i.prevout).collect();
        let spent: Vec<TxOut> = coins
            .iter()
            .map(|c| w.chain.utxo(c).unwrap().unwrap().output)
            .collect();
        signed(coins, &spent, tx.outputs)
    };
    let restake_before = restake(&mut w);
    mempool.accept(restake_before.clone(), &w.chain).unwrap();
    let attestations = w.attestations();
    let block = w.block_with(
        Vec::new(),
        attestations,
        vec![double_vote(burned_staker, 41)],
        &w.votes(),
    );
    w.chain.accept_block(&block, unix_now()).unwrap();
    mempool.chain_changed(&[block], &[], &w.chain);
    assert!(!mempool.contains(&unstake.txid()), "spends a burned coin");
    assert!(
        !mempool.contains(&restake_before.txid()),
        "stakes with a burned key"
    );
    let restake_after = restake(&mut w);
    let error = mempool.accept(restake_after, &w.chain).unwrap_err();
    assert!(error.to_string().contains("burned"), "{error}");
    // Templates from that mempool stay valid.
    let template = {
        let mut block =
            build_template(&w.chain, &mempool, lock_of(&key(9)), unix_now(), &w.votes()).unwrap();
        mine(&mut block.header, params()).unwrap();
        block
    };
    let tip = w.chain.tip_hash();
    w.chain.accept_block(&template, unix_now()).unwrap();
    assert_ne!(w.chain.tip_hash(), tip);
    let state = w.chain.finality_state().unwrap();
    let ffg_key = sign::public(&ffg_secret(burned_staker));
    assert!(state.banned.contains(&ffg_key));
    assert_eq!(state.burned, 10 * COIN);
    assert!(w.chain.utxo(&stake).unwrap().is_none(), "burned");
    assert!(w
        .chain
        .stakes()
        .unwrap()
        .iter()
        .all(|s| s.outpoint != stake));

    // Its vote on the next block is refused; without it the block stands.
    // Templates leave it out, so it is put in by hand (the rule is checked
    // before the coinbase, which pays the votes the template carried).
    let with_burned = w.votes_with(true, true);
    assert!(with_burned.iter().any(|v| v.stake == stake));
    let tip = w.chain.tip_hash();
    let mut refused = w.block_with(Vec::new(), Vec::new(), Vec::new(), &with_burned);
    assert!(
        refused.votes.iter().all(|v| v.stake != stake),
        "templates skip it"
    );
    refused.votes = with_burned;
    refused.header.merkle_root = refused.compute_merkle_root();
    refused.header.filter_root = filter_root(&refused, &w.chain.tip_filter_root());
    mine(&mut refused.header, params()).unwrap();
    let error = w.chain.accept_block(&refused, unix_now()).unwrap_err();
    assert!(error.to_string().contains("burned stake"), "{error}");
    assert_eq!(w.chain.tip_hash(), tip);
    // The same evidence again burns nothing: invalid.
    let again = w.block_with(
        Vec::new(),
        Vec::new(),
        vec![double_vote(burned_staker, 41)],
        &w.votes(),
    );
    assert!(w.chain.accept_block(&again, unix_now()).is_err());
    w.mine(Vec::new()).unwrap();

    // Another node never saw the evidence and mines a longer branch.
    // Fork choice goes by justification first (§9). The burned validator
    // has left our totals, so our votes already justify epoch 42; theirs,
    // with all five validators counted, need further: they mine until
    // their branch's justification is later than ours.
    while other.chain.height() < 44 * l + 3 {
        other.mine(Vec::new()).unwrap();
    }
    for h in fork_at + 1..=other.chain.height() {
        let hash = other.chain.hash_at(h).unwrap();
        let block = other.chain.block(&hash).unwrap().unwrap();
        w.chain.accept_block(&block, unix_now()).unwrap();
    }
    assert_eq!(w.chain.tip_hash(), other.chain.tip_hash());
    assert!(w.chain.utxo(&stake).unwrap().is_some(), "restored");
    let state = w.chain.finality_state().unwrap();
    assert_eq!(state, other.chain.finality_state().unwrap());
    assert_eq!(state.burned, 0);
    assert!(state.banned.is_empty());
    assert_eq!(w.chain.stakes().unwrap(), other.chain.stakes().unwrap());
    assert_fund_totals(&w.chain);
    assert_fund_totals(&other.chain);
    assert_eq!(w.chain.fund_totals(), other.chain.fund_totals());
}

/// §8's cancellation order on a node: block N unstakes a stake and carries
/// evidence against its key, burning the new Unbonding output; N+1's votes
/// cancel N, which undoes that burn with the output and burns the restored
/// stake instead. Replacing N+1 with an approving block restores N with
/// its burn; both nodes agree on every step.
#[test]
fn a_cancelled_unstake_burns_the_restored_stake() {
    let (mut w, stakes) = staked();
    let l = params().ffg.checkpoint_interval;
    // N at 219, so N+1 opens a voter period (10 on regtest) and fixes a
    // stake root right after the cancellation (review M1).
    w.mine_to(44 * l - 2);
    assert_eq!((w.chain.height() + 2) % params().voter_period, 0);
    let burned_staker = STAKERS[4];
    let stake = OutPoint {
        txid: stakes.txid(),
        vout: 4,
    };
    let spent = w.chain.utxo(&stake).unwrap().unwrap().output;
    let unstake = signed(
        vec![stake],
        &[spent],
        vec![TxOut {
            amount: spent.amount,
            lock: lock_of(&key(1)),
            kind: OutputKind::Unbonding,
        }],
    );
    let unbonding = OutPoint {
        txid: unstake.txid(),
        vout: 0,
    };
    let block_n = w.block_with(
        vec![unstake],
        Vec::new(),
        vec![double_vote(burned_staker, 41)],
        &w.votes(),
    );
    w.chain.accept_block(&block_n, unix_now()).unwrap();
    let n = w.chain.height();
    assert!(
        w.chain.utxo(&unbonding).unwrap().is_none(),
        "burned at once"
    );
    assert!(w.chain.utxo(&stake).unwrap().is_none(), "spent");
    assert_eq!(w.chain.finality_state().unwrap().burned, 10 * COIN);

    // A second node, at N, approves it instead.
    let mut other = w.fork(n);

    // N+1 cancels N: the four unburned stakes reject it.
    let rejects = w.votes_with(false, false);
    assert_eq!(rejects.len(), STAKERS.len() - 1);
    let cancelling = w.block_with(Vec::new(), Vec::new(), Vec::new(), &rejects);
    w.chain.accept_block(&cancelling, unix_now()).unwrap();
    assert_eq!(
        w.chain.cancelled_parent(&cancelling.id()).unwrap(),
        Some(true)
    );
    let state = w.chain.finality_state().unwrap();
    assert_eq!(state.burned, 10 * COIN, "the stake's, not the Unbonding's");
    assert!(
        w.chain.utxo(&stake).unwrap().is_none(),
        "restored, then burned"
    );
    assert!(w.chain.utxo(&unbonding).unwrap().is_none(), "never existed");
    assert!(state
        .banned
        .contains(&sign::public(&ffg_secret(burned_staker))));
    // The root N+1 fixes leaves the burned stake out: it was burned at the
    // cancellation, before the snapshot point (§4, §8).
    let root = w.chain.stake_root_at(n + 1).unwrap().unwrap();
    let unspent = w.chain.stakes().unwrap();
    assert!(unspent.iter().all(|s| s.outpoint != stake));
    assert_eq!(
        (root.count + root.rest_count) as usize,
        unspent.len(),
        "the root commits only stakes that exist"
    );

    // The other node's longer branch approves N: the Unbonding burn stands.
    for _ in 0..2 {
        let block = other.block(Vec::new(), Vec::new());
        other.chain.accept_block(&block, unix_now()).unwrap();
    }
    for h in n + 1..=other.chain.height() {
        let hash = other.chain.hash_at(h).unwrap();
        let block = other.chain.block(&hash).unwrap().unwrap();
        w.chain.accept_block(&block, unix_now()).unwrap();
    }
    assert_eq!(w.chain.tip_hash(), other.chain.tip_hash());
    assert!(w.chain.utxo(&stake).unwrap().is_none(), "spent by N again");
    assert!(w.chain.utxo(&unbonding).unwrap().is_none(), "burned by N");
    let state = w.chain.finality_state().unwrap();
    assert_eq!(state, other.chain.finality_state().unwrap());
    assert_eq!(state.burned, 10 * COIN);
    assert_eq!(w.chain.utxos().unwrap(), other.chain.utxos().unwrap());
    assert_fund_totals(&w.chain);
    assert_fund_totals(&other.chain);
    assert_eq!(w.chain.fund_totals(), other.chain.fund_totals());
}

/// Feeds `from`'s active blocks above `height` to `to`.
fn feed(from: &World, to: &mut World, height: u64) {
    for h in height + 1..=from.chain.height() {
        let hash = from.chain.hash_at(h).unwrap();
        let block = from.chain.block(&hash).unwrap().unwrap();
        to.chain.accept_block(&block, unix_now()).unwrap();
    }
}

/// Fork choice by justification (§9 rule 3): a branch with more work but
/// no attestations doesn't replace a branch whose attestations justify a
/// later checkpoint; and a node on the heavier branch moves to the
/// lighter, better-justified one once it sees it.
#[test]
fn the_better_justified_branch_wins_over_more_work() {
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(46 * l + 1);
    let fork_at = w.chain.height();
    let mut other = w.fork(fork_at);
    // Ours: two epochs of attestations.
    w.mine_to(48 * l + 3);
    let ours = w.chain.finality_state().unwrap().current_justified;
    // Theirs: more blocks, none carrying attestations.
    while other.chain.height() < w.chain.height() + 3 {
        let block = other.block(Vec::new(), Vec::new());
        other.chain.accept_block(&block, unix_now()).unwrap();
    }
    let theirs = other.chain.finality_state().unwrap().current_justified;
    assert!(ours.epoch > theirs.epoch, "{ours:?} vs {theirs:?}");
    assert!(
        other
            .chain
            .entry(&other.chain.tip_hash())
            .unwrap()
            .chain_work
            > w.chain.entry(&w.chain.tip_hash()).unwrap().chain_work
    );

    let tip = w.chain.tip_hash();
    let planned = w.chain.blocks_planned();
    feed(&other, &mut w, fork_at);
    assert_eq!(w.chain.tip_hash(), tip, "more work, less justification");
    // Fork choice estimated its justification from its finality data and
    // never validated it in full (review N1)...
    assert_eq!(w.chain.blocks_planned(), planned);
    // ...nor while it keeps growing as our own tip moves on: only our own
    // blocks are planned.
    for _ in 0..3 {
        let block = other.block(Vec::new(), Vec::new());
        other.chain.accept_block(&block, unix_now()).unwrap();
        w.chain.accept_block(&block, unix_now()).unwrap();
        w.mine(Vec::new()).unwrap();
    }
    assert_eq!(w.chain.blocks_planned() - planned, 3);
    let tip = w.chain.tip_hash();
    // A restart doesn't take the stored heavier branch either.
    let reopened = Chain::open(Box::new(w.store.clone()), params()).unwrap();
    assert_eq!(reopened.tip_hash(), tip);

    let heavier = other.chain.tip_hash();
    feed(&w, &mut other, fork_at);
    assert_eq!(other.chain.tip_hash(), tip, "moved to the justified branch");
    assert_ne!(other.chain.tip_hash(), heavier);
    assert_eq!(
        other.chain.finality_state().unwrap(),
        w.chain.finality_state().unwrap()
    );
}

/// Finality is never reverted (§9 rule 1): a branch forking below the
/// node's finalized checkpoint is refused, even with more work and a
/// later justified checkpoint (its validators signed both sides here).
#[test]
fn a_branch_below_the_finalized_checkpoint_never_wins() {
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(44 * l + 1);
    let fork_at = w.chain.height();
    let mut other = w.fork(fork_at);
    w.mine_to(52 * l);
    let finalized = w.chain.finality_state().unwrap().finalized;
    assert!(finalized.epoch * l > fork_at, "{finalized:?}");
    // The other branch carries attestations too, and goes further.
    other.mine_to(w.chain.height() + 15);
    let theirs = other.chain.finality_state().unwrap();
    let ours = w.chain.finality_state().unwrap();
    assert!(theirs.current_justified.epoch > ours.current_justified.epoch);

    let tip = w.chain.tip_hash();
    feed(&other, &mut w, fork_at);
    assert_eq!(w.chain.tip_hash(), tip, "finality is never reverted");
    assert_eq!(w.chain.finality_state().unwrap().finalized, finalized);
    // After a restart too.
    let reopened = Chain::open(Box::new(w.store.clone()), params()).unwrap();
    assert_eq!(reopened.tip_hash(), tip);
}

/// Rule 5 (§9): a lighter branch longer than `fork_eval_depth` is never
/// evaluated, so it costs nothing, and the tip stays.
#[test]
fn a_long_lighter_branch_is_not_evaluated() {
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(30 * l);
    let fork_at = w.chain.height();
    let mut other = w.fork(fork_at);
    let depth = params().ffg.fork_eval_depth;
    // Ours: further than the other branch, so it stays the heavier.
    w.mine_to(fork_at + depth + 5);
    while other.chain.height() < fork_at + depth + 2 {
        let block = other.block(Vec::new(), Vec::new());
        other.chain.accept_block(&block, unix_now()).unwrap();
    }
    let tip = w.chain.tip_hash();
    let planned = w.chain.blocks_planned();
    feed(&other, &mut w, fork_at);
    assert_eq!(w.chain.tip_hash(), tip);
    // Only the blocks within the depth were evaluated (rule 5 bounds the
    // fork's depth below the tip too, so here none is).
    assert_eq!(w.chain.blocks_planned(), planned);
}

/// Over the network (§9, rule 3 with presync): a node on a heavier branch
/// with less justification fetches a peer's lighter, better-justified
/// branch, which forks deeper than blocks are taken unasked, and moves to
/// it; the peer stays where it is.
#[test]
fn a_node_fetches_a_lighter_better_justified_branch_from_a_peer() {
    use keystead_node::node::{lock, Node};
    use std::time::{Duration, Instant};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(46 * l + 1);
    let fork_at = w.chain.height();
    let mut other = w.fork(fork_at);
    w.mine_to(48 * l + 3);
    while other.chain.height() < w.chain.height() + 3 {
        let block = other.block(Vec::new(), Vec::new());
        other.chain.accept_block(&block, unix_now()).unwrap();
    }
    let justified = w.chain.tip_hash();
    assert!(w.chain.height() - fork_at > keystead_node::presync::NEAR_TIP);
    let heavier = Node::new(other.chain).unwrap();
    let better = Node::new(w.chain).unwrap();
    let addr = better.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    heavier.connect(addr).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while lock(&heavier.chain).tip_hash() != justified {
        assert!(
            Instant::now() < deadline,
            "never fetched the justified branch"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(lock(&better.chain).tip_hash(), justified);
}

/// f6's node side end to end: each staker asks the node for its duty,
/// signs a single-signer vote and submits it; the node pools them, its
/// templates carry them aggregated by committee, and the blocks it mines
/// justify and finalise checkpoints. A vote with two signers isn't relayed;
/// what each key voted is remembered for the doppelganger check.
/// One block on a node: every staker's block vote, then, if `finality`,
/// each staker's finality vote if it has one due; then a block from the
/// node's template. How many finality votes the node took as new.
fn vote_and_mine(node: &keystead_node::node::Node, finality: bool) -> usize {
    vote_and_mine_without(node, finality, None)
}

/// [`vote_and_mine`], with staker `skip` signing no finality vote.
fn vote_and_mine_without(
    node: &keystead_node::node::Node,
    finality: bool,
    skip: Option<u8>,
) -> usize {
    let submitted = cast_votes(node, finality, skip);
    let mut block = keystead_node::work::template(node, lock_of(&key(9))).unwrap();
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    submitted
}

/// Every staker's block vote on the tip, then, if `finality`, each
/// staker's finality vote if it has one due (but `skip`'s), all given to
/// the node. How many finality votes it took as new.
fn cast_votes(node: &keystead_node::node::Node, finality: bool, skip: Option<u8>) -> usize {
    use keystead_node::node::lock;
    let mut submitted = 0;
    // Block votes, as the World's helper signs them.
    let tip = lock(&node.chain).tip_hash();
    if lock(&node.chain).voting_in_force(&tip).unwrap() {
        let voters = lock(&node.chain).voters_for(&tip).unwrap();
        let seed = lock(&node.chain).seed_of(&tip).unwrap();
        for member in voters.ranking(seed.as_hash(), COMMITTEE_SIZE) {
            let n = STAKERS
                .into_iter()
                .find(|&n| key(n).public_key() == member.voter_key)
                .unwrap();
            let vote = Vote {
                stake: member.outpoint,
                block: tip,
                approve: true,
                signals: 0,
                sig: sign_vote(
                    n,
                    Vote::digest(params().magic, &member.outpoint, &tip, true, 0),
                ),
            };
            let _ = node.submit_vote(vote, None);
        }
    }
    for n in STAKERS.into_iter().filter(|n| finality && Some(*n) != skip) {
        let key_n = sign::public(&ffg_secret(n));
        let Some(duty) = node.finality_duty(&key_n).unwrap() else {
            continue;
        };
        let sig = sign::sign(
            &ffg_secret(n),
            &params().ffg_root("vote", &duty.data.to_bytes()),
        );
        let single = Attestation {
            committee: duty.committee,
            data: duty.data,
            bits: bits_for(duty.size, &[duty.position]),
            sig,
        };
        if node.submit_attestation(single, None) == Ok(true) {
            submitted += 1;
            assert!(node.seen_votes(&key_n).contains(&duty.data));
        }
    }
    submitted
}

#[test]
fn a_node_pools_wallets_votes_and_its_templates_finalise() {
    use keystead_node::node::{lock, AttestationError, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(39 * l);
    let node = Node::new(w.chain).unwrap();
    let mut submitted = 0;
    for _ in 0..(12 * l) {
        submitted += vote_and_mine(&node, true);
    }
    assert!(submitted > 0);
    // A due vote with another key's signature: refused as bad (and counted
    // against a peer that relays it), never pooled.
    for n in STAKERS {
        let Some(duty) = node.finality_duty(&sign::public(&ffg_secret(n))).unwrap() else {
            continue;
        };
        let other = STAKERS.into_iter().find(|&m| m != n).unwrap();
        let forged = Attestation {
            committee: duty.committee,
            data: duty.data,
            bits: bits_for(duty.size, &[duty.position]),
            sig: sign::sign(
                &ffg_secret(other),
                &params().ffg_root("vote", &duty.data.to_bytes()),
            ),
        };
        if let Err(e) = node.submit_attestation(forged, None) {
            assert_eq!(e, AttestationError::BadSignature);
        }
        break;
    }
    let state = lock(&node.chain).finality_state().unwrap();
    assert!(state.on);
    assert!(state.finalized.epoch >= 45, "{:?}", state.finalized);
    // The seeds' monitor reads the same through getfinalityinfo: every
    // staker signed, so the previous epoch's share is over two-thirds.
    let Ok(info) = keystead_node::rpc::call_in_process(&node, "getfinalityinfo", &[]) else {
        panic!("getfinalityinfo failed");
    };
    assert_eq!(info["on"], true);
    assert_eq!(info["checkpoint_interval"], l);
    // The current epoch's weight is there too, its share in range or null
    // (no votes for it included yet).
    let cur = &info["current"]["share_bp"];
    assert!(
        cur.is_null() || cur.as_u64().is_some_and(|bp| bp <= 10_000),
        "{info}"
    );
    assert_eq!(info["finalized_epoch"], state.finalized.epoch);
    assert_eq!(info["justified_epoch"], state.current_justified.epoch);
    let share = info["previous"]["share_bp"].as_u64().unwrap();
    assert!((6_667..=10_000).contains(&share), "{info}");
    assert_eq!(
        info["previous"]["epoch"],
        info["epoch"].as_u64().unwrap() - 1
    );
    // Without the flag, no key list (the monitor's reply stays small).
    assert!(info.get("keys").is_none(), "{info}");
    // With it, key by key: the weights add up to the totals beside them,
    // the signed ones to the attesting weight, heaviest first.
    let Ok(verbose) =
        keystead_node::rpc::call_in_process(&node, "getfinalityinfo", &[serde_json::json!(true)])
    else {
        panic!("getfinalityinfo true failed");
    };
    let keys = verbose["keys"].as_array().unwrap();
    assert!(!keys.is_empty(), "{verbose}");
    assert_eq!(verbose["keys_omitted"], 0);
    assert_eq!(verbose["omitted_weight"]["previous"], "0");
    for slot in ["previous", "current"] {
        let weight =
            |k: &serde_json::Value| k[slot]["weight"].as_str().unwrap().parse::<u128>().unwrap();
        let total: u128 = keys.iter().map(weight).sum();
        let signed: u128 = keys
            .iter()
            .filter(|k| k[slot]["counted"] == true)
            .map(weight)
            .sum();
        assert_eq!(total.to_string(), verbose[slot]["total_weight"], "{slot}");
        assert_eq!(
            signed.to_string(),
            verbose[slot]["attesting_weight"],
            "{slot}"
        );
    }
    let firsts: Vec<u128> = keys
        .iter()
        .map(|k| k["previous"]["weight"].as_str().unwrap().parse().unwrap())
        .collect();
    assert!(firsts.windows(2).all(|w| w[0] >= w[1]), "heaviest first");
    for k in keys {
        let key = k["key"].as_str().unwrap();
        assert_eq!(key.len(), 96);
        assert_eq!(k["id"].as_str().unwrap(), &key[..16]);
    }
    assert!(keystead_node::rpc::call_in_process(
        &node,
        "getfinalityinfo",
        &[serde_json::json!("yes")]
    )
    .is_err());
    // Two signers in one relayed vote: refused.
    let two = Attestation {
        committee: 0,
        data: keystead_consensus::ffg::VoteData {
            slot_height: 0,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: 0,
            target_hash: Hash256::ZERO,
        },
        bits: vec![3],
        sig: [0; 96],
    };
    assert_eq!(
        node.submit_attestation(two, None),
        Err(AttestationError::NotSingle)
    );
}

/// ADR 0080: a relayed vote names its signer. On the tip, the
/// key must be the one its committee position names. Off the tip (another
/// branch's checkpoint), a vote by a key possession-proven here is checked
/// against that key and kept as evidence: a double vote found that way is
/// evidence the next block carries, with neither vote in any block. A
/// node handed that evidence by a peer checks it and carries it too.
/// ADR 0109: before finality has switched on, nothing is burnable, a
/// peer's evidence is dropped before any signature check, and none reaches
/// a template.
#[test]
fn evidence_before_finality_switches_on_is_dropped() {
    use keystead_node::node::{lock, Node};
    let (w, _) = staked();
    let node = Node::new(w.chain).unwrap();
    let key_0 = sign::public(&ffg_secret(STAKERS[0]));
    let epoch = {
        let chain = lock(&node.chain);
        assert!(!chain.finality_state().unwrap().ever_on());
        assert_eq!(chain.evidence_floor().unwrap(), None);
        assert!(!chain.burnable(&key_0).unwrap());
        chain.height() / params().ffg.checkpoint_interval
    };
    assert!(matches!(
        node.submit_evidence(double_vote(STAKERS[0], epoch), None),
        Ok(false)
    ));
    assert!(node.evidence_for(&lock(&node.chain)).is_empty());
}

/// ADR 0109 review M2: before finality has switched on, a staked key's
/// two relayed votes for one target (free to sign, since neither can burn)
/// are refused as foreign votes, so nodes keep and relay neither.
#[test]
fn relayed_double_votes_before_finality_switches_on_are_refused() {
    use keystead_node::message::RelayedAttestation;
    use keystead_node::node::{lock, AttestationError, Node};
    let (w, _) = staked();
    let node = Node::new(w.chain).unwrap();
    let key_0 = sign::public(&ffg_secret(STAKERS[0]));
    let epoch = {
        let chain = lock(&node.chain);
        assert!(!chain.finality_state().unwrap().ever_on());
        chain.height() / params().ffg.checkpoint_interval
    };
    for target in [1, 2] {
        let data = VoteData {
            slot_height: epoch * params().ffg.checkpoint_interval + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        let relayed = RelayedAttestation {
            attestation: Attestation {
                committee: 0,
                data,
                bits: bits_for(8, &[0]),
                sig: sign::sign(
                    &ffg_secret(STAKERS[0]),
                    &params().ffg_root("vote", &data.to_bytes()),
                ),
            },
            key: key_0,
        };
        assert!(matches!(
            node.relay_attestation(relayed, None),
            Err(AttestationError::Invalid(_))
        ));
    }
    assert!(node.evidence_for(&lock(&node.chain)).is_empty());
}

#[test]
fn a_vote_for_another_branch_is_evidence_from_its_relay_alone() {
    use keystead_node::message::RelayedAttestation;
    use keystead_node::node::{lock, AttestationError, EvidenceError, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(39 * l);
    let node = Node::new(w.chain).unwrap();
    for _ in 0..(8 * l) {
        vote_and_mine(&node, true);
    }
    assert!(lock(&node.chain).finality_state().unwrap().on);
    // Block votes only, until some staker has a finality vote due that the
    // node doesn't hold yet.
    let (n, duty) = loop {
        vote_and_mine(&node, false);
        if let Some(due) = STAKERS.into_iter().find_map(|n| {
            node.finality_duty(&sign::public(&ffg_secret(n)))
                .unwrap()
                .map(|duty| (n, duty))
        }) {
            break due;
        }
    };
    let key_n = sign::public(&ffg_secret(n));
    let other = STAKERS.into_iter().find(|&m| m != n).unwrap();
    let key_other = sign::public(&ffg_secret(other));
    let relay = |data: VoteData, by: u8, key: [u8; 48]| RelayedAttestation {
        attestation: Attestation {
            committee: duty.committee,
            data,
            bits: bits_for(duty.size, &[duty.position]),
            sig: sign::sign(
                &ffg_secret(by),
                &params().ffg_root("vote", &data.to_bytes()),
            ),
        },
        key,
    };
    // On the tip: the key its position names, and no other.
    assert_eq!(
        node.relay_attestation(relay(duty.data, n, key_other), None),
        Err(AttestationError::WrongKey)
    );
    assert_eq!(
        node.relay_attestation(relay(duty.data, n, key_n), None),
        Ok(true)
    );
    // A second node on the same chain, given the evidence only by a peer
    // (it never sees the other vote).
    let twin = {
        let chain = lock(&node.chain);
        let copy =
            Node::new(Chain::open(Box::new(MemoryStore::default()), params()).unwrap()).unwrap();
        for height in 1..=chain.height() {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            copy.submit_block(&block, None).unwrap();
        }
        copy
    };
    // The same target with another checkpoint: another branch's vote.
    let elsewhere = VoteData {
        target_hash: Hash256([7; 32]),
        ..duty.data
    };
    // Not a key with coins here, too far ahead or behind, or not the key
    // that signed: refused, the last as a relay no honest node sends.
    let stranger = sign::public(&ffg_secret(200));
    assert!(matches!(
        node.relay_attestation(relay(elsewhere, 200, stranger), None),
        Err(AttestationError::Invalid(_))
    ));
    let ahead = VoteData {
        target_epoch: lock(&node.chain).height() / l + 3,
        ..elsewhere
    };
    assert!(matches!(
        node.relay_attestation(relay(ahead, n, key_n), None),
        Err(AttestationError::Invalid(_))
    ));
    // Review H1: an old vote, which the gatherer wouldn't keep, is refused
    // before its signature is checked (a bad one shows no error).
    let behind = VoteData {
        target_epoch: (lock(&node.chain).height() / l).saturating_sub(16),
        ..elsewhere
    };
    assert!(matches!(
        node.relay_attestation(relay(behind, other, key_n), None),
        Err(AttestationError::Invalid(_))
    ));
    assert_eq!(
        node.relay_attestation(relay(elsewhere, n, key_other), None),
        Err(AttestationError::BadSignature)
    );
    assert!(node.evidence_for(&lock(&node.chain)).is_empty());
    // Signed by its key: the double vote is found.
    assert!(node
        .relay_attestation(relay(elsewhere, n, key_n), None)
        .is_ok());
    let found = node.evidence_for(&lock(&node.chain));
    assert_eq!(found.len(), 1);
    // A repeat is dropped before its signature is checked: with a bad one
    // it shows no error.
    assert_eq!(
        node.relay_attestation(relay(elsewhere, other, key_n), None),
        Ok(false)
    );
    // The twin takes it from a peer, once; a piece with a bad signature is
    // refused as no honest relay sends it, and never held.
    let mut forged = found[0].clone();
    forged.second.sig = forged.first.sig;
    assert_eq!(
        twin.submit_evidence(forged, None),
        Err(EvidenceError::Invalid("evidence signature"))
    );
    assert!(twin.evidence_for(&lock(&twin.chain)).is_empty());
    assert_eq!(twin.submit_evidence(found[0].clone(), None), Ok(true));
    assert_eq!(twin.submit_evidence(found[0].clone(), None), Ok(false));
    // Both carry it in their next block, and the key burns.
    for node in [&node, &twin] {
        vote_and_mine(node, true);
        let chain = lock(&node.chain);
        let block = chain.block(&chain.tip_hash()).unwrap().unwrap();
        assert_eq!(block.evidence, found);
        assert!(chain.finality_state().unwrap().banned.contains(&key_n));
    }
    // Review M1, H2: once the key is burned, its votes for other branches
    // and evidence against it are dropped before any signature check.
    let later = VoteData {
        target_hash: Hash256([8; 32]),
        ..elsewhere
    };
    assert!(matches!(
        node.relay_attestation(relay(later, n, key_n), None),
        Err(AttestationError::Invalid(_))
    ));
    let mut unchecked = found[0].clone();
    unchecked.second.sig = unchecked.first.sig;
    assert_eq!(node.submit_evidence(unchecked, None), Ok(false));
}

/// `finality.md` §7: a stake whose own key signs no finality vote (its block
/// votes not delegated) isn't paid for its block votes once finality has
/// run two epochs past its missed vote; every other committee vote is, and
/// its vote still counts toward the block's three and the PoW share.
#[test]
fn a_stake_missing_finality_is_unpaid_for_its_block_votes() {
    use keystead_node::node::{lock, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(39 * l);
    let node = Node::new(w.chain).unwrap();
    for _ in 0..(12 * l) {
        vote_and_mine(&node, true);
    }
    assert!(lock(&node.chain).finality_state().unwrap().on);
    // Every stake pays to one lock here: one output per paid vote.
    let paid = |block: &Block| {
        block.txs[0]
            .outputs
            .iter()
            .filter(|o| o.lock == lock_of(&key(30)))
            .count()
    };
    {
        let chain = lock(&node.chain);
        let tip = chain.block(&chain.tip_hash()).unwrap().unwrap();
        assert_eq!((tip.votes.len(), paid(&tip)), (5, 5), "all five paid");
    }
    // Stake 26 stops signing finality.
    for _ in 0..(4 * l) {
        vote_and_mine_without(&node, true, Some(26));
    }
    let chain = lock(&node.chain);
    let tip = chain.block(&chain.tip_hash()).unwrap().unwrap();
    assert_eq!(tip.votes.len(), 5, "its block vote is still carried");
    assert_eq!(paid(&tip), 4, "and unpaid");
}

/// F3 (`finality.md` §9 rule 2): a node whose own final checkpoint falls
/// more than the weak-subjectivity period below the chain it is shown says
/// so, and keeps saying it for the run. Here finality stalls (no one signs)
/// while blocks go on, as the chain would look to a node back from a long
/// time offline; while finality keeps up, nothing is said.
#[test]
fn a_node_far_behind_its_final_checkpoint_warns() {
    use keystead_node::node::{lock, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(39 * l);
    let node = Node::new(w.chain).unwrap();
    for _ in 0..(12 * l) {
        vote_and_mine(&node, true);
    }
    assert!(lock(&node.chain).own_final_height().unwrap() > 0);
    assert!(!node.offline_too_long(), "finality keeps up");
    // Votes already pooled can still finalise one more checkpoint, so the
    // gap is read afresh each block.
    loop {
        let (height, own, period) = {
            let chain = lock(&node.chain);
            (
                chain.height(),
                chain.own_final_height().unwrap(),
                chain.weak_subjectivity_blocks().unwrap(),
            )
        };
        assert!(period > 0);
        if height > own + period {
            break;
        }
        assert!(!node.offline_too_long(), "{height} {own} {period}");
        vote_and_mine(&node, false);
    }
    assert!(node.offline_too_long());
    // Held for the run, whatever happens next.
    for _ in 0..(4 * l) {
        vote_and_mine(&node, true);
    }
    assert!(node.offline_too_long());
}

/// A burned stake stays in its snapshot, but its votes are invalid from the
/// block after the burn (§8). The node's vote pool refuses them, as it must
/// hold only votes a block may carry: one held would make every template
/// carrying it an invalid block.
#[test]
fn the_vote_pool_refuses_a_burned_stakes_vote() {
    use keystead_node::node::{lock, Node, VoteError};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(42 * l + 1);
    let burned_staker = STAKERS[4];
    let attestations = w.attestations();
    let block = w.block_with(
        Vec::new(),
        attestations,
        vec![double_vote(burned_staker, 41)],
        &w.votes(),
    );
    w.chain.accept_block(&block, unix_now()).unwrap();
    let banned = w.chain.finality_state().unwrap().banned;
    assert_eq!(banned.len(), 1);
    // Every committee member's vote on the tip, the burned one's included
    // (five stakers, a committee of five: all of them sit on it).
    let votes = w.votes_with(true, true);
    assert_eq!(votes.len(), COMMITTEE_SIZE);
    let node = Node::new(w.chain).unwrap();
    let burned_stake = {
        let chain = lock(&node.chain);
        let tip = chain.tip_hash();
        chain
            .voters_for(&tip)
            .unwrap()
            .stakes()
            .iter()
            .find(|s| banned.contains(&s.ffg_key))
            .unwrap()
            .outpoint
    };
    for vote in votes {
        let result = node.submit_vote(vote, None);
        if vote.stake == burned_stake {
            assert!(matches!(result, Err(VoteError::Burned)), "{result:?}");
        } else {
            assert!(matches!(result, Ok(true)), "{result:?}");
        }
    }
    assert!(node.votes_for_tip().iter().all(|v| v.stake != burned_stake));
    // And the node no longer asks for it.
    let (_, wanted) = node.voters_wanted().unwrap();
    assert!(wanted.iter().all(|s| s.outpoint != burned_stake));
}

/// A finality key no stake holds, from a counter: keys a piece of evidence
/// names besides the one it burns.
fn named_secret(n: u32) -> SecretKey {
    let mut ikm = [0xEE; 32];
    ikm[..4].copy_from_slice(&n.to_le_bytes());
    sign::key_from(&ikm).unwrap()
}

/// A double vote by staker `n` for epoch `epoch` that also names 63 keys
/// holding nothing on each side, each with an inline proof of possession:
/// the most signature checks one piece can cost (2 + 126, §11). `next`
/// numbers the extra keys, so no two pieces share one.
fn heavy_double_vote(n: u8, epoch: u64, next: &mut u32) -> Evidence {
    let mut extra = || {
        *next += 1;
        named_secret(*next)
    };
    let a: Vec<SecretKey> = (0..63).map(|_| extra()).collect();
    let b: Vec<SecretKey> = (0..63).map(|_| extra()).collect();
    let vote = |others: &[SecretKey], target: u8| {
        let data = VoteData {
            slot_height: epoch * params().ffg.checkpoint_interval + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        let root = params().ffg_root("vote", &data.to_bytes());
        let mut signers: Vec<&SecretKey> = others.iter().collect();
        let own = ffg_secret(n);
        signers.push(&own);
        signers.sort_by_key(|s| sign::public(s));
        IndexedVote {
            keys: signers.iter().map(|s| sign::public(s)).collect(),
            data,
            sig: sign::aggregate(
                &signers
                    .iter()
                    .map(|s| sign::sign(s, &root))
                    .collect::<Vec<_>>(),
            )
            .unwrap(),
        }
    };
    let mut pops: Vec<keystead_consensus::ffg::Pop> = a
        .iter()
        .chain(&b)
        .map(|s| keystead_consensus::ffg::Pop {
            key: sign::public(s),
            pop: sign::pop(s),
        })
        .collect();
    pops.sort_by_key(|p| p.key);
    Evidence {
        first: vote(&a, 1),
        second: vote(&b, 2),
        pops,
    }
}

/// Node policy, end to end: the evidence a node's template carries fits the
/// block's signature budget (§11) with the attestations it carries too.
/// Four checked pieces of the largest kind (2 + 126 checks each) use the
/// whole budget by themselves; the template must leave out what doesn't
/// fit, keep it for a later block, and the block it builds must be valid.
#[test]
fn a_template_keeps_evidence_and_attestations_within_the_signature_budget() {
    use keystead_node::node::{lock, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    let budget = params().ffg.max_bls_per_block;
    w.mine_to(39 * l);
    let node = Node::new(w.chain).unwrap();
    for _ in 0..(8 * l) {
        vote_and_mine(&node, true);
    }
    assert!(lock(&node.chain).finality_state().unwrap().on);
    // Votes until the next block has finality votes to carry.
    loop {
        cast_votes(&node, true, None);
        if !node.attestations_for(&lock(&node.chain)).is_empty() {
            break;
        }
        let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
    let epoch = lock(&node.chain).height() / l - 1;
    let mut next = 0;
    let pieces: Vec<Evidence> = STAKERS[..4]
        .iter()
        .map(|&n| heavy_double_vote(n, epoch, &mut next))
        .collect();
    for piece in &pieces {
        assert_eq!(piece.pops.len(), 126);
        assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));
    }
    // The four take the whole budget alone.
    assert_eq!(pieces.len() * (2 + 126), budget);

    let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
    let checks = block.attestations.len()
        + block
            .evidence
            .iter()
            .map(|e| 2 + e.pops.len())
            .sum::<usize>();
    assert!(!block.attestations.is_empty());
    assert!(!block.evidence.is_empty(), "it carries what fits");
    mine(&mut block.header, params()).unwrap();
    let accepted = node.submit_block(&block, None);
    assert!(
        accepted.is_ok(),
        "the node's own template is refused ({} attestations, {} pieces, {checks} of {budget} checks): {accepted:?}",
        block.attestations.len(),
        block.evidence.len(),
    );
    assert!(checks <= budget);
    let chain = lock(&node.chain);
    assert_eq!(chain.tip_hash(), block.id());
    let banned = chain.finality_state().unwrap().banned;
    let (carried, left): (Vec<&Evidence>, Vec<&Evidence>) =
        pieces.iter().partition(|p| block.evidence.contains(p));
    for piece in &carried {
        let shared = piece
            .first
            .keys
            .iter()
            .find(|k| piece.second.keys.contains(k));
        assert!(banned.contains(shared.unwrap()));
    }
    // What didn't fit is still offered for the next block (not refused).
    assert!(!left.is_empty());
    drop(chain);
    let offered = node.evidence_for(&lock(&node.chain));
    for piece in left {
        assert!(offered.contains(piece), "a piece left out is kept");
    }
}

/// A transaction of key 1's coins creating one 10 KSTD stake with
/// finality key `n`, paying a fee so the mempool takes it.
fn stake_with_fee(w: &mut World, n: u8) -> Tx {
    let mut tx = w.tx(3, vec![stake_out(n)]);
    let change = tx.outputs.len() - 1;
    tx.outputs[change].amount = Amount::from_units(tx.outputs[change].amount.units() - 10_000);
    let coins: Vec<OutPoint> = tx.inputs.iter().map(|i| i.prevout).collect();
    let spent: Vec<TxOut> = coins
        .iter()
        .map(|c| w.chain.utxo(c).unwrap().unwrap().output)
        .collect();
    signed(coins, &spent, tx.outputs)
}

/// A node on a chain where finality is on, and a fee-paying stake
/// transaction for each finality key in `stakes`, made beforehand from
/// key 1's coins (not yet given to the node).
fn finality_node(stakes: &[u8]) -> (Arc<keystead_node::node::Node>, Vec<Tx>) {
    use keystead_node::node::{lock, Node};
    let (mut w, _) = staked();
    let l = params().ffg.checkpoint_interval;
    w.mine_to(39 * l);
    let txs = stakes.iter().map(|&n| stake_with_fee(&mut w, n)).collect();
    let node = Node::new(w.chain).unwrap();
    for _ in 0..(8 * l) {
        vote_and_mine(&node, true);
    }
    assert!(lock(&node.chain).finality_state().unwrap().on);
    (node, txs)
}

/// A double vote by staker `staker` for the epoch before the node's
/// current one whose first vote (both votes, if `both`) also names
/// finality key `other`, with an inline proof for it.
fn double_vote_naming(
    node: &keystead_node::node::Node,
    staker: u8,
    other: u8,
    both: bool,
) -> Evidence {
    use keystead_node::node::lock;
    let l = params().ffg.checkpoint_interval;
    let epoch = lock(&node.chain).height() / l - 1;
    let staker = ffg_secret(staker);
    let other = ffg_secret(other);
    let vote = |signers: &[&SecretKey], target: u8| {
        let data = VoteData {
            slot_height: epoch * l + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        let root = params().ffg_root("vote", &data.to_bytes());
        let mut signers = signers.to_vec();
        signers.sort_by_key(|s| sign::public(s));
        IndexedVote {
            keys: signers.iter().map(|s| sign::public(s)).collect(),
            data,
            sig: sign::aggregate(
                &signers
                    .iter()
                    .map(|s| sign::sign(s, &root))
                    .collect::<Vec<_>>(),
            )
            .unwrap(),
        }
    };
    Evidence {
        first: vote(&[&staker, &other], 1),
        second: if both {
            vote(&[&staker, &other], 2)
        } else {
            vote(&[&staker], 2)
        },
        pops: vec![keystead_consensus::ffg::Pop {
            key: sign::public(&other),
            pop: sign::pop(&other),
        }],
    }
}

/// Mines a block on the node's tip from `mempool`'s transactions and no
/// finality data (built by hand), after the stakers' block votes.
fn mine_plain(node: &keystead_node::node::Node) -> Block {
    use keystead_node::node::lock;
    cast_votes(node, false, None);
    let votes = node.votes_for_tip();
    let block = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        let mut block =
            build_template(&chain, &mempool, lock_of(&key(9)), unix_now(), &votes).unwrap();
        mine(&mut block.header, params()).unwrap();
        block
    };
    node.submit_block(&block, None).unwrap();
    block
}

/// Templates check evidence's signatures outside the chain's lock
/// (`Node::check_template_evidence`), once per tip; under the lock only the
/// cheap part runs. An answer is used only on the tip it was made for:
/// here the next block changes the state the piece is checked against, so
/// that on the new tip the piece no longer passes. It is checked again
/// there, refused, and the node's next block is valid.
#[test]
fn template_evidence_is_checked_outside_the_lock_and_only_used_on_its_tip() {
    use keystead_node::node::lock;
    let (node, txs) = finality_node(&[40]);
    let piece = double_vote_naming(&node, STAKERS[0], 40, false);
    assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));

    // Checked beforehand: under the lock, no signature is checked again,
    // however often templates ask.
    node.check_template_evidence();
    let before = lock(&node.chain).evidence_checks();
    for _ in 0..3 {
        let chain = lock(&node.chain);
        assert_eq!(node.finality_for(&chain).evidence, vec![piece.clone()]);
    }
    assert_eq!(lock(&node.chain).evidence_checks(), before);

    // A block with a stake transaction and no evidence: the piece is
    // still offered on the new tip.
    node.submit_tx(txs[0].clone(), None).unwrap();
    let block = mine_plain(&node);
    assert!(block.txs.iter().any(|tx| tx.txid() == txs[0].txid()));
    assert!(lock(&node.chain)
        .burnable(&sign::public(&ffg_secret(STAKERS[0])))
        .unwrap());

    // The answer for the old tip isn't used: the piece is checked again,
    // in full, under the lock (nothing checked it on this tip), and
    // refused.
    let before = lock(&node.chain).evidence_checks();
    {
        let chain = lock(&node.chain);
        assert!(node.finality_for(&chain).evidence.is_empty());
    }
    assert_eq!(lock(&node.chain).evidence_checks(), before + 1);
    // And the node's next block is valid.
    vote_and_mine(&node, true);
    let chain = lock(&node.chain);
    let tip = chain.block(&chain.tip_hash()).unwrap().unwrap();
    assert!(tip.evidence.is_empty());
}

/// A piece the check outside the lock refused on this tip is refused
/// under it without being checked again, and is no longer offered: it
/// waits (dormant), not dropped.
#[test]
fn template_evidence_refused_outside_the_lock_is_refused_unchecked() {
    use keystead_node::node::lock;
    let (node, txs) = finality_node(&[40]);
    let piece = double_vote_naming(&node, STAKERS[0], 40, false);
    assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));
    node.submit_tx(txs[0].clone(), None).unwrap();
    mine_plain(&node);

    // On the new tip the piece fails; checked outside the lock.
    node.check_template_evidence();
    let before = lock(&node.chain).evidence_checks();
    {
        let chain = lock(&node.chain);
        assert!(node.finality_for(&chain).evidence.is_empty());
    }
    assert_eq!(
        lock(&node.chain).evidence_checks(),
        before,
        "not checked under the lock"
    );
    // Refused: no longer offered on this tip, so nothing more is checked.
    node.check_template_evidence();
    {
        let chain = lock(&node.chain);
        assert!(node.finality_for(&chain).evidence.is_empty());
        assert!(node.evidence_for(&chain).is_empty());
    }
    assert_eq!(lock(&node.chain).evidence_checks(), before);
}

/// A block's transactions are applied before its evidence (§8), and a new
/// stake makes its finality key possession-proven: evidence with an
/// inline proof for that key would then be invalid in the same block. The
/// node's template carries the evidence and leaves that transaction for a
/// later block, so the block is valid, and the next one takes the
/// transaction.
#[test]
fn a_template_keeps_its_evidence_and_defers_a_stake_for_a_key_it_proves() {
    use keystead_node::node::lock;
    let (node, txs) = finality_node(&[41]);
    let piece = double_vote_naming(&node, STAKERS[0], 41, false);
    assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));
    node.submit_tx(txs[0].clone(), None).unwrap();

    cast_votes(&node, true, None);
    let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
    mine(&mut block.header, params()).unwrap();
    let accepted = node.submit_block(&block, None);
    let carries_stake = block.txs.iter().any(|tx| tx.txid() == txs[0].txid());
    assert!(
        accepted.is_ok(),
        "the node's own template is refused (evidence {}, stake transaction carried: {carries_stake}): {accepted:?}",
        block.evidence.len(),
    );
    assert_eq!(block.evidence, vec![piece]);
    assert!(!carries_stake);
    assert!(lock(&node.mempool).contains(&txs[0].txid()), "it waits");
    assert!(lock(&node.chain)
        .finality_state()
        .unwrap()
        .banned
        .contains(&sign::public(&ffg_secret(STAKERS[0]))));
    // The next block takes it.
    vote_and_mine(&node, true);
    let chain = lock(&node.chain);
    let tip = chain.block(&chain.tip_hash()).unwrap().unwrap();
    assert!(tip.txs.iter().any(|tx| tx.txid() == txs[0].txid()));
}

/// New stakes take what the attestations and the evidence leave of the
/// block's signature budget (§11): with evidence leaving one check, one
/// of two waiting stake transactions goes in, the other waits, and the
/// block is valid.
#[test]
fn new_stakes_take_what_evidence_leaves_of_the_signature_budget() {
    use keystead_node::node::lock;
    let budget = params().ffg.max_bls_per_block;
    let (node, txs) = finality_node(&[41, 42]);
    // Votes until the next block has finality votes to carry.
    let attestations = loop {
        cast_votes(&node, true, None);
        let carried = node.attestations_for(&lock(&node.chain)).len();
        if carried > 0 {
            break carried;
        }
        vote_and_mine(&node, true);
    };
    let epoch = lock(&node.chain).height() / params().ffg.checkpoint_interval - 1;
    let mut next = 0;
    let mut pieces: Vec<Evidence> = STAKERS[..3]
        .iter()
        .map(|&n| heavy_double_vote(n, epoch, &mut next))
        .collect();
    // The fourth sized to leave exactly one check.
    let proofs = budget - attestations - 3 * 128 - 2 - 1;
    pieces.push(sized_double_vote(STAKERS[3], epoch, proofs, &mut next));
    for piece in &pieces {
        assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));
    }
    for tx in &txs {
        node.submit_tx(tx.clone(), None).unwrap();
    }

    let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
    assert_eq!(block.attestations.len(), attestations);
    assert_eq!(block.evidence.len(), 4);
    let stakes = block
        .txs
        .iter()
        .flat_map(|tx| &tx.outputs)
        .filter(|o| o.is_stake())
        .count();
    assert_eq!(stakes, 1, "the one check left");
    assert_eq!(keystead_consensus::ffg::bls_checks(&block), budget);
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    assert_eq!(lock(&node.chain).tip_hash(), block.id());
    let waiting = txs
        .iter()
        .filter(|tx| lock(&node.mempool).contains(&tx.txid()))
        .count();
    assert_eq!(waiting, 1);
}

/// A double vote by staker `n` for `epoch` naming `proofs` more keys
/// holding nothing, split between its two votes, each with an inline
/// proof.
fn sized_double_vote(n: u8, epoch: u64, proofs: usize, next: &mut u32) -> Evidence {
    let mut extra = || {
        *next += 1;
        named_secret(*next)
    };
    let a: Vec<SecretKey> = (0..proofs.div_ceil(2)).map(|_| extra()).collect();
    let b: Vec<SecretKey> = (0..proofs / 2).map(|_| extra()).collect();
    let vote = |others: &[SecretKey], target: u8| {
        let data = VoteData {
            slot_height: epoch * params().ffg.checkpoint_interval + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: epoch,
            target_hash: Hash256([target; 32]),
        };
        let root = params().ffg_root("vote", &data.to_bytes());
        let own = ffg_secret(n);
        let mut signers: Vec<&SecretKey> = others.iter().collect();
        signers.push(&own);
        signers.sort_by_key(|s| sign::public(s));
        IndexedVote {
            keys: signers.iter().map(|s| sign::public(s)).collect(),
            data,
            sig: sign::aggregate(
                &signers
                    .iter()
                    .map(|s| sign::sign(s, &root))
                    .collect::<Vec<_>>(),
            )
            .unwrap(),
        }
    };
    let mut pops: Vec<keystead_consensus::ffg::Pop> = a
        .iter()
        .chain(&b)
        .map(|s| keystead_consensus::ffg::Pop {
            key: sign::public(s),
            pop: sign::pop(s),
        })
        .collect();
    pops.sort_by_key(|p| p.key);
    Evidence {
        first: vote(&a, 1),
        second: vote(&b, 2),
        pops,
    }
}

/// Template requests arriving together on a new tip (pools polling) check
/// each offered piece once between them, not once each.
#[test]
fn concurrent_templates_check_each_piece_once() {
    use keystead_node::node::lock;
    let (node, _) = finality_node(&[]);
    let epoch = lock(&node.chain).height() / params().ffg.checkpoint_interval - 1;
    let mut next = 0;
    let piece = heavy_double_vote(STAKERS[0], epoch, &mut next);
    assert_eq!(node.submit_evidence(piece, None), Ok(true));
    let before = node.template_evidence_checks();
    let start = Arc::new(std::sync::Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|_| {
            let (node, start) = (node.clone(), start.clone());
            std::thread::spawn(move || {
                start.wait();
                node.check_template_evidence();
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(node.template_evidence_checks(), before + 1);
}

/// As above, but the piece names the stake's key in both votes, so it
/// burns that key too: the held-back stake transaction then has a burned
/// key, and the mempool drops it rather than mine it in the next block.
/// Both blocks are valid.
#[test]
fn a_held_back_stake_whose_key_the_evidence_burns_leaves_the_mempool() {
    use keystead_node::node::lock;
    let (node, txs) = finality_node(&[43]);
    let piece = double_vote_naming(&node, STAKERS[0], 43, true);
    assert_eq!(node.submit_evidence(piece.clone(), None), Ok(true));
    node.submit_tx(txs[0].clone(), None).unwrap();

    cast_votes(&node, true, None);
    let mut block = keystead_node::work::template(&node, lock_of(&key(9))).unwrap();
    assert_eq!(block.evidence, vec![piece]);
    assert!(block.txs.iter().all(|tx| tx.txid() != txs[0].txid()));
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
    let banned = lock(&node.chain).finality_state().unwrap().banned;
    assert!(banned.contains(&sign::public(&ffg_secret(43))));
    assert!(!lock(&node.mempool).contains(&txs[0].txid()), "dropped");
    // The next template is valid, without it.
    vote_and_mine(&node, true);
    let chain = lock(&node.chain);
    let tip = chain.block(&chain.tip_hash()).unwrap().unwrap();
    assert!(tip.txs.iter().all(|tx| tx.txid() != txs[0].txid()));
}
