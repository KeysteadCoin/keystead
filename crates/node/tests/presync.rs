//! Headers-first presync (ADR 0074).
//!
//! p1: walking a branch of headers without their proofs gives exactly the
//! work and the ancestry the node's own chain has, header for header, and
//! refuses a header that breaks any rule but the proof, without spending
//! anything on proofs.

mod common;

use common::*;
use keystead_common::Hash256;
use keystead_consensus::block::{DigestedHeader, PowProof};
use keystead_consensus::branch::BranchCheck;
use keystead_consensus::monero::{mine_monero, unique_id};
use keystead_consensus::multi::{
    mine, PowCache, PowEngines, ALGOS, KAWPOW, RANDOMX, SCRYPT, SHA256D,
};
use keystead_consensus::pow::{compact_to_target, MEDIAN_TIME_SPAN};
use keystead_consensus::{Block, BlockError, BlockHeader};
use keystead_node::chain::Chain;
use keystead_node::mempool::Mempool;
use keystead_node::miner::build_template_for;

/// A block of `algo` on the tip, a minute after it; for RandomX with
/// `merged_seed`, a Monero-merged block naming that seed.
fn next(chain: &Chain, engines: &mut PowCache, algo: u8, merged_seed: Option<[u8; 32]>) -> Block {
    let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
    let mut block = build_template_for(
        chain,
        &Mempool::default(),
        lock_of(&key(9)),
        tip_time + 60,
        &[],
        algo,
    )
    .unwrap();
    let height = chain.height() + 1;
    match merged_seed {
        Some(seed) => {
            block.header.extra = Hash256(seed);
            block.header.nonce = 0;
            let target = compact_to_target(block.header.bits).unwrap();
            let rx = engines.randomx(&block.header.extra).unwrap();
            let proof = mine_monero(
                &block.header.commitment(),
                &unique_id(params().magic),
                rx,
                target,
            )
            .unwrap();
            block.pow_proof = PowProof::Monero(Box::new(proof));
        }
        None => {
            let seed = block.header.extra;
            mine(&mut block.header, height, &seed, engines, params()).unwrap();
        }
    }
    block
}

/// A chain past the first native seed change (height 2,112), mixing all
/// four algorithms, with merged RandomX blocks naming two merged seeds.
fn mixed_chain(engines: &mut PowCache) -> Chain {
    let mut chain = new_chain();
    for i in 0..2_300u64 {
        let (algo, merged) = match i % 23 {
            5 => (SCRYPT, None),
            9 => (RANDOMX, None),
            13 => (KAWPOW, None),
            17 if i > 300 && i < 360 => (RANDOMX, Some([0xa1; 32])),
            17 if i > 1_500 => (RANDOMX, Some([0xb2; 32])),
            _ => (SHA256D, None),
        };
        let block = next(&chain, engines, algo, merged);
        let t = block.header.time + 3_600;
        chain.accept_block(&block, t).unwrap();
    }
    chain
}

/// `chain`'s active headers from `from` to `to`, with their proofs'
/// digests (as bare-header messages carry them, ADR 0114).
fn headers(chain: &Chain, from: u64, to: u64) -> Vec<DigestedHeader> {
    (from..=to)
        .map(|h| {
            let entry = chain.entry(&chain.hash_at(h).unwrap()).unwrap();
            DigestedHeader {
                header: entry.header,
                proof_digest: entry.proof_digest,
            }
        })
        .collect()
}

fn walk_from(chain: &Chain, fork: u64) -> BranchCheck {
    let hash = chain.hash_at(fork).unwrap();
    BranchCheck::new(
        chain.entry(&hash).unwrap().header,
        hash,
        fork,
        chain.ancestry(&hash).unwrap(),
        chain.ancestors(&hash, MEDIAN_TIME_SPAN),
    )
}

#[test]
fn a_branch_weighed_from_headers_alone_matches_the_node_header_for_header() {
    let mut engines = PowCache::default();
    let chain = mixed_chain(&mut engines);
    let tip = chain.height();
    let now = chain.entry(&chain.tip_hash()).unwrap().header.time + 3_600;
    let seed_below = |h: u64| chain.hash_at(h);
    // From genesis, and from forks before and after the seed change: the
    // last ones need the branch's own hash at the seed height.
    for fork in [0, 1_000, 2_048, 2_200] {
        let mut walk = walk_from(&chain, fork);
        let mut algos = [0usize; ALGOS];
        for digested in headers(&chain, fork + 1, tip) {
            let header = digested.header;
            let height = walk.tip().1 + 1;
            let work = walk
                .push(&header, &digested.proof_digest, now, params(), &seed_below)
                .unwrap();
            let node = |h: u64| chain.entry(&chain.hash_at(h).unwrap()).unwrap().chain_work;
            assert_eq!(
                primitive_types::U512::from(work),
                node(height) - node(height - 1),
                "fork {fork}, height {height}"
            );
            algos[usize::from(header.algo)] += 1;
        }
        assert_eq!(walk.tip().1, tip);
        assert_eq!(walk.ancestry(), &chain.ancestry(&chain.tip_hash()).unwrap());
        let node_work = |h: u64| chain.entry(&chain.hash_at(h).unwrap()).unwrap().chain_work;
        assert_eq!(walk.work(), node_work(tip) - node_work(fork));
        if fork < 1_500 {
            assert!(algos.iter().all(|&n| n > 0), "every algorithm walked");
        }
    }
    // The merged seeds were walked: the latest one is live at the tip.
    assert_eq!(
        chain
            .ancestry(&chain.tip_hash())
            .unwrap()
            .seeds
            .most_recent(tip + 1),
        Some(Hash256([0xb2; 32]))
    );
}

#[test]
fn a_header_breaking_a_rule_is_refused_and_the_walk_stays_put() {
    let mut engines = PowCache::default();
    let mut chain = new_chain();
    for i in 0..40u8 {
        let algo = [SHA256D, SCRYPT, RANDOMX, KAWPOW][usize::from(i % 4)];
        let block = next(&chain, &mut engines, algo, None);
        let t = block.header.time + 3_600;
        chain.accept_block(&block, t).unwrap();
    }
    let now = chain.entry(&chain.tip_hash()).unwrap().header.time + 3_600;
    let seed_below = |h: u64| chain.hash_at(h);
    let all = headers(&chain, 11, 40);
    let mut walk = walk_from(&chain, 10);
    for h in &all[..10] {
        walk.push(&h.header, &h.proof_digest, now, params(), &seed_below)
            .unwrap();
    }
    let (before_tip, before_height) = (*walk.tip().0, walk.tip().1);
    let before_work = walk.work();
    let (good, digest) = (all[10].header, all[10].proof_digest);
    let refused =
        |h: BlockHeader, walk: &mut BranchCheck| walk.push(&h, &digest, now, params(), &seed_below);

    let mut bad = good;
    bad.bits ^= 1;
    assert!(matches!(
        refused(bad, &mut walk),
        Err(BlockError::WrongBits { .. })
    ));
    let mut bad = good;
    bad.time = 0;
    assert_eq!(refused(bad, &mut walk), Err(BlockError::TimeTooOld));
    let mut bad = good;
    bad.prev_hash = Hash256::ZERO;
    assert_eq!(refused(bad, &mut walk), Err(BlockError::WrongParent));
    let mut bad = good;
    bad.time = now + params().max_future_secs + 10;
    assert_eq!(refused(bad, &mut walk), Err(BlockError::TimeTooNew));
    // A header whose proof would fail isn't this walk's business: its
    // work is weighed from its bits (the proof comes later, or never).
    let mut unproven = good;
    unproven.nonce ^= 0x5a5a;
    // The walk stayed where it was, and the good header still fits.
    assert_eq!((*walk.tip().0, walk.tip().1), (before_tip, before_height));
    assert_eq!(walk.work(), before_work);
    walk.clone()
        .push(&unproven, &digest, now, params(), &seed_below)
        .unwrap();
    // Any value in the reserved field (ADR 0081): the walk takes it, as
    // full nodes and light clients do.
    let mut any_reserved = good;
    any_reserved.reserved = Hash256([1; 32]);
    walk.clone()
        .push(&any_reserved, &digest, now, params(), &seed_below)
        .unwrap();
    walk.push(&good, &digest, now, params(), &seed_below)
        .unwrap();
}

// ---- p2 and p3: presync between nodes ----------------------------------

use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_node::message::{Message, PROTOCOL_VERSION};
use keystead_node::node::{lock, Node};

fn localhost() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn node_on(chain: Chain) -> Arc<Node> {
    Node::new(chain).unwrap()
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Mines `count` SHA-256d blocks on `node`'s tip, paying key `finder`.
fn mine_on(node: &Node, count: usize, finder: u8) {
    let mut engines = PowCache::default();
    for _ in 0..count {
        let block = {
            let chain = lock(&node.chain);
            let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
            let mut block = build_template_for(
                &chain,
                &Mempool::default(),
                lock_of(&key(finder)),
                tip_time + 60,
                &[],
                SHA256D,
            )
            .unwrap();
            let height = chain.height() + 1;
            let seed = block.header.extra;
            mine(&mut block.header, height, &seed, &mut engines, params()).unwrap();
            block
        };
        node.submit_block(&block, None).unwrap();
    }
}

/// Copies `from`'s active chain up to `height` into a fresh chain.
fn copy_up_to(from: &Chain, height: u64) -> Chain {
    let mut chain = new_chain();
    for h in 1..=height {
        let block = from.block(&from.hash_at(h).unwrap()).unwrap().unwrap();
        let t = block.header.time + 3_600;
        chain.accept_block(&block, t).unwrap();
    }
    chain
}

/// A scripted peer speaking the node protocol, as a node: the node asks
/// it for headers, and weighs what it sends.
struct Script {
    reader: keystead_transport::SecureReader<TcpStream>,
    writer: keystead_transport::SecureWriter<TcpStream>,
}

impl Script {
    fn connect(addr: SocketAddr) -> Script {
        let magic = params().magic;
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let session = keystead_transport::connect(
            stream.try_clone().unwrap(),
            stream,
            &keystead_transport::StaticKey::generate().unwrap(),
            magic,
            keystead_node::message::HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let mut s = Script {
            reader: session.reader,
            writer: session.writer,
        };
        s.send(&Message::Version {
            protocol: PROTOCOL_VERSION,
            height: 0,
            nonce: 0x5c41,
            client: false,
            chat: false,
        });
        assert!(matches!(s.read(), Some(Message::Version { .. })));
        assert!(matches!(s.read(), Some(Message::Verack)));
        s.send(&Message::Verack);
        s
    }

    fn send(&mut self, msg: &Message) {
        msg.write_to(&mut self.writer, params().magic).unwrap();
    }

    /// The next message, `None` when the node closed the connection or
    /// said nothing for the read timeout.
    fn read(&mut self) -> Option<Message> {
        Message::read_from(&mut self.reader, params().magic).ok()
    }

    /// Waits for the node's request for headers; its id.
    fn asked_headers(&mut self) -> u32 {
        self.expect(|m| match m {
            Message::GetHeadersBare { id, .. } => Some(id),
            _ => None,
        })
        .expect("the node asks for headers")
    }

    /// Waits for the node's request for headers and answers it.
    fn answer_headers(&mut self, headers: Vec<DigestedHeader>) {
        let id = self.asked_headers();
        self.send(&Message::HeadersBare { id, headers });
    }

    /// Waits for the node's request for headers with proofs and answers.
    fn answer_proven(&mut self, headers: Vec<ProvenHeader>) {
        let id = self
            .expect(|m| match m {
                Message::GetHeadersProven { id, .. } => Some(id),
                _ => None,
            })
            .expect("the node asks for headers with proofs");
        self.send(&Message::HeadersProven { id, headers });
    }

    /// Reads until a message `pick` takes, skipping others; `None` if none
    /// comes before the connection ends or goes quiet.
    fn expect<T>(&mut self, mut pick: impl FnMut(Message) -> Option<T>) -> Option<T> {
        while let Some(msg) = self.read() {
            if let Some(found) = pick(msg) {
                return Some(found);
            }
        }
        None
    }
}

#[test]
fn a_fresh_node_syncs_a_chain_through_presync() {
    let a = node_on(new_chain());
    mine_on(&a, 40, 1);
    let addr = a.listen(localhost()).unwrap();
    let b = node_on(new_chain());
    b.connect(addr).unwrap();
    wait_for("B to sync A's chain", || {
        lock(&b.chain).tip_hash() == lock(&a.chain).tip_hash()
    });
    a.request_shutdown();
    b.request_shutdown();
}

/// A heavier branch forking deeper than the near-tip window is weighed
/// from its headers, then downloaded and taken.
#[test]
fn a_deep_heavier_fork_is_weighed_then_taken() {
    let a = node_on(new_chain());
    mine_on(&a, 12, 1);
    let b = node_on(copy_up_to(&lock(&a.chain), 3));
    mine_on(&b, 20, 2);
    const { assert!(12 - 3 > keystead_node::presync::NEAR_TIP) };
    let addr = b.listen(localhost()).unwrap();
    a.connect(addr).unwrap();
    wait_for("A to take B's heavier branch", || {
        lock(&a.chain).tip_hash() == lock(&b.chain).tip_hash()
    });
    assert_eq!(lock(&a.chain).height(), 23);
    a.request_shutdown();
    b.request_shutdown();
}

/// A branch lighter than the tip costs nothing: its headers aren't
/// followed by a download, and its blocks sent unasked (RandomX blocks
/// naming fresh merged seeds among them) are neither stored nor checked:
/// no RandomX cache is built for them (ADR 0061's bounded rebuilds).
#[test]
fn a_lighter_deep_branch_costs_no_downloads_storage_or_cache_builds() {
    let a = node_on(new_chain());
    mine_on(&a, 30, 1);
    // The lighter branch: 10 blocks forking at 5, on a copy.
    let mut engines = PowCache::default();
    let mut side = copy_up_to(&lock(&a.chain), 5);
    let mut blocks = Vec::new();
    for i in 0..10u8 {
        // One fresh merged seed: the seed rule allows one introduction here.
        let merged = (i % 3 == 1).then_some([0x40; 32]);
        let algo = if merged.is_some() { RANDOMX } else { SHA256D };
        let block = next(&side, &mut engines, algo, merged);
        let t = block.header.time + 3_600;
        side.accept_block(&block, t).unwrap();
        blocks.push(block);
    }
    let builds = lock(&a.chain).randomx_builds();
    let addr = a.listen(localhost()).unwrap();
    let mut peer = Script::connect(addr);
    peer.answer_headers(blocks.iter().map(|b| b.digested_header()).collect());
    // Its work doesn't beat the tip: nothing is asked for.
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(
        asked.is_none(),
        "the node asked for a lighter branch's blocks"
    );
    // Sent unasked: dropped before any check.
    let mut peer = Script::connect(addr);
    for block in &blocks {
        peer.send(&Message::Block(Box::new(block.clone())));
    }
    peer.send(&Message::Ping(7));
    assert!(peer
        .expect(|m| matches!(m, Message::Pong(7)).then_some(()))
        .is_some());
    let chain = lock(&a.chain);
    assert!(blocks.iter().all(|b| chain.entry(&b.id()).is_none()));
    assert_eq!(chain.randomx_builds(), builds, "no RandomX cache built");
    assert_eq!(chain.height(), 30);
    drop(chain);
    a.request_shutdown();
}

/// Real blocks, then headers whose proofs fail, heavier by their headers
/// (H2, ADR 0074): the proofs are checked before any block is asked for, so
/// the peer is banned and nothing of the branch is stored; an honest
/// heavier chain is still taken after.
#[test]
fn real_blocks_then_fakes_store_nothing_and_ban_the_peer() {
    let a = node_on(new_chain());
    mine_on(&a, 5, 1);
    let tip = lock(&a.chain).tip_hash();
    // Fork at 2: three real blocks, then two fakes.
    let mut engines = PowCache::default();
    let mut side = copy_up_to(&lock(&a.chain), 2);
    for _ in 0..3 {
        let block = next(&side, &mut engines, SHA256D, None);
        let t = block.header.time + 3_600;
        side.accept_block(&block, t).unwrap();
    }
    let mut branch: Vec<ProvenHeader> = proven(&side, 3, 5);
    branch.extend(fakes_after(&side, &side.tip_hash(), 2));
    let addr = a.listen(localhost()).unwrap();
    let mut peer = Script::connect(addr);
    peer.answer_headers(branch.iter().map(|p| p.digested()).collect());
    peer.answer_proven(branch.clone());
    wait_for("the peer to be banned", || !a.bans().is_empty());
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(
        asked.is_none(),
        "blocks asked for before the proofs were checked"
    );
    {
        let chain = lock(&a.chain);
        assert!(branch.iter().all(|p| !chain.contains(&p.id())));
        assert_eq!(chain.tip_hash(), tip);
    }
    // An honest heavier chain is still taken.
    let honest = node_on(copy_up_to(&lock(&a.chain), 5));
    mine_on(&honest, 3, 3);
    let honest_addr = honest.listen(localhost()).unwrap();
    a.connect(honest_addr).unwrap();
    wait_for("A to take the honest chain", || {
        lock(&a.chain).tip_hash() == lock(&honest.chain).tip_hash()
    });
    a.request_shutdown();
    honest.request_shutdown();
}

/// A fully fake branch heavier than the tip (no real blocks at all) costs
/// the node one proof check and the peer a ban.
#[test]
fn a_fully_fake_branch_costs_one_proof_check_and_a_ban() {
    let a = node_on(new_chain());
    mine_on(&a, 5, 1);
    let tip = lock(&a.chain).tip_hash();
    let branch = fakes_after(&lock(&a.chain), &tip, 4);
    // At the presync itself: one proof checked.
    {
        let chain = lock(&a.chain);
        let mut presync = Presync::start(&chain, &tip, LIMITS).unwrap();
        let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
        let next = presync.add(&chain, &headers, false).unwrap();
        assert!(matches!(next, Next::MoreProven(_)));
        assert!(matches!(
            presync.add_proven(&chain, &branch),
            Err(PresyncError::BadProof(_))
        ));
        assert_eq!(presync.proofs_checked(), 1);
    }
    // Between nodes: a ban, nothing asked for.
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    peer.answer_headers(branch.iter().map(|p| p.digested()).collect());
    peer.answer_proven(branch.clone());
    wait_for("the peer to be banned", || !a.bans().is_empty());
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(asked.is_none());
    assert_eq!(lock(&a.chain).tip_hash(), tip);
    a.request_shutdown();
}

/// Cheap proofs first: a RandomX header naming a fresh merged seed, then a
/// fake SHA-256d one, in the same batch: the fake is caught without
/// building the seed's RandomX cache.
#[test]
fn a_fake_cheap_proof_is_caught_before_any_randomx_cache_build() {
    let mut engines = PowCache::default();
    let source = sha_chain(5, &mut engines);
    let mut side = copy_up_to(&source, 5);
    let block = next(&side, &mut engines, RANDOMX, Some([0x77; 32]));
    let t = block.header.time + 3_600;
    side.accept_block(&block, t).unwrap();
    let mut branch = proven(&side, 6, 6);
    branch.extend(fakes_after(&side, &side.tip_hash(), 2));
    let target = copy_up_to(&source, 5);
    let fork = target.tip_hash();
    let builds = target.randomx_builds();
    let mut presync = Presync::start(&target, &fork, LIMITS).unwrap();
    let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
    presync.add(&target, &headers, false).unwrap();
    assert!(presync.is_qualified());
    assert!(matches!(
        presync.add_proven(&target, &branch),
        Err(PresyncError::BadProof(_))
    ));
    assert_eq!(target.randomx_builds(), builds, "a RandomX cache was built");
    assert_eq!(
        presync_builds(&target),
        0,
        "a presync RandomX cache was built"
    );
}

/// RandomX VMs presync's own proof engines have built.
fn presync_builds(chain: &Chain) -> u64 {
    keystead_node::node::lock(&chain.presync_pow()).randomx_builds()
}

/// A qualified branch whose block names a fresh merged seed, on a copy of
/// a 5-block chain: (the target chain, the branch with its proofs, the
/// seed).
fn branch_with_fresh_seed() -> (Chain, Vec<ProvenHeader>, Hash256) {
    let mut engines = PowCache::default();
    let source = sha_chain(5, &mut engines);
    let mut side = copy_up_to(&source, 5);
    let block = next(&side, &mut engines, RANDOMX, Some([0x78; 32]));
    let t = block.header.time + 3_600;
    side.accept_block(&block, t).unwrap();
    (
        copy_up_to(&source, 5),
        proven(&side, 6, 6),
        block.header.extra,
    )
}

/// A seed the node's own engines don't hold is built in presync's, so a
/// branch that may never win can't evict what the active chain uses
/// (ADR 0074's known gap, closed).
#[test]
fn a_fresh_seed_is_built_in_presyncs_own_engines() {
    let (target, branch, _) = branch_with_fresh_seed();
    let builds = target.randomx_builds();
    let fork = target.tip_hash();
    let mut presync = Presync::start(&target, &fork, LIMITS).unwrap();
    let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
    presync.add(&target, &headers, false).unwrap();
    presync.add_proven(&target, &branch).unwrap();
    assert_eq!(presync.proofs_checked(), 1);
    assert_eq!(
        target.randomx_builds(),
        builds,
        "the node's engines built it"
    );
    assert_eq!(presync_builds(&target), 1);
}

/// The same for KawPow: a context the node's engines don't hold is built
/// in presync's own.
#[test]
fn a_kawpow_context_is_built_in_presyncs_own_engines() {
    let mut engines = PowCache::default();
    let source = sha_chain(5, &mut engines);
    let mut side = copy_up_to(&source, 5);
    let block = next(&side, &mut engines, KAWPOW, None);
    let t = block.header.time + 3_600;
    side.accept_block(&block, t).unwrap();
    let branch = proven(&side, 6, 6);
    let target = copy_up_to(&source, 5);
    let fork = target.tip_hash();
    let mut presync = Presync::start(&target, &fork, LIMITS).unwrap();
    let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
    presync.add(&target, &headers, false).unwrap();
    presync.add_proven(&target, &branch).unwrap();
    let epoch = keystead_pow_algos::kawpow_epoch(6);
    let checks = target.proof_checks();
    assert!(!keystead_node::node::lock(&checks).pow.has_kawpow(epoch));
    assert!(keystead_node::node::lock(&target.presync_pow()).has_kawpow(epoch));
}

/// A KawPow context the node's engines hold is used from there.
#[test]
fn a_kawpow_context_the_node_holds_is_reused_by_presync() {
    let mut engines = PowCache::default();
    let source = sha_chain(5, &mut engines);
    let mut side = copy_up_to(&source, 5);
    let block = next(&side, &mut engines, KAWPOW, None);
    let t = block.header.time + 3_600;
    side.accept_block(&block, t).unwrap();
    let branch = proven(&side, 6, 6);
    let target = copy_up_to(&source, 5);
    let epoch = keystead_pow_algos::kawpow_epoch(6);
    {
        let checks = target.proof_checks();
        let mut checks = keystead_node::node::lock(&checks);
        keystead_consensus::multi::PowEngines::kawpow(&mut checks.pow, epoch).unwrap();
    }
    let fork = target.tip_hash();
    let mut presync = Presync::start(&target, &fork, LIMITS).unwrap();
    let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
    presync.add(&target, &headers, false).unwrap();
    presync.add_proven(&target, &branch).unwrap();
    assert!(!keystead_node::node::lock(&target.presync_pow()).has_kawpow(epoch));
}

/// A seed the node's own engines hold already is used from there: nothing
/// is built twice.
#[test]
fn a_seed_the_node_holds_is_reused_by_presync() {
    let (target, branch, seed) = branch_with_fresh_seed();
    {
        let checks = target.proof_checks();
        let mut checks = keystead_node::node::lock(&checks);
        keystead_consensus::multi::PowEngines::randomx(&mut checks.pow, &seed).unwrap();
    }
    let builds = target.randomx_builds();
    let fork = target.tip_hash();
    let mut presync = Presync::start(&target, &fork, LIMITS).unwrap();
    let headers: Vec<DigestedHeader> = branch.iter().map(|p| p.digested()).collect();
    presync.add(&target, &headers, false).unwrap();
    presync.add_proven(&target, &branch).unwrap();
    assert_eq!(target.randomx_builds(), builds);
    assert_eq!(
        presync_builds(&target),
        0,
        "presync built a VM the node had"
    );
}

/// Below the release's minimum chain work, a chain isn't downloaded.
#[test]
fn a_chain_below_the_minimum_work_is_not_downloaded() {
    let a = node_on(new_chain());
    mine_on(&a, 10, 1);
    let addr = a.listen(localhost()).unwrap();
    let strict: &'static keystead_consensus::Params =
        Box::leak(Box::new(keystead_consensus::Params {
            min_chain_work: primitive_types::U512::MAX,
            ..params().clone()
        }));
    let b = node_on(
        Chain::open(
            Box::new(keystead_node::store::MemoryStore::default()),
            strict,
        )
        .unwrap(),
    );
    b.connect(addr).unwrap();
    thread::sleep(Duration::from_secs(3));
    assert_eq!(lock(&b.chain).height(), 0);
    // Not asked for, either.
    let mut peer = Script::connect(b.listen(localhost()).unwrap());
    peer.answer_headers(headers(&lock(&a.chain), 1, 10));
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(asked.is_none(), "blocks asked for below the minimum work");
    a.request_shutdown();
    b.request_shutdown();
}

/// A chain whose node runs with `change` made to the test parameters.
fn chain_with(change: impl FnOnce(&mut keystead_consensus::Params)) -> Chain {
    let mut p = params().clone();
    change(&mut p);
    let p: &'static keystead_consensus::Params = Box::leak(Box::new(p));
    Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap()
}

fn checkpoint_at(chain: &Chain, height: u64) -> keystead_consensus::params::AssumedCheckpoint {
    keystead_consensus::params::AssumedCheckpoint {
        height,
        hash: chain.hash_at(height).unwrap(),
        root: keystead_consensus::stake_root::StakeRoot::empty(),
        issued: chain.block_issued(&chain.hash_at(height).unwrap()).unwrap(),
    }
}

/// With a release's checkpoint set, a fresh node still syncs (its branch
/// forks at genesis, below the checkpoint, and passes through it); a
/// heavier chain that doesn't pass through it isn't downloaded, by a node
/// below the checkpoint or past it.
#[test]
fn a_fresh_node_syncs_through_the_checkpoint_and_refuses_a_chain_leaving_it() {
    let a = node_on(new_chain());
    mine_on(&a, 30, 1);
    let checkpoint = checkpoint_at(&lock(&a.chain), 20);
    let addr = a.listen(localhost()).unwrap();
    let b = node_on(chain_with(|p| p.assumed_checkpoint = Some(checkpoint)));
    b.connect(addr).unwrap();
    wait_for("B to sync through the checkpoint", || {
        lock(&b.chain).tip_hash() == lock(&a.chain).tip_hash()
    });
    // Another chain from genesis, heavier, not through the checkpoint.
    let other = node_on(new_chain());
    mine_on(&other, 40, 2);
    let other_headers = headers(&lock(&other.chain), 1, 40);
    for node in [
        &b,
        &node_on(chain_with(|p| p.assumed_checkpoint = Some(checkpoint))),
    ] {
        let mut peer = Script::connect(node.listen(localhost()).unwrap());
        peer.answer_headers(other_headers.clone());
        let asked = peer.expect(|m| match m {
            Message::GetData(h) => Some(h),
            _ => None,
        });
        assert!(
            asked.is_none(),
            "a chain leaving the checkpoint was asked for"
        );
    }
    assert_eq!(lock(&b.chain).tip_hash(), lock(&a.chain).tip_hash());
    a.request_shutdown();
    b.request_shutdown();
    other.request_shutdown();
}

/// A node below the release's minimum chain work takes no block unasked,
/// even one extending its tip: it syncs only by presync (review M-A).
#[test]
fn a_node_below_the_minimum_work_takes_no_block_unasked() {
    let a = node_on(new_chain());
    mine_on(&a, 2, 1);
    let first = {
        let chain = lock(&a.chain);
        chain.block(&chain.hash_at(1).unwrap()).unwrap().unwrap()
    };
    let b = node_on(chain_with(|p| {
        p.min_chain_work = primitive_types::U512::MAX
    }));
    let mut peer = Script::connect(b.listen(localhost()).unwrap());
    peer.send(&Message::Block(Box::new(first.clone())));
    peer.send(&Message::Ping(9));
    assert!(peer
        .expect(|m| matches!(m, Message::Pong(9)).then_some(()))
        .is_some());
    assert!(!lock(&b.chain).contains(&first.id()));
    a.request_shutdown();
    b.request_shutdown();
}

/// A fork exactly at the checkpoint's height, on a block that isn't the
/// checkpoint, is refused (review M-B).
#[test]
fn a_fork_at_the_checkpoint_height_off_the_checkpoint_is_refused() {
    let a = node_on(new_chain());
    mine_on(&a, 10, 1);
    let checkpoint = checkpoint_at(&lock(&a.chain), 5);
    // Another chain; a node on its first 5 blocks, with A's checkpoint.
    let other = node_on(new_chain());
    mine_on(&other, 12, 2);
    let mut b_chain = chain_with(|p| p.assumed_checkpoint = Some(checkpoint));
    {
        let from = lock(&other.chain);
        for h in 1..=5 {
            let block = from.block(&from.hash_at(h).unwrap()).unwrap().unwrap();
            let t = block.header.time + 3_600;
            b_chain.accept_block(&block, t).unwrap();
        }
    }
    let b = node_on(b_chain);
    let mut peer = Script::connect(b.listen(localhost()).unwrap());
    peer.answer_headers(headers(&lock(&other.chain), 6, 12));
    let asked = peer.expect(|m| match m {
        Message::GetHeadersProven { locator, .. } => Some(locator),
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(asked.is_none(), "a branch off the checkpoint went on");
    a.request_shutdown();
    b.request_shutdown();
    other.request_shutdown();
}

/// Headers sent unasked are ignored: they take no presync place, and no
/// branch is downloaded from them.
#[test]
fn headers_sent_unasked_are_ignored() {
    let a = node_on(new_chain());
    mine_on(&a, 3, 1);
    let heavier = node_on(new_chain());
    mine_on(&heavier, 10, 2);
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    // Answered: nothing to give.
    let id = peer.asked_headers();
    peer.send(&Message::HeadersBare {
        id,
        headers: Vec::new(),
    });
    // (The id of the request just answered: nothing is out now.)
    peer.send(&Message::HeadersBare {
        id,
        headers: headers(&lock(&heavier.chain), 1, 10),
    });
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(
        asked.is_none(),
        "blocks asked for from headers sent unasked"
    );
    a.request_shutdown();
    heavier.request_shutdown();
}

// ---- presync on its own, with small limits -----------------------------

use keystead_consensus::block::ProvenHeader;
use keystead_node::presync::{Limits, Next, Presync, PresyncError, LIMITS};

const SMALL: Limits = Limits {
    hold: 10,
    sample: 7,
    max_len: 1_000,
    stall_secs: 120,
};

fn sha_chain(count: u64, engines: &mut PowCache) -> Chain {
    let mut chain = new_chain();
    for _ in 0..count {
        let block = next(&chain, engines, SHA256D, None);
        let t = block.header.time + 3_600;
        chain.accept_block(&block, t).unwrap();
    }
    chain
}

fn blocks_of(chain: &Chain, hashes: &[Hash256]) -> Vec<Block> {
    hashes
        .iter()
        .map(|h| chain.block(h).unwrap().unwrap())
        .collect()
}

/// `chain`'s active headers from `from` to `to`, with their proofs.
fn proven(chain: &Chain, from: u64, to: u64) -> Vec<ProvenHeader> {
    (from..=to)
        .map(|h| {
            let hash = chain.hash_at(h).unwrap();
            ProvenHeader {
                header: chain.entry(&hash).unwrap().header,
                proof: chain.proof(&hash).unwrap(),
            }
        })
        .collect()
}

/// `count` SHA-256d headers after `parent` (a block `chain` has) that pass
/// every rule but whose proofs fail: free to make.
fn fakes_after(chain: &Chain, parent: &Hash256, count: usize) -> Vec<ProvenHeader> {
    let entry = chain.entry(parent).unwrap();
    let mut walk = BranchCheck::new(
        entry.header,
        *parent,
        entry.height,
        chain.ancestry(parent).unwrap(),
        chain.ancestors(parent, MEDIAN_TIME_SPAN),
    );
    let mut engines = PowCache::default();
    let mut out = Vec::new();
    for _ in 0..count {
        let (tip, height) = (*walk.tip().0, walk.tip().1);
        let mut header = tip;
        header.version = params().header_format_at(height + 1);
        header.prev_hash = walk.tip_id();
        header.time = tip.time + 60;
        header.algo = SHA256D;
        header.bits =
            keystead_consensus::multi::next_bits(SHA256D, walk.ancestry(), params()).unwrap();
        header.nonce = 0;
        header.extra = Hash256::ZERO;
        let seed = header.extra;
        while keystead_consensus::multi::check_pow(
            &header,
            height + 1,
            &seed,
            &mut engines,
            params(),
        )
        .is_ok()
        {
            header.nonce += 1;
        }
        let native = PowProof::Native.digest();
        walk.push(&header, &native, header.time, params(), &|h| {
            chain.hash_at(h)
        })
        .unwrap();
        out.push(ProvenHeader {
            header,
            proof: PowProof::Native,
        });
    }
    out
}

/// A branch too long to hold (and below the minimum work for most of its
/// length, as a first sync is) is weighed in samples, then fetched again
/// with its proofs, every header bound to what was weighed before its
/// block is asked for.
#[test]
fn a_branch_too_long_to_hold_is_weighed_then_fetched_again_and_bound() {
    let mut engines = PowCache::default();
    let source = sha_chain(60, &mut engines);
    let min_work = source
        .entry(&source.hash_at(50).unwrap())
        .unwrap()
        .chain_work;
    let mut target = chain_with(|p| p.min_chain_work = min_work);
    let genesis = target.tip_hash();
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    // Weighed in three replies; below the minimum work until the last.
    for (from, to) in [(1, 20), (21, 40)] {
        let next = presync
            .add(&target, &headers(&source, from, to), true)
            .unwrap();
        assert!(matches!(next, Next::MoreHeaders(l) if l[0] == source.hash_at(to).unwrap()));
        assert!(!presync.is_qualified());
    }
    let next = presync
        .add(&target, &headers(&source, 41, 60), false)
        .unwrap();
    assert!(presync.is_qualified());
    // Fetched again from the fork point, with proofs.
    assert!(matches!(next, Next::MoreProven(l) if l[0] == genesis));
    assert_eq!(presync.follows(), genesis);
    // Up to 25: bound through the sample at 21, asked for.
    let next = presync
        .add_proven(&target, &proven(&source, 1, 25))
        .unwrap();
    let want: Vec<Hash256> = (1..=21).map(|h| source.hash_at(h).unwrap()).collect();
    assert_eq!(next, Next::Download(want.clone()));
    for block in blocks_of(&source, &want) {
        let t = block.header.time + 3_600;
        target.accept_block(&block, t).unwrap();
    }
    assert!(matches!(
        presync.next_step(&target),
        Next::MoreProven(l) if l[0] == source.hash_at(25).unwrap()
    ));
    // The rest, bound by the samples and the weighed tip.
    let next = presync
        .add_proven(&target, &proven(&source, 26, 60))
        .unwrap();
    let want: Vec<Hash256> = (22..=60).map(|h| source.hash_at(h).unwrap()).collect();
    assert_eq!(next, Next::Download(want.clone()));
    for block in blocks_of(&source, &want) {
        let t = block.header.time + 3_600;
        target.accept_block(&block, t).unwrap();
    }
    assert_eq!(target.tip_hash(), source.tip_hash());
    assert_eq!(presync.next_step(&target), Next::Done);
    assert_eq!(presync.proofs_checked(), 60);
}

/// Headers fetched again that differ from the ones weighed (with good
/// proofs) end the connection at the next sample, before any of their
/// blocks is asked for.
#[test]
fn headers_fetched_again_that_differ_are_caught_before_any_download() {
    let mut engines = PowCache::default();
    let source = sha_chain(30, &mut engines);
    // Another branch sharing the first 3 blocks.
    let mut other = copy_up_to(&source, 3);
    for _ in 0..10 {
        let mut block = next(&other, &mut engines, SHA256D, None);
        block.header.time += 1;
        let seed = block.header.extra;
        let height = other.height() + 1;
        mine(&mut block.header, height, &seed, &mut engines, params()).unwrap();
        let t = block.header.time + 3_600;
        other.accept_block(&block, t).unwrap();
    }
    let target = new_chain();
    let genesis = target.tip_hash();
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    presync
        .add(&target, &headers(&source, 1, 30), false)
        .unwrap();
    assert!(presync.is_qualified());
    // Swapped after block 3: caught at the sample at 7.
    let mut sent = proven(&source, 1, 3);
    sent.extend(proven(&other, 4, 10));
    // Good headers, another branch: weighed again (the peer moved), and
    // nothing of it asked for.
    assert!(matches!(
        presync.add_proven(&target, &sent),
        Err(PresyncError::Moved(_))
    ));
}

/// A branch's proofs are checked once however many peers send it (review
/// round 3, H1): a second presync of the same branch checks none.
#[test]
fn a_second_peer_sending_the_same_branch_costs_no_proof_checks() {
    let mut engines = PowCache::default();
    let source = sha_chain(20, &mut engines);
    let target = new_chain();
    let genesis = target.tip_hash();
    let mut first = Presync::start(&target, &genesis, SMALL).unwrap();
    let mut second = Presync::start(&target, &genesis, SMALL).unwrap();
    for p in [&mut first, &mut second] {
        p.add(&target, &headers(&source, 1, 20), false).unwrap();
        assert!(p.is_qualified());
    }
    first.add_proven(&target, &proven(&source, 1, 20)).unwrap();
    assert_eq!(first.proofs_checked(), 20);
    second.add_proven(&target, &proven(&source, 1, 20)).unwrap();
    assert_eq!(second.proofs_checked(), 0);
}

/// Only proofs actually checked are remembered as proven (review round 4,
/// M-E): headers whose blocks are stored skip their check, and aren't
/// recorded either.
#[test]
fn only_checked_proofs_are_remembered_as_proven() {
    let mut engines = PowCache::default();
    let source = sha_chain(10, &mut engines);
    let target = copy_up_to(&source, 5);
    let genesis = target.hash_at(0).unwrap();
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    presync
        .add(&target, &headers(&source, 1, 10), false)
        .unwrap();
    assert!(presync.is_qualified());
    let branch = proven(&source, 1, 10);
    presync.add_proven(&target, &branch).unwrap();
    assert_eq!(presync.proofs_checked(), 5);
    let checks = target.proof_checks();
    let checks = keystead_node::node::lock(&checks);
    for (i, p) in branch.iter().enumerate() {
        let digest = keystead_node::chain::proven_digest(p);
        assert_eq!(checks.is_proven(&digest), i >= 5, "header {}", i + 1);
    }
}

/// An answer is taken only if it echoes the id of the request out: one
/// with a stale id (a late answer to a request given up on) is ignored,
/// and the right one still goes through.
#[test]
fn an_answer_with_a_stale_id_is_ignored() {
    let a = node_on(new_chain());
    mine_on(&a, 2, 1);
    let heavier = node_on(new_chain());
    mine_on(&heavier, 6, 2);
    let branch = headers(&lock(&heavier.chain), 1, 6);
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    let id = peer.asked_headers();
    peer.send(&Message::HeadersBare {
        id: id.wrapping_add(5),
        headers: branch.clone(),
    });
    let asked = peer.expect(|m| match m {
        Message::GetHeadersProven { locator, .. } => Some(locator),
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(asked.is_none(), "an answer with a stale id was taken");
    peer.send(&Message::HeadersBare {
        id,
        headers: branch,
    });
    assert!(
        peer.expect(|m| matches!(m, Message::GetHeadersProven { .. }).then_some(()))
            .is_some(),
        "the answer with the right id was not taken"
    );
    a.request_shutdown();
    heavier.request_shutdown();
}

/// The same for the second pass (headers with their proofs): a stale id
/// is ignored, and an answer built on nothing the request named ends the
/// connection.
#[test]
fn a_proven_answer_is_matched_by_id_and_locator() {
    let a = node_on(new_chain());
    mine_on(&a, 2, 1);
    let heavier = node_on(new_chain());
    mine_on(&heavier, 6, 2);
    let branch = headers(&lock(&heavier.chain), 1, 6);
    let proven_branch = proven(&lock(&heavier.chain), 1, 6);
    let asked_proven = |peer: &mut Script| {
        peer.expect(|m| match m {
            Message::GetHeadersProven { id, .. } => Some(id),
            _ => None,
        })
        .expect("the node asks for headers with proofs")
    };
    // A stale id: ignored; the right one: taken, and its blocks asked for.
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    peer.answer_headers(branch.clone());
    let id = asked_proven(&mut peer);
    peer.send(&Message::HeadersProven {
        id: id.wrapping_add(3),
        headers: proven_branch.clone(),
    });
    let asked = peer.expect(|m| match m {
        Message::GetData(h) => Some(h),
        _ => None,
    });
    assert!(asked.is_none(), "an answer with a stale id was taken");
    peer.send(&Message::HeadersProven {
        id,
        headers: proven_branch,
    });
    assert!(
        peer.expect(|m| matches!(m, Message::GetData(_)).then_some(()))
            .is_some(),
        "the answer with the right id was not taken"
    );
    // Built on a hash the request didn't name: the connection ends.
    let other = node_on(new_chain());
    mine_on(&other, 9, 3);
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    peer.answer_headers(branch);
    let id = asked_proven(&mut peer);
    peer.send(&Message::HeadersProven {
        id,
        headers: proven(&lock(&other.chain), 4, 9),
    });
    peer.send(&Message::Ping(12));
    assert!(
        peer.expect(|m| matches!(m, Message::Pong(12)).then_some(()))
            .is_none(),
        "the connection stayed open"
    );
    a.request_shutdown();
    heavier.request_shutdown();
    other.request_shutdown();
}

/// An answer with the right id that builds on nothing the request named
/// (nor genesis) ends the connection.
#[test]
fn an_answer_not_built_on_the_locator_ends_the_connection() {
    let a = node_on(new_chain());
    mine_on(&a, 2, 1);
    let other = node_on(new_chain());
    mine_on(&other, 8, 2);
    let mut peer = Script::connect(a.listen(localhost()).unwrap());
    // Starts after the other chain's block 2, which A has never seen.
    peer.answer_headers(headers(&lock(&other.chain), 3, 8));
    peer.send(&Message::Ping(11));
    assert!(
        peer.expect(|m| matches!(m, Message::Pong(11)).then_some(()))
            .is_none(),
        "the connection stayed open"
    );
    a.request_shutdown();
    other.request_shutdown();
}

/// A branch through a block this node found invalid is refused as
/// misbehaviour, not weighed (review round 7: weighing and checking it
/// again on every answer would loop).
#[test]
fn a_branch_through_a_known_invalid_block_is_refused() {
    let mut engines = PowCache::default();
    let ours = sha_chain(2, &mut engines);
    // Their branch: two good blocks, then one paying its finder a unit too
    // much, heavier than ours.
    let mut theirs = new_chain();
    let mut ours = ours;
    for _ in 0..2 {
        let mut block = next(&theirs, &mut engines, SHA256D, None);
        block.header.time += 7;
        let seed = block.header.extra;
        let height = theirs.height() + 1;
        mine(&mut block.header, height, &seed, &mut engines, params()).unwrap();
        let t = block.header.time + 3_600;
        theirs.accept_block(&block, t).unwrap();
        ours.accept_block(&block, t).unwrap();
    }
    let mut bad = next(&theirs, &mut engines, SHA256D, None);
    bad.txs[0].outputs[2].amount = bad.txs[0].outputs[2]
        .amount
        .checked_add(keystead_common::Amount::from_units(1))
        .unwrap();
    bad.header.merkle_root = bad.compute_merkle_root();
    let seed = bad.header.extra;
    let height = theirs.height() + 1;
    mine(&mut bad.header, height, &seed, &mut engines, params()).unwrap();
    let t = bad.header.time + 3_600;
    assert!(ours.accept_block(&bad, t).is_err());
    assert!(ours.entry(&bad.id()).unwrap().invalid);
    let genesis = ours.hash_at(0).unwrap();
    let mut presync = Presync::start(&ours, &genesis, SMALL).unwrap();
    let mut branch = headers(&theirs, 1, 2);
    branch.push(bad.digested_header());
    assert!(matches!(
        presync.add(&ours, &branch, false),
        Err(PresyncError::Misbehaving(_))
    ));
}

/// An empty answer to a request for the rest of a qualified branch ends
/// the presync (review round 3, M4): it doesn't ask again forever.
#[test]
fn an_empty_answer_mid_branch_ends_the_presync() {
    let mut engines = PowCache::default();
    let source = sha_chain(20, &mut engines);
    let target = new_chain();
    let genesis = target.tip_hash();
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    presync
        .add(&target, &headers(&source, 1, 20), false)
        .unwrap();
    presync.add_proven(&target, &proven(&source, 1, 5)).unwrap();
    assert!(matches!(
        presync.add_proven(&target, &[]),
        Err(PresyncError::Moved(_))
    ));
}

/// A presync that stops moving is seen as stalled.
#[test]
fn a_presync_that_stops_moving_is_stalled() {
    let target = new_chain();
    let genesis = target.tip_hash();
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    let now = keystead_node::node::unix_now();
    presync.touch(now);
    assert!(!presync.stalled(now + SMALL.stall_secs));
    assert!(presync.stalled(now + SMALL.stall_secs + 1));
}

// ---- ADR 0114: presync across the header-format switch -----------------

/// Regtest with the format switch at height 10 (regtest itself switches at
/// 1), as the testnet will cross it.
fn switch_params() -> &'static keystead_consensus::Params {
    Box::leak(Box::new(keystead_consensus::Params {
        proof_bound_id_height: 10,
        ..params().clone()
    }))
}

/// `count` SHA-256d blocks, native and merged by turns of three, on
/// `params`: format 4 below the switch, format 5 from it.
fn switch_chain(count: u64, p: &'static keystead_consensus::Params) -> Chain {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    let mut engines = PowCache::default();
    let mut chain = Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap();
    for height in 1..=count {
        let mut block = next(&chain, &mut engines, SHA256D, None);
        if height % 3 == 0 {
            block.header.nonce = 0;
            let target = compact_to_target(block.header.bits).unwrap();
            let proof =
                mine_auxpow(&block.header.commitment(), AUXPOW_CHAIN_ID, SHA256D, target).unwrap();
            block.pow_proof = PowProof::AuxPow(Box::new(proof));
        }
        let t = block.header.time + 3_600;
        chain.accept_block(&block, t).unwrap();
    }
    for h in 1..=count {
        let id = chain.hash_at(h).unwrap();
        let commitment = chain.entry(&id).unwrap().header.commitment();
        assert_eq!(id == commitment, h < 10, "height {h}");
    }
    chain
}

/// A branch crossing the switch is weighed from bare headers with their
/// digests, fetched again with proofs, bound by id at the samples and the
/// tip, and downloaded. A forged digest on a format-4 header changes
/// nothing (its id is its commitment); on a format-5 header it names
/// another block, caught as soon as it matters.
#[test]
fn a_branch_crossing_the_switch_is_presynced_by_its_ids() {
    let p = switch_params();
    let source = switch_chain(30, p);
    let forged = Hash256([0x66; 32]);

    // A forged digest at height 5 (format 4): weighed and bound as is.
    let mut target =
        Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap();
    let genesis = target.tip_hash();
    let mut bare = headers(&source, 1, 30);
    bare[4].proof_digest = forged;
    assert_eq!(bare[4].id(), source.hash_at(5).unwrap());
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    presync.add(&target, &bare, false).unwrap();
    assert!(presync.is_qualified());
    let mut next = presync
        .add_proven(&target, &proven(&source, 1, 30))
        .unwrap();
    let mut downloaded = 0;
    while let Next::Download(want) = next {
        for block in blocks_of(&source, &want) {
            assert_eq!(block.id(), source.hash_at(downloaded + 1).unwrap());
            let t = block.header.time + 3_600;
            target.accept_block(&block, t).unwrap();
            downloaded += 1;
        }
        next = presync.next_step(&target);
    }
    assert_eq!(next, Next::Done);
    assert_eq!(target.tip_hash(), source.tip_hash());
    for h in 0..=30 {
        let id = source.hash_at(h).unwrap();
        assert_eq!(target.hash_at(h), Some(id));
        assert_eq!(target.seed_of(&id).unwrap(), source.seed_of(&id).unwrap());
    }

    // A forged digest at the tip (format 5): weighed as another block, so
    // the real proven tip doesn't bind, and nothing is downloaded.
    let target = Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap();
    let mut bare = headers(&source, 1, 30);
    bare[29].proof_digest = forged;
    assert_ne!(bare[29].id(), source.hash_at(30).unwrap());
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    presync.add(&target, &bare, false).unwrap();
    assert!(presync.is_qualified());
    assert!(matches!(
        presync.add_proven(&target, &proven(&source, 1, 30)),
        Err(PresyncError::Moved(_))
    ));
    assert_eq!(target.height(), 0);

    // Mid-branch (height 12, format 5): the next header's parent isn't the
    // id it names, so the walk refuses it.
    let mut bare = headers(&source, 1, 30);
    bare[11].proof_digest = forged;
    let mut presync = Presync::start(&target, &genesis, SMALL).unwrap();
    assert!(matches!(
        presync.add(&target, &bare, false),
        Err(PresyncError::Misbehaving(_))
    ));
}

/// Two nodes on parameters with the switch: a fresh one presyncs the
/// other's chain across it over P2P and names and seeds every block alike.
#[test]
fn a_fresh_node_presyncs_a_chain_across_the_switch() {
    let p = switch_params();
    let open = || Chain::open(Box::new(keystead_node::store::MemoryStore::default()), p).unwrap();
    let a = node_on(open());
    mine_on(&a, 30, 1);
    let addr = a.listen(localhost()).unwrap();
    let b = node_on(open());
    b.connect(addr).unwrap();
    wait_for("B to sync A's chain", || {
        lock(&b.chain).tip_hash() == lock(&a.chain).tip_hash()
    });
    {
        let (a, b) = (lock(&a.chain), lock(&b.chain));
        for h in 0..=30 {
            let id = a.hash_at(h).unwrap();
            assert_eq!(b.hash_at(h), Some(id), "height {h}");
            assert_eq!(b.seed_of(&id).unwrap(), a.seed_of(&id).unwrap(), "{h}");
            let header = b.entry(&id).unwrap().header;
            assert_eq!(header.has_proof_bound_id(), h >= 10, "height {h}");
            assert_eq!(id == header.commitment(), h < 10, "height {h}");
        }
    }
    a.request_shutdown();
    b.request_shutdown();
}
