use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::Duration;

use keystead_wire::Message;
use proptest::prelude::*;

use super::*;

const MAGIC: [u8; 4] = *b"KSTR";
const PROTOCOL: u32 = 5;

/// One direction of an in-memory connection: each write arrives as one
/// chunk (our writer sends each frame, and each handshake message, in one).
struct PipeWriter(Sender<Vec<u8>>);

impl Write for PipeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .send(data.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct PipeReader {
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buf.is_empty() {
            match self.rx.recv_timeout(Duration::from_secs(5)) {
                Ok(chunk) => self.buf.extend(chunk),
                // The other end is gone: end of stream.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                Err(_) => return Err(io::Error::from(io::ErrorKind::TimedOut)),
            }
        }
        let n = out.len().min(self.buf.len());
        for (slot, byte) in out.iter_mut().zip(self.buf.drain(..n)) {
            *slot = byte;
        }
        Ok(n)
    }
}

fn pipe() -> (PipeWriter, PipeReader) {
    let (tx, rx) = channel();
    (
        PipeWriter(tx),
        PipeReader {
            rx,
            buf: VecDeque::new(),
        },
    )
}

/// What the man in the middle does to the client's chunks (handshake
/// messages 1 and 3 are chunks 0 and 1; frames follow): forwarded as they
/// are, or changed, held back, repeated or swapped.
type Meddle = Box<dyn FnMut(usize, Vec<u8>) -> Vec<Vec<u8>> + Send>;

type Pair = (
    Result<Session<PipeReader, PipeWriter>, TransportError>,
    Result<Session<PipeReader, PipeWriter>, TransportError>,
);

/// A client and a server connected through a man in the middle on the
/// client-to-server direction, with their own magic and protocol.
fn pair_with(
    client: ([u8; 4], u32),
    server: ([u8; 4], u32),
    server_key: StaticKey,
    mut meddle: Meddle,
) -> Pair {
    let (c_out, m_in) = pipe();
    let (mut m_out, s_in) = pipe();
    let (s_out, c_in) = pipe();
    thread::spawn(move || {
        let mut i = 0;
        while let Ok(chunk) = m_in.rx.recv() {
            for out in meddle(i, chunk) {
                if m_out.write_all(&out).is_err() {
                    return;
                }
            }
            i += 1;
        }
    });
    let srv = thread::spawn(move || accept(s_in, s_out, &server_key, server.0, server.1));
    let cli = connect(
        c_in,
        c_out,
        &StaticKey::generate().unwrap(),
        client.0,
        client.1,
    );
    (cli, srv.join().unwrap())
}

fn pair(meddle: Meddle) -> Pair {
    pair_with(
        (MAGIC, PROTOCOL),
        (MAGIC, PROTOCOL),
        StaticKey::generate().unwrap(),
        meddle,
    )
}

fn honest() -> Meddle {
    Box::new(|_, chunk| vec![chunk])
}

#[test]
fn both_sides_agree_and_carry_messages_both_ways() {
    let server_key = StaticKey::generate().unwrap();
    let server_public = server_key.public();
    let (cli, srv) = pair_with((MAGIC, PROTOCOL), (MAGIC, PROTOCOL), server_key, honest());
    let (mut cli, mut srv) = (cli.unwrap(), srv.unwrap());
    // The client learns the server's identity; both share one hash.
    assert_eq!(cli.remote, server_public);
    assert_ne!(srv.remote, server_public);
    assert_eq!(cli.handshake_hash, srv.handshake_hash);
    // P2P messages, small and spanning many frames, each way.
    let hashes: Vec<_> = (0..500u32)
        .map(|n| keystead_common::Hash256::sha256(&n.to_le_bytes()))
        .collect();
    for msg in [Message::Ping(7), Message::Inv(hashes)] {
        msg.write_to(&mut cli.writer, MAGIC).unwrap();
        assert_eq!(Message::read_from(&mut srv.reader, MAGIC).unwrap(), msg);
        msg.write_to(&mut srv.writer, MAGIC).unwrap();
        assert_eq!(Message::read_from(&mut cli.reader, MAGIC).unwrap(), msg);
    }
    let big: Vec<u8> = (0..300_000u32).map(|n| n as u8).collect();
    cli.writer.write_all(&big).unwrap();
    let mut back = vec![0u8; big.len()];
    srv.reader.read_exact(&mut back).unwrap();
    assert_eq!(back, big);
    // Nothing on the wire is the plaintext: a fresh nonce per frame.
    let a = &mut cli.writer;
    a.write_all(b"same").unwrap();
    a.write_all(b"same").unwrap();
    let mut two = [0u8; 8];
    srv.reader.read_exact(&mut two).unwrap();
    assert_eq!(&two, b"samesame");
}

#[test]
fn a_wallet_key_is_new_for_every_connection() {
    let server_key = StaticKey::generate().unwrap();
    let first = pair_with(
        (MAGIC, PROTOCOL),
        (MAGIC, PROTOCOL),
        StaticKey::from_private(server_key.private()),
        honest(),
    );
    let second = pair_with((MAGIC, PROTOCOL), (MAGIC, PROTOCOL), server_key, honest());
    let (a, b) = (first.1.unwrap(), second.1.unwrap());
    assert_ne!(a.remote, b.remote);
    assert_ne!(a.handshake_hash, b.handshake_hash);
    // The server is the same one both times.
    assert_eq!(first.0.unwrap().remote, second.0.unwrap().remote);
}

#[test]
fn another_network_or_protocol_never_connects() {
    for (client, server) in [
        ((MAGIC, PROTOCOL), (*b"KSTT", PROTOCOL)),
        ((MAGIC, PROTOCOL), (MAGIC, PROTOCOL + 1)),
    ] {
        let (cli, srv) = pair_with(client, server, StaticKey::generate().unwrap(), honest());
        // The client finds out at the second message, and so the server,
        // which never gets the third.
        assert!(matches!(cli, Err(TransportError::Handshake(_))), "{cli:?}");
        assert!(srv.is_err());
    }
}

#[test]
fn a_changed_handshake_never_connects() {
    for (at, byte) in [(0, 5), (1, 40), (1, 2)] {
        let (_, srv) = pair(Box::new(move |i, mut chunk| {
            if i == at {
                chunk[byte] ^= 1;
            }
            vec![chunk]
        }));
        assert!(srv.is_err(), "chunk {at} byte {byte}");
    }
}

#[test]
fn a_plaintext_peer_is_refused_at_once() {
    // An old node's Version, unencrypted.
    let (mut to_server, s_in) = pipe();
    let (s_out, _c_in) = pipe();
    Message::Version {
        protocol: 4,
        height: 0,
        nonce: 1,
        client: false,
        chat: false,
    }
    .write_to(&mut to_server, MAGIC)
    .unwrap();
    let got = accept(
        s_in,
        s_out,
        &StaticKey::generate().unwrap(),
        MAGIC,
        PROTOCOL,
    );
    assert!(matches!(
        got,
        Err(TransportError::Handshake(
            "not a Keystead encrypted handshake"
        ))
    ));
}

/// Sends `frames` frames from the client through `meddle`, and returns what
/// the server read before the first error (and whether there was one).
fn through(meddle: Meddle, frames: usize) -> (Vec<u8>, bool) {
    let (cli, srv) = pair(meddle);
    let (mut cli, mut srv) = (cli.unwrap(), srv.unwrap());
    for n in 0..frames {
        cli.writer.write_all(&[n as u8; 10]).unwrap();
    }
    drop(cli);
    let mut got = Vec::new();
    let failed = srv.reader.read_to_end(&mut got).is_err();
    (got, failed)
}

#[test]
fn frames_changed_dropped_repeated_or_reordered_end_the_connection() {
    // Honest: all three arrive, and the end is clean.
    let (got, failed) = through(honest(), 3);
    assert_eq!(got.len(), 30);
    assert!(!failed);
    // Chunk 2 is the first frame, chunk 3 the second.
    let cases: Vec<(&str, Meddle)> = vec![
        (
            "changed",
            Box::new(|i, mut c| {
                if i == 3 {
                    let last = c.len() - 1;
                    c[last] ^= 1;
                }
                vec![c]
            }),
        ),
        (
            "dropped",
            Box::new(|i, c| if i == 3 { vec![] } else { vec![c] }),
        ),
        (
            "repeated",
            Box::new(|i, c| if i == 3 { vec![c.clone(), c] } else { vec![c] }),
        ),
        ("reordered", {
            let mut held = None;
            Box::new(move |i, c| match i {
                2 => {
                    held = Some(c);
                    vec![]
                }
                3 => vec![c, held.take().unwrap()],
                _ => vec![c],
            })
        }),
        (
            "too short",
            Box::new(|i, c| {
                if i == 3 {
                    vec![vec![0, 5, 1, 2, 3, 4, 5]]
                } else {
                    vec![c]
                }
            }),
        ),
        (
            "cut off",
            Box::new(|i, c| {
                if i == 3 {
                    vec![c[..c.len() - 1].to_vec()]
                } else {
                    vec![c]
                }
            }),
        ),
    ];
    for (what, meddle) in cases {
        let (got, failed) = through(meddle, 3);
        assert!(failed, "{what}");
        // Only what came before the meddling is handed on: the first frame
        // (none when it is the one swapped), and for a repeat, the genuine
        // copy of the second.
        let before = match what {
            "repeated" => 20,
            "reordered" => 0,
            _ => 10,
        };
        assert_eq!(got.len(), before, "{what}");
        assert!(got.iter().take(10).all(|b| *b == 0), "{what}");
    }
}

#[test]
fn after_a_bad_frame_every_read_fails_and_nothing_more_is_handed_on() {
    // The second frame is changed in transit; it is shorter than what was
    // read of the first, which once made the reader hand on raw bytes or
    // panic when read again.
    let (cli, srv) = pair(Box::new(|i, mut c| {
        if i == 3 {
            let last = c.len() - 1;
            c[last] ^= 1;
        }
        vec![c]
    }));
    let (mut cli, mut srv) = (cli.unwrap(), srv.unwrap());
    cli.writer.write_all(&[1; 10]).unwrap();
    cli.writer.write_all(&[2; 3]).unwrap();
    cli.writer.write_all(&[3; 10]).unwrap();
    let mut first = [0u8; 10];
    srv.reader.read_exact(&mut first).unwrap();
    assert_eq!(first, [1; 10]);
    let mut buf = [0u8; 32];
    for _ in 0..4 {
        let e = srv.reader.read(&mut buf).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }
    assert_eq!(buf, [0; 32]);
}

#[test]
fn frames_at_their_smallest_and_largest() {
    let sizes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&sizes);
    let (cli, srv) = pair(Box::new(move |_, c| {
        seen.lock().unwrap().push(c.len());
        vec![c]
    }));
    let (mut cli, mut srv) = (cli.unwrap(), srv.unwrap());
    let data: Vec<u8> = (0..MAX_CHUNK * 2 + 2).map(|n| n as u8).collect();
    cli.writer.write_all(&data[..1]).unwrap();
    cli.writer.write_all(&data[1..]).unwrap();
    let mut back = vec![0u8; data.len()];
    srv.reader.read_exact(&mut back).unwrap();
    assert_eq!(back, data);
    // After the handshake's two messages: a 1-byte frame (17 bytes of
    // ciphertext), two full ones (65,535) and the last byte.
    let sizes = sizes.lock().unwrap();
    assert_eq!(sizes[2..], [2 + 17, 2 + MAX_FRAME, 2 + MAX_FRAME, 2 + 17]);
}

#[test]
fn after_a_failed_write_every_write_fails() {
    let (cli, srv) = pair(honest());
    let (mut cli, srv) = (cli.unwrap(), srv.unwrap());
    // The other side goes away; writes start failing once that is seen.
    drop(srv);
    let mut failed = false;
    for _ in 0..200 {
        if cli.writer.write_all(b"hello").is_err() {
            failed = true;
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(failed);
    let e = cli.writer.write(b"again").unwrap_err();
    assert!(e.to_string().contains("already failed"), "{e}");
    assert!(cli.writer.flush().is_err());
}

#[test]
fn over_tcp_with_timeouts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let key = StaticKey::generate().unwrap();
    let public = key.public();
    let server = thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut session = accept(s.try_clone().unwrap(), s, &key, MAGIC, PROTOCOL).unwrap();
        let msg = Message::read_from(&mut session.reader, MAGIC).unwrap();
        msg.write_to(&mut session.writer, MAGIC).unwrap();
    });
    let s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut session = connect(
        s.try_clone().unwrap(),
        s,
        &StaticKey::generate().unwrap(),
        MAGIC,
        PROTOCOL,
    )
    .unwrap();
    assert_eq!(session.remote, public);
    Message::Pong(9)
        .write_to(&mut session.writer, MAGIC)
        .unwrap();
    assert_eq!(
        Message::read_from(&mut session.reader, MAGIC).unwrap(),
        Message::Pong(9)
    );
    server.join().unwrap();
    // The halves can live on different threads.
    fn sendable<T: Send>() {}
    sendable::<SecureReader<TcpStream>>();
    sendable::<SecureWriter<TcpStream>>();
}

#[test]
fn a_key_comes_back_from_its_private_half_and_never_shows_it() {
    let key = StaticKey::generate().unwrap();
    let again = StaticKey::from_private(key.private());
    assert_eq!(again.public(), key.public());
    assert_ne!(StaticKey::generate().unwrap().public(), key.public());
    let shown = format!("{key:?}");
    assert!(!shown.contains(&hex(key.private())));
    assert!(shown.contains(&hex(&key.public())));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn any_writes_read_back_the_same(sizes in prop::collection::vec(1usize..200_000, 1..6)) {
        let (cli, srv) = pair(honest());
        let (mut cli, mut srv) = (cli.unwrap(), srv.unwrap());
        let data: Vec<u8> = (0..sizes.iter().sum::<usize>()).map(|n| (n * 7) as u8).collect();
        let reader = thread::spawn(move || {
            let mut got = Vec::new();
            srv.reader.read_to_end(&mut got).unwrap();
            got
        });
        let mut at = 0;
        for size in sizes {
            cli.writer.write_all(&data[at..at + size]).unwrap();
            at += size;
        }
        drop(cli);
        prop_assert_eq!(reader.join().unwrap(), data);
    }
}

#[test]
fn a_peer_trickling_its_handshake_runs_out_of_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        let started = std::time::Instant::now();
        let reader =
            DeadlineReader::new(s.try_clone().unwrap(), started + Duration::from_millis(400));
        let got = accept(reader, s, &StaticKey::generate().unwrap(), MAGIC, PROTOCOL);
        (got.is_err(), started.elapsed())
    });
    // A plausible length, then a byte every 100 ms: each read is quick, the
    // whole handshake never is.
    let mut s = TcpStream::connect(addr).unwrap();
    let _ = s.write_all(&[0, 32]);
    for _ in 0..15 {
        if s.write_all(&[7]).is_err() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let (failed, took) = server.join().unwrap();
    assert!(failed);
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[test]
fn once_cleared_a_deadline_no_longer_ends_a_quiet_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (s, _) = listener.accept().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        let reader = DeadlineReader::new(s.try_clone().unwrap(), deadline);
        let mut session =
            accept(reader, s, &StaticKey::generate().unwrap(), MAGIC, PROTOCOL).unwrap();
        session.reader.get_mut().clear_deadline().unwrap();
        // Well past the deadline.
        Message::read_from(&mut session.reader, MAGIC).unwrap()
    });
    let s = TcpStream::connect(addr).unwrap();
    let mut session = connect(
        s.try_clone().unwrap(),
        s,
        &StaticKey::generate().unwrap(),
        MAGIC,
        PROTOCOL,
    )
    .unwrap();
    thread::sleep(Duration::from_millis(800));
    Message::Ping(3)
        .write_to(&mut session.writer, MAGIC)
        .unwrap();
    assert_eq!(server.join().unwrap(), Message::Ping(3));
}
