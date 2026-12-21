//! Multi-node regtest tests over real TCP on localhost: initial sync, block
//! and transaction relay, network-wide reorgs, and the RPC interface.

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::block::PowProof;
use keystead_consensus::filter::{chain_filter_hash, BlockFilter};
use keystead_consensus::LockHash;
use keystead_node::node::{lock, Node};
use keystead_node::rpc;
use keystead_wallet_core::address_for;
use serde_json::{json, Value};

fn localhost() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn new_node() -> Arc<Node> {
    Node::new(new_chain()).unwrap()
}

/// Polls until `condition` holds, failing the test after ten seconds.
fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn mine_on(node: &Node, count: usize, finder: LockHash) {
    for _ in 0..count {
        let block = {
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            next_block(&chain, &mempool, finder)
        };
        node.submit_block(&block, None).unwrap();
    }
}

fn tip(node: &Node) -> keystead_common::Hash256 {
    lock(&node.chain).tip_hash()
}

/// A bare P2P connection that speaks like a light client: the encrypted
/// handshake (ADR 0040), versions, then requests (ADR 0034).
struct LightPeer {
    reader: keystead_transport::SecureReader<TcpStream>,
    writer: keystead_transport::SecureWriter<TcpStream>,
    magic: [u8; 4],
    /// The node's identity, as the connection proved it.
    node_key: [u8; 32],
    /// The connection's handshake hash, known to both ends only.
    handshake_hash: [u8; 32],
}

impl LightPeer {
    fn connect(addr: SocketAddr, magic: [u8; 4]) -> Self {
        Self::try_connect(addr, magic).expect("let in")
    }

    /// As [`Self::connect`], but `None` when the node closes the connection
    /// instead of finishing the handshake (no room, ADR 0048).
    fn try_connect(addr: SocketAddr, magic: [u8; 4]) -> Option<Self> {
        Self::try_connect_over(TcpStream::connect(addr).unwrap(), magic)
    }

    /// As [`Self::try_connect`], over a socket already connected.
    fn try_connect_over(stream: TcpStream, magic: [u8; 4]) -> Option<Self> {
        use keystead_node::message::{Message, PROTOCOL_VERSION};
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
        // Closed before the handshake: refused (a ban, or no room).
        .ok()?;
        let mut peer = LightPeer {
            reader: session.reader,
            writer: session.writer,
            magic,
            node_key: session.remote,
            handshake_hash: session.handshake_hash,
        };
        peer.send(&Message::Version {
            protocol: PROTOCOL_VERSION,
            height: 0,
            nonce: 0x1157,
            client: true,
            chat: false,
        });
        assert!(matches!(peer.read(), Message::Version { .. }));
        match Message::read_from(&mut peer.reader, magic) {
            Ok(Message::Verack) => {}
            Ok(other) => panic!("expected verack, got {other:?}"),
            Err(_) => return None,
        }
        peer.send(&Message::Verack);
        Some(peer)
    }

    fn send(&mut self, msg: &keystead_node::message::Message) {
        msg.write_to(&mut self.writer, self.magic).unwrap();
    }

    fn read(&mut self) -> keystead_node::message::Message {
        keystead_node::message::Message::read_from(&mut self.reader, self.magic).unwrap()
    }

    /// The next message `pick` accepts, skipping the node's own chatter
    /// (it asks every peer for blocks, and announces new ones).
    fn expect<T>(
        &mut self,
        mut pick: impl FnMut(keystead_node::message::Message) -> Option<T>,
    ) -> T {
        loop {
            if let Some(found) = pick(self.read()) {
                return found;
            }
        }
    }
}

#[test]
fn a_node_serves_light_wallets_what_they_can_check() {
    use keystead_consensus::block::tail_matches_header;
    use keystead_node::message::{Message, MAX_FILTERS};

    let node = new_node();
    let finder = key(1);
    mine_on(&node, 102, lock_of(&finder));
    let addr = node.listen(localhost()).unwrap();
    let mut peer = LightPeer::connect(addr, node.params.magic);
    // The node proved the identity it keeps (ADR 0040).
    assert_eq!(peer.node_key, node.public_key());
    let (genesis, tip_hash, height) = {
        let chain = lock(&node.chain);
        (chain.hash_at(0).unwrap(), chain.tip_hash(), chain.height())
    };

    // Headers after genesis: every one links to the one before, and the
    // last is the tip.
    peer.send(&Message::GetHeaders(vec![genesis]));
    let proven = peer.expect(|m| match m {
        Message::Headers(h) => Some(h),
        _ => None,
    });
    // Mined natively: every proof is the native tag (multi-algo §2).
    assert!(proven.iter().all(|h| h.proof == PowProof::Native));
    let ids: Vec<_> = proven.iter().map(|h| h.id()).collect();
    let headers: Vec<_> = proven.into_iter().map(|h| h.header).collect();
    assert_eq!(headers.len() as u64, height);
    assert_eq!(headers[0].prev_hash, genesis);
    for (pair, parent) in headers.windows(2).zip(&ids) {
        assert_eq!(pair[1].prev_hash, *parent);
    }
    assert_eq!(*ids.last().unwrap(), tip_hash);
    // From the tip there is nothing more, and it says so.
    peer.send(&Message::GetHeaders(vec![tip_hash]));
    assert!(peer
        .expect(|m| match m {
            Message::Headers(h) => Some(h),
            _ => None,
        })
        .is_empty());

    // Filters: each for the block named, and chained into its header's
    // filter_root exactly as the wallet checks it.
    peer.send(&Message::GetFilters {
        start: 1,
        count: u32::MAX,
    });
    let (start, filters) = peer.expect(|m| match m {
        Message::Filters { start, filters } => Some((start, filters)),
        _ => None,
    });
    assert_eq!(start, 1);
    assert_eq!(filters.len() as u64, height.min(MAX_FILTERS as u64));
    let mut parent_root = lock(&node.chain)
        .entry(&genesis)
        .unwrap()
        .header
        .filter_root;
    for ((entry, header), id) in filters.iter().zip(&headers).zip(&ids) {
        assert_eq!(entry.block, *id);
        assert_eq!(
            chain_filter_hash(&entry.filter.hash(), &parent_root),
            header.filter_root
        );
        parent_root = header.filter_root;
    }
    // Past the tip: an empty answer, not silence.
    peer.send(&Message::GetFilters {
        start: height + 1,
        count: 10,
    });
    assert!(peer
        .expect(|m| match m {
            Message::Filters { filters, .. } => Some(filters),
            _ => None,
        })
        .is_empty());

    // Votes, proven against the header (none on regtest without stakes).
    peer.send(&Message::GetVotes(tip_hash));
    let (votes, tail, cancelled) = peer.expect(|m| match m {
        Message::Votes {
            block,
            votes,
            tail,
            parent_cancelled,
        } if block == tip_hash => Some((votes, tail, parent_cancelled)),
        _ => None,
    });
    let tip_header = *headers.last().unwrap();
    assert!(tail_matches_header(&tip_header, &votes, &tail));
    assert!(!cancelled);
    // An unknown block gets no answer: the ping sent after it comes back
    // first.
    peer.send(&Message::GetVotes(Hash256::sha256(b"no such block")));
    peer.send(&Message::Ping(77));
    peer.expect(|m| match m {
        Message::Votes { .. } => panic!("answered for an unknown block"),
        Message::Pong(77) => Some(()),
        _ => None,
    });

    // Stake pages (header-v4 §5). No stakes on this chain: a period's
    // window has no stake transactions, and its root is the empty one,
    // served as one empty page.
    let period_start = lock(&node.chain).hash_at(100).unwrap();
    peer.send(&Message::GetStakeDiff {
        period_start,
        page: 0,
    });
    let (last, entries) = peer.expect(|m| match m {
        Message::StakeDiff {
            period_start: p,
            page: 0,
            last,
            entries,
            ..
        } if p == period_start => Some((last, entries)),
        _ => None,
    });
    assert!(last && entries.is_empty());
    let root = headers[99].stake_root;
    peer.send(&Message::GetStakeSet { root, page: 0 });
    let (last, drawn, rest) = peer.expect(|m| match m {
        Message::StakeSet {
            root: r,
            page: 0,
            last,
            drawn,
            rest,
            ..
        } if r == root => Some((last, drawn, rest)),
        _ => None,
    });
    assert!(last && drawn.is_empty() && rest.is_empty());
    // Its index (ADR 0082) proves itself against the root.
    peer.send(&Message::GetStakeSetIndex { root });
    let index = peer.expect(|m| match m {
        Message::StakeSetIndex {
            root: r,
            index: Some(index),
        } if r == root => Some(index),
        _ => None,
    });
    assert_eq!(index.preimage.hash(), root);
    // A page past the last, a block that doesn't open a period, and an
    // unknown root get no answer.
    peer.send(&Message::GetStakeDiff {
        period_start,
        page: 1,
    });
    peer.send(&Message::GetStakeDiff {
        period_start: tip_hash,
        page: 0,
    });
    peer.send(&Message::GetStakeSet {
        root: Hash256::sha256(b"no such root"),
        page: 0,
    });
    peer.send(&Message::GetStakeSetIndex {
        root: Hash256::sha256(b"no such root"),
    });
    peer.send(&Message::Ping(78));
    peer.expect(|m| match m {
        Message::StakeDiff { .. } | Message::StakeSet { .. } | Message::StakeSetIndex { .. } => {
            panic!("answered a request with nothing behind it")
        }
        Message::Pong(78) => Some(()),
        _ => None,
    });

    // Filters from the largest possible height: an empty answer, no
    // overflow, and the connection carries on.
    peer.send(&Message::GetFilters {
        start: u64::MAX,
        count: 500,
    });
    assert!(peer
        .expect(|m| match m {
            Message::Filters { filters, .. } => Some(filters),
            _ => None,
        })
        .is_empty());

    // A block the node holds but not on its active chain: no answer.
    let side = mine_blocks(&mut new_chain(), 1, lock_of(&key(3))).remove(0);
    node.submit_block(&side, None).unwrap();
    assert!(!lock(&node.chain).is_active(&side.id()));
    peer.send(&Message::GetVotes(side.id()));
    peer.send(&Message::Ping(78));
    peer.expect(|m| match m {
        Message::Votes { .. } => panic!("answered for a side-chain block"),
        Message::Pong(78) => Some(()),
        _ => None,
    });

    // The waiting queue: IDs, highest fee rate first, then the
    // transactions themselves.
    let pay = |height: u64, fee: u64| {
        let chain = lock(&node.chain);
        let block = chain
            .block(&chain.hash_at(height).unwrap())
            .unwrap()
            .unwrap();
        spend(
            &chain,
            finder_coin(&block),
            &condition(&finder),
            &[&finder],
            lock_of(&key(2)),
            fee,
        )
    };
    let tx = pay(1, 10_000);
    let txid = node.submit_tx(tx.clone(), None).unwrap();
    let richer = node.submit_tx(pay(2, 50_000), None).unwrap();
    peer.send(&Message::GetMempool);
    let ids = peer.expect(|m| match m {
        Message::MempoolTxids(ids) => Some(ids),
        _ => None,
    });
    assert_eq!(ids, vec![richer, txid]);
    peer.send(&Message::GetTxs(vec![Hash256::sha256(b"unknown"), txid]));
    let got = peer.expect(|m| match m {
        Message::Tx(t) => Some(*t),
        _ => None,
    });
    assert_eq!(got, tx);

    // A request over its cap is malformed: the node hangs up.
    let mut payload = Vec::new();
    keystead_common::codec::write_vec(&mut payload, &vec![Hash256::ZERO; 65]);
    let mut frame = node.params.magic.to_vec();
    frame.push(11);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&Hash256::sha256d(&payload).0[..4]);
    frame.extend_from_slice(&payload);
    peer.writer.write_all(&frame).unwrap();
    let closed = loop {
        match Message::read_from(&mut peer.reader, peer.magic) {
            Ok(_) => continue,
            Err(_) => break true,
        }
    };
    assert!(closed);
    // The node itself is unharmed.
    assert_eq!(lock(&node.chain).height(), height);
}

/// The chat relay over P2P (ADR 0038): a sender who knows a mailbox's
/// address posts; its owner fetches and acknowledges with proofs signed for
/// this relay and connection; a node that doesn't relay says so; a peer
/// fetching too much is told to wait.
#[test]
fn a_relay_node_holds_chat_envelopes_until_their_owner_reads_them() {
    use ed25519_dalek::{Signer, SigningKey};
    use keystead_node::message::Message;
    use keystead_relay::{Relay, RelayConfig};
    use keystead_wire::relay::{
        envelope_hash, mailbox_address, proof_message, relay_id, MailboxProof, PostResult,
        RelayTerms, MAX_FETCH_MAILBOXES,
    };
    use keystead_wire::stamp;

    let post = |peer: &mut LightPeer, id: [u8; 32], envelope: &[u8], nonce: u64| {
        peer.send(&Message::RelayPost {
            relay_id: id,
            envelope: envelope.to_vec(),
            nonce,
        });
        peer.expect(|m| match m {
            Message::RelayPosted {
                relay_id,
                envelope_hash: hash,
                result,
            } => {
                assert_eq!((relay_id, hash), (id, envelope_hash(envelope)));
                Some(result)
            }
            _ => None,
        })
    };
    let fetch = |peer: &mut LightPeer, proofs: Vec<MailboxProof>, after: u64| {
        peer.send(&Message::RelayFetch { proofs, after });
        peer.expect(|m| match m {
            Message::RelayItems { items, more } => Some((items, more)),
            _ => None,
        })
    };
    let terms = |peer: &mut LightPeer| {
        peer.send(&Message::GetRelayTerms);
        peer.expect(|m| match m {
            Message::RelayTerms(terms) => Some(terms),
            _ => None,
        })
    };
    let prove = |key: &SigningKey, terms: &RelayTerms| {
        let public = key.verifying_key().to_bytes();
        MailboxProof {
            public,
            signature: key
                .sign(&proof_message(&terms.salt, &terms.challenge, &public))
                .to_bytes(),
        }
    };
    let key = SigningKey::from_bytes(&[7; 32]);
    let address = mailbox_address(&key.verifying_key().to_bytes());
    let envelope = b"sealed: nobody here can read this, not even the relay".as_slice();

    // A node that doesn't relay.
    let plain = new_node();
    let addr = plain.listen(localhost()).unwrap();
    let mut peer = LightPeer::connect(addr, plain.params.magic);
    assert_eq!(terms(&mut peer), None);
    assert_eq!(post(&mut peer, [1; 32], envelope, 0), PostResult::NotRelay);
    let unused = MailboxProof {
        public: [1; 32],
        signature: [2; 64],
    };
    assert_eq!(fetch(&mut peer, vec![unused], 0), (vec![], false));
    plain.request_shutdown();

    // A relay.
    let dir = tempfile::tempdir().unwrap();
    let node = new_node();
    let relay = Relay::open(
        &dir.path().join("relay.db"),
        RelayConfig {
            stamp_bits: 10,
            ..RelayConfig::default()
        },
        keystead_node::node::unix_now(),
    )
    .unwrap();
    assert!(node.enable_relay(relay));
    let again = Relay::open(
        &dir.path().join("other.db"),
        RelayConfig::default(),
        keystead_node::node::unix_now(),
    )
    .unwrap();
    assert!(!node.enable_relay(again), "a node has one relay");
    let addr = node.listen(localhost()).unwrap();
    let mut sender = LightPeer::connect(addr, node.params.magic);
    let mut owner = LightPeer::connect(addr, node.params.magic);
    let to_sender = terms(&mut sender).expect("a relay");
    let to_owner = terms(&mut owner).expect("a relay");
    assert_eq!(to_sender.salt, to_owner.salt);
    assert_ne!(
        to_sender.challenge, to_owner.challenge,
        "one per connection"
    );
    // What proofs sign is the connection's own handshake hash (ADR 0040).
    assert_eq!(to_sender.challenge, sender.handshake_hash);
    assert_eq!(to_owner.challenge, owner.handshake_hash);
    assert_eq!(to_sender.stamp_bits, 10);
    assert_eq!(to_sender.max_envelope, 21 * 1024);
    assert_eq!(to_sender.retention_secs, 30 * 24 * 60 * 60);

    // The sender works out the ID from the address and the relay's salt.
    // Unstamped: refused. Stamped: stored, once.
    let id = relay_id(&to_sender.salt, &address);
    let bad = (0u64..)
        .find(|n| !stamp::check(&id, envelope, *n, 10))
        .unwrap();
    assert_eq!(post(&mut sender, id, envelope, bad), PostResult::BadStamp);
    let nonce = stamp::make(&id, envelope, 10).unwrap();
    assert_eq!(post(&mut sender, id, envelope, nonce), PostResult::Stored);
    assert_eq!(
        post(&mut sender, id, envelope, nonce),
        PostResult::AlreadyHeld
    );

    // The owner reads it with a proof for their own connection; that same
    // proof, replayed on the sender's connection, reads nothing.
    let proof = prove(&key, &to_owner);
    assert_eq!(fetch(&mut sender, vec![proof], 0), (vec![], false));
    let (items, more) = fetch(&mut owner, vec![proof], 0);
    assert!(!more);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].envelope, envelope);
    assert_eq!(items[0].relay_id, id);
    // After the cursor, nothing.
    assert_eq!(fetch(&mut owner, vec![proof], items[0].seq).0, vec![]);

    // A replayed proof can't delete it either; the owner's can (no reply;
    // the node reads messages in order, so the next fetch sees it): gone,
    // and not stored again if reposted.
    sender.send(&Message::RelayAck {
        proof,
        hashes: vec![envelope_hash(envelope)],
    });
    assert_eq!(fetch(&mut owner, vec![proof], 0).0.len(), 1);
    owner.send(&Message::RelayAck {
        proof,
        hashes: vec![envelope_hash(envelope)],
    });
    assert_eq!(fetch(&mut owner, vec![proof], 0), (vec![], false));
    assert_eq!(
        post(&mut sender, id, envelope, nonce),
        PostResult::AlreadyHeld
    );
    let usage = node.relay().unwrap().usage();
    assert_eq!((usage.rows, usage.bytes), (1, 0));

    // A peer fetching 64 mailboxes again and again runs out of budget
    // (about 1 MiB each, 256 MiB a minute) and is told "nothing yet, more
    // to come" instead of being served. From an address of its own: the
    // budget is its address group's (pentest F-14), so it runs out for
    // every connection from there.
    let mut greedy =
        LightPeer::try_connect_over(tcp_from_str("127.0.0.9", addr), node.params.magic).unwrap();
    let mine = terms(&mut greedy).expect("a relay");
    let proofs: Vec<MailboxProof> = (0..MAX_FETCH_MAILBOXES as u8)
        .map(|n| prove(&SigningKey::from_bytes(&[n; 32]), &mine))
        .collect();
    let mut told_to_wait = false;
    for _ in 0..300 {
        if fetch(&mut greedy, proofs.clone(), 0) == (vec![], true) {
            told_to_wait = true;
            break;
        }
    }
    assert!(told_to_wait);
    // Others are still served.
    assert_eq!(fetch(&mut owner, vec![proof], 0), (vec![], false));
    node.request_shutdown();
}

#[test]
fn nodes_sync_relay_and_reorg() {
    let (a, b) = (new_node(), new_node());
    let miner = key(1);

    // A has history before B ever connects.
    mine_on(&a, 120, lock_of(&miner));
    let a_addr = a.listen(localhost()).unwrap();
    b.connect(a_addr).unwrap();
    wait_for("initial sync", || tip(&b) == tip(&a));
    assert_eq!(lock(&b.chain).height(), 120);
    assert_eq!(a.peers().len(), 1);
    assert!(a.peers()[0].inbound);
    assert!(!b.peers()[0].inbound);

    // A new block on A reaches B, and one on B reaches A.
    mine_on(&a, 1, lock_of(&miner));
    wait_for("block relay A->B", || tip(&b) == tip(&a));
    mine_on(&b, 1, lock_of(&miner));
    wait_for("block relay B->A", || tip(&a) == tip(&b));
    assert_eq!(lock(&a.chain).height(), 122);

    // A transaction submitted to B shows up in A's mempool, then confirms.
    let tx = {
        let chain = lock(&b.chain);
        let first = chain.block(&chain.hash_at(1).unwrap()).unwrap().unwrap();
        spend(
            &chain,
            finder_coin(&first),
            &condition(&miner),
            &[&miner],
            lock_of(&key(2)),
            50_000,
        )
    };
    let txid = b.submit_tx(tx, None).unwrap();
    wait_for("transaction relay", || lock(&a.mempool).contains(&txid));
    mine_on(&a, 1, lock_of(&miner));
    wait_for("confirmation to reach B", || {
        tip(&b) == tip(&a) && lock(&b.mempool).is_empty()
    });
    assert_eq!(
        balance(&lock(&b.chain), &lock_of(&key(2))),
        FINDER_SHARE - 50_000
    );

    // C mined a longer chain in isolation. Once it connects, everyone
    // abandons the shorter chain.
    let c = new_node();
    mine_on(&c, 130, lock_of(&key(3)));
    c.connect(a_addr).unwrap();
    wait_for("network-wide reorg", || {
        tip(&a) == tip(&c) && tip(&b) == tip(&c)
    });
    for node in [&a, &b, &c] {
        let chain = lock(&node.chain);
        assert_eq!(chain.height(), 130);
        assert_eq!(utxo_total(&chain), chain.totals().minted);
    }
    assert_eq!(
        lock(&a.chain).utxos().unwrap(),
        lock(&c.chain).utxos().unwrap()
    );

    for node in [&a, &b, &c] {
        node.request_shutdown();
    }
}

#[test]
fn nodes_on_different_networks_do_not_talk() {
    use keystead_consensus::Network;
    use keystead_node::chain::Chain;
    use keystead_node::store::MemoryStore;

    let regtest = new_node();
    let testnet = Node::new(
        Chain::open(Box::new(MemoryStore::default()), Network::Testnet.params()).unwrap(),
    )
    .unwrap();
    let addr = regtest.listen(localhost()).unwrap();
    testnet.connect(addr).unwrap();
    // The magic bytes differ, so the handshake fails on both sides.
    thread::sleep(Duration::from_millis(500));
    assert!(regtest.peers().is_empty());
    assert!(testnet.peers().is_empty());
    regtest.request_shutdown();
    testnet.request_shutdown();
}

fn call(addr: SocketAddr, token: &str, method: &str, params: Value) -> (u16, Value) {
    let body = json!({"method": method, "params": params}).to_string();
    let result = ureq::post(&format!("http://{addr}/"))
        .set("Authorization", &format!("Bearer {token}"))
        .send_string(&body);
    let (status, text) = match result {
        Ok(r) => (r.status(), r.into_string().unwrap()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap()),
        Err(e) => panic!("transport error: {e}"),
    };
    (status, serde_json::from_str(&text).unwrap())
}

/// Sends raw bytes to the RPC server and returns its whole answer.
fn raw(addr: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.write_all(request).unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    answer
}

#[test]
fn rpc_refuses_hostile_requests_without_hanging_or_reading_them() {
    let node = new_node();
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let auth = "Authorization: Bearer secret-token\r\n";

    // No token, a body claimed to be 1 GB that never comes: refused at once,
    // without reading or reserving any of it.
    let started = Instant::now();
    let answer = raw(
        addr,
        b"POST / HTTP/1.1\r\nContent-Length: 1000000000\r\n\r\n",
    );
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(2));
    // With the token, still refused before reading: over the limit.
    let answer = raw(
        addr,
        format!(
            "POST / HTTP/1.1\r\n{auth}Content-Length: {}\r\n\r\n",
            rpc::MAX_BODY + 1
        )
        .as_bytes(),
    );
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    // Chunked bodies, a missing length, other methods, endless headers,
    // and doubled headers are all refused.
    let chunked = raw(
        addr,
        format!("POST / HTTP/1.1\r\n{auth}Transfer-Encoding: chunked\r\n\r\n").as_bytes(),
    );
    assert!(chunked.starts_with("HTTP/1.1 400"), "{chunked}");
    let no_length = raw(addr, format!("POST / HTTP/1.1\r\n{auth}\r\n").as_bytes());
    assert!(no_length.starts_with("HTTP/1.1 411"), "{no_length}");
    let get = raw(addr, b"GET / HTTP/1.1\r\n\r\n");
    assert!(get.starts_with("HTTP/1.1 405"), "{get}");
    let endless = raw(
        addr,
        format!("POST / HTTP/1.1\r\nX: {}\r\n", "a".repeat(20_000)).as_bytes(),
    );
    assert!(endless.starts_with("HTTP/1.1 431"), "{endless}");
    let doubled = raw(
        addr,
        format!("POST / HTTP/1.1\r\n{auth}{auth}Content-Length: 2\r\n\r\n{{}}").as_bytes(),
    );
    assert!(doubled.starts_with("HTTP/1.1 400"), "{doubled}");

    // A client stuck half-way through its body does not hold up anyone
    // else: a normal call still answers promptly.
    let mut stuck = TcpStream::connect(addr).unwrap();
    stuck
        .write_all(
            format!("POST / HTTP/1.1\r\n{auth}Content-Length: 100\r\n\r\n{{\"meth").as_bytes(),
        )
        .unwrap();
    let started = Instant::now();
    let (status, reply) = call(addr, "secret-token", "getblockcount", json!([]));
    assert_eq!((status, reply["result"].clone()), (200, json!(0)));
    assert!(started.elapsed() < Duration::from_secs(2));

    drop(stuck);
    let ok_call = || {
        raw(
            addr,
            format!("POST / HTTP/1.1\r\n{auth}Content-Length: 2\r\n\r\n{{}}").as_bytes(),
        )
    };

    // Connections that never show the token have their own budget: 16 of
    // them do not lock out a real caller...
    let idle: Vec<TcpStream> = (0..rpc::MAX_CONNECTIONS)
        .map(|_| {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(b"POST / HTTP/1.1\r\n").unwrap();
            s
        })
        .collect();
    thread::sleep(Duration::from_millis(100));
    assert!(
        ok_call().starts_with("HTTP/1.1 400"),
        "a real caller was locked out"
    );
    drop(idle);
    // ...and past that budget, extras without the token are told to come
    // back, not queued, while a caller whose head carries the token still
    // gets in, to a place kept for it (pentest F-2: silent local
    // connections refused real callers); the head deadline (1 s) frees the
    // budget soon after.
    let no_token = || raw(addr, b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
    let crowd: Vec<TcpStream> = (0..rpc::MAX_PENDING)
        .map(|_| TcpStream::connect(addr).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(100));
    let refused = no_token();
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    for _ in 0..rpc::RESERVED_PENDING + 2 {
        let served = ok_call();
        assert!(served.starts_with("HTTP/1.1 400"), "{served}");
    }
    wait_for("the head deadline to free the budget", || {
        no_token().starts_with("HTTP/1.1 401")
    });
    drop(crowd);

    // Callers with the token are capped too: 16 stuck mid-body fill the
    // served budget, and the next is told to come back.
    let held: Vec<TcpStream> = (0..rpc::MAX_CONNECTIONS)
        .map(|_| {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(
                format!("POST / HTTP/1.1\r\n{auth}Content-Length: 100\r\n\r\n{{").as_bytes(),
            )
            .unwrap();
            s
        })
        .collect();
    thread::sleep(Duration::from_millis(200));
    assert!(ok_call().starts_with("HTTP/1.1 503"));
    drop(held);
    wait_for("the served budget to free up", || {
        ok_call().starts_with("HTTP/1.1 400")
    });

    // A wrong token followed by a body: the caller still reads the answer
    // (no "connection reset" from closing on unread data).
    let mut late = TcpStream::connect(addr).unwrap();
    late.write_all(
        b"POST / HTTP/1.1\r\nAuthorization: Bearer nope\r\nContent-Length: 30000\r\n\r\n",
    )
    .unwrap();
    thread::sleep(Duration::from_millis(50));
    let _ = late.write_all(&[b'x'; 30_000]);
    let mut answer = String::new();
    let _ = late.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");

    // A head trickled byte by byte is cut off at the deadline.
    let started = Instant::now();
    let mut trickle = TcpStream::connect(addr).unwrap();
    let mut answer = String::new();
    // One byte every 50 ms, stopping once past the 1-second deadline.
    for byte in b"POST / HTTP/1.1\r\nX: aaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
        if started.elapsed() > Duration::from_millis(1_200) || trickle.write_all(&[*byte]).is_err()
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = trickle.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(3));

    // HTTP/1.0 works, and so does "Expect: 100-continue" (curl).
    let old = raw(
        addr,
        format!("POST / HTTP/1.0\r\n{auth}Content-Length: 2\r\n\r\n{{}}").as_bytes(),
    );
    assert!(
        old.starts_with("HTTP/1.1 400") && old.contains("missing method"),
        "{old}"
    );
    let body = r#"{"method":"getblockcount","params":[]}"#;
    let mut polite = TcpStream::connect(addr).unwrap();
    polite
        .write_all(
            format!(
                "POST / HTTP/1.1\r\n{auth}Expect: 100-continue\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    let mut first = [0u8; 25];
    polite.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"HTTP/1.1 100 Continue\r\n\r\n");
    polite.write_all(body.as_bytes()).unwrap();
    let mut answer = String::new();
    polite.read_to_string(&mut answer).unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 200") && answer.contains("\"result\":0"),
        "{answer}"
    );

    // After "stop", calls are no longer started.
    let (status, _) = call(addr, "secret-token", "stop", json!([]));
    assert_eq!(status, 200);
    assert!(node.is_shutting_down());
}

#[test]
fn rpc_requires_the_token_and_serves_chain_data() {
    let node = new_node();
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let ok = |method: &str, params: Value| {
        let (status, reply) = call(addr, "secret-token", method, params);
        assert_eq!(status, 200, "{method} failed: {reply}");
        reply["result"].clone()
    };

    let (status, _) = call(addr, "wrong-token", "getblockcount", json!([]));
    assert_eq!(status, 401);
    let (status, reply) = call(addr, "secret-token", "nosuchmethod", json!([]));
    assert_eq!(status, 400);
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown method"));

    assert_eq!(ok("getblockcount", json!([])), json!(0));
    // The node's identity on encrypted connections, for its operator to read
    // out (ADR 0040): the public key, as the wallet's Node tab shows it.
    let node_key = ok("getnodekey", json!([]));
    assert_eq!(
        node_key,
        json!(keystead_transport::fingerprint(&node.public_key()))
    );
    assert!(ok("getpeerinfo", json!([])).as_array().unwrap().is_empty());

    let miner = key(1);
    let address = address_for(&lock_of(&miner), params()).unwrap();
    let hashes = ok("generatetoaddress", json!([101, address]));
    assert_eq!(hashes.as_array().unwrap().len(), 101);
    assert_eq!(ok("getblockcount", json!([])), json!(101));
    assert_eq!(ok("getbestblockhash", json!([])), hashes[100]);
    assert_eq!(ok("getblockhash", json!([101])), hashes[100]);

    let info = ok("getblockchaininfo", json!([]));
    assert_eq!(info["network"], "regtest");
    // Regtest asks for no minimum chain work (ADR 0072).
    assert_eq!(info["minimum_chain_work_reached"], json!(true));
    // 101 blocks mined at once from a genesis in the past: stamped far
    // behind real time, but catching up, so no clock-lag warning (ADR 0070).
    assert_eq!(info["clock_lag_secs"], json!(null));
    assert_eq!(info["minted_units"], json!(101 * POW_REWARD));
    assert_eq!(info["staking_reserve_units"], json!(101 * STAKING_BUDGET));

    let balance = ok("getbalance", json!([address]));
    assert_eq!(balance["total_units"], json!(101 * FINDER_SHARE));
    // The next block is 102, so the rewards from blocks 1 and 2 (100+ blocks
    // old by then) are spendable.
    assert_eq!(balance["spendable_units"], json!(2 * FINDER_SHARE));

    let funds = ok("getfundinfo", json!([]));
    assert_eq!(funds["dev_fund"]["total_units"], json!(101 * FUND_SHARE));
    assert_eq!(
        funds["liquidity_pool"]["total_units"],
        json!(101 * FUND_SHARE)
    );
    assert!(funds["dev_fund"]["address"]
        .as_str()
        .unwrap()
        .starts_with("rkstd1"));

    // Send a transaction through the RPC and mine it.
    let tx = {
        let chain = lock(&node.chain);
        let first = chain.block(&chain.hash_at(1).unwrap()).unwrap().unwrap();
        spend(
            &chain,
            finder_coin(&first),
            &condition(&miner),
            &[&miner],
            lock_of(&key(2)),
            70_000,
        )
    };
    let txid = ok("sendrawtransaction", json!([hex::encode(tx.to_bytes())]));
    assert_eq!(txid, json!(tx.txid().to_string()));
    assert_eq!(ok("getrawmempool", json!([])), json!([txid]));
    ok("generatetoaddress", json!([1, address]));
    assert_eq!(ok("getrawmempool", json!([])), json!([]));
    let out = ok("gettxout", json!([txid, 0]));
    assert_eq!(out["amount_units"], json!(FINDER_SHARE - 70_000));

    // A light wallet can check the served filter against the header alone.
    let tip_hash = ok("getbestblockhash", json!([]));
    let served = ok("getblockfilter", json!([tip_hash]));
    let filter_bytes = hex::decode(served["filter"].as_str().unwrap()).unwrap();
    let filter = BlockFilter::from_bytes(&filter_bytes).unwrap();
    let parent_root: Hash256 = served["parent_filter_root"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let header = ok("getblock", json!([tip_hash]));
    assert_eq!(
        chain_filter_hash(&filter.hash(), &parent_root).to_string(),
        header["filter_root"].as_str().unwrap()
    );
    // Header v4's fields: the period's stake root, and the unused algo and
    // extra (header-v4 §1).
    assert_eq!(header["stake_root"].as_str().unwrap().len(), 64);
    assert_eq!(header["algo"], 0);
    assert_eq!(header["extra"], Hash256::ZERO.to_string());
    // It shows the payment to key 2 and nothing for an unrelated key.
    let prev: Hash256 = header["previous_block_hash"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(filter.matches_lock(&prev, &lock_of(&key(2))));
    assert!(!filter.matches_lock(&prev, &lock_of(&key(99))));

    // Maturing rewards count toward the total but not toward spendable, and
    // every coin says what kind it is.
    let listed = ok("listunspent", json!([address]));
    let coins = listed.as_array().unwrap();
    assert!(coins.iter().all(|c| c["kind"] == "pay"));
    assert_eq!(coins.iter().filter(|c| c["spendable"] == true).count(), 2);
    let after = ok("getbalance", json!([address]));
    assert_eq!(after["staked_units"], json!(0));
    assert_eq!(after["unlocking_units"], json!(0));

    // Bad input gets a clear error, not a crash.
    let (status, reply) = call(
        addr,
        "secret-token",
        "generatetoaddress",
        json!([1, "kstd1notanaddress"]),
    );
    assert_eq!(status, 400);
    assert!(!reply["error"]["message"].as_str().unwrap().is_empty());
    let (status, _) = call(addr, "secret-token", "sendrawtransaction", json!(["zz"]));
    assert_eq!(status, 400);

    ok("stop", json!([]));
    assert!(node.is_shutting_down());
}

#[test]
fn one_address_cannot_take_every_connection_slot() {
    use keystead_node::node::MAX_CONNECTIONS_PER_IP;
    use std::net::TcpStream;

    let (a, b) = (new_node(), new_node());
    let addr = a.listen(localhost()).unwrap();

    // Fill this IP's allowance with sockets that never say anything.
    let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS_PER_IP)
        .map(|_| TcpStream::connect(addr).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(300));

    // One more from the same address is closed on arrival.
    b.connect(addr).unwrap();
    thread::sleep(Duration::from_millis(500));
    assert!(a.peers().is_empty());
    assert!(b.peers().is_empty());

    // Once the idle sockets go away, the slots come back.
    drop(idle);
    wait_for("slots to free up and the peer to connect", || {
        if a.peers().is_empty() {
            let _ = b.connect(addr);
            thread::sleep(Duration::from_millis(200));
        }
        a.peers().len() == 1
    });

    a.request_shutdown();
    b.request_shutdown();
}

#[test]
fn an_unencrypted_peer_is_refused_at_once() {
    use keystead_node::message::{Message, PROTOCOL_VERSION};
    use std::io::Read;
    let node = new_node();
    let addr = node.listen(localhost()).unwrap();
    // An old node: a plaintext version, as before encryption (ADR 0040).
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let started = std::time::Instant::now();
    Message::Version {
        protocol: PROTOCOL_VERSION,
        height: 0,
        nonce: 1,
        client: false,
        chat: false,
    }
    .write_to(&mut stream, node.params.magic)
    .unwrap();
    // The node writes its first handshake message only when it dials out,
    // so nothing comes back: the connection just ends, quickly.
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    assert!(rest.is_empty());
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(node.peers().is_empty());
}

#[test]
fn one_deadline_covers_the_handshake_and_the_version_after_it() {
    use std::io::Read;
    let node = new_node();
    let addr = node.listen(localhost()).unwrap();
    // A peer that finishes the encrypted handshake quickly, then never
    // sends its version: the node gives up when the one deadline (10 s)
    // runs out, not later.
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let started = std::time::Instant::now();
    let mut session = keystead_transport::connect(
        stream.try_clone().unwrap(),
        stream,
        &keystead_transport::StaticKey::generate().unwrap(),
        node.params.magic,
        keystead_node::message::HANDSHAKE_PROTOCOL,
    )
    .unwrap();
    // The node's version arrives; then, when it gives up, the end.
    let mut rest = Vec::new();
    let _ = session.reader.read_to_end(&mut rest);
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(9), "{took:?}");
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert!(node.peers().is_empty());
}

#[test]
fn a_node_dialling_out_shows_a_fresh_key_never_its_own() {
    let (a, b) = (new_node(), new_node());
    let addr = b.listen(localhost()).unwrap();
    let wait_for_peer = |n: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while b.peers().len() < n {
            assert!(std::time::Instant::now() < deadline, "no peer");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    a.connect(addr).unwrap();
    wait_for_peer(1);
    let first = b.peers()[0].key;
    // A, as B sees it, is not A's kept identity; and A sees B's.
    assert_ne!(first, a.public_key());
    assert_eq!(a.peers()[0].key, b.public_key());
    // A second dial shows another key again.
    a.connect(addr).unwrap();
    wait_for_peer(2);
    let keys: Vec<[u8; 32]> = b.peers().iter().map(|p| p.key).collect();
    assert_ne!(keys[0], keys[1]);
    // A node dialling itself is dropped (its own key comes back).
    let own = a.listen(localhost()).unwrap();
    a.connect(own).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(a.peers().iter().all(|p| p.key != a.public_key()));
}

/// ADR 0048: clients (light wallets, chat apps) have slots of their own,
/// a few per address, apart from the nodes' peer slots; and of what the
/// node passes on they get only news of blocks.
#[test]
fn clients_have_slots_of_their_own_and_get_only_news_of_blocks() {
    use keystead_node::message::Message;
    use keystead_node::node::MAX_LIGHT_CLIENTS_PER_IP as MAX_CLIENTS_PER_IP;

    let node = new_node();
    let miner = key(1);
    mine_on(&node, 101, lock_of(&miner));
    let addr = node.listen(localhost()).unwrap();
    let magic = node.params.magic;
    let clients_now = || node.peers().iter().filter(|p| p.client).count();
    let mut clients: Vec<LightPeer> = (0..MAX_CLIENTS_PER_IP)
        .map(|_| LightPeer::connect(addr, magic))
        .collect();
    wait_for("the clients", || clients_now() == MAX_CLIENTS_PER_IP);
    // One more from the same address is closed before its handshake ends.
    assert!(LightPeer::try_connect(addr, magic).is_none());
    assert_eq!(clients_now(), MAX_CLIENTS_PER_IP);
    // A node from that same address still gets a peer slot.
    let other = new_node();
    other.connect(addr).unwrap();
    wait_for("the node peer", || node.peers().iter().any(|p| !p.client));
    // A transaction: passed on to the node, not to the clients.
    let first = lock(&node.chain).hash_at(1).unwrap();
    let block = lock(&node.chain).block(&first).unwrap().unwrap();
    let tx = {
        let chain = lock(&node.chain);
        spend(
            &chain,
            finder_coin(&block),
            &condition(&miner),
            &[&miner],
            lock_of(&key(2)),
            400_000,
        )
    };
    let txid = node.submit_tx(tx, None).unwrap();
    wait_for("the node peer to have it", || {
        lock(&other.mempool).contains(&txid)
    });
    for client in &mut clients {
        client.send(&Message::Ping(77));
        client.expect(|m| match m {
            Message::Tx(_) | Message::Vote(_) => panic!("a client was sent {m:?}"),
            Message::Pong(77) => Some(()),
            _ => None,
        });
    }
    node.request_shutdown();
    other.request_shutdown();
}

/// ADR 0048: we dial nodes only; one that answers as a client is dropped.
#[test]
fn a_dialled_peer_answering_as_a_client_is_dropped() {
    use keystead_node::message::{Message, PROTOCOL_VERSION};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    let node = new_node();
    let magic = node.params.magic;
    let listener = TcpListener::bind(localhost()).unwrap();
    let at = listener.local_addr().unwrap();
    let closed = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&closed);
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let session = keystead_transport::accept(
            stream.try_clone().unwrap(),
            stream,
            &keystead_transport::StaticKey::generate().unwrap(),
            magic,
            keystead_node::message::HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let (mut reader, mut writer) = (session.reader, session.writer);
        assert!(matches!(
            Message::read_from(&mut reader, magic),
            Ok(Message::Version { client: false, .. })
        ));
        Message::Version {
            protocol: PROTOCOL_VERSION,
            height: 0,
            nonce: 0xc1,
            client: true,
            chat: false,
        }
        .write_to(&mut writer, magic)
        .unwrap();
        // No verack: the connection just ends.
        if Message::read_from(&mut reader, magic).is_err() {
            seen.store(true, Ordering::SeqCst);
        }
    });
    node.connect(at).unwrap();
    wait_for("the dialled 'client' to be dropped", || {
        closed.load(Ordering::SeqCst)
    });
    assert!(node.peers().is_empty());
    node.request_shutdown();
}

/// Merged mining through the aux-block RPC (multi-algo §5), as pool
/// software uses it: the hash comes byte-reversed, the proof goes back in
/// Namecoin's serialization.
#[test]
fn merged_mining_through_the_aux_block_rpc() {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    use keystead_consensus::pow::compact_to_target;
    use primitive_types::U256;

    let node = new_node();
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let ok = |method: &str, params: Value| {
        let (status, reply) = call(addr, "secret-token", method, params);
        assert_eq!(status, 200, "{method} failed: {reply}");
        reply["result"].clone()
    };
    let address = address_for(&lock_of(&key(1)), params()).unwrap();
    for (n, algo) in [(1, "sha256d"), (2, "scrypt"), (3, "sha256d")] {
        let aux = ok("createauxblock", json!([address, algo]));
        assert_eq!(aux["chainid"], json!(AUXPOW_CHAIN_ID));
        assert_eq!(aux["chainid"], json!(0x4B53));
        assert_eq!(aux["algo"], json!(algo));
        assert_eq!(aux["height"], json!(n));
        let mut previous = lock(&node.chain).tip_hash().0;
        previous.reverse();
        assert_eq!(aux["previousblockhash"], json!(hex::encode(previous)));
        let bits = u32::from_str_radix(aux["bits"].as_str().unwrap(), 16).unwrap();
        let target_le = hex::decode(aux["target"].as_str().unwrap()).unwrap();
        let target = U256::from_little_endian(&target_le);
        assert_eq!(Some(target), compact_to_target(bits));
        assert!(aux["coinbasevalue"].as_u64().unwrap() > 0);

        // The pool reverses the hash it's given to get the leaf.
        let shown = hex::decode(aux["hash"].as_str().unwrap()).unwrap();
        let mut leaf = [0u8; 32];
        leaf.copy_from_slice(&shown);
        leaf.reverse();
        let algo_id = if algo == "sha256d" { 0 } else { 1 };
        let proof = mine_auxpow(&Hash256(leaf), AUXPOW_CHAIN_ID, algo_id, target).unwrap();
        let hex_proof = hex::encode(proof.to_namecoin());
        assert_eq!(
            ok("submitauxblock", json!([aux["hash"], hex_proof])),
            json!(true)
        );
        assert_eq!(ok("getblockcount", json!([])), json!(n));
        // The best block's id (ADR 0114) covers the proof; the hash the
        // pool committed to is its header's commitment.
        let tip = lock(&node.chain).tip_hash();
        let entry = *lock(&node.chain).entry(&tip).unwrap();
        assert_eq!(entry.header.commitment(), Hash256(leaf));
        assert_eq!(
            tip,
            keystead_consensus::block::block_id(&entry.header, &entry.proof_digest)
        );
        assert_ne!(tip, Hash256(leaf), "a format-5 id isn't the commitment");
        assert_eq!(ok("getbestblockhash", json!([])), json!(tip.to_string()));
        // Once accepted, the block isn't kept for another proof: its hash
        // is unknown now, an error as on Namecoin (not `false`).
        let (status, reply) = call(
            addr,
            "secret-token",
            "submitauxblock",
            json!([aux["hash"], hex_proof]),
        );
        assert_ne!(status, 200);
        assert_eq!(reply["error"]["code"], json!(-8), "{reply}");
        // The pool finds its block by the hash it was given (byte-reversed,
        // as shown), as on Namecoin: the same block, by its id.
        let found = ok("getblock", json!([aux["hash"]]));
        assert_eq!(found["hash"], json!(tip.to_string()));
        assert_eq!(found["aux_hash"], aux["hash"]);
        assert_eq!(found["confirmations"], json!(1));
        assert_eq!(found["height"], json!(n));
        assert_eq!(
            ok("getblock", json!([tip.to_string()]))["aux_hash"],
            aux["hash"]
        );
    }
    // Deeper blocks count their confirmations, by either hash.
    let first = ok("getblockhash", json!([1]));
    assert_eq!(ok("getblock", json!([first]))["confirmations"], json!(3));
    let first_aux = ok("getblock", json!([first]))["aux_hash"].clone();
    assert_eq!(ok("getblock", json!([first_aux]))["hash"], first);
    // A hash that names no block, either way, isn't found.
    let (status, _) = call(addr, "secret-token", "getblock", json!(["11".repeat(32)]));
    assert_eq!(status, 400);
    // Only the algorithms that merge, and only proofs that parse whole.
    let (status, _) = call(
        addr,
        "secret-token",
        "createauxblock",
        json!([address, "randomx"]),
    );
    assert_eq!(status, 400);
    let aux = ok("createauxblock", json!([address]));
    assert_eq!(aux["algo"], json!("sha256d"));
    let (status, _) = call(
        addr,
        "secret-token",
        "submitauxblock",
        json!([aux["hash"], "00"]),
    );
    assert_eq!(status, 400);
    // A proof for another block: refused with `false` (HTTP 200), as
    // Namecoin's and Dogecoin's `submitauxblock` answer, and the block
    // stays on offer.
    let other = mine_auxpow(&Hash256::ZERO, AUXPOW_CHAIN_ID, 0, U256::MAX >> 1).unwrap();
    let (status, reply) = call(
        addr,
        "secret-token",
        "submitauxblock",
        json!([aux["hash"], hex::encode(other.to_namecoin())]),
    );
    assert_eq!((status, &reply["result"]), (200, &json!(false)), "{reply}");
    assert_eq!(ok("getblockcount", json!([])), json!(3));
    // Namecoin's form answers the same way.
    let (status, reply) = call(
        addr,
        "secret-token",
        "getauxblock",
        json!([aux["hash"], hex::encode(other.to_namecoin())]),
    );
    assert_eq!((status, &reply["result"]), (200, &json!(false)), "{reply}");
    // And the right proof still goes through afterwards.
    let shown = hex::decode(aux["hash"].as_str().unwrap()).unwrap();
    let mut leaf = [0u8; 32];
    leaf.copy_from_slice(&shown);
    leaf.reverse();
    let bits = u32::from_str_radix(aux["bits"].as_str().unwrap(), 16).unwrap();
    let proof = mine_auxpow(
        &Hash256(leaf),
        AUXPOW_CHAIN_ID,
        0,
        compact_to_target(bits).unwrap(),
    )
    .unwrap();
    assert_eq!(
        ok(
            "submitauxblock",
            json!([aux["hash"], hex::encode(proof.to_namecoin())])
        ),
        json!(true)
    );
    assert_eq!(ok("getblockcount", json!([])), json!(4));
}

/// Standard pool software (Namecoin's and Dogecoin's interfaces) matches
/// replies by `id` and sends batches: each reply carries its call's `id`,
/// and a batch is answered by an array in order, every call with HTTP 200
/// and its own error, if any.
#[test]
fn rpc_replies_carry_the_id_and_batches_are_answered_in_order() {
    let node = new_node();
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let post = |body: Value| {
        let result = ureq::post(&format!("http://{addr}/"))
            .set("Authorization", "Bearer secret-token")
            .send_string(&body.to_string());
        let (status, text) = match result {
            Ok(r) => (r.status(), r.into_string().unwrap()),
            Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap()),
            Err(e) => panic!("transport error: {e}"),
        };
        (status, serde_json::from_str::<Value>(&text).unwrap())
    };

    // One call: its id, whatever its type; none given, null.
    let (status, reply) = post(json!({"method": "getblockcount", "params": [], "id": 7}));
    assert_eq!(
        (status, &reply["id"], &reply["result"]),
        (200, &json!(7), &json!(0))
    );
    let (_, reply) = post(json!({"method": "getblockcount", "id": "pool-1"}));
    assert_eq!(reply["id"], json!("pool-1"));
    let (_, reply) = post(json!({"method": "getblockcount"}));
    assert_eq!(reply["id"], Value::Null);
    assert!(reply.as_object().unwrap().contains_key("id"));
    // An error keeps the id too.
    let (status, reply) = post(json!({"method": "nosuchmethod", "id": 9}));
    assert_eq!(status, 400);
    assert_eq!(reply["id"], json!(9));
    assert!(reply["error"]["message"].is_string());

    // A batch: answered in order, each with its own id and error.
    let (status, reply) = post(json!([
        {"method": "getblockcount", "params": [], "id": 1},
        {"method": "nosuchmethod", "id": 2},
        {"id": 3},
        {"method": "getbestblockhash", "id": 4},
    ]));
    assert_eq!(status, 200);
    let replies = reply.as_array().unwrap();
    assert_eq!(replies.len(), 4);
    let ids: Vec<&Value> = replies.iter().map(|r| &r["id"]).collect();
    assert_eq!(ids, [&json!(1), &json!(2), &json!(3), &json!(4)]);
    assert_eq!(replies[0]["result"], json!(0));
    assert!(replies[0]["error"].is_null());
    assert!(replies[1]["error"].is_object() && replies[1]["result"].is_null());
    assert!(replies[2]["error"].is_object(), "a call without a method");
    assert!(replies[3]["result"].is_string());

    // An empty batch, and one over the cap, are refused whole.
    let (status, reply) = post(json!([]));
    assert_eq!(status, 400);
    assert!(reply["error"].is_object());
    let too_many: Vec<Value> = (0..=rpc::MAX_BATCH)
        .map(|i| json!({"method": "getblockcount", "id": i}))
        .collect();
    let (status, _) = post(Value::Array(too_many));
    assert_eq!(status, 400);
    let most: Vec<Value> = (0..rpc::MAX_BATCH)
        .map(|i| json!({"method": "getblockcount", "id": i}))
        .collect();
    let (status, reply) = post(Value::Array(most));
    assert_eq!(
        (status, reply.as_array().map(Vec::len)),
        (200, Some(rpc::MAX_BATCH))
    );
}

/// One RPC call with `authorization` as the whole header value.
fn call_auth(addr: SocketAddr, authorization: &str) -> u16 {
    let body = json!({"method": "getblockcount", "params": []}).to_string();
    match ureq::post(&format!("http://{addr}/"))
        .set("Authorization", authorization)
        .send_string(&body)
    {
        Ok(r) => r.status(),
        Err(ureq::Error::Status(code, _)) => code,
        Err(e) => panic!("transport error: {e}"),
    }
}

/// Pool software sends HTTP Basic auth (docs/plans/asic-lanes.md, part 1):
/// the cookie token or the fixed password, as the password, with any user
/// name; Bearer still works; anything else is refused.
#[test]
fn rpc_takes_basic_auth_and_a_fixed_password() {
    use base64::Engine as _;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let node = new_node();
    // A colon in the password: Basic auth splits at the first one only.
    let fixed = "a-fixed:password-of-at-least-32-chars";
    let addr = rpc::serve_with_password(
        node.clone(),
        localhost(),
        "secret-token".into(),
        Some(fixed.into()),
    )
    .unwrap();
    for good in [
        format!("Basic {}", b64("pool:secret-token")),
        format!("Basic {}", b64(":secret-token")),
        format!("Basic {}", b64(&format!("anyone:{fixed}"))),
        format!("Bearer {fixed}"),
        "Bearer secret-token".to_string(),
    ] {
        assert_eq!(call_auth(addr, &good), 200, "{good}");
    }
    for bad in [
        format!("Basic {}", b64("pool:wrong")),
        format!("Basic {}", b64("secret-token")),
        format!("Basic {}", b64("pool:secret-token-and-more")),
        format!("Basic {}", b64("pool:a-fixed")),
        "Basic !!!not-base64!!!".to_string(),
        format!("basic {}", b64("pool:secret-token")),
        format!("Bearer {}", b64("pool:secret-token")),
        "Bearer ".to_string(),
    ] {
        assert_eq!(call_auth(addr, &bad), 401, "{bad}");
    }
    // Without a fixed password, only the token.
    let plain = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    assert_eq!(
        call_auth(plain, &format!("Basic {}", b64(&format!("x:{fixed}")))),
        401
    );
    assert_eq!(
        call_auth(plain, &format!("Basic {}", b64("x:secret-token"))),
        200
    );
    node.request_shutdown();
}

/// `--auxpow-algo` and `--aux-address`: Dogecoin's `createauxblock
/// <address>` gets the default algorithm, and Namecoin's `getauxblock`
/// makes a block paying the configured address and takes the proof back.
#[test]
fn getauxblock_and_the_default_algorithm() {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    use keystead_consensus::multi::SCRYPT;
    use keystead_consensus::pow::compact_to_target;
    use keystead_node::work::AuxDefaults;

    // Unset: SHA-256d, and getauxblock says what's missing.
    let bare = new_node();
    let bare_addr = rpc::serve(bare.clone(), localhost(), "secret-token".into()).unwrap();
    let (status, reply) = call(bare_addr, "secret-token", "getauxblock", json!([]));
    assert_ne!(status, 200);
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--aux-address"));
    bare.request_shutdown();

    let node = new_node();
    let pays = lock_of(&key(1));
    assert!(node.set_aux_defaults(AuxDefaults {
        algo: SCRYPT,
        address: Some(pays),
    }));
    // Once only.
    assert!(!node.set_aux_defaults(AuxDefaults::default()));
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let ok = |method: &str, params: Value| {
        let (status, reply) = call(addr, "secret-token", method, params);
        assert_eq!(status, 200, "{method} failed: {reply}");
        reply["result"].clone()
    };
    let other = address_for(&lock_of(&key(2)), params()).unwrap();
    assert_eq!(
        ok("createauxblock", json!([other]))["algo"],
        json!("scrypt")
    );
    assert_eq!(
        ok("createauxblock", json!([other, "sha256d"]))["algo"],
        json!("sha256d")
    );

    let aux = ok("getauxblock", json!([]));
    assert_eq!(aux["algo"], json!("scrypt"));
    assert_eq!(aux["chainid"], json!(AUXPOW_CHAIN_ID));
    let mut leaf = [0u8; 32];
    leaf.copy_from_slice(&hex::decode(aux["hash"].as_str().unwrap()).unwrap());
    leaf.reverse();
    let bits = u32::from_str_radix(aux["bits"].as_str().unwrap(), 16).unwrap();
    let proof = mine_auxpow(
        &Hash256(leaf),
        AUXPOW_CHAIN_ID,
        SCRYPT,
        compact_to_target(bits).unwrap(),
    )
    .unwrap();
    let (status, _) = call(addr, "secret-token", "getauxblock", json!([aux["hash"]]));
    assert_eq!(status, 400);
    assert_eq!(
        ok(
            "getauxblock",
            json!([aux["hash"], hex::encode(proof.to_namecoin())])
        ),
        json!(true)
    );
    assert_eq!(ok("getblockcount", json!([])), json!(1));
    // It paid the configured address.
    let block = lock(&node.chain).tip_hash();
    let tip = lock(&node.chain).block(&block).unwrap().unwrap();
    assert!(tip.txs[0].outputs.iter().any(|o| o.lock == pays));
    node.request_shutdown();
}

/// One pool's asking can't push out the block another pool is mining
/// (docs/plans/asic-lanes.md, part 1): before, 16 templates were kept in
/// all, so 20 other payout addresses asking once each dropped it.
#[test]
fn aux_blocks_are_kept_per_payout_address() {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    use keystead_consensus::pow::compact_to_target;

    let node = new_node();
    let addr = rpc::serve(node.clone(), localhost(), "secret-token".into()).unwrap();
    let ok = |method: &str, params: Value| {
        let (status, reply) = call(addr, "secret-token", method, params);
        assert_eq!(status, 200, "{method} failed: {reply}");
        reply["result"].clone()
    };
    let first = address_for(&lock_of(&key(1)), params()).unwrap();
    let aux = ok("createauxblock", json!([first, "sha256d"]));
    for k in 2..22u8 {
        let other = address_for(&lock_of(&key(k)), params()).unwrap();
        ok("createauxblock", json!([other, "sha256d"]));
    }
    let mut leaf = [0u8; 32];
    leaf.copy_from_slice(&hex::decode(aux["hash"].as_str().unwrap()).unwrap());
    leaf.reverse();
    let bits = u32::from_str_radix(aux["bits"].as_str().unwrap(), 16).unwrap();
    let proof = mine_auxpow(
        &Hash256(leaf),
        AUXPOW_CHAIN_ID,
        0,
        compact_to_target(bits).unwrap(),
    )
    .unwrap();
    assert_eq!(
        ok(
            "submitauxblock",
            json!([aux["hash"], hex::encode(proof.to_namecoin())])
        ),
        json!(true)
    );
    node.request_shutdown();
}

/// One call to the merge-mining server, as P2Pool makes it: JSON-RPC 2.0,
/// named parameters, no token.
fn mm_call(addr: SocketAddr, method: &str, params: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": "0", "method": method, "params": params});
    let reply = ureq::post(&format!("http://{addr}/"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .unwrap()
        .into_string()
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

/// A Monero block blob whose work under `seed` meets `aux_diff` for the
/// aux hash P2Pool was given (one aux chain, one transaction).
fn monero_blob(node: &Node, aux_hash: &str, seed: Hash256, diff: u64) -> String {
    use keystead_consensus::monero::{mine_monero, unique_id, write_varint};
    use keystead_consensus::multi::{PowCache, PowEngines};
    let leaf: Hash256 = aux_hash.parse().unwrap();
    // The target P2Pool works to: 2^256 / diff.
    let target = (primitive_types::U256::MAX / primitive_types::U256::from(diff)).max(1.into());
    let mut cache = PowCache::default();
    let rx = cache.randomx(&seed).unwrap();
    let proof = mine_monero(&leaf, &unique_id(node.params.magic), rx, target).unwrap();
    let mut blob = proof.monero_header.clone();
    blob.extend_from_slice(&proof.coinbase);
    write_varint(&mut blob, 0);
    hex::encode(blob)
}

/// P2Pool's merge-mining interface end to end (multi-algo §8.3, ADR 0071):
/// the chain ID, a template and its polling, a solution accepted; a
/// solution under another Monero seed refused but learned, so the next
/// template names that seed and its block is accepted; malformed calls
/// answered with errors.
#[test]
fn merged_mining_with_p2pool_s_interface() {
    use keystead_consensus::monero::unique_id;
    let node = new_node();
    let addr = rpc::serve_merge_mining(node.clone(), localhost()).unwrap();
    let address = address_for(&lock_of(&key(1)), params()).unwrap();

    let id = mm_call(addr, "merge_mining_get_chain_id", json!({}));
    assert_eq!(
        id["result"]["chain_id"],
        json!(unique_id(params().magic).to_string())
    );
    assert_eq!(id["result"]["ticker"], json!("KSTD"));

    let get = |aux_hash: &str, monero_height: u64| {
        mm_call(
            addr,
            "merge_mining_get_aux_block",
            json!({"address": address, "aux_hash": aux_hash, "height": monero_height,
                   "prev_id": "00".repeat(32)}),
        )["result"]
            .clone()
    };
    let job = get(&"00".repeat(32), 1);
    let aux_hash = job["aux_hash"].as_str().unwrap().to_string();
    assert_eq!(job["aux_blob"], job["aux_hash"]);
    assert_eq!(job["aux_height"], json!(1));
    assert!(job["aux_diff"].as_u64().unwrap() >= 1);
    // Polling with the job it holds: nothing new.
    assert_eq!(get(&aux_hash, 1), json!({}));

    // A fresh chain knows no Monero seed: the template names the native
    // one, and a solution under it is accepted.
    let native = {
        let chain = lock(&node.chain);
        chain.native_seed(&chain.tip_hash(), 1).unwrap()
    };
    let diff = job["aux_diff"].as_u64().unwrap();
    let blob = monero_blob(&node, &aux_hash, native, diff);
    let submit = |aux_hash: &str, blob: &str, seed: Hash256| {
        mm_call(
            addr,
            "merge_mining_submit_solution",
            json!({"aux_blob": aux_hash, "aux_hash": aux_hash, "blob": blob,
                   "merkle_proof": [], "path": 0, "seed_hash": seed.to_string()}),
        )
    };
    let reply = submit(&aux_hash, &blob, native);
    assert_eq!(reply["result"]["status"], json!("accepted"), "{reply}");
    assert_eq!(lock(&node.chain).height(), 1);
    // Already used: unknown now.
    assert!(submit(&aux_hash, &blob, native)["error"].is_object());

    // An earlier job is still taken after a newer one was handed out
    // (P2Pool may solve it late).
    let early = get(&"00".repeat(32), 1);
    let _later = get(&"00".repeat(32), 1);
    let early_hash = early["aux_hash"].as_str().unwrap().to_string();
    let blob = monero_blob(&node, &early_hash, native, diff);
    let reply = submit(&early_hash, &blob, native);
    assert_eq!(reply["result"]["status"], json!("accepted"), "{reply}");
    assert_eq!(lock(&node.chain).height(), 2);

    // Monero's real seed differs: P2Pool's work under it is refused for
    // this template, but its seed is learned (the work checks out).
    let monero_seed = Hash256([0x5e; 32]);
    let job = get(&"00".repeat(32), 1);
    let aux_hash = job["aux_hash"].as_str().unwrap().to_string();
    let blob = monero_blob(&node, &aux_hash, monero_seed, diff);
    let reply = submit(&aux_hash, &blob, monero_seed);
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another Monero seed"));
    assert_eq!(lock(&node.chain).height(), 2);
    // Another new seed straight after: not checked yet (one a minute).
    let other_seed = Hash256([0x6f; 32]);
    let blob_other = monero_blob(&node, &aux_hash, other_seed, diff);
    let reply = submit(&aux_hash, &blob_other, other_seed);
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("try again shortly"));
    // The next job, for the same Monero seed epoch, names it; solved under
    // it, the block is accepted and names that seed.
    let job = get(&"00".repeat(32), 1);
    let aux_hash = job["aux_hash"].as_str().unwrap().to_string();
    let blob = monero_blob(&node, &aux_hash, monero_seed, diff);
    let reply = submit(&aux_hash, &blob, monero_seed);
    assert_eq!(reply["result"]["status"], json!("accepted"), "{reply}");
    let chain = lock(&node.chain);
    assert_eq!(chain.height(), 3);
    assert_eq!(
        chain.entry(&chain.tip_hash()).unwrap().header.extra,
        monero_seed
    );
    drop(chain);

    // A web page can't call it: an Origin, or no JSON content type, is
    // refused before anything is read.
    let body = json!({"jsonrpc": "2.0", "id": "0", "method": "merge_mining_get_chain_id"});
    let page = ureq::post(&format!("http://{addr}/"))
        .set("Content-Type", "application/json")
        .set("Origin", "https://example.com")
        .send_string(&body.to_string());
    assert!(matches!(page, Err(ureq::Error::Status(403, _))));
    let plain = ureq::post(&format!("http://{addr}/"))
        .set("Content-Type", "text/plain")
        .send_string(&body.to_string());
    assert!(matches!(plain, Err(ureq::Error::Status(403, _))));

    // Malformed calls get errors, not a crash.
    assert!(submit(&"11".repeat(32), "00", native)["error"].is_object());
    assert!(mm_call(addr, "getblockcount", json!({}))["error"].is_object());
    assert!(mm_call(addr, "merge_mining_get_aux_block", json!({}))["error"].is_object());
}

/// ADR 0072: a peer that sends a block whose proof of work fails is
/// banned for a day (inbound: by its IP, refused before any handshake),
/// and an honest heavier branch from a node we dial is still taken.
#[test]
fn a_peer_sending_a_failed_proof_is_banned_and_an_honest_heavier_branch_still_wins() {
    use keystead_consensus::multi::{check_pow, PowCache};
    use keystead_node::node::{BanKey, BAN_SECS};
    let a = new_node();
    let a_addr = a.listen(localhost()).unwrap();
    let honest = new_node();
    mine_on(&a, 2, lock_of(&key(1)));
    mine_on(&honest, 4, lock_of(&key(2)));

    // A block on A's tip whose work falls short of its target.
    let mut bad = {
        let chain = lock(&a.chain);
        let mempool = lock(&a.mempool);
        next_block(&chain, &mempool, lock_of(&key(3)))
    };
    let height = lock(&a.chain).height() + 1;
    let mut engines = PowCache::default();
    let seed = bad.header.extra;
    while check_pow(&bad.header, height, &seed, &mut engines, params()).is_ok() {
        bad.header.nonce += 1;
    }
    let mut liar = LightPeer::connect(a_addr, params().magic);
    liar.send(&keystead_node::message::Message::Block(Box::new(bad)));
    wait_for("the liar to be banned", || !a.bans().is_empty());
    let bans = a.bans();
    assert_eq!(bans.len(), 1);
    // The sender's address group only (ADR 0072), never its network
    // range: a rented host mustn't get its provider's range banned.
    assert_eq!(bans[0].0, BanKey::Inbound("127.0.0.1".parse().unwrap()));
    let left = bans[0].1 - keystead_node::node::unix_now();
    assert!(left > BAN_SECS - 60 && left <= BAN_SECS);
    assert_eq!(lock(&a.chain).height(), 2);

    // Back again: the socket is closed before any handshake.
    let mut again = TcpStream::connect(a_addr).unwrap();
    again
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut byte = [0u8; 1];
    assert!(matches!(again.read(&mut byte), Ok(0) | Err(_)));

    // A dials the honest node (an outbound peer, not covered by the
    // inbound ban) and takes its heavier branch.
    let honest_addr = honest.listen(localhost()).unwrap();
    a.connect(honest_addr).unwrap();
    wait_for("A to reorganise to the honest branch", || {
        tip(&a) == tip(&honest)
    });
    assert_eq!(lock(&a.chain).height(), 4);
}

/// The merge-mining listener's rate limits (pre-testnet gate): a burst of
/// calls past the bucket is refused with 429, each kind of call has its own
/// bucket, and the limit refills.
#[test]
fn the_merge_mining_listener_limits_calls() {
    let node = new_node();
    let addr = rpc::serve_merge_mining(node.clone(), localhost()).unwrap();
    let post = |method: &str| {
        let body = json!({"jsonrpc": "2.0", "id": "0", "method": method, "params": {}});
        match ureq::post(&format!("http://{addr}/"))
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
        {
            Ok(r) => r.status(),
            Err(ureq::Error::Status(code, _)) => code,
            Err(e) => panic!("transport error: {e}"),
        }
    };
    // Junk costs nothing: solutions naming no job, and unknown methods,
    // are refused before they're charged, however many come.
    for _ in 0..100 {
        assert_eq!(post("merge_mining_submit_solution"), 200);
        assert_eq!(post("no_such_method"), 200);
    }
    let (rate, burst) = rpc::MM_OTHER;
    let statuses: Vec<u16> = (0..burst + 60)
        .map(|_| post("merge_mining_get_chain_id"))
        .collect();
    let refused = statuses.iter().filter(|&&s| s == 429).count() as u64;
    assert!(refused >= 10, "{statuses:?}");
    assert!(
        statuses[..burst as usize].iter().all(|&s| s == 200),
        "{statuses:?}"
    );
    // Another kind of call has its own bucket.
    assert_eq!(post("merge_mining_get_aux_block"), 200);
    // And the limit refills.
    thread::sleep(Duration::from_millis(1_100 / rate + 50));
    assert_eq!(post("merge_mining_get_chain_id"), 200);
}

/// A connection to `to` from the loopback address `src` (127.0.0.0/8 is
/// all loopback), to test limits kept per source address.
fn tcp_from(src: [u8; 4], to: SocketAddr) -> TcpStream {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    let from = SocketAddr::from((src, 0));
    socket.bind(&from.into()).unwrap();
    socket
        .connect_timeout(&to.into(), Duration::from_secs(5))
        .unwrap();
    socket.into()
}

/// One merge-mining call from `src`: the status line and the JSON reply.
fn mm_call_from(src: [u8; 4], addr: SocketAddr, method: &str, params: Value) -> (String, Value) {
    let body = json!({"jsonrpc": "2.0", "id": "0", "method": method, "params": params}).to_string();
    let mut stream = tcp_from(src, addr);
    stream
        .write_all(
            format!(
                "POST / HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    let status = answer.lines().next().unwrap_or("").to_string();
    let reply = answer
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    (status, reply)
}

/// Pentest F-3: the merge-mining listener has no token, so anyone who can
/// reach it could take every place with slow or silent connections. Now
/// bodies are held to the size of P2Pool's calls and 2 seconds, and one
/// source address holds at most a couple of served places and a few
/// pending ones, so P2Pool on another address is still served.
#[test]
fn slow_callers_cannot_take_every_place_on_the_merge_mining_listener() {
    let node = new_node();
    let addr = rpc::serve_merge_mining(node.clone(), localhost()).unwrap();
    let head = |length: usize| {
        format!(
            "POST / HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
        )
    };
    let honest = [127, 0, 0, 2];
    let chain_id = || mm_call_from(honest, addr, "merge_mining_get_chain_id", json!({}));

    // A body larger than any of P2Pool's calls is refused before any of it
    // is read (it used to be waited for, up to 2 MB and 30 s).
    let started = Instant::now();
    let answer = raw(addr, head(rpc::MM_MAX_BODY + 1).as_bytes());
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    assert!(started.elapsed() < Duration::from_secs(2));

    // Twenty bodies stalled after one byte, from one address: it gets
    // two served places, the rest are refused, and P2Pool on another
    // address is served.
    let mut slow: Vec<TcpStream> = (0..20)
        .map(|_| {
            let mut s = tcp_from([127, 0, 0, 1], addr);
            s.write_all(format!("{}{{", head(100)).as_bytes()).unwrap();
            s
        })
        .collect();
    thread::sleep(Duration::from_millis(200));
    let (status, reply) = chain_id();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert_eq!(reply["result"]["ticker"], json!("KSTD"));
    // The stalled bodies are cut off at the listener's 2-second deadline,
    // not the full RPC's 30.
    let started = Instant::now();
    let mut timed_out = 0;
    for s in &mut slow {
        let mut answer = String::new();
        let _ = s.read_to_string(&mut answer);
        if answer.starts_with("HTTP/1.1 408") {
            timed_out += 1;
        } else {
            assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
        }
    }
    assert!(timed_out <= rpc::MM_SERVED_PER_SOURCE, "{timed_out}");
    assert!(
        started.elapsed() < rpc::MM_BODY_DEADLINE + Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    drop(slow);

    // Silent connections from one address can't take every pending place.
    let silent: Vec<TcpStream> = (0..rpc::MAX_PENDING)
        .map(|_| tcp_from([127, 0, 0, 1], addr))
        .collect();
    thread::sleep(Duration::from_millis(200));
    let (status, _) = chain_id();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    drop(silent);
}

/// Pentest F-4: new seeds were checked once a minute for everyone, so one
/// caller naming a bogus seed each minute kept the node from learning
/// Monero's real one. Now each caller has its own minute: P2Pool's solution
/// under the real seed, sent from another address straight after, is
/// checked and learned, and the next block names that seed.
#[test]
fn a_bogus_seed_from_one_caller_does_not_block_learning_from_another() {
    let node = new_node();
    let addr = rpc::serve_merge_mining(node.clone(), localhost()).unwrap();
    let address = address_for(&lock_of(&key(1)), params()).unwrap();
    let (attacker, honest) = ([127, 0, 0, 1], [127, 0, 0, 2]);
    let job = |src| {
        let (status, reply) = mm_call_from(
            src,
            addr,
            "merge_mining_get_aux_block",
            json!({"address": address, "aux_hash": "00".repeat(32), "height": 1,
                   "prev_id": "00".repeat(32)}),
        );
        assert!(status.starts_with("HTTP/1.1 200"), "{status} {reply}");
        let aux_hash = reply["result"]["aux_hash"].as_str().unwrap().to_string();
        (aux_hash, reply["result"]["aux_diff"].as_u64().unwrap())
    };
    let submit = |src, aux_hash: &str, blob: &str, seed: Hash256| {
        mm_call_from(
            src,
            addr,
            "merge_mining_submit_solution",
            json!({"aux_blob": aux_hash, "aux_hash": aux_hash, "blob": blob,
                   "merkle_proof": [], "path": 0, "seed_hash": seed.to_string()}),
        )
        .1
    };

    // The attacker names a seed of its own, with a job id anyone can get.
    let (aux_hash, diff) = job(attacker);
    let bogus = Hash256([0x0b; 32]);
    let blob = monero_blob(&node, &aux_hash, bogus, diff);
    let reply = submit(attacker, &aux_hash, &blob, bogus);
    assert!(reply["error"].is_object(), "{reply}");

    // P2Pool, within the same minute, under Monero's real seed: checked
    // and learned (it used to be told to try again shortly).
    let real = Hash256([0x5e; 32]);
    let (aux_hash, diff) = job(honest);
    let blob = monero_blob(&node, &aux_hash, real, diff);
    let reply = submit(honest, &aux_hash, &blob, real);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("another Monero seed"),
        "{reply}"
    );
    let (aux_hash, diff) = job(honest);
    let blob = monero_blob(&node, &aux_hash, real, diff);
    let reply = submit(honest, &aux_hash, &blob, real);
    assert_eq!(reply["result"]["status"], json!("accepted"), "{reply}");
    let chain = lock(&node.chain);
    assert_eq!(chain.entry(&chain.tip_hash()).unwrap().header.extra, real);
    drop(chain);

    // The attacker's own next try within the minute is refused unchecked.
    let (aux_hash, diff) = job(attacker);
    let other = Hash256([0x0c; 32]);
    let blob = monero_blob(&node, &aux_hash, other, diff);
    let reply = submit(attacker, &aux_hash, &blob, other);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("try again shortly"),
        "{reply}"
    );
}

/// Peer discovery (ADR 0084): B dials A and says where it listens; C knows
/// only A, asks it who it knows, and its discovery dials B on its own. A
/// node that doesn't advertise is never passed on.
#[test]
fn a_node_finds_peers_through_another_node() {
    let a = new_node();
    let a_addr = a.listen(localhost()).unwrap();
    let b = new_node();
    let b_addr = b.listen(localhost()).unwrap();
    b.set_advertise(Some(b_addr.port()));
    b.connect(a_addr).unwrap();
    wait_for("A to learn where B listens", || a.known_addresses() == 1);
    // D dials A too, without advertising: A learns nothing of it.
    let d = new_node();
    d.listen(localhost()).unwrap();
    d.connect(a_addr).unwrap();
    wait_for("D to be connected", || a.peers().len() == 2);
    let c = new_node();
    c.start_discovery(None, false);
    c.connect(a_addr).unwrap();
    // Discovery looks every 5 seconds.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !b.peers().iter().any(|p| p.inbound) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for C to dial B"
        );
        thread::sleep(Duration::from_millis(50));
    }
    // A knows B's listening address only (it dialled nobody itself), and
    // C knows A (dialled) and B (heard of, then dialled).
    assert_eq!(a.known_addresses(), 1);
    assert_eq!(c.known_addresses(), 2);
    for node in [&a, &b, &c, &d] {
        node.request_shutdown();
    }
}

/// Anchors (ADR 0108): the outbound peers a node had when it stopped are
/// dialled first when it starts again, before the book is used, so
/// whoever surrounds a node while it is down can't take its peers. Here the
/// book is gone, so only the anchors can lead the restarted node to B.
#[test]
fn a_restarted_node_dials_its_anchors_first() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("peers.dat");
    let b = new_node();
    let b_addr = b.listen(localhost()).unwrap();
    let a = new_node();
    a.start_discovery(Some(book.clone()), false);
    a.connect(b_addr).unwrap();
    wait_for("A to be connected to B", || b.peers().len() == 1);
    // Discovery saves its outbound peers as they change (every 5 seconds),
    // so they are there however the node stops (review H1).
    let anchors = dir.path().join("anchors.dat");
    let deadline = Instant::now() + Duration::from_secs(15);
    // An empty list is its 4-byte count alone.
    while std::fs::metadata(&anchors).map_or(true, |m| m.len() <= 4) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the anchors"
        );
        thread::sleep(Duration::from_millis(50));
    }
    a.request_shutdown();
    wait_for("B to see A go", || b.peers().is_empty());
    // The book may not have been saved yet (every ten minutes, and at
    // the end): either way the restarted node starts without it.
    let _ = std::fs::remove_file(&book);

    let restarted = new_node();
    restarted.start_discovery(Some(book.clone()), false);
    // At once: well before discovery's first pass would look at the book.
    let deadline = Instant::now() + Duration::from_secs(3);
    while b.peers().is_empty() {
        assert!(Instant::now() < deadline, "the anchor wasn't dialled first");
        thread::sleep(Duration::from_millis(20));
    }
    for node in [&b, &restarted] {
        node.request_shutdown();
    }
}

/// Feelers (ADR 0108): a node with a working peer tests an address it has
/// only heard of with a short connection, and the address moves to the
/// tried table.
#[test]
fn a_feeler_moves_an_address_it_heard_of_to_tried() {
    let a = new_node();
    let a_addr = a.listen(localhost()).unwrap();
    let b = new_node();
    let b_addr = b.listen(localhost()).unwrap();
    let c = new_node();
    c.start_discovery(None, false);
    c.connect(a_addr).unwrap();
    wait_for("C to be connected to A", || a.peers().len() == 1);
    c.add_addresses(
        &[keystead_wire::NetAddr {
            addr: b_addr,
            seen: keystead_node::node::unix_now(),
        }],
        &a_addr,
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while c.feelers_made() == 0 {
        assert!(Instant::now() < deadline, "timed out waiting for a feeler");
        thread::sleep(Duration::from_millis(50));
    }
    // A (dialled) and B (felt) are both tried now.
    assert_eq!(c.tried_addresses(), 2);
    for node in [&a, &b, &c] {
        node.request_shutdown();
    }
}

/// A TCP connection to `to` from `src`, any loopback address: another
/// address group, or another network range, on one machine.
fn tcp_from_str(src: &str, to: SocketAddr) -> TcpStream {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    let src: SocketAddr = format!("{src}:0").parse().unwrap();
    socket.bind(&src.into()).unwrap();
    socket
        .connect_timeout(&to.into(), Duration::from_secs(5))
        .unwrap();
    socket.into()
}

/// Pentest F-9: sockets still in their handshake count per network range
/// (an IPv4 /16): past `MAX_HALF_OPEN_PER_RANGE` one more from that range
/// is closed on arrival, from any of its addresses, while a light wallet
/// from another range still gets in. (Before: eight per address, and 104
/// in all, from anywhere.)
#[test]
fn a_network_range_holds_only_a_few_half_open_sockets() {
    use keystead_node::node::MAX_HALF_OPEN_PER_RANGE;
    let node = new_node();
    let addr = node.listen(localhost()).unwrap();
    let _idle: Vec<TcpStream> = (0..MAX_HALF_OPEN_PER_RANGE)
        .map(|_| TcpStream::connect(addr).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(300));
    let mut extra = tcp_from_str("127.0.9.9", addr);
    extra
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let started = Instant::now();
    let mut byte = [0u8; 1];
    let read = extra.read(&mut byte);
    let closed = matches!(read, Ok(0)) || started.elapsed() < Duration::from_secs(4);
    assert!(closed, "a fifth half-open socket from one /16 was kept");
    let other = tcp_from_str("127.1.0.1", addr);
    assert!(
        LightPeer::try_connect_over(other, node.params.magic).is_some(),
        "a light wallet from another range was kept out"
    );
}

/// Pentest F-14: an invalid block (its fault not its proof) bans the
/// sender's address group for ten minutes, so it can't just reconnect;
/// another address is unaffected.
#[test]
fn a_peer_sending_an_invalid_block_is_banned_for_a_while() {
    use keystead_node::message::Message;
    use keystead_node::node::{BanKey, SHORT_BAN_SECS};
    let node = new_node();
    mine_on(&node, 2, lock_of(&key(1)));
    let addr = node.listen(localhost()).unwrap();
    let magic = node.params.magic;
    let mut bad = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        next_block(&chain, &mempool, lock_of(&key(1)))
    };
    bad.txs[0].lock_time ^= 1; // the merkle root no longer matches
    let mut liar =
        LightPeer::try_connect_over(tcp_from_str("127.0.0.7", addr), magic).expect("let in");
    liar.send(&Message::Block(Box::new(bad)));
    wait_for("the liar to be banned", || !node.bans().is_empty());
    let bans = node.bans();
    assert_eq!(bans[0].0, BanKey::Inbound("127.0.0.7".parse().unwrap()));
    let left = bans[0].1 - keystead_node::node::unix_now();
    assert!(left > SHORT_BAN_SECS - 60 && left <= SHORT_BAN_SECS);
    // Back again: refused before any handshake. Another address isn't.
    assert!(
        LightPeer::try_connect_over(tcp_from_str("127.0.0.7", addr), magic).is_none(),
        "the liar was let back in"
    );
    assert!(LightPeer::try_connect_over(tcp_from_str("127.0.0.8", addr), magic).is_some());
}

/// Review of F-14: a block refused only relative to this node's view (one
/// it marked invalid before, or one building on such a block) ends the
/// connection but bans nobody: an honest peer may relay a branch it hasn't
/// checked yet.
#[test]
fn a_block_known_invalid_here_ends_the_connection_without_a_ban() {
    use keystead_common::Amount;
    use keystead_consensus::pow::mine;
    use keystead_node::chain::ChainError;
    use keystead_node::message::Message;
    let node = new_node();
    mine_on(&node, 2, lock_of(&key(1)));
    let addr = node.listen(localhost()).unwrap();
    let magic = node.params.magic;
    // A block with valid work that pays its finder one unit too much: the
    // chain marks it invalid.
    let mut bad = {
        let chain = lock(&node.chain);
        let mempool = lock(&node.mempool);
        next_block(&chain, &mempool, lock_of(&key(1)))
    };
    bad.txs[0].outputs[2].amount = bad.txs[0].outputs[2]
        .amount
        .checked_add(Amount::from_units(1))
        .unwrap();
    bad.header.merkle_root = bad.compute_merkle_root();
    mine(&mut bad.header, params()).unwrap();
    assert!(matches!(
        node.submit_block(&bad, None),
        Err(ChainError::Invalid(_))
    ));
    let mut child = bad.clone();
    child.header.prev_hash = bad.id();
    child.header.time += 60;
    mine(&mut child.header, params()).unwrap();

    // Each from its own address: the connection ends, and no ban.
    for (src, block) in [("127.0.0.11", bad), ("127.0.0.12", child)] {
        let mut relayer =
            LightPeer::try_connect_over(tcp_from_str(src, addr), magic).expect("let in");
        let started = Instant::now();
        relayer.send(&Message::Block(Box::new(block)));
        while Message::read_from(&mut relayer.reader, magic).is_ok() {}
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "the connection from {src} wasn't ended"
        );
        assert!(
            node.bans().is_empty(),
            "{src} was banned: {:?}",
            node.bans()
        );
        assert!(LightPeer::try_connect_over(tcp_from_str(src, addr), magic).is_some());
    }
}

/// ADR 0114 (second review C1, L3), from a peer: a format-5 merged block
/// whose AuxPoW proof is valid but for a nonzero `parent_hash` isn't taken,
/// and its sender is banned; the header isn't marked invalid, so the same
/// block with the field zero is still accepted.
#[test]
fn a_peers_block_with_a_nonzero_auxpow_parent_hash_is_refused() {
    use keystead_consensus::auxpow::{mine_auxpow, AUXPOW_CHAIN_ID};
    use keystead_consensus::multi::SHA256D;
    use keystead_consensus::pow::compact_to_target;
    use keystead_node::mempool::Mempool;
    use keystead_node::message::Message;
    let node = new_node();
    mine_on(&node, 2, lock_of(&key(1)));
    let addr = node.listen(localhost()).unwrap();
    let mut good = {
        let chain = lock(&node.chain);
        let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
        keystead_node::miner::build_template_for(
            &chain,
            &Mempool::default(),
            lock_of(&key(1)),
            tip_time + 60,
            &[],
            SHA256D,
        )
        .unwrap()
    };
    assert!(good.header.has_proof_bound_id());
    good.header.nonce = 0;
    let target = compact_to_target(good.header.bits).unwrap();
    let proof = mine_auxpow(&good.header.commitment(), AUXPOW_CHAIN_ID, SHA256D, target).unwrap();
    good.pow_proof = PowProof::AuxPow(Box::new(proof));
    let mut bad = good.clone();
    let PowProof::AuxPow(aux) = &mut bad.pow_proof else {
        unreachable!()
    };
    aux.parent_hash = Hash256([0x5a; 32]);

    let mut liar = LightPeer::try_connect_over(tcp_from_str("127.0.0.9", addr), params().magic)
        .expect("let in");
    liar.send(&Message::Block(Box::new(bad.clone())));
    wait_for("the sender to be banned", || !node.bans().is_empty());
    assert_eq!(lock(&node.chain).height(), 2);
    assert!(lock(&node.chain).entry(&bad.id()).is_none());
    assert!(matches!(
        node.submit_block(&good, None),
        Ok(keystead_node::chain::Accepted::NewTip { .. })
    ));
    assert_eq!(tip(&node), good.id());
}

/// Kept peers (`kstd-node --connect`): dialled at once, and again when the
/// connection is lost, after a wait (here 20 s: the connection held
/// less than 5 minutes, so the backoff wasn't reset). 2026-11-28: the pool's
/// node had lost its link to seed1 and discovery never dialled it again.
#[test]
fn a_kept_peer_is_redialled_after_it_comes_back() {
    let b = new_node();
    let b_addr = b.listen(localhost()).unwrap();
    let a = new_node();
    a.keep_connected(&[b_addr]);
    assert_eq!(a.kept_peers(), vec![b_addr]);
    wait_for("A to dial B at once", || b.peers().len() == 1);
    // Long enough for A's check (every second on regtest) to see the
    // connection, so its loss is a loss, not a failed first dial.
    thread::sleep(Duration::from_millis(2_500));

    // B goes away; A sees it go.
    b.request_shutdown();
    wait_for("A to see B go", || a.peers().is_empty());
    // B comes back on the same address: A dials it again by itself (no
    // discovery running here, no connect call).
    // (B's listener closes on its next pass: the address may take a moment
    // to be free.)
    let back = new_node();
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Err(e) = back.listen(b_addr) {
        assert!(
            Instant::now() < deadline,
            "B's address never came free: {e}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while !back.peers().iter().any(|p| p.inbound) {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for A to redial B"
        );
        thread::sleep(Duration::from_millis(50));
    }
    for node in [&a, &back] {
        node.request_shutdown();
    }
}
