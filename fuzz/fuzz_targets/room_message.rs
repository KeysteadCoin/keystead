//! Official-channel room messages (`keystead_wire::room`), as relays read
//! posts and wallets read what relays serve: any bytes, filed in any room,
//! checked by the one gate both use.
//!
//! The first byte picks the room the bytes are filed in; the rest is the
//! message. A copy of a real signed post with the input XORed over it is
//! tried too, so the fuzzer also reaches the checks after decoding.
//!
//! Property: never panics; whatever checks re-encodes to the same bytes,
//! and its ID is that of the decoded message; a valid post changed in any
//! byte never checks.
#![no_main]

use ed25519_dalek::SigningKey;
use keystead_common::{Decode, Encode};
use keystead_wire::room::{check, Body, Draft, Network, Room, RoomMessage};
use libfuzzer_sys::fuzz_target;

const NOW: u64 = 1_800_000_000;

fn sample() -> Vec<u8> {
    Draft {
        network: Network::Regtest,
        room: Room::Suggestions,
        time: NOW,
        body: Body::Post {
            text: "Price alerts on the home screen".into(),
        },
    }
    .sign(&SigningKey::from_bytes(&[7; 32]))
    .to_bytes()
}

fn checked(bytes: &[u8], room: Room) {
    if let Ok(message) = check(bytes, Network::Regtest, room, NOW, Some(NOW - 30 * 86_400)) {
        assert_eq!(message.to_bytes(), bytes, "one encoding per message");
        let again = RoomMessage::from_bytes(bytes).expect("checked bytes decode");
        assert_eq!(again.id(), message.id());
        assert_eq!(message.draft.network, Network::Regtest);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let room = Room::ALL[usize::from(pick) % Room::ALL.len()];
    checked(rest, room);
    // The real post with the input over it.
    let mut near = sample();
    let mut changed = false;
    for (byte, x) in near.iter_mut().zip(rest) {
        changed |= *x != 0;
        *byte ^= x;
    }
    if changed {
        assert!(
            check(&near, Network::Regtest, Room::Suggestions, NOW, None).is_err(),
            "a changed post must not check"
        );
    }
    checked(&near, room);
});
