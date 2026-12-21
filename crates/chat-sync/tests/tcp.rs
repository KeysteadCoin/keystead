//! The sync engine over real TCP, against regtest nodes started with a
//! chat relay: two people connect and talk, each reading from their own
//! home relay.

use std::sync::Arc;

use keystead_chat_sync::tcp::{AddressPolicy, TcpConnector};
use keystead_chat_sync::{ChatSync, SyncReport};
use keystead_consensus::Network;
use keystead_messaging::{Body, Chat, Received};
use keystead_node::chain::Chain;
use keystead_node::node::{unix_now, Node};
use keystead_node::store::MemoryStore;
use keystead_relay::{Relay, RelayConfig};

fn relay_node(dir: &std::path::Path, name: &str) -> (Arc<Node>, String) {
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    let node = Node::new(chain).unwrap();
    let relay = Relay::open(
        &dir.join(format!("{name}.db")),
        RelayConfig {
            stamp_bits: 8,
            ..RelayConfig::default()
        },
        unix_now(),
    )
    .unwrap();
    assert!(node.enable_relay(relay));
    let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
    (node, addr.to_string())
}

fn texts(report: &SyncReport) -> Vec<String> {
    report
        .received
        .iter()
        .filter_map(|r| match r {
            Received::Message { message, .. } => match &message.body {
                Body::Text(t) => Some(t.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[test]
fn two_wallets_talk_through_relay_nodes_over_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let (node_a, at_a) = relay_node(dir.path(), "a");
    let (node_b, at_b) = relay_node(dir.path(), "b");
    let magic = node_a.params.magic;
    let now = unix_now();

    let mut alex = Chat::create(&dir.path().join("alex.db"), &[1; 32]).unwrap();
    let mut sam = Chat::create(&dir.path().join("sam.db"), &[2; 32]).unwrap();
    alex.set_relays(std::slice::from_ref(&at_a), now).unwrap();
    sam.set_relays(std::slice::from_ref(&at_b), now).unwrap();
    // Relays on this machine: allowed only because this is a local test
    // network; on a real one, a contact's relay must be public.
    let mut alex_sync = ChatSync::new(TcpConnector::new(magic, AddressPolicy::Any));
    let mut sam_sync = ChatSync::new(TcpConnector::new(magic, AddressPolicy::Any));

    // A first round each pins their relays, so the invite and the hello
    // name each mailbox's address on its relay (ADR 0086 item 12).
    alex_sync.sync(&mut alex, now).unwrap();
    sam_sync.sync(&mut sam, now).unwrap();
    let invite = alex.new_invite(now, 3_600).unwrap();
    assert_ne!(invite.addresses, vec![invite.mailbox]);
    let (alex_at_sam, _) = sam.accept_invite(&invite, now).unwrap();
    assert_eq!(sam_sync.sync(&mut sam, now).unwrap().posted, 1);
    let report = alex_sync.sync(&mut alex, now).unwrap();
    assert!(
        matches!(report.received.as_slice(), [Received::Contact { .. }]),
        "{report:?}"
    );
    let sam_at_alex = alex.contacts().unwrap()[0].id;
    let report = sam_sync.sync(&mut sam, now).unwrap();
    // The welcome, then Alex's fallback key (ADR 0041).
    assert!(matches!(
        report.received.as_slice(),
        [Received::Welcome { .. }, Received::Keys { .. }]
    ));

    alex.send(sam_at_alex, Body::Text("over TCP".into()), now)
        .unwrap();
    assert_eq!(alex_sync.sync(&mut alex, now).unwrap().posted, 1);
    assert_eq!(texts(&sam_sync.sync(&mut sam, now).unwrap()), ["over TCP"]);
    sam.send(alex_at_sam, Body::Text("and back".into()), now)
        .unwrap();
    sam_sync.sync(&mut sam, now).unwrap();
    assert_eq!(
        texts(&alex_sync.sync(&mut alex, now).unwrap()),
        ["and back"]
    );
    // Over encrypted connections (ADR 0040), each home relay's node key is
    // pinned with its salt: the key the node keeps.
    assert_eq!(
        alex.relay_key_pins().unwrap(),
        vec![(at_a.clone(), node_a.public_key())]
    );
    assert_eq!(
        sam.relay_key_pins().unwrap(),
        vec![(at_b.clone(), node_b.public_key())]
    );
    // Everything read was deleted from the relays (acknowledgements get no
    // answer, so the last may still be on its way).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for node in [&node_a, &node_b] {
        while node.relay().unwrap().usage().bytes != 0 {
            assert!(std::time::Instant::now() < deadline, "not deleted");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    // With the strict policy (a real network), a contact's relay on this
    // machine is refused: Sam's next message can't go to Alex's relay.
    let mut strict = ChatSync::new(TcpConnector::new(magic, AddressPolicy::PublicOnly));
    sam.send(alex_at_sam, Body::Text("refused".into()), now)
        .unwrap();
    let report = strict.sync(&mut sam, now).unwrap();
    assert_eq!((report.posted, report.unsent), (0, 1));
    assert!(report
        .problems
        .iter()
        .any(|p| p.contains("not a public address")));
    for node in [node_a, node_b] {
        node.request_shutdown();
    }
}

/// A relay double on this machine: the encrypted handshake and versions,
/// then terms naming `challenge` (or, with `None`, its own connection's
/// handshake hash, as an honest relay does). Reports whether a fetch (with
/// a proof) ever came.
fn relay_double(challenge: Option<[u8; 32]>) -> (String, std::sync::mpsc::Receiver<bool>) {
    use keystead_wire::relay::RelayTerms;
    use keystead_wire::{Message, PROTOCOL_VERSION};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().to_string();
    let magic = Network::Regtest.params().magic;
    let (told, fetched) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let key = keystead_transport::StaticKey::generate().unwrap();
        let session = keystead_transport::accept(
            socket.try_clone().unwrap(),
            socket,
            &key,
            magic,
            keystead_wire::HANDSHAKE_PROTOCOL,
        )
        .unwrap();
        let (mut reader, mut writer) = (session.reader, session.writer);
        let mut got_fetch = false;
        while let Ok(msg) = Message::read_from(&mut reader, magic) {
            let reply = match msg {
                Message::Version { .. } => vec![
                    Message::Version {
                        protocol: PROTOCOL_VERSION,
                        height: 0,
                        nonce: 0x0bad,
                        client: false,
                        chat: false,
                    },
                    Message::Verack,
                ],
                Message::GetRelayTerms => vec![Message::RelayTerms(Some(RelayTerms {
                    salt: [5; 32],
                    challenge: challenge.unwrap_or(session.handshake_hash),
                    stamp_bits: 0,
                    max_envelope: 21 * 1024,
                    retention_secs: 3_600,
                }))],
                Message::RelayFetch { .. } => {
                    got_fetch = true;
                    vec![Message::RelayItems {
                        items: Vec::new(),
                        more: false,
                    }]
                }
                _ => vec![],
            };
            for m in reply {
                if m.write_to(&mut writer, magic).is_err() {
                    break;
                }
            }
        }
        let _ = told.send(got_fetch);
    });
    (at, fetched)
}

#[test]
fn terms_made_for_another_connection_are_refused_before_anything_is_signed() {
    use keystead_chat_sync::{Connector, Named};
    let magic = Network::Regtest.params().magic;
    // Someone in between passes on a relay's terms from their own
    // connection to it: the challenge isn't this connection's hash.
    let (at, fetched) = relay_double(Some([9; 32]));
    let mut connector = TcpConnector::new(magic, AddressPolicy::Any);
    let mut link = connector.connect(&at, Named::Own).unwrap();
    let e = link.terms().unwrap_err();
    assert!(e.to_string().contains("isn't for this connection"), "{e}");
    // The connection was dropped, and no proof ever reached the double.
    assert!(!fetched.recv().unwrap());
    // And through the sync engine: the relay is never trusted or read.
    let (at, fetched) = relay_double(Some([9; 32]));
    let dir = tempfile::tempdir().unwrap();
    let mut alex = Chat::create(&dir.path().join("alex.db"), &[1; 32]).unwrap();
    alex.set_relays(std::slice::from_ref(&at), unix_now())
        .unwrap();
    // Nothing pinned: no mailbox can be named yet (ADR 0086 item 12).
    assert!(alex.new_invite(unix_now(), 3_600).is_err());
    let mut sync = ChatSync::new(TcpConnector::new(magic, AddressPolicy::Any));
    let report = sync.sync(&mut alex, unix_now()).unwrap();
    assert!(
        report
            .problems
            .iter()
            .any(|p| p.contains("isn't for this connection")),
        "{report:?}"
    );
    drop(sync);
    assert!(!fetched.recv().unwrap());
    assert!(alex.relay_pins().unwrap().is_empty());
    // The same double naming its own connection's hash is read.
    let (at, _) = relay_double(None);
    let mut link = connector.connect(&at, Named::Own).unwrap();
    assert_eq!(link.terms().unwrap().unwrap().salt, [5; 32]);
}
