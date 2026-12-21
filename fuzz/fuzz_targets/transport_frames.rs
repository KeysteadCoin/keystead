//! Encrypted P2P connections (ADR 0040) as a node reads them, from someone
//! hostile:
//! - first byte even: the bytes are the other side's whole handshake, as a
//!   node accepting a connection reads it;
//! - first byte odd: a real handshake is made and one honest frame sent,
//!   then the bytes are what arrives on the connection afterwards, as the
//!   node's reader reads it, and reads again after any error.
//!
//! Property: nothing panics or allocates more than a frame, and nothing the
//! fuzzer makes (without the keys) is ever handed on as plaintext: only the
//! honest frame comes out.
#![no_main]

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;

use keystead_transport::{accept, connect, StaticKey};
use libfuzzer_sys::fuzz_target;

const MAGIC: [u8; 4] = *b"KSTR";
const PROTOCOL: u32 = 5;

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
            match self.rx.recv() {
                Ok(chunk) => self.buf.extend(chunk),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        for (slot, byte) in out.iter_mut().zip(self.buf.drain(..n)) {
            *slot = byte;
        }
        Ok(n)
    }
}

fn pipe() -> (Sender<Vec<u8>>, PipeReader) {
    let (tx, rx) = channel();
    (
        tx,
        PipeReader {
            rx,
            buf: VecDeque::new(),
        },
    )
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, rest)) = data.split_first() else {
        return;
    };
    let server_key = StaticKey::from_private(&[7; 32]);
    if mode % 2 == 0 {
        let _ = accept(rest, io::sink(), &server_key, MAGIC, PROTOCOL);
        return;
    }
    let (to_server, server_in) = pipe();
    let (to_client, client_in) = pipe();
    let inject = to_server.clone();
    let server = thread::spawn(move || {
        accept(server_in, PipeWriter(to_client), &server_key, MAGIC, PROTOCOL)
    });
    let mut client = connect(
        client_in,
        PipeWriter(to_server),
        &StaticKey::from_private(&[9; 32]),
        MAGIC,
        PROTOCOL,
    )
    .expect("an honest handshake");
    let mut session = server.join().unwrap().expect("an honest handshake");
    client.writer.write_all(b"hello").unwrap();
    drop(client);
    let _ = inject.send(rest.to_vec());
    drop(inject);
    let mut got = Vec::new();
    let failed = session.reader.read_to_end(&mut got).is_err();
    assert_eq!(got, b"hello", "a forged frame was accepted");
    if failed {
        let mut more = [0u8; 64];
        assert!(session.reader.read(&mut more).is_err());
    }
});
