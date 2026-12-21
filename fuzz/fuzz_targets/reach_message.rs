//! The reachability messages (protocol 31, owner 2026-12-09): `CheckReach`
//! (command 48, a port) and `Reach` (49, a flag), framed and decoded as a
//! node reads them.
//!
//! Property: nothing panics; whatever decodes is the message its command
//! says and re-encodes to the same message. (Where a seed dials is never in
//! the message: only the connection's own address, see node.rs.)
#![no_main]

use keystead_common::Hash256;
use keystead_wire::Message;
use libfuzzer_sys::fuzz_target;

const MAGIC: [u8; 4] = *b"KSTR";

fuzz_target!(|data: &[u8]| {
    let Some((&pick, payload)) = data.split_first() else {
        return;
    };
    let command = if pick & 1 == 0 { 48 } else { 49 };
    let mut frame = Vec::with_capacity(13 + payload.len());
    frame.extend_from_slice(&MAGIC);
    frame.push(command);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&Hash256::sha256d(payload).0[..4]);
    frame.extend_from_slice(payload);
    let Ok(message) = Message::read_from_peer(&mut frame.as_slice(), MAGIC, 31) else {
        return;
    };
    match (&message, command) {
        (Message::CheckReach(_), 48) | (Message::Reach(_), 49) => {}
        _ => panic!("command {command} decoded as {message:?}"),
    }
    let again = Message::read_from(&mut message.frame_for(MAGIC, 31).unwrap().as_slice(), MAGIC)
        .expect("a decoded reach message re-encodes");
    assert_eq!(again, message);
});
