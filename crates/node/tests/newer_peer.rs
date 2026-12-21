//! A peer on a newer protocol than ours (2026-12-16): accepted, both ways,
//! and spoken to at ours. 0.2.0 to 0.2.4 refused any peer above their own
//! protocol, so 0.2.4's bump to 31 split the testnet's 0.2.0 seeds from it.
//! Only a peer older than the minimum is refused.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_consensus::{Network, Params};
use keystead_node::chain::Chain;
use keystead_node::message::{
    Message, HANDSHAKE_PROTOCOL, MIN_PROTOCOL_VERSION, PROOF_BOUND_ID_PROTOCOL, PROTOCOL_VERSION,
    VERSION_FIELD_PROTOCOL,
};
use keystead_node::node::Node;
use keystead_node::store::MemoryStore;
use keystead_transport::{SecureReader, SecureWriter, StaticKey};

fn params() -> &'static Params {
    Network::Regtest.params()
}

fn node() -> Arc<Node> {
    let chain = Chain::open(Box::new(MemoryStore::default()), params()).unwrap();
    Node::new(chain).unwrap()
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A `Version` nonce marked with `protocol`, as `version_nonce` marks ours.
fn marked(protocol: u32, random: u32) -> u64 {
    (0x4b50 << 48) | (u64::from(protocol) << 32) | u64::from(random)
}

type Halves = (SecureReader<TcpStream>, SecureWriter<TcpStream>);

/// The `Version`/`Verack` exchange as a node announcing `protocol`: the
/// field at 29, the protocol in the nonce, as every node since 0.1.6 does.
/// `None` when the other side closes the connection instead of its `Verack`.
fn handshake_as(protocol: u32, (mut reader, mut writer): Halves) -> Option<Halves> {
    let magic = params().magic;
    Message::Version {
        protocol: VERSION_FIELD_PROTOCOL,
        height: 0,
        nonce: marked(protocol, 0x5eed),
        client: false,
        chat: false,
    }
    .write_to(&mut writer, magic)
    .ok()?;
    let Ok(Message::Version { .. }) = Message::read_from(&mut reader, magic) else {
        return None;
    };
    let Ok(Message::Verack) = Message::read_from(&mut reader, magic) else {
        return None;
    };
    Message::Verack.write_to(&mut writer, magic).ok()?;
    Some((reader, writer))
}

/// Dials `addr` as a node announcing `protocol`.
fn dial_as(protocol: u32, addr: SocketAddr) -> Option<Halves> {
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let session = keystead_transport::connect(
        stream.try_clone().unwrap(),
        stream,
        &StaticKey::generate().unwrap(),
        params().magic,
        HANDSHAKE_PROTOCOL,
    )
    .ok()?;
    handshake_as(protocol, (session.reader, session.writer))
}

fn protocols(node: &Node) -> Vec<u32> {
    node.peers().iter().map(|p| p.protocol).collect()
}

#[test]
fn a_newer_node_dialling_in_is_accepted_and_spoken_to_at_ours() {
    let node = node();
    let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    let newer = PROTOCOL_VERSION + 1;
    let (mut reader, mut writer) =
        dial_as(newer, addr).expect("a newer peer is let in, not closed before its Verack");
    wait_for("the peer", || protocols(&node) == [PROTOCOL_VERSION]);
    // What it announced stays visible (getpeerinfo's announced_protocol).
    assert_eq!(node.peers()[0].announced_protocol, newer);
    // The session works past the handshake: asked for headers, it answers,
    // in our protocol's framing.
    let magic = params().magic;
    Message::GetHeaders(vec![])
        .write_to(&mut writer, magic)
        .unwrap();
    loop {
        match Message::read_from(&mut reader, magic) {
            Ok(Message::Headers(_)) => break,
            Ok(_) => continue,
            Err(e) => panic!("the node closed on a newer peer: {e}"),
        }
    }
    // Even the furthest protocol a nonce can carry.
    assert!(dial_as(0xffff, addr).is_some());
}

#[test]
fn a_node_dialling_out_keeps_a_newer_peer() {
    let node = node();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Told when the test has looked, so the connection is held open that
    // long however busy the machine (review L5).
    let (looked, until_looked) = std::sync::mpsc::channel::<()>();
    let newer = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let session = keystead_transport::accept(
            stream.try_clone().unwrap(),
            stream,
            &StaticKey::generate().unwrap(),
            params().magic,
            HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let halves = handshake_as(PROTOCOL_VERSION + 1, (session.reader, session.writer));
        let _ = until_looked.recv_timeout(Duration::from_secs(60));
        halves.is_some()
    });
    node.connect(addr).unwrap();
    wait_for("the outbound peer", || {
        protocols(&node) == [PROTOCOL_VERSION]
    });
    assert_eq!(node.peers()[0].announced_protocol, PROTOCOL_VERSION + 1);
    looked.send(()).unwrap();
    assert!(
        newer.join().unwrap(),
        "the node sent its Verack to a newer peer"
    );
}

#[test]
fn only_a_peer_older_than_the_minimum_is_refused() {
    let node = node();
    let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    // Older than the minimum: the field says it, with a plain nonce.
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let session = keystead_transport::connect(
        stream.try_clone().unwrap(),
        stream,
        &StaticKey::generate().unwrap(),
        params().magic,
        HANDSHAKE_PROTOCOL,
    )
    .unwrap();
    let (mut reader, mut writer) = (session.reader, session.writer);
    let magic = params().magic;
    Message::Version {
        protocol: MIN_PROTOCOL_VERSION - 1,
        height: 0,
        nonce: 0x0015_0000_9999,
        client: false,
        chat: false,
    }
    .write_to(&mut writer, magic)
    .unwrap();
    assert!(matches!(
        Message::read_from(&mut reader, magic),
        Ok(Message::Version { .. })
    ));
    assert!(
        !matches!(Message::read_from(&mut reader, magic), Ok(Message::Verack)),
        "an older peer is closed before the Verack"
    );
    assert!(protocols(&node).is_empty());
    // The oldest this chain still takes is let in: 30 (regtest is past
    // ADR 0114's switch from block 1, which leaves 29 behind on its own).
    // Held open while we look: a closed connection leaves the table.
    let _held = dial_as(PROOF_BOUND_ID_PROTOCOL, addr).expect("a 30 peer is let in");
    wait_for("the 30 peer", || {
        protocols(&node) == [PROOF_BOUND_ID_PROTOCOL]
    });
}
