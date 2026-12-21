//! Multi-algorithm proof of work on regtest with real hashes (multi-algo
//! revision 3, ADR 0068): every algorithm mines blocks the node accepts,
//! and the chain never halts as algorithms come and go (§7's required
//! tests), with the cap switching on and off exactly as defined.

mod common;

use std::collections::VecDeque;

use common::*;
use keystead_consensus::multi::{
    cap_in_force, mine, PowCache, ALGOS, CAP_ACTIVE_ALGOS, CAP_ACTIVE_BLOCKS, CAP_LIMIT,
    CAP_WINDOW, KAWPOW, RANDOMX, SCRYPT, SHA256D,
};
use keystead_consensus::{Block, BlockError};
use keystead_node::chain::{Accepted, Chain, ChainError};
use keystead_node::mempool::Mempool;
use keystead_node::miner::{build_template_for, TemplateError};

/// A chain with a clock the test controls.
struct World {
    chain: Chain,
    engines: PowCache,
    now: u64,
    /// The algorithms of every block mined here, in order: an independent
    /// record to check the cap against.
    algos: VecDeque<u8>,
    escapes: usize,
}

impl World {
    fn new() -> World {
        World {
            chain: new_chain(),
            engines: PowCache::default(),
            now: params().genesis_time + 1,
            algos: VecDeque::new(),
            escapes: 0,
        }
    }

    fn tip_time(&self) -> u64 {
        self.chain
            .entry(&self.chain.tip_hash())
            .unwrap()
            .header
            .time
    }

    /// Builds and mines a block of `algo`, stamped at the world's clock.
    fn block(&mut self, algo: u8) -> Result<Block, TemplateError> {
        let height = self.chain.height() + 1;
        let mut block = build_template_for(
            &self.chain,
            &Mempool::default(),
            lock_of(&key(9)),
            self.now,
            &[],
            algo,
        )?;
        let seed = block.header.extra;
        mine(
            &mut block.header,
            height,
            &seed,
            &mut self.engines,
            params(),
        )
        .unwrap();
        Ok(block)
    }

    fn accept(&mut self, block: &Block) -> Result<Accepted, ChainError> {
        let gap = block.header.time.saturating_sub(self.tip_time());
        let accepted = self.chain.accept_block(block, self.now)?;
        if gap >= params().cap_escape_secs {
            self.escapes += 1;
        }
        self.record(block.header.algo, gap);
        Ok(accepted)
    }

    /// Records a block, checking the cap independently: no block shorter
    /// than the escape takes an algorithm past 40 of 100 while three
    /// algorithms each have 10 among the 100 before it.
    fn record(&mut self, algo: u8, gap: u64) {
        let window: Vec<u8> = self.algos.iter().rev().take(CAP_WINDOW).copied().collect();
        let mut counts = [0usize; ALGOS];
        for &a in &window {
            counts[usize::from(a)] += 1;
        }
        let in_force =
            counts.iter().filter(|&&c| c >= CAP_ACTIVE_BLOCKS).count() >= CAP_ACTIVE_ALGOS;
        let with_this = 1 + window
            .iter()
            .take(CAP_WINDOW - 1)
            .filter(|&&a| a == algo)
            .count();
        if in_force && gap < params().cap_escape_secs {
            assert!(with_this <= CAP_LIMIT, "a block broke the cap");
        }
        self.algos.push_back(algo);
    }

    /// Mines the next block with the first of `algos` (in turn from
    /// `start`) that isn't capped, as honest miners would; if every one is
    /// capped, takes the escape. Returns whether it took the escape. Checks,
    /// before and after, that the chain's view of the cap matches an
    /// independent count of the blocks mined.
    fn step(&mut self, algos: &[u8], start: usize) -> bool {
        assert_eq!(
            self.cap_in_force(),
            self.counted_in_force(),
            "before block {}",
            self.algos.len() + 1
        );
        self.now += params().target_spacing / 4;
        let mut escaped = true;
        for i in 0..algos.len() {
            let algo = algos[(start + i) % algos.len()];
            match self.block(algo) {
                Ok(block) => {
                    self.accept(&block).unwrap();
                    escaped = false;
                    break;
                }
                Err(TemplateError::Capped(_)) => continue,
                Err(e) => panic!("template: {e}"),
            }
        }
        if escaped {
            // Every algorithm still mined is capped: the escape.
            self.now = self.now.max(self.tip_time() + params().cap_escape_secs);
            let block = self.block(algos[start % algos.len()]).unwrap();
            self.accept(&block).unwrap();
        }
        assert_eq!(
            self.cap_in_force(),
            self.counted_in_force(),
            "after block {}",
            self.algos.len()
        );
        escaped
    }

    fn cap_in_force(&self) -> bool {
        cap_in_force(&self.chain.ancestry(&self.chain.tip_hash()).unwrap())
    }

    /// Whether the cap is in force for the next block, counted here from
    /// the record of blocks mined (genesis isn't in it): three algorithms
    /// with at least 10 of the last 100.
    fn counted_in_force(&self) -> bool {
        let mut counts = [0usize; ALGOS];
        for &a in self.algos.iter().rev().take(CAP_WINDOW) {
            counts[usize::from(a)] += 1;
        }
        counts.iter().filter(|&&c| c >= CAP_ACTIVE_BLOCKS).count() >= CAP_ACTIVE_ALGOS
    }
}

#[test]
fn every_algorithm_mines_a_block_the_node_accepts() {
    let mut w = World::new();
    for algo in [SHA256D, SCRYPT, RANDOMX, KAWPOW] {
        w.now += 15;
        let block = w.block(algo).unwrap();
        assert!(
            matches!(w.accept(&block).unwrap(), Accepted::NewTip { .. }),
            "algo {algo}"
        );
        assert_eq!(
            w.chain.entry(&w.chain.tip_hash()).unwrap().header.algo,
            algo
        );
    }
    assert_eq!(w.chain.height(), 4);
    // A RandomX block naming another seed is refused.
    w.now += 15;
    let mut wrong = w.block(RANDOMX).unwrap();
    wrong.header.extra.0[0] ^= 1;
    let seed = wrong.header.extra;
    let height = w.chain.height() + 1;
    let _ = mine(&mut wrong.header, height, &seed, &mut w.engines, params());
    assert!(matches!(
        w.chain.accept_block(&wrong, w.now),
        Err(ChainError::Invalid(BlockError::BadSeed))
    ));
}

#[test]
fn one_algorithm_for_5000_blocks_then_all_four_join_without_a_halt() {
    let mut w = World::new();
    for i in 0..5_000 {
        assert!(
            !w.step(&[SHA256D], i),
            "one algorithm never needs the escape"
        );
        assert!(!w.cap_in_force(), "one algorithm can't switch the cap on");
    }
    // The others join, in turn. Each step checks the chain's cap against the
    // independent count; here also where it first switches on: with the
    // block that gives a third algorithm its tenth among the last 100, and
    // not one block earlier.
    let all = [SHA256D, SCRYPT, RANDOMX, KAWPOW];
    let mut switched_on = None;
    for i in 0..400 {
        let before = w.counted_in_force();
        w.step(&all, i);
        if !before && w.counted_in_force() && switched_on.is_none() {
            switched_on = Some(w.algos.len());
        }
    }
    let on = switched_on.expect("the cap switches on once three algorithms mine");
    // Round-robin from block 5,001: the third algorithm (RandomX) reaches 10
    // with its tenth block, the 39th of the round-robin (5,000 + 4 × 9 + 3).
    assert_eq!(on, 5_039);
    assert!(w.cap_in_force());
    assert_eq!(w.chain.height(), 5_400);
}

#[test]
fn four_algorithms_then_two_leave_then_all_but_one_and_the_chain_goes_on() {
    let mut w = World::new();
    let all = [SHA256D, SCRYPT, RANDOMX, KAWPOW];
    for i in 0..200 {
        assert!(
            !w.step(&all, i),
            "four algorithms in turn never need the escape"
        );
    }
    assert!(w.cap_in_force());
    // Two leave: the two left each want half the blocks, which the cap
    // refuses, so they take the escape until the window no longer shows
    // three algorithms in use; then ordinary blocks resume, and no escape
    // is needed again.
    let mut escapes = 0;
    let mut off_at = None;
    for i in 0..300 {
        let escaped = w.step(&[SHA256D, SCRYPT], i);
        if escaped {
            assert!(off_at.is_none(), "an escape after the cap switched off");
            escapes += 1;
        }
        if off_at.is_none() && !w.counted_in_force() {
            off_at = Some(w.algos.len());
        }
    }
    assert!(escapes > 0, "the escape kept the chain moving");
    let off = off_at.expect("the cap switched off once two algorithms were left");
    assert!(off > 200 && off < 500, "switched off at {off}");
    // All but one leave.
    for i in 0..200 {
        assert!(!w.step(&[SCRYPT], i));
    }
    assert!(!w.cap_in_force());
    assert_eq!(w.chain.height(), 700);
}

#[test]
fn three_algorithms_then_all_but_one_leave_and_the_chain_goes_on() {
    let mut w = World::new();
    let three = [SHA256D, SCRYPT, RANDOMX];
    for i in 0..150 {
        w.step(&three, i);
    }
    assert!(w.cap_in_force());
    // One left: capped at once, so escapes until two of the others drop
    // below 10 of the last 100; then ordinary blocks, never an escape again.
    let mut off_at = None;
    let mut escapes = 0;
    for i in 0..300 {
        let escaped = w.step(&[KAWPOW], i);
        if escaped {
            assert!(off_at.is_none(), "an escape after the cap switched off");
            escapes += 1;
        }
        if off_at.is_none() && !w.counted_in_force() {
            off_at = Some(w.algos.len());
        }
    }
    assert!(escapes > 0);
    assert!(off_at.is_some());
    assert!(!w.cap_in_force());
    assert_eq!(w.chain.height(), 450);
}

#[test]
fn the_escape_is_600_seconds_from_the_parent_not_599() {
    let mut w = World::new();
    let all = [SHA256D, SCRYPT, RANDOMX, KAWPOW];
    for i in 0..200 {
        w.step(&all, i);
    }
    // Push SHA-256d to the cap with escapes, then try one more just short of
    // the escape.
    while w.block(SHA256D).is_ok() {
        w.step(&[SHA256D], 0);
    }
    let tip_time = w.tip_time();
    w.now = tip_time + params().cap_escape_secs - 1;
    assert!(matches!(
        w.block(SHA256D),
        Err(TemplateError::Capped(SHA256D))
    ));
    // Forced into a block anyway: refused by the node.
    w.now = tip_time + params().cap_escape_secs;
    let mut block = w.block(SHA256D).unwrap();
    block.header.time = tip_time + params().cap_escape_secs - 1;
    block.header.merkle_root = block.compute_merkle_root();
    let height = w.chain.height() + 1;
    let seed = block.header.extra;
    mine(&mut block.header, height, &seed, &mut w.engines, params()).unwrap();
    assert!(matches!(
        w.chain.accept_block(&block, w.now),
        Err(ChainError::Invalid(BlockError::CapExceeded(SHA256D)))
    ));
    // At 600 s it passes, and adds no work.
    let block = w.block(SHA256D).unwrap();
    let before = w.chain.entry(&w.chain.tip_hash()).unwrap().chain_work;
    w.accept(&block).unwrap();
    assert_eq!(
        w.chain.entry(&w.chain.tip_hash()).unwrap().chain_work,
        before
    );
}

/// P5-4c review: a node that can't build a RandomX cache or a KawPow
/// context (memory) didn't receive an invalid block, so it doesn't drop
/// the peer that sent it (multi-algo §8.2: a cache miss never refuses).
#[test]
fn a_local_proof_engine_failure_isnt_the_peers_fault() {
    assert!(!ChainError::Invalid(BlockError::PowEngine("no memory".into())).is_invalid_block());
    assert!(ChainError::Invalid(BlockError::BadSeed).is_invalid_block());
    assert!(ChainError::Invalid(BlockError::BadMix).is_invalid_block());
}

/// ADR 0070 (P5-4c review, high): a miner stamps its block as early as the
/// rules allow (the median time past + 1). The next honest template,
/// built at real time, stamps its block just under the escape after that
/// parent, so it keeps its work rather than becoming a zero-work escape.
#[test]
fn an_honest_block_after_a_backdated_parent_keeps_its_work() {
    let mut w = World::new();
    // One algorithm at its own spacing (240 s), so the median time past
    // lags real time by about 20 minutes.
    for i in 0..30 {
        w.now += params().algo_spacing;
        let block = w.block(SHA256D).unwrap();
        w.accept(&block).unwrap();
        let _ = i;
    }
    // The backdated block: at the median time past + 1.
    let recent = w.chain.recent_headers();
    let mtp = keystead_consensus::pow::median_time_past(&recent);
    w.now += params().algo_spacing;
    let mut early = w.block(SHA256D).unwrap();
    early.header.time = mtp + 1;
    let height = w.chain.height() + 1;
    let seed = early.header.extra;
    mine(&mut early.header, height, &seed, &mut w.engines, params()).unwrap();
    w.accept(&early).unwrap();
    assert!(
        w.now - early.header.time >= params().cap_escape_secs,
        "the parent is well behind real time"
    );
    // The honest block at real time.
    w.now += params().algo_spacing;
    let honest = w.block(SHA256D).unwrap();
    assert_eq!(
        honest.header.time,
        early.header.time + params().cap_escape_secs - 1
    );
    let before = w.chain.entry(&w.chain.tip_hash()).unwrap().chain_work;
    w.accept(&honest).unwrap();
    assert!(
        w.chain.entry(&w.chain.tip_hash()).unwrap().chain_work > before,
        "it keeps its work"
    );
}
