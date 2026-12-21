//! Light clients across ADR 0114's upgrade (protocol 29 to 30): until the
//! switch a 30 light client uses 29 nodes as well as 30 ones, and a 29
//! light client (as 0.1.5 wallets connect) is served by a 30 node; once
//! its own best header is just below the switch, the 30 light client stops
//! using 29 nodes, and a 30 node refuses 29 light clients.

use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network, Params};
use keystead_light::peer::Peer;
use keystead_light::{HeaderChain, LightSource};
use keystead_node::chain::Chain;
use keystead_node::node::{lock, Node};
use keystead_node::store::MemoryStore;
use keystead_node::work::template;
use keystead_transport::StaticKey;
use keystead_wallet_core::ChainSource;
use keystead_wire::{Message, HANDSHAKE_PROTOCOL, PROTOCOL_VERSION};

const H: u64 = 12;

fn switch_at(height: u64) -> &'static Params {
    Box::leak(Box::new(Params {
        proof_bound_id_height: height,
        ..Network::Regtest.params().clone()
    }))
}

fn listen(node: &Arc<Node>) -> SocketAddr {
    node.listen("127.0.0.1:0".parse().unwrap()).unwrap()
}

fn mine_to(node: &Node, count: usize) {
    for _ in 0..count {
        let mut block = template(node, LockHash([9; 32])).unwrap();
        mine(&mut block.header, node.params).unwrap();
        node.submit_block(&block, None).unwrap();
    }
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Connects as a 0.1.5 light wallet did: protocol 29 in the field, a plain
/// random nonce, and only a 29 `Version` from the node taken. `None` when
/// the node closes the connection instead.
fn connect_as_29(addr: SocketAddr, magic: [u8; 4]) -> Option<(u32, bool)> {
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let session = keystead_transport::connect(
        stream.try_clone().unwrap(),
        stream,
        &StaticKey::generate().unwrap(),
        magic,
        HANDSHAKE_PROTOCOL,
    )
    .ok()?;
    let (mut reader, mut writer) = (session.reader, session.writer);
    Message::Version {
        protocol: 29,
        height: 0,
        nonce: 0x0015_0000_1234,
        client: true,
        chat: false,
    }
    .write_to(&mut writer, magic)
    .ok()?;
    let Ok(Message::Version { protocol, .. }) = Message::read_from(&mut reader, magic) else {
        return None;
    };
    let verack = matches!(Message::read_from(&mut reader, magic), Ok(Message::Verack));
    // Asked for headers, as 0.1.5 wallets do: answered.
    Message::Verack.write_to(&mut writer, magic).ok()?;
    Message::GetHeaders(vec![])
        .write_to(&mut writer, magic)
        .ok()?;
    let headers = loop {
        match Message::read_from(&mut reader, magic) {
            Ok(Message::Headers(h)) => break !h.is_empty(),
            Ok(_) => continue,
            Err(_) => return None,
        }
    };
    Some((protocol, verack && headers))
}

/// Opens a connection as a 0.1.5 chat app did (protocol 29, `chat`) and
/// keeps it: the session's halves once the node let it in (its `Verack`),
/// `None` when it closed the connection instead.
fn chat_as_29(
    addr: SocketAddr,
    magic: [u8; 4],
) -> Option<(
    keystead_transport::SecureReader<TcpStream>,
    keystead_transport::SecureWriter<TcpStream>,
)> {
    raw_29(addr, magic, true)
}

/// As [`chat_as_29`], for a chat app (`chat`) or a 0.1.5 node.
fn raw_29(
    addr: SocketAddr,
    magic: [u8; 4],
    chat: bool,
) -> Option<(
    keystead_transport::SecureReader<TcpStream>,
    keystead_transport::SecureWriter<TcpStream>,
)> {
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let session = keystead_transport::connect(
        stream.try_clone().unwrap(),
        stream,
        &StaticKey::generate().unwrap(),
        magic,
        HANDSHAKE_PROTOCOL,
    )
    .ok()?;
    let (mut reader, mut writer) = (session.reader, session.writer);
    Message::Version {
        protocol: 29,
        height: 0,
        nonce: 0x0015_0000_5678 + u64::from(chat),
        client: chat,
        chat,
    }
    .write_to(&mut writer, magic)
    .ok()?;
    let Ok(Message::Version { .. }) = Message::read_from(&mut reader, magic) else {
        return None;
    };
    // The node sends its own `Version` first; a peer it refuses is closed
    // before its `Verack`.
    let Ok(Message::Verack) = Message::read_from(&mut reader, magic) else {
        return None;
    };
    Message::Verack.write_to(&mut writer, magic).ok()?;
    Some((reader, writer))
}

/// Eight fresh, routable addresses in `8.8.<net>.0/24`, as a node gossips.
fn gossip(net: u8) -> Vec<keystead_wire::NetAddr> {
    let seen = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    (1..=8u8)
        .map(|i| keystead_wire::NetAddr {
            addr: SocketAddr::from(([8, 8, net, i], 39_333)),
            seen,
        })
        .collect()
}

fn chat_29_peers(node: &Node) -> usize {
    node.peers()
        .iter()
        .filter(|peer| peer.chat && peer.protocol == 29)
        .count()
}

#[test]
fn light_clients_use_both_protocols_until_the_switch_then_only_30() {
    let p = switch_at(H);
    let new = Node::new(Chain::open(Box::new(MemoryStore::default()), p).unwrap()).unwrap();
    let old = Node::new_as_protocol_29(
        Chain::open(Box::new(MemoryStore::default()), switch_at(u64::MAX)).unwrap(),
    )
    .unwrap();
    let (new_addr, old_addr) = (listen(&new), listen(&old));
    old.connect(new_addr).unwrap();
    mine_to(&new, 4);
    wait_for("the 29 node to sync", || {
        lock(&old.chain).tip_hash() == lock(&new.chain).tip_hash()
    });

    // A 30 light client uses either.
    assert_eq!(Peer::connect(old_addr, p.magic, 1).unwrap().protocol(), 29);
    assert_eq!(
        Peer::connect(new_addr, p.magic, 2).unwrap().protocol(),
        PROTOCOL_VERSION
    );
    let source = LightSource::new(HeaderChain::in_memory(p).unwrap(), vec![old_addr, new_addr]);
    assert_eq!(source.tip().unwrap().0, 4);
    let mut connected = source.connected();
    connected.sort();
    let mut both = vec![old_addr, new_addr];
    both.sort();
    assert_eq!(connected, both);

    // A 29 light client is served by the 30 node (its field says 29), and
    // so is a 29 chat app, until the switch.
    assert_eq!(connect_as_29(new_addr, p.magic), Some((29, true)));
    let chat = chat_as_29(new_addr, p.magic).expect("a 29 chat app served before the switch");
    // And a 29 node that will keep its end open once dropped.
    let held = raw_29(new_addr, p.magic, false).expect("a 29 node served before the switch");
    // Before the switch, what it gossips is taken (the control for the
    // check past it, below).
    let mut held = held;
    let before = new.known_addresses();
    let _ = Message::Addr(gossip(3)).write_to(&mut held.1, p.magic);
    wait_for("the 29 node's gossip to be taken", || {
        new.known_addresses() > before
    });
    wait_for("the 29 chat app to be a peer", || chat_29_peers(&new) == 1);

    // The next block is format 5: the 30 light client, once its best
    // header is there, drops the 29 node and uses it no more; the 30 node
    // refuses 29 light clients.
    mine_to(&new, (H - 1 - 4) as usize);
    wait_for("the light client to reach H - 1", || {
        source.tip().is_ok_and(|(h, _)| h == H - 1)
    });
    // Its next rounds of requests leave the 29 node out (dropped when it
    // next connects, which a busy machine may delay by a round).
    wait_for("the light client to drop the 29 node", || {
        let _ = source.tip();
        source.connected() == vec![new_addr]
    });
    assert_eq!(source.tip().unwrap().0, H - 1);
    assert_eq!(source.connected(), vec![new_addr]);
    // The 29 chat app connected before the switch is dropped with the rest.

    wait_for("the 29 chat app to be dropped", || chat_29_peers(&new) == 0);
    assert!(new
        .peers()
        .iter()
        .all(|peer| peer.protocol == PROTOCOL_VERSION));
    assert_eq!(connect_as_29(new_addr, p.magic), None);
    // Chat apps on 29 too (owner, 2026-11-22): a new one is refused.
    // Held open on its side, it gets nothing more: a request is never
    // answered (the node's read may still take it, on Windows).
    let (mut chat_reader, mut chat_writer) = chat;
    let _ = Message::GetHeaders(vec![]).write_to(&mut chat_writer, p.magic);
    loop {
        match Message::read_from(&mut chat_reader, p.magic) {
            Ok(Message::Headers(_)) => panic!("a dropped 29 chat app was answered"),
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    drop((chat_reader, chat_writer));
    // Nor is anything it sends acted on when no answer is due: addresses a
    // node gossips unasked would go straight into the address book.
    let (held_reader, mut held_writer) = held;
    let known = new.known_addresses();
    let _ = Message::Addr(gossip(4)).write_to(&mut held_writer, p.magic);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        new.known_addresses(),
        known,
        "a dropped 29 node was listened to"
    );
    drop((held_reader, held_writer));
    assert!(
        chat_as_29(new_addr, p.magic).is_none(),
        "a 29 chat app refused past the switch"
    );
    assert_eq!(chat_29_peers(&new), 0);

    // Past the switch, it follows the 30 node.
    mine_to(&new, 2);
    let want = {
        let chain = lock(&new.chain);
        (chain.height(), chain.tip_hash())
    };
    wait_for("the light client to follow past the switch", || {
        source.tip().is_ok_and(|t| t == want)
    });
    assert_eq!(source.connected(), vec![new_addr]);

    new.request_shutdown();
    old.request_shutdown();
}
