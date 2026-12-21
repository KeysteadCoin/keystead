//! Pentest 2026-10 F-12: a hostile node pushing large replies at a light
//! client. Only the replies a request waits for are held, and never more
//! than [`MAX_QUEUED_BYTES`] of them at once.

use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_common::Hash256;
use keystead_consensus::block::{PowProof, ProvenHeader};
use keystead_consensus::monero::MoneroProof;
use keystead_consensus::{BlockHeader, Network};
use keystead_light::peer::{Peer, MAX_QUEUED_BYTES};
use keystead_transport::{SecureReader, SecureWriter, StaticKey};
use keystead_wire::{Message, PROTOCOL_VERSION};

/// One `Headers` message of about 3.9 MB: 39 headers, each with a Monero
/// proof carrying a 100,000-byte coinbase (the proof cap).
fn big_headers() -> Message {
    let header = |n: u32| BlockHeader {
        version: 4,
        prev_hash: Hash256::ZERO,
        merkle_root: Hash256::ZERO,
        filter_root: Hash256::ZERO,
        stake_root: Hash256::ZERO,
        reserved: Hash256::ZERO,
        time: 1_800_000_000,
        bits: 0x207f_ffff,
        algo: 2,
        nonce: u64::from(n),
        extra: Hash256::ZERO,
    };
    Message::Headers(
        (0..39)
            .map(|n| ProvenHeader {
                header: header(n),
                proof: PowProof::Monero(Box::new(MoneroProof {
                    monero_header: vec![16; 64],
                    coinbase: vec![0x5a; 100_000],
                    tx_count: 1,
                    tx_branch: Vec::new(),
                    aux_index: 0,
                    aux_count: 1,
                    aux_branch: Vec::new(),
                })),
            })
            .collect(),
    )
}

type Session = (
    SecureReader<std::net::TcpStream>,
    SecureWriter<std::net::TcpStream>,
);

/// A fake node: shakes hands, then runs `script` on the connection.
fn fake_node(script: impl FnOnce(Session, [u8; 4]) + Send + 'static) -> SocketAddr {
    let magic = Network::Regtest.params().magic;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let session = keystead_transport::accept(
            stream.try_clone().unwrap(),
            stream,
            &StaticKey::generate().unwrap(),
            magic,
            keystead_wire::HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let (mut r, mut w) = (session.reader, session.writer);
        let _client_version = Message::read_from(&mut r, magic).unwrap();
        Message::Version {
            protocol: PROTOCOL_VERSION,
            height: 1_000,
            nonce: 7,
            client: false,
            chat: false,
        }
        .write_to(&mut w, magic)
        .unwrap();
        Message::Verack.write_to(&mut w, magic).unwrap();
        let _verack = Message::read_from(&mut r, magic);
        script((r, w), magic);
    });
    addr
}

/// Unasked replies, pushed between requests, are dropped as they arrive:
/// nothing is held, and the connection still answers the next request.
#[test]
fn unasked_replies_are_not_held() {
    const PUSHES: usize = 20;
    let pushed = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&pushed);
    let addr = fake_node(move |(mut r, mut w), magic| {
        let msg = big_headers();
        for _ in 0..PUSHES {
            if msg.write_to(&mut w, magic).is_err() {
                return;
            }
            counter.fetch_add(1, Ordering::SeqCst);
        }
        // Then honest: answers a ping.
        while let Ok(msg) = Message::read_from(&mut r, magic) {
            if let Message::Ping(n) = msg {
                if Message::Pong(n).write_to(&mut w, magic).is_err() {
                    return;
                }
            }
        }
    });
    let magic = Network::Regtest.params().magic;
    let peer = Peer::connect(addr, magic, 1).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut most = 0;
    while pushed.load(Ordering::SeqCst) < PUSHES {
        assert!(
            Instant::now() < deadline,
            "the node's pushes never went out"
        );
        most = most.max(peer.queued_bytes());
        thread::sleep(Duration::from_millis(5));
    }
    // The last push may still be on its way through the reader.
    thread::sleep(Duration::from_millis(500));
    most = most.max(peer.queued_bytes());
    assert_eq!(most, 0, "unasked replies were held");
    assert!(!peer.is_closed());
    let pong = peer
        .request(&Message::Ping(42), |m| match m {
            Message::Pong(42) => Some(()),
            _ => None,
        })
        .map(|()| true);
    assert_eq!(pong.ok(), Some(true));
}

/// While a request waits, a node answering with many large messages before
/// the reply can't make the client hold more than the byte cap: the reader
/// stops reading until the request takes what is queued.
#[test]
fn replies_to_a_slow_request_stay_under_the_byte_cap() {
    const PUSHES: usize = 12;
    let addr = fake_node(|(mut r, mut w), magic| {
        let Ok(Message::Ping(n)) = Message::read_from(&mut r, magic) else {
            return;
        };
        let msg = big_headers();
        for _ in 0..PUSHES {
            if msg.write_to(&mut w, magic).is_err() {
                return;
            }
        }
        let _ = Message::Pong(n).write_to(&mut w, magic);
        // Stay connected while the client reads.
        thread::sleep(Duration::from_secs(20));
    });
    let magic = Network::Regtest.params().magic;
    let peer = Peer::connect(addr, magic, 1).unwrap();
    let done = AtomicBool::new(false);
    let most = AtomicUsize::new(0);
    let seen = thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                most.fetch_max(peer.queued_bytes(), Ordering::SeqCst);
                thread::sleep(Duration::from_millis(2));
            }
        });
        let mut seen = 0;
        let outcome = peer.request(&Message::Ping(9), |m| match m {
            Message::Pong(9) => Some(()),
            _ => {
                // A slow consumer: the node's messages pile up meanwhile.
                seen += 1;
                thread::sleep(Duration::from_millis(250));
                None
            }
        });
        done.store(true, Ordering::SeqCst);
        outcome.unwrap();
        seen
    });
    assert_eq!(seen, PUSHES, "every message reached the request");
    let most = most.load(Ordering::SeqCst);
    assert!(
        most > 0,
        "nothing was ever queued: the test measured nothing"
    );
    assert!(
        most <= MAX_QUEUED_BYTES,
        "{most} bytes queued, over the {MAX_QUEUED_BYTES}-byte cap"
    );
}
