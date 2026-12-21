//! Finality over a real regtest network (f8; `docs/spec/finality.md`):
//! nodes over TCP on localhost, stakers' wallets signing their finality
//! votes as the app does (the watch for the key signing elsewhere, then
//! each duty through the wallet's signing protection), votes relayed
//! between nodes and carried by whichever node mines. Covers the
//! pre-testnet gate's "finalising on a multi-node regtest", stakers going
//! offline mid-epoch, a node cut off and rejoining, and a key signing on
//! both sides of a partition being burned everywhere.
//!
//! Block voting is in force throughout (regtest needs 3 stakes): every
//! block needs 3 of its committee's 5 votes, so a side of a partition
//! holding fewer than 3 voting stakes can't mine at all. Two sides both
//! mining needs a stake voting on both, which is the double-sign case.
//! That the better-justified branch beats more work is tested on a chain
//! of its own (`tests/finality.rs`).

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::{address, Amount};
use keystead_consensus::ffg::Attestation;
use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network, Params};
use keystead_node::attest::bits_for;
use keystead_node::chain::Chain;
use keystead_node::first_watch::{self, Step, Waiting};
use keystead_node::node::{lock, Node, WatchGate};
use keystead_node::source::NodeSource;
use keystead_node::store::MemoryStore;
use keystead_node::work::template;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{RecoveryPhrase, Wallet};
use tempfile::TempDir;

/// Deliberately weak key stretching so tests do not take seconds each.
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const COIN: u64 = 100_000_000;

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

/// Regtest's parameters with backup voters admissible a second apart, not
/// 30: in a partition a side's committee draw can miss one of its stakes,
/// and its block then needs a backup's vote, which a test can't wait 30
/// seconds a rank for. `dormant_epochs` too, when given.
fn partition_params(dormant_epochs: Option<u64>) -> &'static Params {
    Box::leak(Box::new(Params {
        vote_step_secs: 1,
        ffg: keystead_consensus::params::FfgParams {
            dormant_epochs: dormant_epochs.unwrap_or(params().ffg.dormant_epochs),
            ..params().ffg
        },
        ..params().clone()
    }))
}

fn node_with(params: &'static Params) -> Arc<Node> {
    Node::new(Chain::open(Box::new(MemoryStore::default()), params).unwrap()).unwrap()
}

fn listen(node: &Arc<Node>) -> SocketAddr {
    node.listen("127.0.0.1:0".parse().unwrap()).unwrap()
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn lock_of_address(addr: &str) -> LockHash {
    LockHash(address::decode(params().hrp, addr).unwrap())
}

/// Mines one block on `node` from its own template (carrying the votes and
/// evidence it holds).
fn mine_on(node: &Node) {
    mine_to(node, lock_of(&key(9)));
}

/// As [`mine_on`], paying `finder`. Every block comes from a template, so
/// its time is the clock's (`finality.md` §12: a node counts only recent
/// blocks' votes for the signing watch and the evidence gatherer, and an
/// old chain would also let blocks wait out the vote timeout).
fn mine_to(node: &Node, finder: LockHash) {
    // Relayed block votes may still be on their way: wait for them. Still
    // short after a moment (a committee seat whose staker is elsewhere),
    // the block is stamped later, a step at a time, until backups' votes
    // count, as a miner waiting would (§4.6). The chain's clock runs ahead
    // of the real one here (blocks a second apart, mined faster), so
    // waiting in real time would never get there.
    let deadline = Instant::now() + Duration::from_secs(10);
    let started = Instant::now();
    let mut later = 0;
    let mut block = loop {
        let built = if started.elapsed() < Duration::from_millis(300) {
            template(node, finder)
        } else {
            later += 1;
            let votes = node.votes_for_tip();
            let chain = lock(&node.chain);
            let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
            let finality = node.finality_for(&chain);
            let mempool = lock(&node.mempool);
            keystead_node::miner::build_template_carrying(
                &chain,
                &mempool,
                finder,
                tip_time + later * chain.params().vote_step_secs,
                &votes,
                0,
                &finality,
            )
            .map_err(|e| keystead_miner::WorkError::Other(e.to_string()))
        };
        match built {
            Ok(block) => break block,
            Err(e) => {
                assert!(Instant::now() < deadline, "no template: {e}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    mine(&mut block.header, params()).unwrap();
    node.submit_block(&block, None).unwrap();
}

/// A staker: a wallet holding one 10 KSTD stake, signing on `node`.
struct Staker {
    _dir: TempDir,
    wallet: Wallet,
    phrase: RecoveryPhrase,
    node: usize,
    online: bool,
    watching: bool,
    /// Its chain isn't confirmed on this computer yet: the first-watch rule
    /// applies (`keystead_node::first_watch`, ADR 0120), as in the app.
    gate: bool,
}

impl Staker {
    fn key(&self) -> [u8; 48] {
        self.wallet.finality_public_key()
    }

    /// What the app's signing tick does (`sign_finality`), less its random
    /// delay: start the watch once, take what the node saw this key vote,
    /// then sign the duty if the protection allows. Whether it signed.
    fn tick(&mut self, node: &Node) -> bool {
        if !self.online {
            return false;
        }
        // Block votes first, as the app casts them; for every rank at once,
        // backups too, where the app signs a backup's vote once its time
        // comes (`mine_to` stamps blocks later rather than wait for it).
        let (tip, wanted) = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            let voters = chain.voters_for(&tip).unwrap();
            let seed = chain.seed_of(&tip).unwrap();
            let ranked = voters.ranking(seed.as_hash(), voters.len());
            (tip, ranked)
        };
        for stake in &wanted {
            if let Some(vote) = self.wallet.sign_vote(stake, &tip, true).unwrap() {
                let _ = node.submit_vote(vote, None);
            }
        }
        let l = params().ffg.checkpoint_interval;
        let (height, justified) = {
            let chain = lock(&node.chain);
            (chain.height(), chain.justified_epoch().unwrap())
        };
        let epoch = height / l;
        if self.gate {
            let long = self.wallet.finality_watch_is_long().unwrap();
            match first_watch::step(node, true, self.watching, long) {
                Step::Wait(_) => return false,
                Step::StopLong => {
                    self.watching = false;
                    return false;
                }
                Step::BeginLong if !self.watching => {
                    self.wallet
                        .begin_long_finality_watch(epoch, justified)
                        .unwrap();
                    self.watching = true;
                }
                Step::BeginUsual if !self.watching => {
                    // Confirmed by peers in enough groups: remembered.
                    self.gate = false;
                }
                _ => {}
            }
        }
        if !self.watching {
            self.wallet.begin_finality_watch(epoch, justified).unwrap();
            self.watching = true;
        }
        let key = self.key();
        self.wallet
            .observe_finality_votes(&node.seen_votes(&key))
            .unwrap();
        let Some(duty) = node.finality_duty(&key).unwrap() else {
            return false;
        };
        self.wallet
            .note_finality_duty(duty.data.target_epoch)
            .unwrap();
        let Some(sig) = self.wallet.sign_finality_vote(&duty.data, epoch).unwrap() else {
            return false;
        };
        // The long watch ran in full: the computer is marked, as the app
        // marks it (ADR 0120).
        self.gate = false;
        let attestation = Attestation {
            committee: duty.committee,
            data: duty.data,
            bits: bits_for(duty.size, &[duty.position]),
            sig,
        };
        let _ = node.submit_attestation(attestation, None);
        true
    }
}

/// `count` stakers' wallets, each with one 10 KSTD stake, on a chain built
/// on one node; and that node.
fn staked_world(count: usize) -> (Arc<Node>, Vec<Staker>) {
    staked_world_on(count, new_node())
}

/// As [`staked_world`], on `node` (fresh, at genesis).
fn staked_world_on(count: usize, node: Arc<Node>) -> (Arc<Node>, Vec<Staker>) {
    let source = NodeSource(node.clone());
    let mut stakers: Vec<Staker> = (0..count)
        .map(|_| {
            let dir = tempfile::tempdir().unwrap();
            let (mut wallet, phrase) =
                Wallet::create(dir.path(), Network::Regtest, "password", FAST).unwrap();
            wallet.mark_backup_confirmed().unwrap();
            Staker {
                _dir: dir,
                wallet,
                phrase,
                node: 0,
                online: true,
                watching: false,
                gate: false,
            }
        })
        .collect();
    // Regtest's genesis is old, and templates stamp a block at most
    // `cap_escape_secs - 1` after its parent, so a chain mined from it
    // would trail the clock for good. One block stamped now catches it up
    // (it takes the escape and adds no work, which doesn't matter here).
    {
        let mut block = template(&node, lock_of(&key(9))).unwrap();
        block.header.time = keystead_node::node::unix_now();
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
    for staker in &stakers {
        let address = staker.wallet.receive_address().unwrap();
        for _ in 0..25 {
            mine_to(&node, lock_of_address(&address));
        }
    }
    for _ in 0..101 {
        mine_on(&node);
    }
    for staker in stakers.iter_mut() {
        staker.wallet.sync(&source).unwrap();
        let stake = staker
            .wallet
            .prepare_stake(Amount::from_units(10 * COIN))
            .unwrap();
        staker.wallet.send_staking(&stake, &source).unwrap();
    }
    mine_on(&node);
    (node, stakers)
}

/// A node holding `from`'s active chain, fed block by block (no network).
fn copy_of(from: &Node) -> Arc<Node> {
    let node = node_with(from.params);
    let chain = lock(&from.chain);
    for height in 1..=chain.height() {
        let block = chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        node.submit_block(&block, None).unwrap();
    }
    node
}

fn tip(node: &Node) -> keystead_common::Hash256 {
    lock(&node.chain).tip_hash()
}

fn finalized(node: &Node) -> (u64, keystead_common::Hash256) {
    let state = lock(&node.chain).finality_state().unwrap();
    (state.finalized.epoch, state.finalized.hash)
}

/// One round: every online staker signs on its node, `miner` mines, and
/// every node in `group` reaches its tip.
fn round(nodes: &[Arc<Node>], stakers: &mut [Staker], miner: usize, group: &[usize]) {
    for staker in stakers.iter_mut() {
        let node = nodes[staker.node].clone();
        staker.tick(&node);
    }
    // Relayed votes reach the miner before it builds its template.
    thread::sleep(Duration::from_millis(30));
    mine_on(&nodes[miner]);
    let want = tip(&nodes[miner]);
    wait_for("the block to reach every node", || {
        group.iter().all(|&i| tip(&nodes[i]) == want)
    });
}

fn shut(nodes: &[Arc<Node>]) {
    for node in nodes {
        node.request_shutdown();
    }
}

/// The pre-testnet gate (owner, 2026-10-23): three nodes in a line (A–B–C,
/// so A's and C's votes cross B), stakers on every node, each node mining
/// in turn. Every node finalises the same checkpoints, with the same
/// finality state.
#[test]
fn three_nodes_finalise_with_stakers_spread_across_them() {
    let (a, mut stakers) = staked_world(4);
    let (b, c) = (copy_of(&a), copy_of(&a));
    let a_addr = listen(&a);
    let b_addr = listen(&b);
    b.connect(a_addr).unwrap();
    c.connect(b_addr).unwrap();
    let nodes = vec![a, b, c];
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 0, 1, 2][i];
    }
    let all = [0, 1, 2];
    let mut rounds = 0;
    while finalized(&nodes[0]).0 < 8 {
        assert!(rounds < 400, "never finalised: {:?}", finalized(&nodes[0]));
        round(&nodes, &mut stakers, rounds % 3, &all);
        rounds += 1;
    }
    let state = lock(&nodes[0].chain).finality_state().unwrap();
    for node in &nodes[1..] {
        assert_eq!(finalized(node), finalized(&nodes[0]));
        assert_eq!(
            lock(&node.chain).finality_state().unwrap().commitment(),
            state.commitment()
        );
    }
    shut(&nodes);
}

/// Stakers going offline mid-epoch (`finality.md` §2, §5): with one of
/// five equal stakes gone, four-fifths remain and finality goes on. With
/// two gone, blocks still get their 3 votes but three-fifths can't
/// justify: finality stalls until the two go dormant (F1), out of the
/// totals, and the three carry it again. When they come back they return
/// from dormancy, and nothing final was ever reverted.
#[test]
fn stakers_going_offline_stall_finality_until_dormancy_and_return() {
    use keystead_consensus::ffg_state::flag;
    let (a, mut stakers) = staked_world(5);
    let b = copy_of(&a);
    b.connect(listen(&a)).unwrap();
    let nodes = vec![a, b];
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = i % 2;
    }
    let all = [0, 1];
    let l = params().ffg.checkpoint_interval as usize;
    let mut rounds = 0;
    let run = |stakers: &mut Vec<Staker>, rounds: &mut usize, count: usize| {
        for _ in 0..count {
            round(&nodes, stakers, *rounds % 2, &all);
            *rounds += 1;
        }
    };
    let justified = || {
        lock(&nodes[0].chain)
            .finality_state()
            .unwrap()
            .current_justified
            .epoch
    };
    let dormant = |key: &[u8; 48]| {
        let state = lock(&nodes[0].chain).finality_state().unwrap();
        state
            .validators
            .iter()
            .any(|v| v.key == *key && v.flags & flag::DORMANT != 0)
    };
    while finalized(&nodes[0]).0 < 6 {
        assert!(rounds < 400, "never finalised");
        run(&mut stakers, &mut rounds, 1);
    }
    // One goes offline two blocks into an epoch, for two epochs.
    while lock(&nodes[0].chain).height() as usize % l != 2 {
        run(&mut stakers, &mut rounds, 1);
    }
    stakers[4].online = false;
    let before = finalized(&nodes[0]);
    run(&mut stakers, &mut rounds, 2 * l);
    assert!(
        finalized(&nodes[0]).0 > before.0,
        "four-fifths should finalise"
    );
    stakers[4].online = true;
    let back_by = rounds + 20 * l;
    while dormant(&stakers[4].key()) || finalized(&nodes[0]).0 < before.0 + 4 {
        assert!(rounds < back_by, "the first staker never came back");
        run(&mut stakers, &mut rounds, 1);
    }

    // Two go offline mid-epoch: justification stalls.
    while lock(&nodes[0].chain).height() as usize % l != 2 {
        run(&mut stakers, &mut rounds, 1);
    }
    stakers[3].online = false;
    stakers[4].online = false;
    let stalled = finalized(&nodes[0]);
    let mut last = justified();
    let mut still_since = rounds;
    let mut stall = 0;
    let resumed_by = rounds + 30 * l;
    while finalized(&nodes[0]).0 <= stalled.0 + 1 {
        assert!(rounds < resumed_by, "finality never resumed with three");
        run(&mut stakers, &mut rounds, 1);
        if justified() != last {
            stall = stall.max(rounds - still_since);
            last = justified();
            still_since = rounds;
        }
    }
    assert!(stall > l, "no stall: justified moved every {stall} blocks");
    assert!(dormant(&stakers[3].key()) && dormant(&stakers[4].key()));

    // Both return: they leave dormancy, and finality goes on.
    stakers[3].online = true;
    stakers[4].online = true;
    let back_by = rounds + 30 * l;
    let resumed = finalized(&nodes[0]);
    while dormant(&stakers[3].key())
        || dormant(&stakers[4].key())
        || finalized(&nodes[0]).0 < resumed.0 + 2
    {
        assert!(rounds < back_by, "the two never came back");
        run(&mut stakers, &mut rounds, 1);
    }
    let chain = lock(&nodes[0].chain);
    for checkpoint in [stalled, resumed] {
        assert_eq!(
            chain.hash_at(checkpoint.0 * l as u64).unwrap(),
            checkpoint.1,
            "a final checkpoint left the chain"
        );
    }
    drop(chain);
    assert_eq!(finalized(&nodes[1]), finalized(&nodes[0]));
    shut(&nodes);
}

/// A node cut off from the rest (§9, §10): its one staker can't give its
/// blocks 3 votes, so it mines nothing; B and C, with four of five stakes,
/// keep finalising. Rejoined, A takes their chain, with the same final
/// checkpoint, and every node goes on finalising together.
#[test]
fn a_node_cut_off_stalls_and_rejoins_the_final_chain() {
    let (a, mut stakers) = staked_world(5);
    let b = copy_of(&a);
    let a_addr = listen(&a);
    b.connect(a_addr).unwrap();
    let nodes = vec![a, b];
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 1, 1, 1, 1][i];
    }
    let all = [0, 1];
    let mut rounds = 0;
    while finalized(&nodes[1]).0 < 6 {
        assert!(rounds < 400, "never finalised");
        round(&nodes, &mut stakers, 1, &all);
        rounds += 1;
    }
    // A goes: a fresh node on its own takes its place, with its staker.
    let shared = finalized(&nodes[1]);
    nodes[0].request_shutdown();
    let cut = copy_of(&nodes[1]);
    let nodes = vec![cut, nodes[1].clone()];
    let l = params().ffg.checkpoint_interval as usize;
    for _ in 0..(6 * l) {
        round(&nodes, &mut stakers, 1, &[1]);
        // A's one staker votes on A's tip; A can't build a block.
        let node = nodes[0].clone();
        stakers[0].tick(&node);
        assert!(template(&nodes[0], lock_of(&key(9))).is_err());
    }
    assert!(finalized(&nodes[1]).0 > shared.0 + 3);
    assert_eq!(finalized(&nodes[0]), shared);
    // Rejoined: A takes the final chain, and both go on together.
    nodes[0].connect(listen(&nodes[1])).unwrap();
    let want = tip(&nodes[1]);
    wait_for("A to catch up", || tip(&nodes[0]) == want);
    assert_eq!(finalized(&nodes[0]), finalized(&nodes[1]));
    let before = finalized(&nodes[1]).0;
    for i in 0..(4 * l) {
        round(&nodes, &mut stakers, i % 2, &all);
    }
    assert!(finalized(&nodes[0]).0 > before);
    assert_eq!(finalized(&nodes[0]), finalized(&nodes[1]));
    shut(&nodes);
}

/// A key signing on both sides of a partition (§8): the same recovery
/// phrase on two computers, one with each side, each turned on by hand
/// (both start at once, so neither sees the other in its watch). With
/// five stakes, every stake sits on every committee, and the doubled
/// stake gives each side the 3 votes its blocks need. Its votes for one
/// target conflict; once the sides join, a node's evidence gatherer finds
/// them in the two branches' blocks, its template carries the evidence,
/// and the key is burned on every node, its stake gone.
#[test]
fn a_key_signing_on_both_sides_of_a_partition_is_burned_everywhere() {
    // Regtest's dormancy is fast (2 epochs, half the weight an epoch), so
    // in a partition each side would soon drop the other's stake from its
    // totals and finalise on its own, and the two final checkpoints would
    // then keep the sides apart for good (rule 1; rule 6's alert and
    // operator choice aren't built). Mainnet's and testnet's churn bounds
    // that to weeks (§8, the weak-subjectivity period). So here dormancy
    // waits long enough that neither side justifies while apart.
    let (a, mut stakers) = staked_world_on(5, node_with(partition_params(Some(200))));
    // Finality first, on one node: stakes become validators only through
    // finality-fixed history (§2).
    let mut rounds = 0;
    while finalized(&a).0 < 6 {
        assert!(rounds < 400, "never finalised");
        round(std::slice::from_ref(&a), &mut stakers, 0, &[0]);
        rounds += 1;
    }
    let b = copy_of(&a);
    let nodes = vec![a, b];
    // Staker 4's phrase on a second computer, with B.
    let twin_dir = tempfile::tempdir().unwrap();
    let twin = Wallet::restore(
        twin_dir.path(),
        Network::Regtest,
        &stakers[4].phrase,
        "password",
        FAST,
    )
    .unwrap();
    // A restore signs by default, after its watch (ADR 0112).
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 0, 1, 1, 0][i];
    }
    let phrase = RecoveryPhrase::parse(&stakers[4].phrase.words().join(" ")).unwrap();
    stakers.push(Staker {
        _dir: twin_dir,
        wallet: twin,
        phrase,
        node: 1,
        online: true,
        watching: false,
        gate: false,
    });
    let burned = stakers[4].key();
    assert_eq!(stakers[5].key(), burned);
    let l = params().ffg.checkpoint_interval as usize;
    // Apart for long enough that both copies sign a vote for a target
    // whose checkpoint differs between the branches. A mines faster.
    for i in 0..(10 * l) {
        round(&nodes, &mut stakers, 0, &[0]);
        if i % 2 == 0 {
            round(&nodes, &mut stakers, 1, &[1]);
        }
    }
    // Joined: blocks from both branches reach both nodes.
    let before = [tip(&nodes[0]), tip(&nodes[1])];
    nodes[1].connect(listen(&nodes[0])).unwrap();
    wait_for("the nodes to join", || tip(&nodes[1]) == tip(&nodes[0]));
    // The node that kept its own branch never fetches the lighter one; a
    // side block reaches a node in a short fork. Given that branch's blocks
    // as side blocks, it builds the evidence from their votes too (f8
    // review H1).
    let kept = (0..2).find(|&i| tip(&nodes[i]) == before[i]).unwrap();
    let moved = 1 - kept;
    let lost: Vec<keystead_consensus::Block> = {
        let chain = lock(&nodes[moved].chain);
        let mut blocks = Vec::new();
        let mut cursor = before[moved];
        while !chain.is_active(&cursor) {
            let block = chain.block(&cursor).unwrap().unwrap();
            cursor = block.header.prev_hash;
            blocks.push(block);
        }
        blocks.reverse();
        blocks
    };
    assert!(!lost.is_empty());
    let fresh = copy_of(&nodes[kept]);
    for block in &lost {
        fresh.submit_block(block, None).unwrap();
    }
    assert_eq!(
        tip(&fresh),
        tip(&nodes[kept]),
        "the side branch stays aside"
    );
    wait_for("the side blocks' votes to make evidence", || {
        let chain = lock(&fresh.chain);
        !fresh.evidence_for(&chain).is_empty()
    });
    fresh.request_shutdown();
    // The twin, now seeing its key's other votes, stops signing.
    // The next blocks carry the evidence.
    let mut rounds = 0;
    while !lock(&nodes[0].chain)
        .finality_state()
        .unwrap()
        .banned
        .contains(&burned)
    {
        assert!(rounds < 4 * l, "the double-signing key was never burned");
        round(&nodes, &mut stakers, rounds % 2, &[0, 1]);
        rounds += 1;
    }
    // Evidence is carried once: the gatherer drops it once the key burns.
    for _ in 0..(2 * l) {
        round(&nodes, &mut stakers, 0, &[0, 1]);
    }
    for node in &nodes {
        let state = lock(&node.chain).finality_state().unwrap();
        assert!(state.banned.contains(&burned));
        assert_eq!(state.burned, 10 * COIN);
    }
    let carried: usize = {
        let chain = lock(&nodes[0].chain);
        (1..=chain.height())
            .map(|h| {
                chain
                    .block(&chain.hash_at(h).unwrap())
                    .unwrap()
                    .unwrap()
                    .evidence
                    .len()
            })
            .sum()
    };
    assert_eq!(carried, 1);
    shut(&nodes);
}

/// Rule 6 (§9): both sides of a partition finalise (regtest's dormancy is
/// fast; seven stakes, three on one side and three on the other, and one
/// phrase signing on both, so each side keeps 3 voting stakes even once
/// that key is burned). Joined, the node shown the other branch keeps its
/// own chain (rule 1), records the conflict and says so, and its evidence
/// gatherer takes the double-signer's votes from the other branch: its
/// next blocks burn that key. The operator's choice then moves it to the
/// other chain, whose final checkpoint becomes its own, and the two nodes
/// go on together.
#[test]
fn conflicting_finality_is_flagged_and_the_operator_chooses() {
    let (a, mut stakers) = staked_world_on(7, node_with(partition_params(None)));
    let mut rounds = 0;
    while finalized(&a).0 < 6 {
        assert!(rounds < 400, "never finalised");
        round(std::slice::from_ref(&a), &mut stakers, 0, &[0]);
        rounds += 1;
    }
    let b = copy_of(&a);
    let nodes = vec![a, b];
    let twin_dir = tempfile::tempdir().unwrap();
    let twin = Wallet::restore(
        twin_dir.path(),
        Network::Regtest,
        &stakers[6].phrase,
        "password",
        FAST,
    )
    .unwrap();
    // A restore signs by default, after its watch (ADR 0112).
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 0, 0, 1, 1, 1, 0][i];
    }
    let phrase = RecoveryPhrase::parse(&stakers[6].phrase.words().join(" ")).unwrap();
    stakers.push(Staker {
        _dir: twin_dir,
        wallet: twin,
        phrase,
        node: 1,
        online: true,
        watching: false,
        gate: false,
    });
    let doubled = stakers[6].key();
    let fork = finalized(&nodes[0]);
    let l = params().ffg.checkpoint_interval as usize;
    // Apart until each side has finalised a checkpoint of its own.
    let mut apart = 0;
    while finalized(&nodes[0]).0 <= fork.0 + 1 || finalized(&nodes[1]).0 <= fork.0 + 1 {
        assert!(apart < 40 * l, "the sides never both finalised");
        round(&nodes, &mut stakers, 0, &[0]);
        round(&nodes, &mut stakers, 1, &[1]);
        apart += 1;
    }
    let finals = [finalized(&nodes[0]), finalized(&nodes[1])];
    assert_ne!(finals[0].1, finals[1].1);

    // Joined: whichever is shown the other's branch flags it and stays.
    nodes[1].connect(listen(&nodes[0])).unwrap();
    wait_for("a node to flag the conflict", || {
        nodes
            .iter()
            .any(|n| lock(&n.chain).final_conflict().is_some())
    });
    let flagged = (0..2)
        .find(|&i| lock(&nodes[i].chain).final_conflict().is_some())
        .unwrap();
    let other = 1 - flagged;
    // First recorded as the branch arrives; it names the branch's latest
    // final checkpoint once all of it is in.
    wait_for(
        "the conflict to name the other side's final checkpoint",
        || {
            lock(&nodes[flagged].chain)
                .final_conflict()
                .is_some_and(|c| c.theirs.1 == finals[other].1)
        },
    );
    let conflict = lock(&nodes[flagged].chain)
        .final_conflict()
        .cloned()
        .unwrap();
    assert!(conflict.verified);
    assert_eq!(conflict.ours.1, finals[flagged].1);
    assert_eq!(conflict.theirs.1, finals[other].1);
    assert_eq!(finalized(&nodes[flagged]), finals[flagged]);
    let branch_tip = tip(&nodes[other]);
    wait_for("the conflict to name the other tip", || {
        lock(&nodes[flagged].chain)
            .final_conflict()
            .is_some_and(|c| c.branch_tip == branch_tip)
    });
    // Its own blocks go on, and carry the evidence against the doubled key.
    let mut more = 0;
    while !lock(&nodes[flagged].chain)
        .finality_state()
        .unwrap()
        .banned
        .contains(&doubled)
    {
        assert!(more < 4 * l, "the double-signer was never burned");
        round(&nodes, &mut stakers, flagged, &[flagged]);
        more += 1;
    }
    assert_eq!(
        lock(&nodes[flagged].chain).final_conflict().map(|c| c.ours),
        Some(conflict.ours),
        "still flagged, still on its own chain"
    );

    // Never a rewind (f8 re-review N2): a block on its own chain is
    // refused, and so is any choice once no conflict is recorded.
    let own = lock(&nodes[flagged].chain)
        .hash_at(conflict.fork_height)
        .unwrap();
    assert!(nodes[flagged].choose_final(own).is_err());

    // The operator chooses the other chain.
    let chosen = tip(&nodes[other]);
    nodes[flagged].choose_final(chosen).unwrap();
    assert!(
        nodes[flagged].choose_final(chosen).is_err(),
        "nothing left to choose"
    );
    assert_eq!(tip(&nodes[flagged]), chosen);
    assert!(lock(&nodes[flagged].chain).final_conflict().is_none());
    assert_eq!(finalized(&nodes[flagged]), finalized(&nodes[other]));
    // The deepest reorganisation a node makes keeps its running fund
    // totals right (ADR 0107, review L1).
    assert_fund_totals(&lock(&nodes[flagged].chain));
    assert_eq!(
        lock(&nodes[flagged].chain).fund_totals(),
        lock(&nodes[other].chain).fund_totals()
    );
    // The other node mines first: it holds the votes on this tip, which
    // reached the flagged node while it was elsewhere (nodes offer their
    // votes again every half minute; a test doesn't wait for that).
    for i in 0..(2 * l) {
        let miner = if i % 2 == 0 { other } else { flagged };
        round(&nodes, &mut stakers, miner, &[0, 1]);
    }
    assert_eq!(tip(&nodes[0]), tip(&nodes[1]));
    assert_eq!(finalized(&nodes[0]), finalized(&nodes[1]));
    // The evidence the flagged node kept burns the double-signer on the
    // chosen chain too (f8 review M4).
    for node in &nodes {
        let state = lock(&node.chain).finality_state().unwrap();
        assert!(
            state.banned.contains(&doubled),
            "not burned on the chosen chain"
        );
    }
    shut(&nodes);
}

/// ADR 0080: a vote for a branch no node here has is caught
/// from its relay alone. Three nodes in a line, A–B–C. Staker 0's phrase is
/// also on a second computer, which signs a vote for the target staker 0
/// voted on with another checkpoint, as on a branch none of the nodes has,
/// and a peer on that branch hands it to C, naming its key. C holds staker
/// 0's real vote (relayed from A), finds the double vote and relays the
/// evidence: A, which never sees the other vote, and a node joining later
/// both get it, and the key is burned on every node.
#[test]
fn a_vote_for_a_branch_no_node_has_is_caught_from_its_relay() {
    use keystead_node::message::RelayedAttestation;
    let (a, mut stakers) = staked_world(4);
    let (b, c) = (copy_of(&a), copy_of(&a));
    let a_addr = listen(&a);
    let b_addr = listen(&b);
    b.connect(a_addr).unwrap();
    c.connect(b_addr).unwrap();
    let mut nodes = vec![a, b, c];
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 0, 1, 2][i];
    }
    let all = [0, 1, 2];
    let mut rounds = 0;
    while finalized(&nodes[0]).0 < 4 {
        assert!(rounds < 400, "never finalised");
        round(&nodes, &mut stakers, rounds % 3, &all);
        rounds += 1;
    }
    let l = params().ffg.checkpoint_interval;
    let epoch_now = |node: &Node| lock(&node.chain).height() / l;
    let twin_dir = tempfile::tempdir().unwrap();
    let twin = Wallet::restore(
        twin_dir.path(),
        Network::Regtest,
        &stakers[0].phrase,
        "password",
        FAST,
    )
    .unwrap();
    // A restore signs by default, after its watch (ADR 0112).
    let from = epoch_now(&nodes[2]);
    let justified = lock(&nodes[2].chain).justified_epoch().unwrap();
    twin.begin_finality_watch(from, justified).unwrap();
    let key = stakers[0].key();
    // Until the twin's watch is over and C holds a vote by staker 0 for a
    // target past the twin's floor.
    let real = loop {
        round(&nodes, &mut stakers, rounds % 3, &all);
        rounds += 1;
        assert!(rounds < 600, "no vote to contradict");
        let seen = nodes[2].seen_votes(&key);
        let latest = seen.iter().filter(|v| v.target_epoch > from).max();
        if let Some(vote) =
            latest.filter(|_| epoch_now(&nodes[2]) >= from + twin.finality_watch_epochs().unwrap())
        {
            break *vote;
        }
    };
    let elsewhere = keystead_consensus::ffg::VoteData {
        target_hash: keystead_common::Hash256([7; 32]),
        ..real
    };
    // The twin had a vote due in each epoch of its watch (ADR 0112).
    for e in from..=epoch_now(&nodes[2]) {
        twin.note_finality_duty(e).unwrap();
    }
    let sig = twin
        .sign_finality_vote(&elsewhere, epoch_now(&nodes[2]))
        .unwrap()
        .expect("the twin signs");
    let relayed = RelayedAttestation {
        attestation: Attestation {
            committee: 0,
            data: elsewhere,
            bits: vec![1],
            sig,
        },
        key,
    };
    assert!(nodes[2].relay_attestation(relayed, None).is_ok());
    wait_for("the evidence to cross B to A", || {
        let chain = lock(&nodes[0].chain);
        !nodes[0].evidence_for(&chain).is_empty()
    });
    assert!(!nodes[0].seen_votes(&key).contains(&elsewhere));
    // A node joining later gets it from A's rebroadcast.
    let late = copy_of(&nodes[0]);
    late.connect(listen(&nodes[0])).unwrap();
    wait_for("the late node to connect", || !late.peers().is_empty());
    nodes[0].rebroadcast_votes();
    wait_for("the evidence to reach the late node", || {
        let chain = lock(&late.chain);
        !late.evidence_for(&chain).is_empty()
    });
    nodes.push(late);
    let everyone = [0, 1, 2, 3];
    let mut rounds = 0;
    while !nodes.iter().all(|node| {
        lock(&node.chain)
            .finality_state()
            .unwrap()
            .banned
            .contains(&key)
    }) {
        assert!(rounds < 4 * l, "the double-signing key was never burned");
        round(&nodes, &mut stakers, 3, &everyone);
        rounds += 1;
    }
    shut(&nodes);
}

/// The testnet stall of 2026-12-09 (ADR 0120): every peer a wallet dials is
/// in one network group (here 127.0.0.1; there the seeds' one /16) and no
/// user node is reachable, so peers in 4 groups never confirm the tip and,
/// before ADR 0120, a wallet whose chain wasn't confirmed on its computer
/// never began its watch and never signed. With the two release-pinned
/// seeds confirming the tip, it begins the long watch, and then signs.
#[test]
fn a_signer_whose_peers_share_one_network_group_signs_after_the_long_watch() {
    let (a, mut stakers) = staked_world(4);
    let (s1, s2, w) = (copy_of(&a), copy_of(&a), copy_of(&a));
    let a_addr = listen(&a);
    s1.connect(a_addr).unwrap();
    s2.connect(a_addr).unwrap();
    w.connect(listen(&s1)).unwrap();
    w.connect(listen(&s2)).unwrap();
    w.pin_seed_keys_for_regtest(vec![s1.public_key(), s2.public_key()])
        .unwrap();
    let nodes = vec![a, s1, s2, w];
    stakers[3].node = 3;
    stakers[3].gate = true;
    wait_for("both seeds to confirm the wallet node's tip", || {
        nodes[3].tip_confirming_seeds() == 2
    });
    // One network group only: the usual path stays closed.
    assert_eq!(nodes[3].tip_confirming_groups(), 1);
    assert_eq!(nodes[3].watch_gate(), WatchGate::Seeds);
    let all = [0, 1, 2, 3];
    let l = params().ffg.checkpoint_interval as usize;
    let mut rounds = 0;
    let mut began = None;
    loop {
        let signed = stakers[3].tick(&nodes[3].clone());
        if began.is_none() && stakers[3].watching {
            began = Some(lock(&nodes[3].chain).height());
            assert!(stakers[3].wallet.finality_watch_is_long().unwrap());
        }
        if signed {
            break;
        }
        assert!(
            rounds < (keystead_wallet_core::wallet::LONG_WATCH_EPOCHS as usize + 12) * l,
            "the signer never started signing"
        );
        round(&nodes, &mut stakers[..3], rounds % 3, &all);
        rounds += 1;
    }
    // It waited the long watch, not the usual one.
    let waited = lock(&nodes[3].chain).height() - began.unwrap();
    assert!(
        waited
            >= keystead_wallet_core::wallet::LONG_WATCH_EPOCHS * params().ffg.checkpoint_interval
                - params().ffg.checkpoint_interval,
        "signed after {waited} blocks"
    );
    // And it is remembered: the next start would use the usual watch.
    assert!(!stakers[3].gate);
    shut(&nodes);
}

/// ADR 0120: the seeds count only by the keys pinned in the release, proved
/// on the encrypted connection. Nodes at the seeds' places that can't prove
/// those keys don't open the long watch: the signer waits, and says why.
#[test]
fn seeds_that_cant_prove_their_pinned_keys_dont_open_the_long_watch() {
    let (a, mut stakers) = staked_world(4);
    let (s1, s2, w) = (copy_of(&a), copy_of(&a), copy_of(&a));
    let a_addr = listen(&a);
    s1.connect(a_addr).unwrap();
    s2.connect(a_addr).unwrap();
    w.connect(listen(&s1)).unwrap();
    w.connect(listen(&s2)).unwrap();
    // The release's keys aren't the ones these nodes prove.
    w.pin_seed_keys_for_regtest(vec![[1; 32], [2; 32]]).unwrap();
    let nodes = vec![a, s1, s2, w];
    stakers[3].node = 3;
    stakers[3].gate = true;
    wait_for("the wallet node's peers to announce its tip", || {
        nodes[3].tip_confirming_groups() == 1
    });
    let all = [0, 1, 2, 3];
    let l = params().ffg.checkpoint_interval as usize;
    for i in 0..6 * l {
        assert!(!stakers[3].tick(&nodes[3].clone()), "signed unconfirmed");
        assert!(!stakers[3].watching);
        round(&nodes, &mut stakers[..3], i % 3, &all);
    }
    assert_eq!(nodes[3].tip_confirming_seeds(), 0);
    let step = first_watch::step(&nodes[3], true, false, false);
    assert_eq!(
        step,
        Step::Wait(Waiting::Confirmations {
            groups: 1,
            seeds: 0
        })
    );
    // What the node log says: plainly that no seed is reachable either.
    let Step::Wait(waiting) = step else {
        unreachable!()
    };
    assert!(first_watch::log_text(waiting).contains("no seed server is reachable"));
    shut(&nodes);
}

/// ADR 0120: a long watch rests on the seeds' word, so it stops as soon as
/// a node this one dialled shows a conflicting branch (here two sides each
/// final on its own branch, as in the rule 6 test). The usual watch isn't
/// affected, and a key not yet watching waits, saying why.
#[test]
fn a_dialled_peer_on_a_conflicting_branch_stops_the_long_watch() {
    let (a, mut stakers) = staked_world_on(7, node_with(partition_params(None)));
    let mut rounds = 0;
    while finalized(&a).0 < 6 {
        assert!(rounds < 400, "never finalised");
        round(std::slice::from_ref(&a), &mut stakers, 0, &[0]);
        rounds += 1;
    }
    let b = copy_of(&a);
    let nodes = vec![a, b];
    let twin_dir = tempfile::tempdir().unwrap();
    let twin = Wallet::restore(
        twin_dir.path(),
        Network::Regtest,
        &stakers[6].phrase,
        "password",
        FAST,
    )
    .unwrap();
    for (i, staker) in stakers.iter_mut().enumerate() {
        staker.node = [0, 0, 0, 1, 1, 1, 0][i];
    }
    let phrase = RecoveryPhrase::parse(&stakers[6].phrase.words().join(" ")).unwrap();
    stakers.push(Staker {
        _dir: twin_dir,
        wallet: twin,
        phrase,
        node: 1,
        online: true,
        watching: false,
        gate: false,
    });
    let fork = finalized(&nodes[0]);
    let l = params().ffg.checkpoint_interval as usize;
    let mut apart = 0;
    while finalized(&nodes[0]).0 <= fork.0 + 1 || finalized(&nodes[1]).0 <= fork.0 + 1 {
        assert!(apart < 40 * l, "the sides never both finalised");
        round(&nodes, &mut stakers, 0, &[0]);
        round(&nodes, &mut stakers, 1, &[1]);
        apart += 1;
    }
    let addrs = [listen(&nodes[0]), listen(&nodes[1])];
    nodes[1].connect(addrs[0]).unwrap();
    wait_for("a node to hold the other's branch", || {
        nodes
            .iter()
            .any(|n| lock(&n.chain).final_conflict().is_some())
    });
    let flagged = (0..2)
        .find(|&i| lock(&nodes[i].chain).final_conflict().is_some())
        .unwrap();
    let other = 1 - flagged;
    // Only nodes it dialled count: the flagged node dials the other.
    if flagged == 0 {
        nodes[0].connect(addrs[1]).unwrap();
    }
    let node = &nodes[flagged];
    node.pin_seed_keys_for_regtest(vec![nodes[other].public_key(), [5; 32]])
        .unwrap();
    wait_for("the conflicting branch to be seen", || {
        node.branch_conflict()
    });
    assert_eq!(node.watch_gate(), WatchGate::Conflict);
    assert_eq!(
        first_watch::step(node, true, false, false),
        Step::Wait(Waiting::Conflict)
    );
    assert!(first_watch::log_text(Waiting::Conflict).contains("conflicting branch"));
    assert_eq!(first_watch::step(node, true, true, true), Step::StopLong);
    assert_eq!(first_watch::step(node, true, true, false), Step::Go);
    // A staker in its long watch on that node stops it and signs nothing.
    let i = stakers.iter().position(|s| s.node == flagged).unwrap();
    let (height, justified) = {
        let chain = lock(&node.chain);
        (chain.height(), chain.justified_epoch().unwrap())
    };
    stakers[i]
        .wallet
        .begin_long_finality_watch(height / l as u64, justified)
        .unwrap();
    stakers[i].watching = true;
    stakers[i].gate = true;
    assert!(!stakers[i].tick(&node.clone()));
    assert!(!stakers[i].watching, "the long watch went on");
    shut(&nodes);
}
