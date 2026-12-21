//! Every P2P message, as the node and the light client read it off a
//! socket: framed (magic, command, length, checksum), then decoded. The
//! frame is built correctly here so the fuzzer spends its time on the
//! payload decoders rather than on guessing checksums.
//!
//! Property: decoding never panics, and anything that decodes re-encodes to
//! a message that decodes to the same thing, both as the current protocol
//! and as read from a protocol-29 peer.
#![no_main]

use keystead_common::Hash256;
use keystead_wire::Message;
use libfuzzer_sys::fuzz_target;

const MAGIC: [u8; 4] = *b"KSTR";

fuzz_target!(|data: &[u8]| {
    let Some((&command, payload)) = data.split_first() else {
        return;
    };
    let mut frame = Vec::with_capacity(13 + payload.len());
    frame.extend_from_slice(&MAGIC);
    frame.push(command);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&Hash256::sha256d(payload).0[..4]);
    frame.extend_from_slice(payload);
    // As read from a protocol-29 peer (ADR 0114's upgrade: plain headers
    // in `HeadersBare`): the same property, in that protocol.
    if let Ok(message) = Message::read_from_peer(&mut frame.as_slice(), MAGIC, 29) {
        let mut again = Vec::new();
        message
            .write_for(&mut again, MAGIC, 29)
            .expect("a message read as 29 re-encodes as 29");
        let back =
            Message::read_from_peer(&mut again.as_slice(), MAGIC, 29).expect("and decodes again");
        assert_eq!(back, message);
    }
    let Ok(message) = Message::read_from(&mut frame.as_slice(), MAGIC) else {
        return;
    };
    let mut again = Vec::new();
    message
        .write_to(&mut again, MAGIC)
        .expect("a decoded message re-encodes");
    let back = Message::read_from(&mut again.as_slice(), MAGIC).expect("and decodes again");
    assert_eq!(back, message);
});
