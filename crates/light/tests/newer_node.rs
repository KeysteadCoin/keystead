//! A light wallet meeting a node on a newer protocol (2026-12-16): it
//! connects and speaks its own protocol, instead of refusing the node as
//! 0.2.0 to 0.2.4 did.

use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use keystead_consensus::Network;
use keystead_light::peer::Peer;
use keystead_transport::StaticKey;
use keystead_wire::{Message, HANDSHAKE_PROTOCOL, PROTOCOL_VERSION, VERSION_FIELD_PROTOCOL};

/// A node that announces `protocol` in its `Version` nonce and completes
/// the handshake, then holds the connection a moment.
fn node_announcing(protocol: u32) -> (std::net::SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let magic = Network::Regtest.params().magic;
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let session = keystead_transport::accept(
            stream.try_clone().unwrap(),
            stream,
            &StaticKey::generate().unwrap(),
            magic,
            HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let (mut reader, mut writer) = (session.reader, session.writer);
        assert!(matches!(
            Message::read_from(&mut reader, magic),
            Ok(Message::Version { client: true, .. })
        ));
        Message::Version {
            protocol: VERSION_FIELD_PROTOCOL,
            height: 0,
            nonce: (0x4b50 << 48) | (u64::from(protocol) << 32) | 0xabc,
            client: false,
            chat: false,
        }
        .write_to(&mut writer, magic)
        .unwrap();
        Message::Verack.write_to(&mut writer, magic).unwrap();
        let _ = Message::read_from(&mut reader, magic);
        thread::sleep(Duration::from_secs(1));
    });
    (addr, handle)
}

#[test]
fn a_light_wallet_connects_to_a_newer_node_at_its_own_protocol() {
    let (addr, node) = node_announcing(PROTOCOL_VERSION + 1);
    let peer = Peer::connect(addr, Network::Regtest.params().magic, 42)
        .expect("a newer node is not refused");
    assert_eq!(peer.protocol(), PROTOCOL_VERSION);
    node.join().unwrap();
}
