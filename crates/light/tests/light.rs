//! The light client against real in-process full nodes (ADR 0034, L2):
//! a wallet syncing through it must end up exactly where a wallet on a full
//! node does, and a node that lies must be caught, dropped, and routed
//! around.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::net::{SocketAddr, TcpListener};

use keystead_transport::StaticKey;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_common::{address, Amount, Hash256};
use keystead_consensus::block::PowProof;
use keystead_consensus::delegation::MemoryDeleg;
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network, Params};
use keystead_light::peer::Peer;
use keystead_light::{HeaderChain, LightSource};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::source::NodeSource;
use keystead_node::store::MemoryStore;
use keystead_node::work::template;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::{ChainSource, RecoveryPhrase, Wallet};
use keystead_wire::{Message, PROTOCOL_VERSION};
use tempfile::TempDir;

const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};
const COIN: u64 = 100_000_000;

fn params() -> &'static Params {
    Network::Regtest.params()
}

fn new_node() -> Arc<Node> {
    let chain = Chain::open(Box::new(MemoryStore::default()), params()).unwrap();
    Node::new(chain).unwrap()
}

fn listen(node: &Arc<Node>) -> SocketAddr {
    node.listen("127.0.0.1:0".parse().unwrap()).unwrap()
}

fn mine_to(node: &Node, count: usize, finder: LockHash) {
    for _ in 0..count {
        let mut block = template(node, finder).unwrap();
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
}

fn lock_of(address: &str) -> LockHash {
    LockHash(address::decode(params().hrp, address).unwrap())
}

fn wallet() -> (TempDir, Wallet, RecoveryPhrase) {
    let dir = tempfile::tempdir().unwrap();
    let (mut wallet, phrase) =
        Wallet::create(dir.path(), Network::Regtest, "password", FAST).unwrap();
    wallet.mark_backup_confirmed().unwrap();
    (dir, wallet, phrase)
}

fn light(addresses: Vec<SocketAddr>) -> LightSource {
    LightSource::new(HeaderChain::in_memory(params()).unwrap(), addresses)
}

/// Two wallets' histories agree on everything the chain decides. `time`
/// is each wallet's own (when it got the block, if it was following the
/// chain then, or when it sent), so two wallets syncing moments apart can
/// date the same transaction a second or two apart: compared within a
/// minute rather than exactly.
fn same_history(
    a: &[keystead_wallet_core::wallet::HistoryEntry],
    b: &[keystead_wallet_core::wallet::HistoryEntry],
) {
    assert_eq!(a.len(), b.len(), "{a:?}\n{b:?}");
    for (x, y) in a.iter().zip(b) {
        assert!(x.time.abs_diff(y.time) <= 60, "{x:?}\n{y:?}");
        let (mut x, mut y) = (x.clone(), y.clone());
        (x.time, y.time) = (0, 0);
        assert_eq!(x, y);
    }
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_light_wallet_ends_up_exactly_where_a_full_node_wallet_does() {
    let node = new_node();
    let addr = listen(&node);
    let (_dir, mut light_wallet, phrase) = wallet();
    mine_to(
        &node,
        101,
        lock_of(&light_wallet.receive_address().unwrap()),
    );

    let source = light(vec![addr]);
    let report = light_wallet.sync(&source).unwrap();
    assert_eq!(report.height, 101);
    assert_eq!(report.blocks_fetched, 101);

    // The same phrase on the full node's own data.
    let full_dir = tempfile::tempdir().unwrap();
    let mut full =
        Wallet::restore(full_dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
    full.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(light_wallet.balance().unwrap(), full.balance().unwrap());
    same_history(
        &light_wallet.history(500).unwrap(),
        &full.history(500).unwrap(),
    );

    // A payment sent through the light client reaches the network...
    let (_bob_dir, mut bob, _) = wallet();
    let prepared = light_wallet
        .prepare_send(&bob.receive_address().unwrap(), Amount::from_units(COIN))
        .unwrap();
    let txid = light_wallet.send(prepared, &source).unwrap();
    wait_for("the payment to reach the node", || {
        lock(&node.mempool).contains(&txid)
    });
    // ...shows as waiting, then confirms, and both wallets still agree.
    light_wallet.sync(&source).unwrap();
    assert!(light_wallet.history(1).unwrap()[0].height.is_none());
    mine_to(&node, 1, LockHash([9; 32]));
    // The node announces the block from each peer's own send queue
    // (pentest F-10), so it may land just after `mine_to` returns: sync
    // until the light wallet has it.
    let deadline = Instant::now() + Duration::from_secs(20);
    while light_wallet.sync(&source).unwrap().height < 102 {
        assert!(Instant::now() < deadline, "timed out waiting for block 102");
        thread::sleep(Duration::from_millis(50));
    }
    full.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(light_wallet.balance().unwrap(), full.balance().unwrap());
    same_history(
        &light_wallet.history(500).unwrap(),
        &full.history(500).unwrap(),
    );
    bob.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(bob.balance().unwrap().total, Amount::from_units(COIN));
    assert!(source.banned().is_empty());
}

/// ADR 0086: since pentest F-10 the node announces blocks from each peer's
/// own send queue, so nothing waits on a slow peer; this checks the queue
/// still delivers an announcement to a light client promptly.
#[test]
fn a_new_block_is_announced_to_a_light_client_within_seconds() {
    let node = new_node();
    let addr = listen(&node);
    mine_to(&node, 1, LockHash([9; 32]));
    let peer = Peer::connect(addr, params().magic, 1).unwrap();
    wait_for("the client to connect", || {
        node.peers().iter().any(|p| p.client)
    });
    peer.take_announcement();
    for _ in 0..3 {
        mine_to(&node, 1, LockHash([9; 32]));
        let mined = Instant::now();
        while !peer.take_announcement() {
            assert!(
                mined.elapsed() < Duration::from_secs(5),
                "no announcement within 5 s"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn a_payment_on_its_way_shows_then_counts_once() {
    let node = new_node();
    let addr = listen(&node);
    let (_payer_dir, mut payer, _) = wallet();
    mine_to(&node, 101, lock_of(&payer.receive_address().unwrap()));
    payer.sync(&NodeSource(node.clone())).unwrap();
    let (_dir, mut payee, _) = wallet();
    let source = light(vec![addr]);
    payee.sync(&source).unwrap();

    let prepared = payer
        .prepare_send(&payee.receive_address().unwrap(), Amount::from_units(COIN))
        .unwrap();
    payer.send(prepared, &NodeSource(node.clone())).unwrap();
    // Read on the first sync (the queue had never been read), then not
    // again for half a minute: the confirmation must still not double it.
    let fresh = light(vec![addr]);
    payee.sync(&fresh).unwrap();
    assert_eq!(payee.balance().unwrap().incoming, Amount::from_units(COIN));
    mine_to(&node, 1, LockHash([9; 32]));
    // Headers refresh on a peer's announcement (or after a while), and the
    // announcement can trail `mine_to`: wait for it, or the sync races it.
    let tip = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    wait_for("the new block", || fresh.tip().is_ok_and(|t| t == tip));
    payee.sync(&fresh).unwrap();
    let balance = payee.balance().unwrap();
    assert_eq!(
        (balance.incoming, balance.spendable),
        (Amount::ZERO, Amount::from_units(COIN))
    );
}

#[test]
fn it_follows_the_node_with_the_most_work() {
    let (short, long) = (new_node(), new_node());
    mine_to(&short, 5, LockHash([1; 32]));
    mine_to(&long, 9, LockHash([2; 32]));
    let source = light(vec![listen(&short), listen(&long)]);
    let (height, hash) = source.tip().unwrap();
    assert_eq!((height, hash), (9, lock(&long.chain).tip_hash()));
    // The short node catches up past it: followed in turn.
    for h in 1..=9 {
        let block = {
            let chain = lock(&long.chain);
            chain.block(&chain.hash_at(h).unwrap()).unwrap().unwrap()
        };
        let _ = short.submit_block(&block, None);
    }
    mine_to(&short, 3, LockHash([1; 32]));
    thread::sleep(Duration::from_secs(4));
    assert_eq!(source.tip().unwrap(), (12, lock(&short.chain).tip_hash()));
}

/// How a test node lies.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Lie {
    /// Honest answers, but a new key on every connection (a node someone
    /// stands in for, or one whose operator gave it a new identity).
    NewKeyEachTime,
    /// A header with difficulty bits the rules do not give.
    WrongBits,
    /// Merged-mining proofs broken (the coinbase moved off index 0).
    BrokenProof,
    /// Filters that hide everything (empty).
    HiddenFilters,
    /// Blocks with transactions missing.
    WrongBlocks,
    /// Votes that are not the block's.
    FakeVotes,
    /// Answers nothing (but stays connected).
    Stall,
    /// Headers as given, but never a block: it answers nothing when asked
    /// for one (a server withholding its pre-mined block 1, ADR 0126).
    NoBlocks,
    /// Withholds blocks for its first seconds, then serves them: an honest
    /// node briefly unreachable at launch (ADR 0126, review M-C).
    NoBlocksAtFirst,
    /// Honest answers, after flooding unasked-for votes and transactions.
    Flood,
    /// Honest, except that its queue of waiting payments is always empty.
    EmptyQueue,
    /// Honest, except for a liquidity-pool total one unit too high.
    WrongStats,
    /// Honest, except that it says no block was ever cancelled by vote.
    NotCancelled,
    /// Honest, except that each block's tail claims another leaf count
    /// that proves just as well (counts aren't pinned, header-v4 §5).
    OtherLeafCount,
    /// Stake diffs (header-v4 §5) with the first entry sent twice: out of
    /// order.
    DiffOutOfOrder,
    /// Stake diffs with the first entry's transaction again at the next
    /// index: a transaction twice in one block.
    DiffTwiceInBlock,
    /// Stake diffs with an extra transaction the block's stake-change leaf
    /// doesn't name.
    DiffUnnamed,
    /// Stake diffs whose pages never end.
    DiffEndless,
    /// Stake diffs with a wrong finality-state value for the root
    /// (`finality.md` §14): served, not yet derived, so not provably a lie.
    WrongFfg,
    /// Stake diffs with every entry left out (withheld, not a lie it can
    /// be caught in).
    DiffWithheld,
    /// Honest, except that it never answers for a block's votes.
    NoVotes,
    /// Stake diffs with every stake spend left out (an unstake's
    /// transaction creates no stake): a spend hidden from the client.
    HideSpend,
    /// Stake sets whose finality state (`finality.md` §14) gives its first
    /// validator another score than the root commits: caught at its chunk
    /// (ADR 0082).
    WrongFfgState,
    /// Stake set indexes whose finality state says one more coin was
    /// burned than the root commits: caught before any page.
    WrongSetIndex,
    /// Honest, except that it says every stake set is too big to send
    /// (`StakeSetIndex { index: None }`): unprovable (pentest F-16).
    SetTooBig,
}

/// Another leaf count under which `tail` proves the same root, if one
/// exists within reach.
fn other_leaf_count(
    votes: &[keystead_consensus::vote::Vote],
    tail: &keystead_consensus::block::TailProof,
) -> Option<u32> {
    use keystead_consensus::block::{root_from_tail_proof, stake_change_leaf, votes_leaf};
    let mut leaves = vec![stake_change_leaf(&tail.changes)];
    leaves.extend(tail.extensions_leaf);
    leaves.push(tail.attestations_leaf);
    leaves.push(tail.evidence_leaf);
    leaves.push(votes_leaf(votes));
    let root = root_from_tail_proof(&leaves, tail.leaves as usize, &tail.proof)?;
    (tail.leaves + 1..tail.leaves + 64)
        .find(|&count| root_from_tail_proof(&leaves, count as usize, &tail.proof) == Some(root))
}

/// A lying node's change to an honest stake-diff page.
fn tamper_diff(lie: Lie, entries: &mut Vec<keystead_wire::StakeDiffEntry>, last: &mut bool) {
    let first = entries.first().cloned();
    match (lie, first) {
        (Lie::DiffOutOfOrder, Some(first)) => entries.insert(1, first),
        (Lie::DiffTwiceInBlock, Some(mut first)) => {
            first.index += 1;
            entries.insert(1, first);
        }
        (Lie::DiffUnnamed, Some(mut first)) => {
            first.index += 1;
            first.tx.lock_time += 1;
            entries.insert(1, first);
        }
        (Lie::DiffEndless, _) => *last = false,
        (Lie::DiffWithheld, _) => entries.clear(),
        (Lie::HideSpend, _) => entries.retain(|e| {
            e.tx.outputs
                .iter()
                .any(|o| matches!(o.kind, keystead_consensus::OutputKind::Stake { .. }))
        }),
        _ => {}
    }
}

/// A node that relays an honest node's answers, but tampers with one kind.
fn lying_node(honest: SocketAddr, lie: Lie) -> SocketAddr {
    let started = Instant::now();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let magic = params().magic;
    // One identity for the node, as a real node keeps (ADR 0043 pins it).
    let key = Arc::new(StaticKey::generate().unwrap());
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { continue };
            let key = if lie == Lie::NewKeyEachTime {
                NEW_KEY_CONNECTIONS.fetch_add(1, Ordering::SeqCst);
                Arc::new(StaticKey::generate().unwrap())
            } else {
                Arc::clone(&key)
            };
            thread::spawn(move || {
                // Handshake, as a node would: encrypted (ADR 0040), then
                // versions.
                let Ok(socket) = client.try_clone() else {
                    return;
                };

                let Ok(session) = keystead_transport::accept(
                    socket,
                    client,
                    &key,
                    magic,
                    keystead_wire::HANDSHAKE_PROTOCOL,
                ) else {
                    return;
                };
                let (mut reader, mut writer) = (session.reader, session.writer);
                let Ok(Message::Version { .. }) = Message::read_limited(&mut reader, magic, 64)
                else {
                    return;
                };
                let version = Message::Version {
                    protocol: PROTOCOL_VERSION,
                    height: 0,
                    nonce: 0x0bad,
                    client: false,
                    chat: false,
                };
                if version.write_to(&mut writer, magic).is_err()
                    || Message::Verack.write_to(&mut writer, magic).is_err()
                {
                    return;
                }
                let Ok(upstream) = Peer::connect(honest, magic, 0xfeed) else {
                    return;
                };
                if lie == Lie::Flood {
                    // Far more than a light client ever queues: votes and
                    // transactions nobody asked for.
                    let vote = Message::Vote(Box::new(keystead_consensus::vote::Vote {
                        stake: keystead_consensus::OutPoint {
                            txid: Hash256::ZERO,
                            vout: 0,
                        },
                        block: Hash256::ZERO,
                        approve: true,
                        signals: 0,
                        sig: [0; 64],
                    }));
                    let tx = Message::Tx(Box::new(keystead_consensus::Tx {
                        version: 2,
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        lock_time: 0,
                        extensions: Vec::new(),
                    }));
                    for _ in 0..5_000 {
                        if vote.write_to(&mut writer, magic).is_err()
                            || tx.write_to(&mut writer, magic).is_err()
                        {
                            return;
                        }
                    }
                }
                let mut nonce = 1u64;
                while let Ok(msg) = Message::read_from(&mut reader, magic) {
                    let reply: Vec<Message> = match (msg, lie) {
                        (Message::Ping(n), _) => vec![Message::Pong(n)],
                        (_, Lie::Stall) => vec![],
                        (Message::GetHeaders(locator), _) => {
                            let Ok(mut headers) =
                                upstream.request(&Message::GetHeaders(locator), |m| match m {
                                    Message::Headers(h) => Some(h),
                                    _ => None,
                                })
                            else {
                                return;
                            };
                            if lie == Lie::WrongBits {
                                if let Some(first) = headers.first_mut() {
                                    first.header.bits = 0x1d00ffff;
                                }
                            }
                            if lie == Lie::BrokenProof {
                                for h in &mut headers {
                                    if let PowProof::AuxPow(aux) = &mut h.proof {
                                        aux.coinbase_index = 1;
                                    }
                                }
                            }
                            vec![Message::Headers(headers)]
                        }
                        (Message::GetFilters { start, count }, _) => {
                            let Ok((start, mut filters)) = upstream.request(
                                &Message::GetFilters { start, count },
                                |m| match m {
                                    Message::Filters { start, filters } => Some((start, filters)),
                                    _ => None,
                                },
                            ) else {
                                return;
                            };
                            if lie == Lie::HiddenFilters {
                                for entry in &mut filters {
                                    entry.filter =
                                        BlockFilter::build(&Hash256::ZERO, &BTreeSet::new());
                                }
                            }
                            vec![Message::Filters { start, filters }]
                        }
                        (Message::GetData(_), Lie::NoBlocks) => vec![],
                        (Message::GetData(_), Lie::NoBlocksAtFirst)
                            if started.elapsed() < Duration::from_secs(8) =>
                        {
                            vec![]
                        }
                        (Message::GetData(hashes), _) => {
                            // As a node does: a block it doesn't have gets
                            // no reply, and the connection stays up (the
                            // ping after the request shows it at once).
                            let wanted = hashes.clone();
                            let Ok(blocks) =
                                upstream.request_batch(&[Message::GetData(hashes)], 0xb10c, |m| {
                                    match m {
                                        Message::Block(b) if wanted.contains(&b.id()) => Some(b),
                                        _ => None,
                                    }
                                })
                            else {
                                return;
                            };
                            blocks
                                .into_iter()
                                .map(|mut block| {
                                    if lie == Lie::WrongBlocks {
                                        block.txs.clear();
                                    }
                                    Message::Block(block)
                                })
                                .collect()
                        }
                        (Message::GetVotes(_), Lie::NoVotes) => vec![],
                        (Message::GetVotes(hash), _) => {
                            let Ok(mut reply) = upstream.request(&Message::GetVotes(hash), |m| {
                                matches!(m, Message::Votes { .. }).then_some(m)
                            }) else {
                                return;
                            };
                            if let (
                                Lie::NotCancelled,
                                Message::Votes {
                                    parent_cancelled, ..
                                },
                            ) = (lie, &mut reply)
                            {
                                *parent_cancelled = false;
                            }
                            if let (Lie::OtherLeafCount, Message::Votes { votes, tail, .. }) =
                                (lie, &mut reply)
                            {
                                if let Some(other) = other_leaf_count(votes, tail) {
                                    tail.leaves = other;
                                }
                            }
                            if let (Lie::FakeVotes, Message::Votes { votes, .. }) =
                                (lie, &mut reply)
                            {
                                votes.push(keystead_consensus::vote::Vote {
                                    stake: keystead_consensus::OutPoint {
                                        txid: Hash256::ZERO,
                                        vout: 0,
                                    },
                                    block: hash,
                                    approve: true,
                                    signals: 0,
                                    sig: [0; 64],
                                });
                            }
                            vec![reply]
                        }
                        (Message::GetChainStats, _) => {
                            let Ok(mut stats) =
                                upstream.request(&Message::GetChainStats, |m| match m {
                                    Message::ChainStats(s) => Some(s),
                                    _ => None,
                                })
                            else {
                                return;
                            };
                            if lie == Lie::WrongStats {
                                stats.lp_units += 1;
                            }
                            vec![Message::ChainStats(stats)]
                        }
                        (Message::GetMempool, Lie::EmptyQueue) => {
                            vec![Message::MempoolTxids(Vec::new())]
                        }
                        (Message::GetMempool, _) => {
                            let Ok(ids) = upstream.request(&Message::GetMempool, |m| match m {
                                Message::MempoolTxids(ids) => Some(ids),
                                _ => None,
                            }) else {
                                return;
                            };
                            vec![Message::MempoolTxids(ids)]
                        }
                        (Message::GetTxs(ids), _) => {
                            nonce += 1;
                            let Ok(txs) =
                                upstream.request_all(&Message::GetTxs(ids), nonce, |m| match m {
                                    Message::Tx(t) => Some(t),
                                    _ => None,
                                })
                            else {
                                return;
                            };
                            txs.into_iter().map(Message::Tx).collect()
                        }
                        (Message::Tx(tx), _) => {
                            let _ = upstream.send(&Message::Tx(tx));
                            vec![]
                        }
                        // Stake proofs (header-v4 §5) are relayed as they
                        // are.
                        (Message::GetStakeDiff { period_start, page }, Lie::DiffEndless)
                            if page > 0 =>
                        {
                            vec![Message::StakeDiff {
                                period_start,
                                page,
                                last: false,
                                ffg: Hash256::ZERO,
                                entries: Vec::new(),
                            }]
                        }
                        (request @ Message::GetStakeDiff { .. }, _) => {
                            let Ok(mut reply) = upstream.request(&request, |m| {
                                matches!(m, Message::StakeDiff { .. }).then_some(m)
                            }) else {
                                return;
                            };
                            if let Message::StakeDiff {
                                entries, last, ffg, ..
                            } = &mut reply
                            {
                                tamper_diff(lie, entries, last);
                                if lie == Lie::WrongFfg {
                                    *ffg = Hash256([0xbb; 32]);
                                }
                            }
                            vec![reply]
                        }
                        (request @ Message::GetStakeSet { .. }, _) => {
                            let Ok(mut reply) = upstream.request(&request, |m| {
                                matches!(m, Message::StakeSet { .. }).then_some(m)
                            }) else {
                                return;
                            };
                            if let Message::StakeSet { finality, .. } = &mut reply {
                                if lie == Lie::WrongFfgState {
                                    if let Some(v) = finality.lists.validators.first_mut() {
                                        v.0.score += 1;
                                    }
                                }
                            }
                            vec![reply]
                        }
                        (Message::GetStakeSetIndex { root }, Lie::SetTooBig) => {
                            vec![Message::StakeSetIndex { root, index: None }]
                        }
                        (request @ Message::GetStakeSetIndex { .. }, _) => {
                            let Ok(mut reply) = upstream.request(&request, |m| {
                                matches!(m, Message::StakeSetIndex { .. }).then_some(m)
                            }) else {
                                return;
                            };
                            if let Message::StakeSetIndex {
                                index: Some(index), ..
                            } = &mut reply
                            {
                                if lie == Lie::WrongSetIndex {
                                    index.ffg_head.burned += 1;
                                }
                            }
                            vec![reply]
                        }
                        _ => vec![],
                    };
                    for message in reply {
                        if message.write_to(&mut writer, magic).is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    addr
}

/// A wallet syncing only through a lying node must fail, the node must be
/// dropped (banned when it lied), and with an honest node added the sync
/// must finish with exactly the honest balance.
fn caught(lie: Lie) {
    let node = new_node();
    let honest = listen(&node);
    let (_dir, mut light_wallet, phrase) = wallet();
    mine_to(
        &node,
        101,
        lock_of(&light_wallet.receive_address().unwrap()),
    );
    // A second block so the first downloaded block has votes to check.
    mine_to(&node, 1, LockHash([9; 32]));
    let liar = lying_node(honest, lie);

    let source = light(vec![liar]);
    assert!(light_wallet.sync(&source).is_err(), "{lie:?}");
    if lie == Lie::Stall {
        assert!(source.connected().is_empty(), "{lie:?}");
    } else {
        assert_eq!(source.banned(), vec![liar], "{lie:?}");
    }

    source.set_addresses(vec![liar, honest]);
    light_wallet.sync(&source).unwrap();
    let full_dir = tempfile::tempdir().unwrap();
    let mut full =
        Wallet::restore(full_dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
    full.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(
        light_wallet.balance().unwrap(),
        full.balance().unwrap(),
        "{lie:?}"
    );
    assert_eq!(source.connected(), vec![honest], "{lie:?}");
}

#[test]
fn a_header_with_the_wrong_difficulty_is_caught() {
    caught(Lie::WrongBits);
}

#[test]
fn a_filter_hiding_payments_is_caught() {
    caught(Lie::HiddenFilters);
}

#[test]
fn a_block_that_does_not_match_its_header_is_caught() {
    caught(Lie::WrongBlocks);
}

#[test]
fn votes_that_are_not_the_blocks_are_caught() {
    caught(Lie::FakeVotes);
}

#[test]
fn a_node_that_stalls_is_left_behind() {
    caught(Lie::Stall);
}

#[test]
fn with_no_reachable_node_it_says_so() {
    let unused = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let source = light(vec![unused]);
    let error = source.tip().unwrap_err().0;
    assert!(error.contains("no Keystead node is reachable"), "{error}");
}

#[test]
fn a_node_flooding_unasked_for_messages_does_not_get_in_the_way() {
    let node = new_node();
    let honest = listen(&node);
    let (_dir, mut light_wallet, phrase) = wallet();
    mine_to(
        &node,
        101,
        lock_of(&light_wallet.receive_address().unwrap()),
    );
    // Only the flooding node: what it floods is set aside, not queued.
    let source = light(vec![lying_node(honest, Lie::Flood)]);
    light_wallet.sync(&source).unwrap();
    let full_dir = tempfile::tempdir().unwrap();
    let mut full =
        Wallet::restore(full_dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
    full.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(light_wallet.balance().unwrap(), full.balance().unwrap());
}

#[test]
fn our_own_fresh_payment_is_not_taken_as_dropped_when_a_node_does_not_list_it() {
    let node = new_node();
    let honest = listen(&node);
    let (_dir, mut light_wallet, _) = wallet();
    mine_to(
        &node,
        101,
        lock_of(&light_wallet.receive_address().unwrap()),
    );
    // A node whose queue never lists anything, read on every sync.
    let source =
        light(vec![lying_node(honest, Lie::EmptyQueue)]).with_mempool_refresh(Duration::ZERO);
    light_wallet.sync(&source).unwrap();
    let prepared = light_wallet
        .prepare_send(&lock_address(LockHash([5; 32])), Amount::from_units(COIN))
        .unwrap();
    let txid = light_wallet.send(prepared, &source).unwrap();
    wait_for("the payment to reach the node", || {
        lock(&node.mempool).contains(&txid)
    });
    // The node says nothing is waiting, but this is our own payment from a
    // moment ago: it stays waiting, not dropped (which the next send would
    // act on by spending its coins again).
    for _ in 0..3 {
        light_wallet.sync(&source).unwrap();
        let newest = &light_wallet.history(1).unwrap()[0];
        assert_eq!((newest.txid, newest.height), (txid, None));
    }
    // It confirms, and is recorded so. (This test node relays no block
    // announcements, so the headers are next asked for after the 3 s
    // refresh.)
    mine_to(&node, 1, LockHash([9; 32]));
    thread::sleep(Duration::from_secs(4));
    light_wallet.sync(&source).unwrap();
    assert!(light_wallet.history(1).unwrap()[0].height.is_some());
}

fn lock_address(lock: LockHash) -> String {
    address::encode(params().hrp, &lock.0).unwrap()
}

#[test]
fn a_reorganisation_seen_through_the_light_client_rolls_the_wallet_back() {
    let (a, b) = (new_node(), new_node());
    let (_dir, mut light_wallet, phrase) = wallet();
    mine_to(&a, 101, lock_of(&light_wallet.receive_address().unwrap()));
    // B shares A's first 100 blocks, then builds a longer branch paying
    // someone else.
    for height in 1..=100 {
        let block = {
            let chain = lock(&a.chain);
            chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap()
        };
        b.submit_block(&block, None).unwrap();
    }
    mine_to(&b, 5, LockHash([7; 32]));

    let source = light(vec![listen(&a)]);
    light_wallet.sync(&source).unwrap();
    let before = light_wallet.balance().unwrap();
    // Now shown B's heavier branch: block 101, which paid the wallet, is
    // gone, and the wallet matches a wallet on B exactly.
    source.set_addresses(vec![listen(&b)]);
    let report = light_wallet.sync(&source).unwrap();
    assert_eq!(report.blocks_rolled_back, 1);
    assert_eq!(report.height, 105);
    let full_dir = tempfile::tempdir().unwrap();
    let mut full =
        Wallet::restore(full_dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
    full.sync(&NodeSource(b.clone())).unwrap();
    assert_eq!(light_wallet.balance().unwrap(), full.balance().unwrap());
    assert!(light_wallet.balance().unwrap().total < before.total);
}

#[test]
fn chain_wide_figures_are_shown_only_when_nodes_agree() {
    let (a, b) = (new_node(), new_node());
    mine_to(&a, 12, LockHash([1; 32]));
    for height in 1..=12 {
        let block = {
            let chain = lock(&a.chain);
            chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap()
        };
        b.submit_block(&block, None).unwrap();
    }
    let (a_addr, b_addr) = (listen(&a), listen(&b));
    let truth = a.chain_stats().unwrap();
    assert!(truth.lp_units > 0 && truth.dev_fund_units > 0);

    // Two nodes giving the same figures for our best block: shown.
    let source = light(vec![a_addr, b_addr]);
    source.tip().unwrap();
    let agreed = source.chain_stats().unwrap();
    assert_eq!((agreed.stats, agreed.nodes), (truth, 2));

    // One node alone is its word only: not shown.
    let alone = light(vec![a_addr]);
    alone.tip().unwrap();
    assert_eq!(alone.chain_stats(), None);

    // A node with other figures breaks the agreement: not shown.
    let liar = lying_node(a_addr, Lie::WrongStats);
    let split = light(vec![b_addr, liar]);
    split.tip().unwrap();
    assert_eq!(split.chain_stats(), None);
}

/// Has `staker` vote on the node's best block with every stake due to.
fn cast(node: &Node, staker: &Wallet, approve: bool) -> usize {
    let (tip, wanted) = node.voters_wanted().unwrap();
    let mut cast = 0;
    for stake in &wanted {
        if let Some(vote) = staker.sign_vote(stake, &tip, approve).unwrap() {
            assert_eq!(node.submit_vote(vote, None), Ok(true));
            cast += 1;
        }
    }
    cast
}

/// The first block whose votes are required on regtest: stakes confirmed
/// at 111 count from 131, and the voter period from 140 first uses them.
const FIRST_VOTED_BLOCK: u64 = 140;

/// A listening node whose voters are three stakes held by the returned
/// wallet, then a payment of 2 KSTD to `payee` in block N, which the stakes
/// vote to cancel in N+1. Returns the node's address, N's height and hash,
/// and the payment's txid.
fn cancelled_payment(
    payee: LockHash,
) -> (
    Arc<Node>,
    SocketAddr,
    (TempDir, Wallet),
    u64,
    Hash256,
    Hash256,
) {
    cancelled_payment_timed(payee, false)
}

/// As [`mine_to`], stamping each block from `clock` (a minute apart) when
/// one is given.
fn mine_with(node: &Node, clock: Option<&Cell<u64>>, count: usize, finder: LockHash) {
    let Some(clock) = clock else {
        return mine_to(node, count, finder);
    };
    for _ in 0..count {
        let mut block = template(node, finder).unwrap();
        block.header.time = clock.get();
        clock.set(clock.get() + 60);
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
}

fn cancelled_payment_timed(
    payee: LockHash,
    late_verdict: bool,
) -> (
    Arc<Node>,
    SocketAddr,
    (TempDir, Wallet),
    u64,
    Hash256,
    Hash256,
) {
    let node = new_node();
    // With a late verdict, blocks are stamped a minute apart from genesis
    // (well in the past), so N + 1 can be stamped the vote timeout after
    // N without being in the future.
    let clock = late_verdict.then(|| Cell::new(params().genesis_time + 60));
    let source = NodeSource(node.clone());
    let (dir, mut staker, _) = wallet();
    mine_with(
        &node,
        clock.as_ref(),
        110,
        lock_of(&staker.receive_address().unwrap()),
    );
    staker.sync(&source).unwrap();
    for _ in 0..3 {
        let stake = staker.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        staker.send_staking(&stake, &source).unwrap();
    }
    mine_with(
        &node,
        clock.as_ref(),
        (FIRST_VOTED_BLOCK - 110) as usize,
        LockHash([9; 32]),
    );
    // One approved block, so every block from here is under voting.
    assert_eq!(cast(&node, &staker, true), 3);
    mine_with(&node, clock.as_ref(), 1, LockHash([9; 32]));
    staker.sync(&source).unwrap();

    let payee_address = address::encode(params().hrp, &payee.0).unwrap();
    let pay = staker
        .prepare_send(&payee_address, Amount::from_units(2 * COIN))
        .unwrap();
    let txid = staker.send(pay, &source).unwrap();
    cast(&node, &staker, true);
    mine_with(&node, clock.as_ref(), 1, LockHash([9; 32]));
    let (n_height, n) = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    // All three stakes reject N; N+1 carries the verdict (stamped the vote
    // timeout after N when late).
    if let Some(clock) = &clock {
        let n_time = lock(&node.chain).block(&n).unwrap().unwrap().header.time;
        clock.set(n_time + params().vote_timeout_secs);
    }
    assert_eq!(cast(&node, &staker, false), 3);
    mine_with(&node, clock.as_ref(), 1, LockHash([9; 32]));
    assert!(lock(&node.chain).body_voided(&n).unwrap());
    // The payment is waiting again, at the node.
    assert!(lock(&node.mempool).contains(&txid));
    let addr = listen(&node);
    (node, addr, (dir, staker), n_height, n, txid)
}

/// header-v4 §4.2 (B6c): a client that derives the stake state from
/// genesis counts a cancellation itself, so neither a tie nor a lying
/// majority of nodes changes the outcome, nothing is left uncertain, and no
/// honest node is banned.
#[test]
fn a_lying_majority_cant_fool_a_client_that_checks_votes() {
    let (_dir, view, phrase) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, txid) = cancelled_payment(payee);
    let liar = lying_node(honest, Lie::NotCancelled);
    let liar2 = lying_node(honest, Lie::NotCancelled);
    for nodes in [vec![honest], vec![liar, honest], vec![liar, liar2, honest]] {
        let dir = tempfile::tempdir().unwrap();
        let mut w =
            Wallet::restore(dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
        let source = light(nodes.clone()).with_mempool_refresh(Duration::ZERO);
        w.sync(&source).unwrap();
        let entry = w
            .history(50)
            .unwrap()
            .into_iter()
            .find(|e| e.txid == txid)
            .unwrap();
        assert_eq!(entry.height, None, "{nodes:?}");
        assert_eq!(w.balance().unwrap().total, Amount::ZERO);
        assert!(source.uncertain_blocks().unwrap().is_empty());
        assert!(source.banned().is_empty());
        // The node lets in 4 clients per address, and every connection
        // here comes from 127.0.0.1: let this one's leave first.
        drop(source);
        wait_for("the clients to leave the honest node", || {
            node.peers().iter().all(|p| !p.client)
        });
    }
}

/// header-v4 §4.4 (B6d): with the state governing the cancelled block's
/// period not derived (its proofs withheld here), the client doesn't follow
/// blocks it can't check. It stays at its last checked block, reports the
/// heavier branch as pending, and keeps working.
#[test]
fn a_client_waits_at_its_checked_tip_while_a_period_is_pending() {
    use keystead_light::source::BranchStatus;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, _n, _txid) = cancelled_payment(payee);
    // N's votes are governed by the state fixed at 130: left out.
    let governing = keystead_consensus::stake::snapshot_fixed_at(n_height, params());
    assert_eq!(governing, Some(130));
    let source = seeded_light_without(&node, vec![honest], false, governing);
    view.sync(&source).unwrap();
    // A block is checked when its own period's root is derived and its
    // carried votes are: the period from 130 has no state, so 129 is the
    // last checked block.
    assert_eq!(source.tip().unwrap().0, 129);
    let tip = lock(&node.chain).height();
    assert_eq!(
        source.branch_status(),
        BranchStatus::HeavierPending { height: tip }
    );
    assert!(source.banned().is_empty());
}

/// Connections the `NewKeyEachTime` node accepted (only one test uses it).
static NEW_KEY_CONNECTIONS: AtomicUsize = AtomicUsize::new(0);

/// ADR 0043: each node named in Settings is pinned by the key it proves on
/// its first connection, and used only while it shows the same one.
#[test]
fn a_node_is_used_only_while_it_shows_the_key_first_seen() {
    let node = new_node();
    let honest = listen(&node);
    mine_to(&node, 3, LockHash([1; 32]));
    let changing = lying_node(honest, Lie::NewKeyEachTime);
    let entry = changing.to_string();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("headers.db");
    let open = |addresses: Vec<SocketAddr>| {
        LightSource::new(HeaderChain::open(&path, params()).unwrap(), addresses)
    };
    let connections = || NEW_KEY_CONNECTIONS.load(Ordering::SeqCst);
    // First seen: its key is pinned, and it is used.
    {
        let source = open(vec![changing]);
        assert!(source.tip().is_ok());
        assert!(source.key_changed().is_empty());
    }
    // Next time it shows another key: not used, and said so.
    let source = open(vec![changing]);
    let error = source.tip().unwrap_err().0;
    assert!(error.contains("different key"), "{error}");
    let changed = source.key_changed();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, entry);
    let shown = changed[0].1;
    assert!(source.connected().is_empty());
    // Asked again, it isn't even tried (no new connection).
    let before = connections();
    assert!(source.tip().is_err());
    assert_eq!(connections(), before);
    // Trusting needs the key that was shown, and pins exactly that one: the
    // node shows yet another next, so it is refused again.
    assert!(!source.trust_new_key(&entry, &[7; 32]).unwrap());
    assert!(!source.trust_new_key("elsewhere:1", &shown).unwrap());
    assert!(source.trust_new_key(&entry, &shown).unwrap());
    assert!(source.key_changed().is_empty());
    let error = source.tip().unwrap_err().0;
    assert!(error.contains("different key"), "{error}");
    assert_ne!(source.key_changed()[0].1, shown);
    drop(source);
    // A node that keeps its key is used every time.
    for _ in 0..2 {
        let source = open(vec![honest]);
        assert!(source.tip().is_ok());
        assert!(source.key_changed().is_empty());
    }
    // A name that fails to resolve keeps its pin: listed again, still
    // refused (fail closed, never seen afresh).
    let source = open(Vec::new());
    source.keep_pins_for(std::slice::from_ref(&entry)).unwrap();
    source.set_nodes(Vec::new());
    source.set_nodes(vec![(entry.clone(), changing)]);
    assert!(source.tip().is_err());
    assert_eq!(source.key_changed()[0].0, entry);
    // Pins are by Settings entry: the same address under a name is another
    // entry, pinned on its own.
    let named = format!("localhost:{}", changing.port());
    source.set_nodes(vec![(named.clone(), changing)]);
    assert!(source.tip().is_ok());
    // Removed from Settings, its pin goes (and its warning): added back, it
    // is seen afresh.
    source.keep_pins_for(std::slice::from_ref(&named)).unwrap();
    assert!(source.key_changed().is_empty());
    source.set_nodes(vec![(entry.clone(), changing)]);
    assert!(source.tip().is_ok());
    // The named entry kept its pin, though: shown a new key, refused.
    source.set_nodes(vec![(named.clone(), changing)]);
    assert!(source.tip().is_err());
    assert_eq!(source.key_changed()[0].0, named);
}

/// header-v4 §5, B6a: after a sync the light client holds every recent
/// block's votes and stake changes, each proven against its header and the
/// same as the node's; older ones are neither held nor fetched.
#[test]
fn a_light_client_holds_each_recent_blocks_proven_votes_and_stake_changes() {
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, _n, _txid) = cancelled_payment(payee);
    let source = light(vec![honest]);
    view.sync(&source).unwrap();
    let chain = lock(&node.chain);
    let tip = chain.height();
    let p = params();
    let floor = tip - (p.light_max_reorg() + 2 * p.voter_period);
    for height in 0..=tip {
        let hash = chain.hash_at(height).unwrap();
        let held = source.proven_tail(&hash).unwrap();
        if height < floor {
            assert!(held.is_none(), "height {height} kept or fetched");
            continue;
        }
        let held = held.unwrap_or_else(|| panic!("no tail for {height}"));
        let reply = chain.votes_reply(&hash).unwrap().unwrap();
        assert_eq!(
            (held.votes, held.tail),
            (reply.votes, reply.tail),
            "{height}"
        );
    }
    // N+1 carries the three rejects of N.
    let carrier = chain.hash_at(n_height + 1).unwrap();
    let held = source.proven_tail(&carrier).unwrap().unwrap();
    assert_eq!(held.votes.iter().filter(|v| !v.approve).count(), 3);
    assert!(source.banned().is_empty());
}

/// A node whose votes don't match the block is banned when the client
/// fetches them, and an honest node then supplies them.
#[test]
fn a_node_lying_about_a_blocks_votes_is_banned_when_they_are_fetched() {
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, _n, _txid) = cancelled_payment(payee);
    let liar = lying_node(honest, Lie::FakeVotes);
    let only_liar = light(vec![liar]);
    assert!(view.sync(&only_liar).is_err());
    assert_eq!(only_liar.banned(), vec![liar]);
    let both = light(vec![liar, honest]);
    view.sync(&both).unwrap();
    let carrier = lock(&node.chain).hash_at(n_height + 1).unwrap();
    assert!(both.proven_tail(&carrier).unwrap().is_some());
}

/// Period states for every voter period's first block of `node`'s chain,
/// as B6c will derive them, built here from the node's own data. In the
/// `cancelled_payment` world the three stakes are created at 111 and never
/// spent, and nobody is absent. `forge` replaces every state with an empty
/// one.
fn seeded_light(node: &Node, addr: SocketAddr, forge: bool) -> LightSource {
    seeded_light_without(node, vec![addr], forge, None)
}

/// [`seeded_light`] talking to `addrs`, with no state for the period
/// starting at `skip`: blocks it governs stay pending.
fn seeded_light_without(
    node: &Node,
    addrs: Vec<SocketAddr>,
    forge: bool,
    skip: Option<u64>,
) -> LightSource {
    use keystead_light::stakes::PeriodState;
    let headers = HeaderChain::in_memory(params()).unwrap();
    let chain = lock(&node.chain);
    let stakes = chain.stakes().unwrap();
    let vp = params().voter_period;
    for height in (vp..=chain.height()).step_by(vp as usize) {
        if Some(height) == skip {
            continue;
        }
        let hash = chain.hash_at(height).unwrap();
        let state = if forge {
            PeriodState::empty()
        } else {
            let unspent: Vec<_> = stakes
                .iter()
                .copied()
                .filter(|s| s.height < height)
                .collect();
            let drawn = keystead_consensus::vote::Snapshot::at_period_start(
                unspent.iter().copied(),
                height + vp,
                params(),
            )
            .stakes()
            .to_vec();
            PeriodState {
                root: chain.stake_root_at(height).unwrap().unwrap(),
                drawn,
                unspent,
                absent: Vec::new(),
                // No records on this chain: the registry is empty.
                deleg: MemoryDeleg::default(),
                issued: chain.block_issued(&chain.hash_at(height).unwrap()).unwrap(),
                // Seeded from the full node: the finality field as served.
                ffg: None,
            }
        };
        headers.store_period(&hash, height, &state).unwrap();
    }
    LightSource::new(headers, addrs).with_mempool_refresh(Duration::ZERO)
}

/// header-v4 §4.2, §4.3 (B6b): with its period states held, the light
/// client checks every block's carried votes itself and reaches the full
/// node's verdict on each, the cancellation included, without asking the
/// nodes' majority.
#[test]
fn a_light_client_checks_carried_votes_and_finds_the_cancellation_itself() {
    use keystead_light::votes::Outcome;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, _n, txid) = cancelled_payment(payee);
    let source = seeded_light(&node, honest, false);
    view.sync(&source).unwrap();

    let chain = lock(&node.chain);
    let tip = chain.height();
    let p = params();
    let floor = tip - (p.light_max_reorg() + 2 * p.voter_period);
    let mut checked = 0;
    for height in floor..tip {
        let voted = chain.hash_at(height).unwrap();
        let child = chain.hash_at(height + 1).unwrap();
        let carried = chain.block(&child).unwrap().unwrap().votes;
        let expected = if chain.body_voided(&voted).unwrap() {
            Outcome::Rejected
        } else if carried.is_empty() {
            Outcome::NotVoted
        } else {
            Outcome::Approved
        };
        assert_eq!(
            source.vote_outcome(&child).unwrap(),
            Some(expected),
            "{height}"
        );
        checked += 1;
    }
    assert!(checked > 20);
    assert_eq!(
        source
            .vote_outcome(&chain.hash_at(n_height + 1).unwrap())
            .unwrap(),
        Some(Outcome::Rejected)
    );
    drop(chain);
    // The payment counts as cancelled on the client's own check: waiting
    // again, and not listed as uncertain.
    let entry = view
        .history(50)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == txid)
        .unwrap();
    assert_eq!(entry.height, None);
    assert!(source.uncertain_blocks().unwrap().is_empty());
    assert!(source.banned().is_empty());
}

/// The check is real: with forged (empty) period states, blocks under
/// voting carry votes where none are allowed, and are found invalid.
#[test]
fn votes_checked_against_a_wrong_stake_state_are_found_invalid() {
    use keystead_light::votes::Outcome;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, _n, _txid) = cancelled_payment(payee);
    let source = seeded_light(&node, honest, true);
    view.sync(&source).unwrap();
    let carrier = lock(&node.chain).hash_at(n_height + 1).unwrap();
    assert_eq!(
        source.vote_outcome(&carrier).unwrap(),
        Some(Outcome::Invalid)
    );
}

/// Mines `count` blocks on `node`, each carrying the staker's votes on its
/// parent when they are due.
fn mine_voting(node: &Node, staker: &Wallet, count: usize) {
    for _ in 0..count {
        cast(node, staker, true);
        mine_to(node, 1, LockHash([9; 32]));
    }
}

/// header-v4 §4.4 (B6c): from genesis, the light client derives every
/// period's stake root itself (stakes created, a block cancelled, a stake
/// unstaked) and reaches exactly the roots the full node fixed, with no
/// derivation failing.
#[test]
fn a_light_client_derives_every_stake_root_from_genesis() {
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, (_staker_dir, mut staker), _n_height, _n, _txid) = cancelled_payment(payee);
    // An unstake, then a few periods for it to work through.
    staker.sync(&NodeSource(node.clone())).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = staker.prepare_unstake(&leaving.outpoint).unwrap();
    staker
        .send_staking(&unstake, &NodeSource(node.clone()))
        .unwrap();
    mine_voting(&node, &staker, 25);

    let source = light(vec![honest]);
    view.sync(&source).unwrap();
    assert_eq!(source.started_from().unwrap(), None);
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    let tip = chain.height();
    let mut compared = 0;
    for height in (vp..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
        // Older states are pruned once derived; those kept must match.
        if let Some(root) = source.derived_root(&hash).unwrap() {
            assert_eq!(Some(root), chain.stake_root_at(height).unwrap(), "{height}");
            compared += 1;
        }
    }
    // The newest period start is derived, and several recent ones are kept.
    let newest = chain.hash_at(tip - tip % vp).unwrap();
    assert!(source.derived_root(&newest).unwrap().is_some());
    assert!(compared >= 3, "only {compared} roots held");
    // The unstaked stake is out of the newest set.
    let root = source.derived_root(&newest).unwrap().unwrap();
    assert_eq!(root.count + root.rest_count, 2);
    assert!(source.banned().is_empty());
}

/// header-v4 §4.1 (B6c): with an assumed checkpoint, the client fetches
/// the two stake sets, rebuilds each root exactly, and derives from there.
#[test]
fn a_light_client_bootstraps_from_a_checkpoint() {
    use keystead_consensus::params::AssumedCheckpoint;
    // A finished world first, to know the checkpoint's block and root.
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, _honest, (_staker_dir, staker), _n_height, _n, _txid) = cancelled_payment(payee);
    mine_voting(&node, &staker, 15);
    let c = 140u64;
    let checkpoint = {
        let chain = lock(&node.chain);
        AssumedCheckpoint {
            height: c,
            hash: chain.hash_at(c).unwrap(),
            root: chain
                .stake_root_at(c - params().voter_period)
                .unwrap()
                .unwrap(),
            issued: chain.block_issued(&chain.hash_at(c).unwrap()).unwrap(),
        }
    };
    // The same chain under parameters that name that checkpoint, so a node
    // keeps its stake sets and the client starts from it.
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(checkpoint),
        ..params().clone()
    }));
    let other =
        Node::new(Chain::open(Box::new(MemoryStore::default()), with_checkpoint).unwrap()).unwrap();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    let addr = listen(&other);
    // On disk, so its seeds can be read back once the source is done.
    let store_dir = tempfile::tempdir().unwrap();
    let store = store_dir.path().join("headers.db");
    let source = LightSource::new(
        HeaderChain::open(&store, with_checkpoint).unwrap(),
        vec![addr],
    );
    view.sync(&source).unwrap();

    // Started from the checkpoint, not genesis.
    assert_eq!(source.started_from().unwrap(), Some(c));
    let chain = lock(&other.chain);
    let vp = params().voter_period;
    // Both checkpoint states, rebuilt from the sets: C's own root, and the
    // one governing period c (C − vp's).
    assert_eq!(
        source.derived_root(&checkpoint.hash).unwrap(),
        chain.stake_root_at(c).unwrap()
    );
    assert_eq!(
        source
            .derived_root(&chain.hash_at(c - vp).unwrap())
            .unwrap(),
        Some(checkpoint.root)
    );
    // And derived on from there to the tip.
    let tip = chain.height();
    let newest = chain.hash_at(tip - tip % vp).unwrap();
    assert_eq!(
        source.derived_root(&newest).unwrap(),
        chain.stake_root_at(tip - tip % vp).unwrap()
    );
    assert!(source.banned().is_empty());

    // ADR 0114 ("a light client started from a checkpoint draws the same
    // committees as a full node"): from the checkpoint on, the voters it
    // derives, drawn by its own stored seeds, are the node's committees,
    // and it judges every child's votes as the node did.
    use keystead_consensus::vote::COMMITTEE_SIZE;
    use keystead_light::votes::Outcome;
    let mut drawn = Vec::new();
    for height in c..tip {
        let voted = chain.hash_at(height).unwrap();
        let child = chain.hash_at(height + 1).unwrap();
        let carried = chain.block(&child).unwrap().unwrap().votes;
        let expected = if chain.body_voided(&voted).unwrap() {
            Outcome::Rejected
        } else if carried.is_empty() {
            Outcome::NotVoted
        } else {
            Outcome::Approved
        };
        assert_eq!(
            source.vote_outcome(&child).unwrap(),
            Some(expected),
            "{height}"
        );
        let theirs = chain.voters_for(&voted).unwrap();
        let ours = source.governing_voters(&voted).unwrap().unwrap();
        assert_eq!(ours.voting_active(), theirs.voting_active(), "{height}");
        if theirs.voting_active() {
            drawn.push((height, voted, ours, theirs));
        }
    }
    assert!(drawn.len() > 10, "only {} blocks under voting", drawn.len());
    drop(chain);
    drop(source);
    let light_store = HeaderChain::open(&store, with_checkpoint).unwrap();
    let chain = lock(&other.chain);
    for height in c..=tip {
        let id = chain.hash_at(height).unwrap();
        let seed = light_store.seed(&id).unwrap().expect("a stored seed");
        assert_eq!(seed, chain.seed_of(&id).unwrap(), "{height}");
        // Format 5: the seed comes from the work, not the id.
        assert_ne!(seed.as_hash(), &id, "{height}");
    }
    for (height, voted, ours, theirs) in drawn {
        let seed = light_store.seed(&voted).unwrap().unwrap();
        assert_eq!(
            ours.ranking(seed.as_hash(), COMMITTEE_SIZE),
            theirs.ranking(chain.seed_of(&voted).unwrap().as_hash(), COMMITTEE_SIZE),
            "{height}"
        );
    }
}

/// Pentest 2026-10 F-16: one node saying a checkpoint's stake set is "too
/// big" (which no root can check) no longer switches the start from the
/// checkpoint off: the honest node beside it is asked, every time.
#[test]
fn one_node_saying_the_stake_set_is_too_big_does_not_stop_the_checkpoint_start() {
    use keystead_consensus::params::AssumedCheckpoint;
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, _honest, (_staker_dir, staker), _n_height, _n, _txid) = cancelled_payment(payee);
    mine_voting(&node, &staker, 15);
    let c = 140u64;
    let checkpoint = {
        let chain = lock(&node.chain);
        AssumedCheckpoint {
            height: c,
            hash: chain.hash_at(c).unwrap(),
            root: chain
                .stake_root_at(c - params().voter_period)
                .unwrap()
                .unwrap(),
            issued: chain.block_issued(&chain.hash_at(c).unwrap()).unwrap(),
        }
    };
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(checkpoint),
        ..params().clone()
    }));
    let other =
        Node::new(Chain::open(Box::new(MemoryStore::default()), with_checkpoint).unwrap()).unwrap();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    let honest = listen(&other);
    let fresh = |nodes: Vec<SocketAddr>| {
        LightSource::new(HeaderChain::in_memory(with_checkpoint).unwrap(), nodes)
    };

    // One node's word, met with no other node to ask: this sync derives
    // from genesis, but the start isn't switched off for the run (before
    // the fix it was, by that one answer), and the node isn't banned.
    let liar = lying_node(honest, Lie::SetTooBig);
    let source = fresh(vec![liar]);
    let _ = source.tip();
    let _ = source.sync_stakes();
    assert_eq!(source.started_from().unwrap(), None);
    assert!(!source.checkpoint_start_off(), "one node switched it off");
    assert!(source.banned().is_empty());

    // Beside an honest node, whichever is asked first: started from it.
    let source = fresh(vec![liar, honest]);
    wait_for("the checkpoint start", || {
        let _ = source.tip();
        let _ = source.sync_stakes();
        source.started_from().is_ok_and(|s| s.is_some())
    });
    assert_eq!(source.started_from().unwrap(), Some(c));
    // (Nodes at two addresses saying so are believed: `source.rs`'s unit
    // test `too_big_needs_nodes_at_two_addresses`.)
}

/// header-v4 §4.5 (B6d): a heavier, fully checked branch that parts more
/// than `light_max_reorg` below the followed tip isn't followed until the
/// user approves; then it is.
#[test]
fn a_deep_reorganisation_waits_for_the_users_approval() {
    use keystead_light::branch::NeedsApproval;
    use keystead_light::source::BranchStatus;
    let ours = new_node();
    mine_to(&ours, 30, LockHash([1; 32]));
    // Another node shares the first 10 blocks, then mines a heavier branch.
    let theirs = new_node();
    {
        let chain = lock(&ours.chain);
        for height in 1..=10 {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.submit_block(&block, None).unwrap();
        }
    }
    mine_to(&theirs, 25, LockHash([2; 32]));
    let source = light(vec![listen(&ours)]);
    assert_eq!(source.tip().unwrap().0, 30);

    // Shown the heavier branch: checked, but 20 blocks deep (regtest's
    // light_max_reorg is 10). Not followed.
    source.set_addresses(vec![listen(&ours), listen(&theirs)]);
    assert_eq!(source.tip().unwrap().0, 30);
    let fork = lock(&ours.chain).hash_at(10).unwrap();
    let tip = lock(&theirs.chain).tip_hash();
    assert_eq!(
        source.branch_status(),
        BranchStatus::NeedsApproval {
            fork,
            fork_height: 10,
            tip,
            tip_height: 35,
            reason: NeedsApproval::TooDeep { depth: 20 },
        }
    );
    // Approving another tip of that fork approves nothing.
    source.approve_fork(fork, fork);
    assert_eq!(source.tip().unwrap().0, 30);
    // Approved: followed.
    source.approve_fork(fork, tip);
    let (height, tip) = source.tip().unwrap();
    assert_eq!((height, tip), (35, lock(&theirs.chain).tip_hash()));
    assert_eq!(source.branch_status(), BranchStatus::UpToDate);
}

/// header-v4 §4.4: a block whose carried votes are invalid makes its
/// branch invalid for good: never followed, whatever its work.
#[test]
fn a_branch_with_invalid_votes_is_never_followed() {
    use keystead_light::source::BranchStatus;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    // Forged (empty) states: the blocks under voting carry votes where the
    // client's state allows none, so their branch is invalid.
    let source = seeded_light_without(&node, vec![honest], true, None);
    view.sync(&source).unwrap();
    // It stops below the first block whose carried votes it found invalid
    // (141, the first to carry votes), and doesn't count that branch as a
    // pending heavier one.
    assert!(source.tip().unwrap().0 < 141);
    assert_eq!(source.branch_status(), BranchStatus::UpToDate);
}

/// A dropped connection is closed even when the system's `shutdown` call
/// fails, as it sometimes does on Windows: the node must see every client
/// leave, or it keeps their places (4 per address) for good.
#[test]
fn dropped_connections_always_close_at_the_node() {
    let node = new_node();
    let addr = listen(&node);
    let clients = || node.peers().iter().filter(|p| p.client).count();
    for round in 0..70 {
        let peers: Vec<Peer> = (0..3)
            .map(|i| Peer::connect(addr, params().magic, round * 10 + i + 1).unwrap())
            .collect();
        wait_for("the clients to connect", || clients() == 3);
        drop(peers);
        let deadline = Instant::now() + Duration::from_secs(10);
        while clients() > 0 {
            assert!(
                Instant::now() < deadline,
                "round {round}: {} closed connections still open at the node",
                clients()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// header-v4 §8: the voters the light client derives for each recent
/// block, and their draw order (ranks 0 to 9, and backup rank 30), are
/// exactly the full node's.
#[test]
fn the_light_clients_draws_match_the_full_nodes() {
    let node = new_node();
    let source_node = NodeSource(node.clone());
    let (_dir, mut staker, _) = wallet();
    mine_to(&node, 300, lock_of(&staker.receive_address().unwrap()));
    staker.sync(&source_node).unwrap();
    for _ in 0..35 {
        let stake = staker.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        staker.send_staking(&stake, &source_node).unwrap();
    }
    mine_to(&node, 1, LockHash([9; 32]));
    mine_voting(&node, &staker, 60);

    let (_view_dir, mut view, _) = wallet();
    let source = light(vec![listen(&node)]);
    view.sync(&source).unwrap();
    let chain = lock(&node.chain);
    let tip = chain.height();
    let mut compared = 0;
    for height in tip - 20..=tip {
        let hash = chain.hash_at(height).unwrap();
        let theirs = chain.voters_for(&hash).unwrap();
        let ours = source.governing_voters(&hash).unwrap().unwrap();
        assert_eq!(ours.stakes(), theirs.stakes(), "{height}");
        assert_eq!(ours.voting_active(), theirs.voting_active());
        if theirs.voting_active() {
            // Drawn by the block's seed, never its id (ADR 0114).
            let seed = *chain.seed_of(&hash).unwrap().as_hash();
            assert_ne!(seed, hash, "{height}");
            assert_eq!(
                ours.ranking(&seed, 31),
                theirs.ranking(&seed, 31),
                "{height}"
            );
            assert_eq!(ours.ranking(&seed, 31).len(), 31);
            compared += 1;
        }
    }
    assert!(compared > 10, "only {compared} blocks under voting");
}

/// header-v4 §4.4: with every proof present but a root that doesn't match
/// (here a period state holding a stake the chain doesn't have, as a rule
/// this client doesn't know would leave it), the branch stays pending, the
/// client waits at its checked tip, and says an update may be needed.
#[test]
fn a_root_that_doesnt_match_raises_the_upgrade_warning() {
    use keystead_light::source::BranchStatus;
    use keystead_light::stakes::PeriodState;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    let headers = HeaderChain::in_memory(params()).unwrap();
    {
        let chain = lock(&node.chain);
        let stakes = chain.stakes().unwrap();
        let vp = params().voter_period;
        // States up to 120 only (130 on is derived), the one at 120 with
        // a stake that doesn't exist.
        for height in (vp..=120).step_by(vp as usize) {
            let mut unspent: Vec<_> = stakes
                .iter()
                .copied()
                .filter(|s| s.height < height)
                .collect();
            if height == 120 {
                let mut bogus = stakes[0];
                bogus.outpoint.txid = Hash256::sha256(b"not a stake");
                unspent.push(bogus);
                unspent.sort_by_key(|s| s.outpoint);
            }
            let drawn = keystead_consensus::vote::Snapshot::at_period_start(
                unspent.iter().copied(),
                height + vp,
                params(),
            )
            .stakes()
            .to_vec();
            let state = PeriodState {
                root: chain.stake_root_at(height).unwrap().unwrap(),
                drawn,
                unspent,
                absent: Vec::new(),
                deleg: MemoryDeleg::default(),
                issued: chain.block_issued(&chain.hash_at(height).unwrap()).unwrap(),
                // Seeded from the full node: the finality field as served.
                ffg: None,
            };
            headers
                .store_period(&chain.hash_at(height).unwrap(), height, &state)
                .unwrap();
        }
    }
    let source = LightSource::new(headers, vec![honest]).with_mempool_refresh(Duration::ZERO);
    view.sync(&source).unwrap();
    assert_eq!(source.upgrade_warning(), Some(130));
    // Never followed past the last checked block before it.
    assert_eq!(source.tip().unwrap().0, 129);
    assert!(matches!(
        source.branch_status(),
        BranchStatus::HeavierPending { .. }
    ));
    assert!(source.banned().is_empty());
}

/// header-v4 §5 (B6 review #2): a stake transaction in a block the stakers
/// cancel is mined again in the same window. Its window then holds it
/// twice (once in a cancelled block): no honest node is banned for that,
/// and the client derives the node's roots.
#[test]
fn a_stake_transaction_mined_again_after_a_cancellation_is_derived() {
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, (_staker_dir, mut staker), _n_height, _n, _txid) = cancelled_payment(payee);
    // N and N + 2 in one window.
    while (lock(&node.chain).height() + 1) % params().voter_period > 6 {
        mine_voting(&node, &staker, 1);
    }
    staker.sync(&NodeSource(node.clone())).unwrap();
    let stake = staker.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
    let stake_txid = staker
        .send_staking(&stake, &NodeSource(node.clone()))
        .unwrap();
    mine_voting(&node, &staker, 1);
    let n = lock(&node.chain).tip_hash();
    let in_block = |hash: &Hash256| {
        let chain = lock(&node.chain);
        chain
            .block(hash)
            .unwrap()
            .unwrap()
            .txs
            .iter()
            .any(|tx| tx.txid() == stake_txid)
    };
    assert!(in_block(&n));
    // N + 1 cancels N; N + 2 mines the staking again.
    assert_eq!(cast(&node, &staker, false), 3);
    mine_to(&node, 1, LockHash([9; 32]));
    assert!(lock(&node.chain).body_voided(&n).unwrap());
    mine_voting(&node, &staker, 1);
    let again = lock(&node.chain).tip_hash();
    assert!(in_block(&again));
    // N + 3 spends it: created and spent in one window, in different
    // blocks (header-v4 §8), after its first block was cancelled.
    staker.sync(&NodeSource(node.clone())).unwrap();
    let created = lock(&node.chain)
        .stakes()
        .unwrap()
        .into_iter()
        .find(|s| s.outpoint.txid == stake_txid)
        .unwrap();
    let unstake = staker.prepare_unstake(&created.outpoint).unwrap();
    let unstake_txid = staker
        .send_staking(&unstake, &NodeSource(node.clone()))
        .unwrap();
    mine_voting(&node, &staker, 1);
    let spent_in = {
        let chain = lock(&node.chain);
        let tip = chain.tip_hash();
        assert!(chain
            .block(&tip)
            .unwrap()
            .unwrap()
            .txs
            .iter()
            .any(|tx| tx.txid() == unstake_txid));
        chain.height()
    };
    let vp = params().voter_period;
    assert_eq!(
        spent_in / vp,
        (spent_in - 3) / vp,
        "N and N + 3 in one window"
    );
    // Past the next period start, so that window is derived.
    mine_voting(&node, &staker, 2 * params().voter_period as usize);

    let source = light(vec![honest]);
    view.sync(&source).unwrap();
    assert!(source.banned().is_empty());
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    let tip = chain.height();
    for height in (vp..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
    }
    let newest = tip - tip % vp;
    assert_eq!(
        source
            .derived_root(&chain.hash_at(newest).unwrap())
            .unwrap(),
        chain.stake_root_at(newest).unwrap()
    );
}

/// header-v4 §5 (B6 review #3): a node that serves every block's tail
/// under another leaf count that proves just as well can't stall the
/// client: an honest node's stake diff is checked under that node's own
/// count, and nobody is banned.
#[test]
fn another_leaf_count_in_a_tail_doesnt_stall_derivation() {
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    let liar = lying_node(honest, Lie::OtherLeafCount);
    // The liar first: its tails are the ones fetched.
    let source = light(vec![liar, honest]);
    view.sync(&source).unwrap();
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    let tip = chain.height();
    let newest = tip - tip % vp;
    assert_eq!(
        source
            .derived_root(&chain.hash_at(newest).unwrap())
            .unwrap(),
        chain.stake_root_at(newest).unwrap()
    );
    // Asked once the node's lock is let go: the client may fetch headers
    // to answer, and the node can't serve them while this test holds its
    // chain (each such request waited out its 15 s and the node was
    // dropped: "no Keystead node gave usable headers").
    let tip_hash = chain.tip_hash();
    drop(chain);
    assert_eq!(source.tip().unwrap(), (tip, tip_hash));
    assert!(source.banned().is_empty());
}

/// header-v4 §4.1 (B6 review #8): a branch without the release's
/// checkpoint is never followed.
#[test]
fn a_branch_without_the_checkpoint_is_never_followed() {
    use keystead_consensus::params::AssumedCheckpoint;
    use keystead_consensus::stake_root::StakeRoot;
    let node = new_node();
    mine_to(&node, 30, LockHash([1; 32]));
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(AssumedCheckpoint {
            height: 20,
            hash: Hash256::sha256(b"not this chain's block"),
            root: StakeRoot::empty(),
            issued: Amount::ZERO,
        }),
        ..params().clone()
    }));
    let source = LightSource::new(
        HeaderChain::in_memory(with_checkpoint).unwrap(),
        vec![listen(&node)],
    );
    assert_eq!(source.tip().unwrap().0, 0);
}

/// Regtest's numbers with the staleness rule on (header-v4 §4.5): only the
/// network decides whether it applies, and a regtest client would be stale
/// after 5 minutes. The client's starting point (genesis) is older than
/// that, so its first sync is a return after time away.
fn staleness_on() -> &'static Params {
    Box::leak(Box::new(Params {
        network: Network::Testnet,
        ..params().clone()
    }))
}

/// Nodes on one chain, each listening on its own loopback address.
fn nodes_at(hosts: &[&str], blocks: usize) -> (Vec<Arc<Node>>, Vec<SocketAddr>) {
    let nodes: Vec<Arc<Node>> = hosts.iter().map(|_| new_node()).collect();
    for _ in 0..blocks {
        let mut block = template(&nodes[0], LockHash([1; 32])).unwrap();
        mine(&mut block.header, params()).unwrap();
        for node in &nodes {
            node.submit_block(&block, None).unwrap();
        }
    }
    let addrs = nodes
        .iter()
        .zip(hosts)
        .map(|(node, host)| node.listen(format!("{host}:0").parse().unwrap()).unwrap())
        .collect();
    (nodes, addrs)
}

/// header-v4 §4.5 "Staleness", end to end: back after time away, the client
/// follows the chain either way, but calls it stake-verified only if nodes
/// in 4 distinct network groups (/16) agree; otherwise only mining is
/// checked from there, for good (until a release covers it).
#[test]
fn a_stale_client_needs_four_network_groups_to_agree() {
    use keystead_light::source::ChainLabel;
    let p = staleness_on();
    assert!(unix_now() > p.genesis_time + keystead_light::branch::stale_after(p).unwrap());

    // One node: one group.
    let (nodes, addrs) = nodes_at(&["127.0.0.1"], 5);
    let source = LightSource::new(HeaderChain::in_memory(p).unwrap(), addrs);
    assert_eq!(source.tip().unwrap().0, 5);
    assert_eq!(
        source.chain_label().unwrap(),
        ChainLabel::ProofOfWorkOnly { from: 1 }
    );
    // Fresh blocks later don't undo it: those blocks were taken on work.
    mine_to(&nodes[0], 2, LockHash([1; 32]));
    // Announced to the client, which fetches them at its next call.
    wait_for("the new blocks", || source.tip().unwrap().0 == 7);
    assert_eq!(
        source.chain_label().unwrap(),
        ChainLabel::ProofOfWorkOnly { from: 1 }
    );

    // Four nodes, but two share a /16: three groups.
    let (_three, addrs) = nodes_at(&["127.0.0.1", "127.0.0.2", "127.1.0.1", "127.2.0.1"], 5);
    let source = LightSource::new(HeaderChain::in_memory(p).unwrap(), addrs);
    assert_eq!(source.tip().unwrap().0, 5);
    assert_eq!(
        source.chain_label().unwrap(),
        ChainLabel::ProofOfWorkOnly { from: 1 }
    );

    // Four groups agreeing: stake-verified.
    let (_four, addrs) = nodes_at(&["127.0.0.1", "127.1.0.1", "127.2.0.1", "127.3.0.1"], 5);
    let source = LightSource::new(HeaderChain::in_memory(p).unwrap(), addrs);
    assert_eq!(source.tip().unwrap().0, 5);
    assert_eq!(source.chain_label().unwrap(), ChainLabel::StakeVerified);
}

/// header-v4 §5 (§8 "a `StakeDiff` out of order, repeated in one block,
/// unnamed by its block's leaf, or over its page count gets the peer
/// banned"): each lie bans the node, and an honest node then settles the
/// periods it lied about.
#[test]
fn stake_diff_lies_get_the_node_banned() {
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    let tip = lock(&node.chain).height();
    for lie in [
        Lie::DiffOutOfOrder,
        Lie::DiffTwiceInBlock,
        Lie::DiffUnnamed,
        Lie::DiffEndless,
    ] {
        let liar = lying_node(honest, lie);
        // The liar alone, so it is the one asked.
        let source = light(vec![liar]);
        let _ = source.tip();
        assert_eq!(source.banned(), vec![liar], "{lie:?}");
        assert!(
            source.tip().map_or(true, |(height, _)| height < tip),
            "{lie:?}"
        );
        // An honest node settles it.
        source.set_addresses(vec![liar, honest]);
        wait_for("the honest node's stake diffs", || {
            source.tip().is_ok_and(|(height, _)| height == tip)
        });
        assert_eq!(source.banned(), vec![liar], "{lie:?}");
    }
}

/// A node serving a wrong finality-state value changes nothing (f7): the
/// light client derives the finality state itself (`finality.md` §14), so
/// even with only that node it follows the honest chain to its tip, with
/// nothing recorded against any period.
#[test]
fn a_wrong_finality_value_cant_stall_the_honest_chain() {
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    let tip = lock(&node.chain).height();
    let liar = lying_node(honest, Lie::WrongFfg);
    let source = light(vec![liar]);
    wait_for("the chain's tip, from the lying node alone", || {
        source.tip().is_ok_and(|(height, _)| height == tip)
    });
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    for height in (vp..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
    }
}

/// header-v4 §4.4, §8 ("a withheld `StakeDiff` entry leaves the branch
/// pending, never invalid"; "withheld votes are fetched elsewhere, not
/// treated as a failure"): a node that withholds proofs isn't banned, the
/// client waits at its checked tip, and another node settles it.
#[test]
fn withheld_proofs_leave_the_client_waiting_not_banning() {
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment(payee);
    let tip = lock(&node.chain).height();
    for lie in [Lie::DiffWithheld, Lie::NoVotes] {
        let liar = lying_node(honest, lie);
        let source = light(vec![liar]);
        let _ = source.tip();
        assert!(source.banned().is_empty(), "{lie:?}");
        let waiting = source.tip().map_or(0, |(height, _)| height);
        assert!(waiting < tip, "{lie:?}: followed {waiting} of {tip}");
        // Nothing was found wrong with the branch: it waits.
        let chain = lock(&node.chain);
        let vp = params().voter_period;
        for height in (vp..=tip).step_by(vp as usize) {
            let hash = chain.hash_at(height).unwrap();
            assert_eq!(
                source.derivation_failure(&hash).unwrap(),
                None,
                "{lie:?} {height}"
            );
        }
        drop(chain);
        source.set_addresses(vec![liar, honest]);
        wait_for("another node's proofs", || {
            source.tip().is_ok_and(|(height, _)| height == tip)
        });
        assert!(source.banned().is_empty(), "{lie:?}");
    }
}

/// B7 review: an approval given while the client keeps extending its own
/// chain isn't dropped by those ordinary follows; only the reorganisation
/// it approves uses it up.
#[test]
fn an_approval_outlives_ordinary_extensions() {
    let ours = new_node();
    mine_to(&ours, 30, LockHash([1; 32]));
    let theirs = new_node();
    {
        let chain = lock(&ours.chain);
        for height in 1..=10 {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.submit_block(&block, None).unwrap();
        }
    }
    mine_to(&theirs, 25, LockHash([2; 32]));
    let source = light(vec![listen(&ours)]);
    assert_eq!(source.tip().unwrap().0, 30);
    // Approved (say, from a full node's word) before this client sees it.
    let fork = lock(&ours.chain).hash_at(10).unwrap();
    let tip = lock(&theirs.chain).tip_hash();
    source.approve_fork(fork, tip);
    // Its own chain grows meanwhile, and it follows that.
    mine_to(&ours, 1, LockHash([1; 32]));
    wait_for("its own chain's new block", || {
        source.tip().is_ok_and(|(height, _)| height == 31)
    });
    // Then shown the approved branch: followed at once.
    source.set_addresses(vec![listen(&ours), listen(&theirs)]);
    assert_eq!(source.tip().unwrap(), (35, tip));
}

/// header-v4 §8: "a timed-out child carrying 3 committee rejects cancels
/// its parent on the light client too" (the timeout only lets a block carry
/// fewer than 3 votes; 3 rejects it carries still cancel).
#[test]
fn a_late_child_carrying_three_rejects_cancels_its_parent_on_the_light_client() {
    use keystead_light::votes::Outcome;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, n_height, n, txid) = cancelled_payment_timed(payee, true);
    let (child, late) = {
        let chain = lock(&node.chain);
        let child = chain.hash_at(n_height + 1).unwrap();
        let time = |hash: &Hash256| chain.block(hash).unwrap().unwrap().header.time;
        (child, time(&child) - time(&n))
    };
    assert!(late >= params().vote_timeout_secs);
    let source = light(vec![honest]);
    view.sync(&source).unwrap();
    assert_eq!(
        source.vote_outcome(&child).unwrap(),
        Some(Outcome::Rejected)
    );
    let entry = view
        .history(50)
        .unwrap()
        .into_iter()
        .find(|e| e.txid == txid)
        .unwrap();
    assert_eq!(entry.height, None);
    assert!(source.banned().is_empty());
}

/// header-v4 §4.5, §8 ("a branch forking within `light_max_reorg` but
/// reaching more than `stake_age − voter_period` past the fork needs the
/// user"), end to end.
#[test]
fn a_shallow_fork_reaching_too_far_past_it_waits_for_the_user() {
    use keystead_light::branch::NeedsApproval;
    use keystead_light::source::BranchStatus;
    let p = params();
    let reach = p.stake_age - p.voter_period;
    let ours = new_node();
    mine_to(&ours, 30, LockHash([1; 32]));
    // Shares 25 blocks: 5 deep, within light_max_reorg.
    let theirs = new_node();
    {
        let chain = lock(&ours.chain);
        for height in 1..=25 {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.submit_block(&block, None).unwrap();
        }
    }
    mine_to(&theirs, reach as usize + 2, LockHash([2; 32]));
    let source = light(vec![listen(&ours)]);
    assert_eq!(source.tip().unwrap().0, 30);
    source.set_addresses(vec![listen(&ours), listen(&theirs)]);
    assert_eq!(source.tip().unwrap().0, 30);
    let fork = lock(&ours.chain).hash_at(25).unwrap();
    let tip = lock(&theirs.chain).tip_hash();
    assert_eq!(
        source.branch_status(),
        BranchStatus::NeedsApproval {
            fork,
            fork_height: 25,
            tip,
            tip_height: 25 + reach + 2,
            reason: NeedsApproval::TooFarPastFork { past: reach + 2 },
        }
    );
    source.approve_fork(fork, tip);
    assert_eq!(source.tip().unwrap(), (25 + reach + 2, tip));
}

/// header-v4 §8: "a majority-hashrate, zero-stake branch forked mid-period
/// is refused or outweighed" (the revision 1 hole). With voting in force,
/// a miner without stake can only make blocks stamped past the vote
/// timeout, which add no work: its longer branch never outweighs the
/// voted one, and the client stays on it.
#[test]
fn a_longer_branch_without_stake_never_outweighs_the_voted_one() {
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment_timed(payee, true);
    let (ours, ours_tip) = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    let vp = params().voter_period;
    let fork = (ours - 2..ours).find(|h| h % vp != 0).unwrap();
    // Shares the voted chain up to mid-period, then mines alone, every
    // block late (it has no votes to carry).
    let theirs = new_node();
    {
        let chain = lock(&node.chain);
        for height in 1..=fork {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.submit_block(&block, None).unwrap();
        }
    }
    let mut time = {
        let chain = lock(&node.chain);
        let hash = chain.hash_at(fork).unwrap();
        chain.block(&hash).unwrap().unwrap().header.time
    };
    for _ in 0..12 {
        time += params().vote_timeout_secs;
        let mut block = template(&theirs, LockHash([2; 32])).unwrap();
        assert!(block.votes.is_empty());
        block.header.time = time;
        mine(&mut block.header, params()).unwrap();
        theirs.submit_block(&block, None).unwrap();
    }
    assert_eq!(lock(&theirs.chain).height(), fork + 12);
    assert!(fork + 12 > ours);

    let source = light(vec![honest, listen(&theirs)]);
    assert_eq!(source.tip().unwrap(), (ours, ours_tip));
    // Nothing heavier waits, and nobody lied.
    assert_eq!(
        source.branch_status(),
        keystead_light::source::BranchStatus::UpToDate
    );
    assert!(source.banned().is_empty());
}

/// Stakers offline: the chain goes on with blocks stamped past the vote
/// timeout, which add no work. A full node takes each as its new tip (it
/// extends the tip), so the light client follows them too, or a light
/// wallet would stop whenever the voters do.
#[test]
fn late_blocks_extending_the_followed_tip_are_followed() {
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, _staker, _n_height, _n, _txid) = cancelled_payment_timed(payee, true);
    let source = light(vec![honest]);
    let before = lock(&node.chain).height();
    assert_eq!(source.tip().unwrap().0, before);
    let mut time = {
        let chain = lock(&node.chain);
        chain.block(&chain.tip_hash()).unwrap().unwrap().header.time
    };
    for _ in 0..3 {
        time += params().vote_timeout_secs;
        let mut block = template(&node, LockHash([9; 32])).unwrap();
        assert!(block.votes.is_empty());
        block.header.time = time;
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
    let tip = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    assert_eq!(tip.0, before + 3, "the full node takes them");
    wait_for("the late blocks", || source.tip().is_ok_and(|t| t == tip));
}

/// Ten equal stakes; in the period starting at 280 only the first votes
/// (each block stamped the vote timeout after its parent, so one vote is
/// enough). ADR 0054 leaves 3 of the 9 silent ones out of the snapshot
/// fixed at 290; everyone votes from 290, so they return in the one fixed
/// at 300. Returns the node (stamped from genesis, a minute apart when on
/// time) and the root heights.
fn absence_world() -> (Arc<Node>, (TempDir, Wallet), RecoveryPhrase) {
    let node = new_node();
    let source = NodeSource(node.clone());
    let (dir, mut staker, phrase) = wallet();
    let clock = Cell::new(params().genesis_time + 60);
    mine_with(
        &node,
        Some(&clock),
        250,
        lock_of(&staker.receive_address().unwrap()),
    );
    staker.sync(&source).unwrap();
    for _ in 0..10 {
        let stake = staker.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        staker.send_staking(&stake, &source).unwrap();
    }
    mine_with(&node, Some(&clock), 1, LockHash([9; 32]));
    mine_with(&node, Some(&clock), 280 - 251, LockHash([9; 32]));
    let voter = lock(&node.chain).stakes().unwrap()[0];
    let vp = params().voter_period;
    while lock(&node.chain).height() < 280 + vp {
        let tip = lock(&node.chain).tip_hash();
        let vote = staker.sign_vote(&voter, &tip, true).unwrap().unwrap();
        assert_eq!(node.submit_vote(vote, None), Ok(true));
        clock.set(clock.get() - 60 + params().vote_timeout_secs);
        mine_with(&node, Some(&clock), 1, LockHash([9; 32]));
    }
    // Everyone drawn votes from here, on time.
    while lock(&node.chain).height() < 280 + 4 * vp {
        assert!(cast(&node, &staker, true) >= 3);
        mine_with(&node, Some(&clock), 1, LockHash([9; 32]));
    }
    {
        let chain = lock(&node.chain);
        let at = |h: u64| chain.stake_root_at(h).unwrap().unwrap();
        // 3 of the silent ones sit out of the snapshot fixed at 290, and
        // are back in the one fixed at 300.
        assert_eq!((at(290).count, at(290).rest_count), (7, 3));
        assert_eq!((at(300).count, at(300).rest_count), (10, 0));
    }
    (node, (dir, staker), phrase)
}

/// header-v4 §8: from genesis, a light wallet ends where a full-node wallet
/// does and derives every root the node computes, across stakes absent
/// and returning.
#[test]
fn absent_and_returning_stakes_are_derived_from_genesis() {
    let (node, (_staker_dir, mut staker), phrase) = absence_world();
    // The staker's own wallet, restored and synced in light mode, ends
    // where the full-node one does.
    let dir = tempfile::tempdir().unwrap();
    let mut view =
        Wallet::restore(dir.path(), Network::Regtest, &phrase, "password", FAST).unwrap();
    let source = light(vec![listen(&node)]);
    view.sync(&source).unwrap();
    staker.sync(&NodeSource(node.clone())).unwrap();
    assert_eq!(view.balance().unwrap(), staker.balance().unwrap());
    same_history(&view.history(500).unwrap(), &staker.history(500).unwrap());
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    let tip = chain.height();
    let mut compared = 0;
    for height in (vp..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
        if let Some(root) = source.derived_root(&hash).unwrap() {
            assert_eq!(Some(root), chain.stake_root_at(height).unwrap(), "{height}");
            compared += 1;
        }
    }
    assert!(compared >= 3);
    // Asked once the node's lock is let go: the client may fetch headers
    // to answer, and the node can't serve them while this test holds its
    // chain (each such request waited out its 15 s and the node was
    // dropped: "no Keystead node gave usable headers").
    let tip_hash = chain.tip_hash();
    drop(chain);
    assert_eq!(source.tip().unwrap(), (tip, tip_hash));
    assert!(source.banned().is_empty());
}

/// header-v4 §8: bootstrap from a checkpoint whose snapshot has stakes
/// sitting out (C = 290); they return the period after, as on the node.
#[test]
fn a_checkpoint_with_stakes_sitting_out_bootstraps_and_they_return() {
    use keystead_consensus::params::AssumedCheckpoint;
    let (node, _staker, _) = absence_world();
    let c = 290u64;
    let vp = params().voter_period;
    let checkpoint = {
        let chain = lock(&node.chain);
        AssumedCheckpoint {
            height: c,
            hash: chain.hash_at(c).unwrap(),
            root: chain.stake_root_at(c - vp).unwrap().unwrap(),
            issued: chain.block_issued(&chain.hash_at(c).unwrap()).unwrap(),
        }
    };
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(checkpoint),
        ..params().clone()
    }));
    let other =
        Node::new(Chain::open(Box::new(MemoryStore::default()), with_checkpoint).unwrap()).unwrap();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    let source = LightSource::new(
        HeaderChain::in_memory(with_checkpoint).unwrap(),
        vec![listen(&other)],
    );
    let chain = lock(&other.chain);
    let tip = chain.height();
    drop(chain);
    assert_eq!(source.tip().unwrap().0, tip);
    assert_eq!(source.started_from().unwrap(), Some(c));
    let chain = lock(&other.chain);
    // C's own state has 3 sitting out; the next period's has them back.
    let at_c = source.derived_root(&checkpoint.hash).unwrap().unwrap();
    assert_eq!((at_c.count, at_c.rest_count), (7, 3));
    let next = source
        .derived_root(&chain.hash_at(c + vp).unwrap())
        .unwrap();
    assert_eq!(next, chain.stake_root_at(c + vp).unwrap());
    assert_eq!(next.map(|r| (r.count, r.rest_count)), Some((10, 0)));
    for height in ((c + vp)..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
    }
    assert!(source.banned().is_empty());
}

/// multi-algo revision 3: a light client checks every header with the full
/// rules, each algorithm's proof included (§8.4, RandomX and KawPow too),
/// and follows a chain mined with all four.
#[test]
fn a_light_client_follows_a_chain_of_all_four_algorithms() {
    use keystead_consensus::multi::{mine as mine_algo, PowCache};
    use keystead_node::miner::build_template_for;
    let node = new_node();
    let mut engines = PowCache::default();
    for i in 0..12u8 {
        let algo = i % 4;
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let mut block =
                build_template_for(&chain, &mempool, LockHash([1; 32]), unix_now(), &[], algo)
                    .unwrap();
            let height = chain.height() + 1;
            let seed = block.header.extra;
            mine_algo(&mut block.header, height, &seed, &mut engines, params()).unwrap();
            block
        };
        node.submit_block(&block, None).unwrap();
    }
    let chain = lock(&node.chain);
    let tip = (chain.height(), chain.tip_hash());
    drop(chain);
    assert_eq!(tip.0, 12);
    let source = light(vec![listen(&node)]);
    assert_eq!(source.tip().unwrap(), tip);
    assert!(source.banned().is_empty());
}

/// A merged-mining proof with a coinbase of about 99 KB, as P2Pool-style
/// pools make: the most a `Headers` reply holds is then about 40 headers.
fn big_merged_proof(block: &keystead_consensus::Block) -> keystead_consensus::auxpow::AuxPow {
    use keystead_consensus::auxpow::{AuxPow, AUXPOW_CHAIN_ID, MERGED_MINING_MARKER};
    use keystead_consensus::pow::compact_to_target;
    let mut root = block.header.commitment().0;
    root.reverse();
    let mut script = MERGED_MINING_MARKER.to_vec();
    script.extend_from_slice(&root);
    script.extend_from_slice(&1u32.to_le_bytes());
    script.extend_from_slice(&0u32.to_le_bytes());
    script.resize(99_000, 0x51);
    let mut tx = 1u32.to_le_bytes().to_vec();
    tx.push(1);
    tx.extend_from_slice(&[0; 32]);
    tx.extend_from_slice(&u32::MAX.to_le_bytes());
    tx.push(0xfe);
    tx.extend_from_slice(&(script.len() as u32).to_le_bytes());
    tx.extend_from_slice(&script);
    tx.extend_from_slice(&u32::MAX.to_le_bytes());
    tx.push(0);
    tx.extend_from_slice(&0u32.to_le_bytes());
    let mut parent_header = [0u8; 80];
    parent_header[36..68].copy_from_slice(&Hash256::sha256d(&tx).0);
    let mut proof = AuxPow {
        parent_coinbase: tx,
        parent_hash: Hash256::ZERO,
        coinbase_branch: Vec::new(),
        coinbase_index: 0,
        chain_branch: Vec::new(),
        chain_index: 0,
        parent_header,
    };
    let target = compact_to_target(block.header.bits).unwrap();
    for nonce in 0u32.. {
        proof.parent_header[76..80].copy_from_slice(&nonce.to_le_bytes());
        if proof
            .check(
                &block.header.commitment(),
                AUXPOW_CHAIN_ID,
                block.header.algo,
                target,
            )
            .is_ok()
        {
            return proof;
        }
    }
    unreachable!()
}

/// A `Headers` reply that stopped at the 4,000,000-byte cap, not at 2,000
/// headers, is full: the client asks again from its last header and
/// reaches the tip in one sync (review M1).
#[test]
fn a_light_client_asks_again_after_a_reply_cut_short_by_its_byte_cap() {
    use keystead_node::miner::build_template_for;
    let node = new_node();
    for _ in 0..90 {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let mut block =
                build_template_for(&chain, &mempool, LockHash([1; 32]), unix_now(), &[], 0)
                    .unwrap();
            block.header.nonce = 0;
            block.pow_proof = PowProof::AuxPow(Box::new(big_merged_proof(&block)));
            block
        };
        node.submit_block(&block, None).unwrap();
    }
    let tip = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    // One reply can't hold them all.
    let genesis = params().genesis_block().id();
    let first = lock(&node.chain)
        .proven_headers_after(&[genesis], 2_000, keystead_wire::MAX_HEADERS_BYTES - 4)
        .unwrap();
    assert!(first.len() < 90, "{}", first.len());
    let source = light(vec![listen(&node)]);
    assert_eq!(source.tip().unwrap(), tip);
    assert!(source.banned().is_empty());
}

/// A node with 8 blocks over four kinds of proof: merged (AuxPoW) and
/// native, each on SHA-256d and Scrypt, the algorithms that merge.
fn merged_and_native_chain() -> Arc<Node> {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    use keystead_consensus::multi::{mine as mine_algo, PowCache};
    use keystead_consensus::pow::compact_to_target;
    use keystead_node::miner::build_template_for;
    let node = new_node();
    let mut engines = PowCache::default();
    for i in 0..8u8 {
        let algo = i % 2; // SHA-256d and Scrypt, the algorithms that merge
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let mut block =
                build_template_for(&chain, &mempool, LockHash([1; 32]), unix_now(), &[], algo)
                    .unwrap();
            let height = chain.height() + 1;
            if i % 4 < 2 {
                block.header.nonce = 0;
                let target = compact_to_target(block.header.bits).unwrap();
                let proof =
                    mine_auxpow(&block.header.commitment(), AUXPOW_CHAIN_ID, algo, target).unwrap();
                block.pow_proof = PowProof::AuxPow(Box::new(proof));
            } else {
                let seed = block.header.extra;
                mine_algo(&mut block.header, height, &seed, &mut engines, params()).unwrap();
            }
            block
        };
        node.submit_block(&block, None).unwrap();
    }
    node
}

/// Merged-mined headers arrive with their proofs, which the light client
/// checks (multi-algo §2): it follows an honest node's chain, and a node
/// that breaks a proof is caught and banned.
#[test]
fn a_light_client_checks_merged_mining_proofs() {
    let node = merged_and_native_chain();
    let tip = {
        let chain = lock(&node.chain);
        (chain.height(), chain.tip_hash())
    };
    assert_eq!(tip.0, 8);
    let honest = listen(&node);

    let liar = lying_node(honest, Lie::BrokenProof);
    let source = light(vec![liar]);
    // Its chain is never taken: the sync fails, or stops at genesis.
    assert_ne!(source.tip().ok(), Some(tip));
    assert_eq!(source.banned(), vec![liar]);

    let source = light(vec![honest]);
    assert_eq!(source.tip().unwrap(), tip);
    assert!(source.banned().is_empty());
}

/// ADR 0114: the light client's stored seed of every block is the full
/// node's, whatever proves its work: native and merged (AuxPoW), on
/// SHA-256d and on Scrypt. Under format 5 a seed is never the block's id,
/// and a merged block's id isn't even its header's commitment.
#[test]
fn the_light_clients_seeds_match_the_full_nodes_across_proof_kinds() {
    let node = merged_and_native_chain();
    let store_dir = tempfile::tempdir().unwrap();
    let store = store_dir.path().join("headers.db");
    let source = LightSource::new(
        HeaderChain::open(&store, params()).unwrap(),
        vec![listen(&node)],
    );
    let tip = lock(&node.chain).height();
    assert_eq!(source.tip().unwrap().0, tip);
    drop(source);
    let light_store = HeaderChain::open(&store, params()).unwrap();
    let chain = lock(&node.chain);
    let mut kinds = BTreeSet::new();
    for height in 1..=tip {
        let id = chain.hash_at(height).unwrap();
        let block = chain.block(&id).unwrap().unwrap();
        let merged = matches!(block.pow_proof, PowProof::AuxPow(_));
        kinds.insert((block.header.algo, merged));
        let seed = light_store.seed(&id).unwrap().expect("a stored seed");
        assert_eq!(seed, chain.seed_of(&id).unwrap(), "{height}");
        assert!(block.header.has_proof_bound_id(), "{height}");
        assert_ne!(seed.as_hash(), &id, "{height}");
        assert_eq!(block.id(), id);
        if merged {
            assert_ne!(block.header.commitment(), id, "{height}");
        }
    }
    assert_eq!(kinds.len(), 4, "{kinds:?}");
}

/// ADR 0114: as above, on the lanes that don't merge with AuxPoW: native
/// RandomX, native KawPow and Monero-merged RandomX. Each block's seed on
/// the light client is the full node's, a function of its work (the
/// RandomX and KawPow outputs the client works out itself), never its id.
#[test]
fn the_light_clients_seeds_match_the_full_nodes_on_randomx_kawpow_and_monero() {
    use keystead_consensus::monero::{mine_monero, unique_id};
    use keystead_consensus::multi::{mine as mine_algo, PowCache, PowEngines, KAWPOW, RANDOMX};
    use keystead_consensus::pow::compact_to_target;
    use keystead_node::work::template_for;
    let node = new_node();
    let mut engines = PowCache::default();
    // (algo, merged with Monero)
    let plan = [
        (RANDOMX, false),
        (KAWPOW, false),
        (RANDOMX, true),
        (RANDOMX, false),
        (KAWPOW, false),
        (RANDOMX, true),
    ];
    for (algo, merged) in plan {
        let mut block = template_for(&node, LockHash([1; 32]), algo).unwrap();
        let height = lock(&node.chain).height() + 1;
        if merged {
            // Under the native seed, so one RandomX cache serves.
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
        } else {
            let seed = block.header.extra;
            mine_algo(&mut block.header, height, &seed, &mut engines, params()).unwrap();
        }
        node.submit_block(&block, None).unwrap();
        assert_eq!(lock(&node.chain).tip_hash(), block.id());
    }
    drop(engines);
    let store_dir = tempfile::tempdir().unwrap();
    let store = store_dir.path().join("headers.db");
    let source = LightSource::new(
        HeaderChain::open(&store, params()).unwrap(),
        vec![listen(&node)],
    );
    let tip = lock(&node.chain).height();
    assert_eq!(source.tip().unwrap().0, tip);
    assert!(source.banned().is_empty());
    drop(source);
    let light_store = HeaderChain::open(&store, params()).unwrap();
    let chain = lock(&node.chain);
    let mut kinds = BTreeSet::new();
    for height in 1..=tip {
        let id = chain.hash_at(height).unwrap();
        let block = chain.block(&id).unwrap().unwrap();
        let merged = matches!(block.pow_proof, PowProof::Monero(_));
        kinds.insert((block.header.algo, merged));
        assert!(block.header.has_proof_bound_id(), "{height}");
        let seed = light_store.seed(&id).unwrap().expect("a stored seed");
        assert_eq!(seed, chain.seed_of(&id).unwrap(), "{height}");
        assert_ne!(seed.as_hash(), &id, "{height}");
        assert_ne!(seed.as_hash(), &block.header.commitment(), "{height}");
    }
    assert_eq!(kinds.len(), 3, "{kinds:?}");
}

/// ADR 0114 (review M2), "a light batch mixing RandomX blocks and their
/// children's votes": native RandomX blocks under voting, each followed by
/// a child carrying its committee's votes, all reach a fresh light client
/// in one batch of headers. A RandomX block's seed exists only once the
/// batch's deferred RandomX check has run, and the client judges each
/// child's votes with it: every one approves, as on the node.
#[test]
fn a_light_batch_judges_votes_on_randomx_blocks_by_their_seeds() {
    use keystead_consensus::multi::{mine as mine_algo, PowCache, RANDOMX};
    use keystead_light::votes::Outcome;
    use keystead_node::work::template_for;
    let (_dir, mut view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, (_staker_dir, staker), _n_height, _n, _txid) = cancelled_payment(payee);
    let mut engines = PowCache::default();
    let mut randomx = Vec::new();
    for _ in 0..3 {
        cast(&node, &staker, true);
        let mut block = template_for(&node, LockHash([9; 32]), RANDOMX).unwrap();
        let height = lock(&node.chain).height() + 1;
        let seed = block.header.extra;
        mine_algo(&mut block.header, height, &seed, &mut engines, params()).unwrap();
        node.submit_block(&block, None).unwrap();
        assert_eq!(lock(&node.chain).tip_hash(), block.id());
        randomx.push((height, block.id()));
        // Its child, natively mined, carries its committee's votes.
        mine_voting(&node, &staker, 1);
    }
    mine_voting(&node, &staker, 2);
    let tip = lock(&node.chain).height();
    // Few enough headers for one reply, so one batch holds them all.
    assert!(tip < 2_000);

    let store_dir = tempfile::tempdir().unwrap();
    let store = store_dir.path().join("headers.db");
    let source = LightSource::new(HeaderChain::open(&store, params()).unwrap(), vec![honest]);
    view.sync(&source).unwrap();
    assert_eq!(source.tip().unwrap().0, tip);
    assert!(source.banned().is_empty());
    let chain = lock(&node.chain);
    for &(height, _) in &randomx {
        let child = chain.hash_at(height + 1).unwrap();
        assert!(!chain.block(&child).unwrap().unwrap().votes.is_empty());
        assert_eq!(
            source.vote_outcome(&child).unwrap(),
            Some(Outcome::Approved),
            "{height}"
        );
    }
    drop(chain);
    drop(source);
    let light_store = HeaderChain::open(&store, params()).unwrap();
    let chain = lock(&node.chain);
    for (height, id) in randomx {
        let seed = light_store.seed(&id).unwrap().expect("a stored seed");
        assert_eq!(seed, chain.seed_of(&id).unwrap(), "{height}");
        assert_ne!(seed.as_hash(), &id, "{height}");
    }
}

// ---- forging-node harness (header-v4 §8, pre-testnet gate) ---------------

/// header-v4 §8 ("a spend hidden from the client is caught: the block's
/// stake-change leaf names it"): a node that leaves a stake's spend out of
/// its stake diffs can't make the client keep the stake. The block's proven
/// leaf names the spend, so the client derives nothing past it from that
/// node: it waits at the block before the period the spend changes, bans no
/// one (withholding isn't a provable lie, §4.4 "missing versus wrong"),
/// records no failure and raises no upgrade warning; an honest node then
/// settles it, every root equal to the node's, the stake gone.
#[test]
fn a_spend_hidden_from_the_client_is_caught() {
    use keystead_light::source::BranchStatus;
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (node, honest, (_staker_dir, mut staker), _n_height, _n, _txid) = cancelled_payment(payee);
    staker.sync(&NodeSource(node.clone())).unwrap();
    let leaving = lock(&node.chain).stakes().unwrap()[0];
    let unstake = staker.prepare_unstake(&leaving.outpoint).unwrap();
    let unstake_txid = unstake.tx().txid();
    staker
        .send_staking(&unstake, &NodeSource(node.clone()))
        .unwrap();
    // The spend goes into the next block.
    let spent_at = lock(&node.chain).height() + 1;
    mine_voting(&node, &staker, 25);
    let vp = params().voter_period;
    // The first period whose root it changes: the next start strictly after
    // its block (a start's snapshot is taken before its own transactions).
    let first_after = (spent_at / vp + 1) * vp;
    let tip = lock(&node.chain).height();
    let spent_block = {
        let chain = lock(&node.chain);
        let hash = chain.hash_at(spent_at).unwrap();
        let block = chain.block(&hash).unwrap().unwrap();
        assert!(block.txs.iter().any(|tx| tx.txid() == unstake_txid));
        hash
    };

    let liar = lying_node(honest, Lie::HideSpend);
    let source = light(vec![liar]);
    let _ = source.tip();
    // The leaf the client holds for that block names the spend.
    let tail = source.proven_tail(&spent_block).unwrap().unwrap();
    assert!(tail.tail.changes.spent.contains(&leaving.outpoint));
    // It waits at the block before the period the spend changes.
    assert_eq!(source.tip().unwrap().0, first_after - 1);
    assert_eq!(
        source.branch_status(),
        BranchStatus::HeavierPending { height: tip }
    );
    {
        let chain = lock(&node.chain);
        for height in (first_after..=tip).step_by(vp as usize) {
            let hash = chain.hash_at(height).unwrap();
            assert_eq!(source.derived_root(&hash).unwrap(), None, "{height}");
            assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
        }
    }
    assert!(source.banned().is_empty());
    assert_eq!(source.upgrade_warning(), None);

    // An honest node settles it (a fresh client, so no retry back-off is
    // pending from the waiting one).
    let source = light(vec![liar, honest]);
    wait_for("the honest node's stake diffs", || {
        source.tip().is_ok_and(|(height, _)| height == tip)
    });
    let chain = lock(&node.chain);
    for height in (first_after..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        if let Some(root) = source.derived_root(&hash).unwrap() {
            assert_eq!(Some(root), chain.stake_root_at(height).unwrap(), "{height}");
        }
    }
    let newest = tip - tip % vp;
    let root = source
        .derived_root(&chain.hash_at(newest).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(root.count + root.rest_count, 2, "the spent stake is gone");
    assert!(source.banned().is_empty());
}

/// header-v4 §8 ("a forged root (stakes that don't exist) can't be
/// derived: the branch stays pending, and the client keeps following the
/// checked one"): a forging node shares the chain up to a period's last
/// block, then mines a heavier branch whose headers commit to a stake root
/// the stakes don't give (an arbitrary hash: for a client that derives the
/// root and compares hashes, any root but the true one is the same case),
/// with real votes. A real node would refuse it. The client derives the
/// true root, finds it differs, keeps the branch pending (a mismatch isn't
/// provably a lie, §4.4: so no ban, and the upgrade warning), and stays on
/// the checked chain.
#[test]
fn a_forged_root_on_a_second_branch_is_never_followed() {
    use keystead_light::source::BranchStatus;
    let (_dir, view, _) = wallet();
    let payee = lock_of(&view.receive_address().unwrap());
    let (ours, honest, (_staker_dir, staker), _n_height, _n, _txid) = cancelled_payment(payee);
    let vp = params().voter_period;
    // Ours: on to two blocks past the next period start.
    let start = (lock(&ours.chain).height() / vp + 1) * vp;
    let ours_tip = start + 2;
    let ours_height = lock(&ours.chain).height();
    mine_voting(&ours, &staker, (ours_tip - ours_height) as usize);

    // Theirs: the same chain up to the block before that period start.
    let theirs = new_node();
    {
        let chain = lock(&ours.chain);
        for height in 1..start {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            theirs.submit_block(&block, None).unwrap();
        }
    }
    // From the period start, a root of stakes that don't exist; four more
    // blocks than ours, voted by the same (real) stakes.
    let forged = Hash256::sha256(b"stakes that don't exist");
    lock(&theirs.chain).forge_stake_root(Some(forged));
    mine_voting(&theirs, &staker, (ours_tip - start + 1 + 4) as usize);
    let theirs_tip = lock(&theirs.chain).height();
    assert_eq!(theirs_tip, ours_tip + 4);
    let forged_start = lock(&theirs.chain).hash_at(start).unwrap();
    assert_eq!(
        lock(&theirs.chain)
            .entry(&forged_start)
            .unwrap()
            .header
            .stake_root,
        forged
    );

    let source = light(vec![honest]);
    wait_for("the client to follow ours", || {
        source.tip().is_ok_and(|(height, _)| height == ours_tip)
    });
    let theirs_addr = listen(&theirs);
    source.set_addresses(vec![honest, theirs_addr]);
    let _ = source.tip();
    let (height, tip) = source.tip().unwrap();
    assert_eq!(
        (height, tip),
        (ours_tip, lock(&ours.chain).tip_hash()),
        "the forged branch was followed"
    );
    assert_eq!(
        source.branch_status(),
        BranchStatus::HeavierPending { height: theirs_tip }
    );
    // Derived, and found to differ: the true root isn't the forged one.
    assert_eq!(source.derived_root(&forged_start).unwrap(), None);
    let failure = source.derivation_failure(&forged_start).unwrap();
    assert!(
        failure.as_deref().is_some_and(|f| f.contains("differs")),
        "{failure:?}"
    );
    assert_eq!(source.upgrade_warning(), Some(start));
    assert!(source.banned().is_empty());
}

/// Mines `count` blocks on `node`, each carrying the approving votes of
/// every staker in `stakers` that is due.
fn mine_voted_by(node: &Node, stakers: &[&Wallet], count: usize) {
    for _ in 0..count {
        for staker in stakers {
            cast(node, staker, true);
        }
        mine_to(node, 1, LockHash([9; 32]));
    }
}

/// Mines `count` blocks on `node` carried by `staker`'s votes alone: each
/// stamped three vote steps after its parent, so every rank is admissible
/// among 7 stakes (5 committee seats plus one backup per step) and the
/// staker's own stakes, wherever they rank, give the 3 votes required.
/// Under the cap's escape, so each block keeps its work.
fn mine_privately(node: &Node, staker: &Wallet, count: usize) {
    let gap = 3 * params().vote_step_secs;
    assert!(gap < params().cap_escape_secs);
    for _ in 0..count {
        let (tip, tip_time, voters) = {
            let chain = lock(&node.chain);
            let tip = chain.tip_hash();
            let tip_time = chain.entry(&tip).unwrap().header.time;
            (tip, tip_time, chain.voters_for(&tip).unwrap())
        };
        let mut signed = 0;
        for stake in voters.stakes() {
            if let Some(vote) = staker.sign_vote(stake, &tip, true).unwrap() {
                assert_eq!(node.submit_vote(vote, None), Ok(true));
                signed += 1;
            }
        }
        assert!(signed >= 3, "the staker holds too few stakes");
        // Fetched before the chain lock is taken (it takes that lock).
        let votes = node.votes_for_tip();
        let mut block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            keystead_node::miner::build_template(
                &chain,
                &mempool,
                LockHash([8; 32]),
                tip_time + gap,
                &votes,
            )
            .unwrap()
        };
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    }
}

/// A public chain voted by two stakers (4 stakes and 3), up to a period
/// start (the fork); a private branch of `length` blocks from there carried
/// by the minority's votes alone; the public chain 2 blocks on; and a full
/// node shown both. Returns (public, private, full, fork height).
fn minority_branch(length: usize) -> (Arc<Node>, Arc<Node>, Arc<Node>, u64) {
    let public = new_node();
    let source_of = |node: &Arc<Node>| NodeSource(node.clone());
    let (_major_dir, mut major, _) = wallet();
    let (_minor_dir, mut minor, _) = wallet();
    // Funds: 130 blocks to the majority, then three payments of 11 KSTD
    // to the minority (a coin for each of its stakes).
    mine_to(&public, 130, lock_of(&major.receive_address().unwrap()));
    major.sync(&source_of(&public)).unwrap();
    for _ in 0..3 {
        let pay = major
            .prepare_send(
                &minor.receive_address().unwrap(),
                Amount::from_units(11 * COIN),
            )
            .unwrap();
        major.send(pay, &source_of(&public)).unwrap();
    }
    mine_to(&public, 1, LockHash([9; 32]));
    major.sync(&source_of(&public)).unwrap();
    minor.sync(&source_of(&public)).unwrap();
    // Stakes: 4 for the majority, 3 for the minority.
    for (staker, count) in [(&mut major, 4), (&mut minor, 3)] {
        for _ in 0..count {
            let stake = staker.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
            staker.send_staking(&stake, &source_of(&public)).unwrap();
        }
    }
    mine_to(&public, 1, LockHash([9; 32]));
    // Old enough to vote, then voting in force for a while: up to a period
    // start, the fork point.
    let vp = params().voter_period;
    let to = (lock(&public.chain).height() + params().stake_age + 2 * vp) / vp * vp;
    let height = lock(&public.chain).height();
    mine_voted_by(&public, &[&major, &minor], (to - height) as usize);
    let fork = lock(&public.chain).height();
    assert_eq!(fork % vp, 0);

    let private = new_node();
    {
        let chain = lock(&public.chain);
        for height in 1..=fork {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            private.submit_block(&block, None).unwrap();
        }
    }
    mine_privately(&private, &minor, length);
    mine_voted_by(&public, &[&major, &minor], 2);

    // A full node shown both.
    let full = new_node();
    for node in [&public, &private] {
        let chain = lock(&node.chain);
        for height in 1..=chain.height() {
            let block = chain
                .block(&chain.hash_at(height).unwrap())
                .unwrap()
                .unwrap();
            let _ = full.submit_block(&block, None);
        }
    }
    (public, private, full, fork)
}

/// The client's roots at every period start from `from` to `to` on the
/// full node's chain equal the full node's; how many it holds.
fn roots_match_full_node(source: &LightSource, full: &Node, from: u64, to: u64) -> usize {
    let chain = lock(&full.chain);
    let mut compared = 0;
    for height in (from..=to).step_by(params().voter_period as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
        if let Some(root) = source.derived_root(&hash).unwrap() {
            assert_eq!(Some(root), chain.stake_root_at(height).unwrap(), "{height}");
            compared += 1;
        }
    }
    compared
}

/// header-v4 §8 ("a minority staker's private branch longer than a period
/// is judged as a full node judges it, up to §4.4's limit"): a staker with
/// 3 of 7 stakes mines a private branch carried by its own votes alone,
/// longer than a voter period and heavier than the public chain. A full
/// node shown both takes it. The client doesn't follow it on its own (it
/// reaches more than `stake_age − voter_period` past the fork, §4.4's
/// limit); once the user approves, it follows it to the same tip and
/// derives the full node's root at the branch's own period start (where
/// the majority's silent stakes count as absent), and bans no one.
#[test]
fn a_minority_stakers_private_branch_is_judged_as_a_full_node_judges_it() {
    use keystead_light::branch::NeedsApproval;
    use keystead_light::source::BranchStatus;
    let (public, private, full, fork) = minority_branch(12);
    let vp = params().voter_period;
    let private_tip = (fork + 12, lock(&private.chain).tip_hash());
    let public_tip = (fork + 2, lock(&public.chain).tip_hash());
    {
        let chain = lock(&full.chain);
        assert_eq!((chain.height(), chain.tip_hash()), private_tip);
    }

    let source = light(vec![listen(&public)]);
    wait_for("the client to follow the public chain", || {
        source.tip().is_ok_and(|tip| tip == public_tip)
    });
    source.set_addresses(vec![listen(&public), listen(&private)]);
    let _ = source.tip();
    assert_eq!(
        source.tip().unwrap(),
        public_tip,
        "followed without the user"
    );
    let fork_hash = lock(&public.chain).hash_at(fork).unwrap();
    assert_eq!(
        source.branch_status(),
        BranchStatus::NeedsApproval {
            fork: fork_hash,
            fork_height: fork,
            tip: private_tip.1,
            tip_height: private_tip.0,
            reason: NeedsApproval::TooFarPastFork { past: 12 },
        }
    );
    // Approved: followed to the full node's tip, with the full node's roots.
    source.approve_fork(fork_hash, private_tip.1);
    assert_eq!(source.tip().unwrap(), private_tip);
    assert_eq!(
        roots_match_full_node(&source, &full, fork, private_tip.0),
        2
    );
    // The branch's own period start, explicitly (not the shared fork's).
    let start = lock(&full.chain).hash_at(fork + vp).unwrap();
    assert_eq!(
        source.derived_root(&start).unwrap(),
        lock(&full.chain).stake_root_at(fork + vp).unwrap()
    );
    assert!(source.banned().is_empty());
}

/// header-v4 §8, the same up to the limit: a private branch reaching
/// exactly `stake_age − voter_period` past the fork is followed without
/// the user, to the full node's tip and roots.
#[test]
fn a_minority_stakers_branch_within_the_limit_is_followed_as_a_full_node_does() {
    use keystead_light::source::BranchStatus;
    let limit = (params().stake_age - params().voter_period) as usize;
    let (public, private, full, fork) = minority_branch(limit);
    let private_tip = (fork + limit as u64, lock(&private.chain).tip_hash());
    {
        let chain = lock(&full.chain);
        assert_eq!((chain.height(), chain.tip_hash()), private_tip);
    }
    let source = light(vec![listen(&public)]);
    wait_for("the client to follow the public chain", || {
        source.tip().is_ok_and(|(height, _)| height == fork + 2)
    });
    source.set_addresses(vec![listen(&public), listen(&private)]);
    wait_for("the client to take the branch", || {
        source.tip().is_ok_and(|tip| tip == private_tip)
    });
    assert_eq!(source.branch_status(), BranchStatus::UpToDate);
    assert!(roots_match_full_node(&source, &full, fork, private_tip.0) >= 2);
    assert!(source.banned().is_empty());
}

/// f7 (`finality.md` §14): four wallets stake on a node, sign their
/// finality duties and the node's templates carry the votes until
/// checkpoints are final; then a block's evidence burns one staker. A light
/// client deriving from genesis follows to the tip, every period's root
/// rebuilt from the finality state it derived itself (attestations and
/// evidence checked), with the same final checkpoint and burn as the node.
#[test]
fn a_light_client_derives_finality_and_follows_a_burn() {
    use keystead_common::Encode;
    use keystead_consensus::ffg::{Attestation, Evidence, IndexedVote, VoteData};
    use keystead_consensus::filter::filter_root;
    use keystead_wallet_core::HdRoot;
    let node = new_node();
    let addr = listen(&node);
    let source_node = NodeSource(node.clone());
    let mut stakers: Vec<(TempDir, Wallet, RecoveryPhrase)> = (0..4).map(|_| wallet()).collect();
    for (_, w, _) in &stakers {
        mine_to(&node, 25, lock_of(&w.receive_address().unwrap()));
    }
    mine_to(&node, 101, LockHash([9; 32]));
    for (_, w, _) in stakers.iter_mut() {
        w.sync(&source_node).unwrap();
        let stake = w.prepare_stake(Amount::from_units(10 * COIN)).unwrap();
        w.send_staking(&stake, &source_node).unwrap();
    }
    mine_to(&node, 1, LockHash([9; 32]));
    let keys: Vec<_> = stakers
        .iter()
        .map(|(_, _, phrase)| HdRoot::new(phrase, Network::Regtest).finality_key(0))
        .collect();
    // A block with every vote due, mined from the node's own template.
    let step = |stakers: &[(TempDir, Wallet, RecoveryPhrase)], evidence: Vec<Evidence>| {
        for (_, w, _) in stakers {
            cast(&node, w, true);
        }
        // The third staker never signs finality: once finality has run
        // two epochs past its first missed vote, its block votes go unpaid
        // (`finality.md` §7), which the client must derive exactly too.
        for key in keys
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 2)
            .map(|(_, k)| k)
        {
            let Some(duty) = node.finality_duty(&key.public_key()).unwrap() else {
                continue;
            };
            let sig = key.sign(&params().ffg_root("vote", &duty.data.to_bytes()));
            let single = Attestation {
                committee: duty.committee,
                data: duty.data,
                bits: keystead_node::attest::bits_for(duty.size, &[duty.position]),
                sig,
            };
            let _ = node.submit_attestation(single, None);
        }
        let mut block = template(&node, LockHash([9; 32])).unwrap();
        if !evidence.is_empty() {
            block.evidence = evidence;
            block.header.merkle_root = block.compute_merkle_root();
            let parent_filter = lock(&node.chain).tip_filter_root();
            block.header.filter_root = filter_root(&block, &parent_filter);
        }
        mine(&mut block.header, params()).unwrap();
        node.submit_block(&block, None).unwrap();
    };
    let l = params().ffg.checkpoint_interval;
    while lock(&node.chain).finality_state().unwrap().finalized.epoch < 3 {
        assert!(lock(&node.chain).height() < 600, "never finalised");
        step(&stakers, Vec::new());
    }
    // A double vote by the fourth staker's key, carried in a block.
    let burned = &keys[3];
    let target = lock(&node.chain).height() / l - 1;
    let vote = |hash: u8| {
        let data = VoteData {
            slot_height: target * l + 2,
            source_epoch: 0,
            source_hash: Hash256::ZERO,
            target_epoch: target,
            target_hash: Hash256([hash; 32]),
        };
        IndexedVote {
            keys: vec![burned.public_key()],
            data,
            sig: burned.sign(&params().ffg_root("vote", &data.to_bytes())),
        }
    };
    step(
        &stakers,
        vec![Evidence {
            first: vote(1),
            second: vote(2),
            pops: Vec::new(),
        }],
    );
    let node_state = lock(&node.chain).finality_state().unwrap();
    assert!(node_state.banned.contains(&burned.public_key()));
    assert_eq!(node_state.burned, 10 * COIN);
    // Two more periods past the burn.
    for _ in 0..(2 * params().voter_period) {
        step(&stakers, Vec::new());
    }

    // The rule did withhold some pay: blocks carrying the third staker's
    // vote with nothing paid to its reward lock.
    {
        let chain = lock(&node.chain);
        let voters = chain.voters_for(&chain.tip_hash()).unwrap();
        let third = voters
            .stakes()
            .iter()
            .find(|s| s.ffg_key == keys[2].public_key())
            .copied()
            .unwrap();
        let unpaid = (1..=chain.height())
            .filter(|&h| {
                let block = chain.block(&chain.hash_at(h).unwrap()).unwrap().unwrap();
                block.votes.iter().any(|v| v.stake == third.outpoint)
                    && !block.txs[0]
                        .outputs
                        .iter()
                        .any(|o| o.lock == third.reward_lock)
            })
            .count();
        assert!(unpaid > 0, "no vote was ever unpaid");
    }
    let source = light(vec![addr]);
    let tip = lock(&node.chain).height();
    wait_for("the light client to reach the tip", || {
        source.tip().is_ok_and(|(height, _)| height == tip)
    });
    let chain = lock(&node.chain);
    let vp = params().voter_period;
    for height in (vp..=tip).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(source.derivation_failure(&hash).unwrap(), None, "{height}");
    }
    // What the client itself derived, at the newest period start: final
    // checkpoints, the burn, and the burned key's stake gone.
    let newest = chain.hash_at(tip - tip % vp).unwrap();
    let derived = source.derived_finality(&newest).unwrap().unwrap();
    assert!(derived.finalized.epoch >= 3, "{:?}", derived.finalized);
    assert!(derived.banned.contains(&burned.public_key()));
    // What the wallet's "Final" label reads: the checkpoint its own state
    // finalised.
    assert_eq!(
        source.final_height().unwrap(),
        derived.finalized.epoch * params().ffg.checkpoint_interval
    );
    assert_eq!(derived.burned, 10 * COIN);
    let root = source.derived_root(&newest).unwrap().unwrap();
    assert_eq!(root.count + root.rest_count, 3, "the burned stake is out");
    drop(chain);
    // The burned staker's wallet, synced through the light client, reads
    // the proven evidence and shows its stake burned (§12).
    let burned_wallet = &mut stakers[3].1;
    burned_wallet.sync(&source).unwrap();
    let balance = burned_wallet.balance().unwrap();
    assert_eq!(balance.staked, Amount::ZERO);
    assert_eq!(balance.burned.units(), 10 * COIN);
    // The source's own list of burned keys, from its derived state (f7
    // review M3): what a wallet reads for blocks it has no tail for.
    let tip_hash = source.tip().unwrap().1;
    let listed = source.burned_keys(&tip_hash).unwrap().unwrap();
    assert_eq!(listed, vec![burned.public_key()]);

    // From an assumed checkpoint before the burn (pre-testnet gate, f7
    // review H1): the `StakeSet` pages carry the checkpoint's finality
    // state, rebuilt to the root's field, so the client applies the
    // evidence itself and derives every period on, burn included, as the
    // node does. A node serving a wrong finality state is caught in the
    // lie, and the honest one is used.
    use keystead_consensus::params::AssumedCheckpoint;
    let burn_height = {
        let chain = lock(&node.chain);
        (1..=chain.height())
            .find(|&h| {
                !chain
                    .block(&chain.hash_at(h).unwrap())
                    .unwrap()
                    .unwrap()
                    .evidence
                    .is_empty()
            })
            .unwrap()
    };
    let before = burn_height - burn_height % vp;
    let c = before - vp;
    let checkpoint = {
        let chain = lock(&node.chain);
        AssumedCheckpoint {
            height: c,
            hash: chain.hash_at(c).unwrap(),
            root: chain.stake_root_at(c - vp).unwrap().unwrap(),
            issued: chain.block_issued(&chain.hash_at(c).unwrap()).unwrap(),
        }
    };
    let with_checkpoint: &'static Params = Box::leak(Box::new(Params {
        assumed_checkpoint: Some(checkpoint),
        ..params().clone()
    }));
    let other =
        Node::new(Chain::open(Box::new(MemoryStore::default()), with_checkpoint).unwrap()).unwrap();
    {
        let ours = lock(&node.chain);
        let mut theirs = lock(&other.chain);
        for height in 1..=ours.height() {
            let block = ours.block(&ours.hash_at(height).unwrap()).unwrap().unwrap();
            theirs.accept_block(&block, unix_now()).unwrap();
        }
    }
    let honest = listen(&other);
    for lie in [Lie::WrongFfgState, Lie::WrongSetIndex] {
        let liar = lying_node(honest, lie);
        let fooled = LightSource::new(HeaderChain::in_memory(with_checkpoint).unwrap(), vec![liar]);
        wait_for("the lie to be caught", || {
            let _ = fooled.tip();
            let _ = fooled.sync_stakes();
            fooled.banned().contains(&liar)
        });
        assert_eq!(fooled.started_from().unwrap(), None);
    }
    let from_checkpoint = LightSource::new(
        HeaderChain::in_memory(with_checkpoint).unwrap(),
        vec![honest],
    );
    let after_hash = lock(&node.chain).hash_at(before + vp).unwrap();
    wait_for("the period after the burn to derive", || {
        let _ = from_checkpoint.tip();
        let _ = from_checkpoint.sync_stakes();
        from_checkpoint
            .derived_root(&after_hash)
            .is_ok_and(|r| r.is_some())
    });
    assert_eq!(from_checkpoint.started_from().unwrap(), Some(c));
    let chain = lock(&node.chain);
    for height in (c..=before + vp).step_by(vp as usize) {
        let hash = chain.hash_at(height).unwrap();
        assert_eq!(
            from_checkpoint.derived_root(&hash).unwrap(),
            chain.stake_root_at(height).unwrap(),
            "{height}"
        );
        assert_eq!(
            from_checkpoint.derivation_failure(&hash).unwrap(),
            None,
            "{height}"
        );
    }
    // ADR 0114 (second review L3): started in epoch e, the client checked
    // attestations that target e − 1, whose shuffle is seeded by the
    // checkpoint block of e − 2, below its start, and derived what the
    // node did (the roots above carry the finality state).
    let e = c / l;
    let earlier: usize = (c..=before + vp)
        .filter(|h| h / l == e)
        .map(|h| {
            let block = chain.block(&chain.hash_at(h).unwrap()).unwrap().unwrap();
            block
                .attestations
                .iter()
                .filter(|a| a.data.target_epoch + 1 == e)
                .count()
        })
        .sum();
    assert!(earlier > 0, "no attestation in epoch {e} targets {}", e - 1);
    let derived = from_checkpoint
        .derived_finality(&after_hash)
        .unwrap()
        .unwrap();
    assert!(derived.banned.contains(&burned.public_key()));
    assert_eq!(derived.burned, 10 * COIN);
    assert_eq!(
        from_checkpoint.burned_keys(&after_hash).unwrap(),
        Some(vec![burned.public_key()])
    );
}

/// ADR 0126, review M1: a header chain without the launch beacon in block 1
/// (mined before the beacon was published: a pre-mine) is never followed
/// by a light client, however much work it has. The client fetches block 1
/// and checks it as a full node does. Regtest's rules with a beacon at
/// quicknet round 1000; the attacker mines on the same genesis without it.
#[test]
fn a_light_wallet_never_follows_a_chain_without_the_launch_beacon() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
    let beaconed: &'static Params = Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }));
    let honest =
        Node::new(Chain::open(Box::new(MemoryStore::default()), beaconed).unwrap()).unwrap();
    lock(&honest.chain)
        .set_launch_beacon(&hex::decode(ROUND_1000).unwrap())
        .unwrap();
    mine_to(&honest, 5, LockHash([1; 32]));
    // More work, no beacon in its block 1.
    let attacker = new_node();
    mine_to(&attacker, 9, LockHash([2; 32]));
    let (honest_addr, attacker_addr) = (listen(&honest), listen(&attacker));

    // Only the attacker: nothing past genesis is followed.
    let alone = LightSource::new(
        HeaderChain::in_memory(beaconed).unwrap(),
        vec![attacker_addr],
    );
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        alone.tip().unwrap().0,
        0,
        "a pre-mined chain is never followed"
    );

    // Both: the honest chain, with less work, is the one followed.
    let source = LightSource::new(
        HeaderChain::in_memory(beaconed).unwrap(),
        vec![attacker_addr, honest_addr],
    );
    wait_for("the honest chain", || {
        source.tip().ok() == Some((5, lock(&honest.chain).tip_hash()))
    });
    thread::sleep(Duration::from_secs(3));
    assert_eq!(source.tip().unwrap(), (5, lock(&honest.chain).tip_hash()));
}

/// ADR 0126, review M-A: a server that serves a heavier pre-mined header
/// chain but never its block 1 can't keep a light wallet from the honest
/// chain: block 1 is asked for without penalty, held out of the most-work
/// header when nobody sends it, and the lighter honest chain is followed.
#[test]
fn a_server_withholding_its_block_one_doesnt_stall_a_light_wallet() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
    let beaconed: &'static Params = Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }));
    let honest =
        Node::new(Chain::open(Box::new(MemoryStore::default()), beaconed).unwrap()).unwrap();
    lock(&honest.chain)
        .set_launch_beacon(&hex::decode(ROUND_1000).unwrap())
        .unwrap();
    mine_to(&honest, 5, LockHash([1; 32]));
    let attacker = new_node();
    mine_to(&attacker, 9, LockHash([2; 32]));
    let withholding = lying_node(listen(&attacker), Lie::NoBlocks);
    let source = LightSource::new(
        HeaderChain::in_memory(beaconed).unwrap(),
        vec![withholding, listen(&honest)],
    );
    wait_for("the honest chain", || {
        source.tip().ok() == Some((5, lock(&honest.chain).tip_hash()))
    });
    thread::sleep(Duration::from_secs(3));
    assert_eq!(source.tip().unwrap(), (5, lock(&honest.chain).tip_hash()));
}

/// ADR 0126, review M-B: more heavier withheld tips than the client has
/// candidate slots (nine pre-mined chains, each behind a server that never
/// sends a block) can't keep it from the honest chain: held branches take
/// no slot, and every connected node's own tip is always considered.
#[test]
fn many_withheld_heavier_tips_dont_stall_a_light_wallet() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
    let beaconed: &'static Params = Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }));
    let honest =
        Node::new(Chain::open(Box::new(MemoryStore::default()), beaconed).unwrap()).unwrap();
    lock(&honest.chain)
        .set_launch_beacon(&hex::decode(ROUND_1000).unwrap())
        .unwrap();
    mine_to(&honest, 5, LockHash([1; 32]));
    let mut servers = Vec::new();
    let mut attackers = Vec::new();
    for n in 0..9u8 {
        let attacker = new_node();
        mine_to(&attacker, 9 + usize::from(n), LockHash([20 + n; 32]));
        servers.push(lying_node(listen(&attacker), Lie::NoBlocks));
        attackers.push(attacker);
    }
    servers.push(listen(&honest));
    let source = LightSource::new(HeaderChain::in_memory(beaconed).unwrap(), servers);
    wait_for("the honest chain", || {
        source.tip().ok() == Some((5, lock(&honest.chain).tip_hash()))
    });
    thread::sleep(Duration::from_secs(3));
    assert_eq!(source.tip().unwrap(), (5, lock(&honest.chain).tip_hash()));
}

/// ADR 0126, review M-C: an honest block 1 held while its node was briefly
/// out (here: withholding blocks for its first seconds) is asked for again
/// as soon as the node is back, however many other held block 1s the
/// attackers' heavier branches add: the nodes' own tips come first.
#[test]
fn an_honest_block_one_held_during_an_outage_is_followed_once_its_node_is_back() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";
    let beaconed: &'static Params = Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }));
    let honest =
        Node::new(Chain::open(Box::new(MemoryStore::default()), beaconed).unwrap()).unwrap();
    lock(&honest.chain)
        .set_launch_beacon(&hex::decode(ROUND_1000).unwrap())
        .unwrap();
    mine_to(&honest, 5, LockHash([1; 32]));
    let mut servers = Vec::new();
    let mut attackers = Vec::new();
    for n in 0..9u8 {
        let attacker = new_node();
        mine_to(&attacker, 9 + usize::from(n), LockHash([40 + n; 32]));
        servers.push(lying_node(listen(&attacker), Lie::NoBlocks));
        attackers.push(attacker);
    }
    servers.push(lying_node(listen(&honest), Lie::NoBlocksAtFirst));
    let source = LightSource::new(HeaderChain::in_memory(beaconed).unwrap(), servers);
    let deadline = Instant::now() + Duration::from_secs(90);
    while source.tip().ok() != Some((5, lock(&honest.chain).tip_hash())) {
        assert!(
            Instant::now() < deadline,
            "the honest chain was never followed"
        );
        thread::sleep(Duration::from_millis(200));
    }
}
