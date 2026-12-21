//! Swap-board messages (`keystead_wire::offer`), as relays read posts and
//! wallets read what relays serve: any bytes, filed in any of the board's
//! rooms, checked by the one gate both use.
//!
//! The first byte picks the room; the rest is the message. A copy of a real
//! signed offer with the input XORed over it is tried too, so the fuzzer
//! also reaches the checks after decoding.
//!
//! Property: never panics; whatever checks re-encodes to the same bytes,
//! has the ID of its decoded copy and belongs in the room it was filed in;
//! a valid offer changed in any byte never checks.
#![no_main]

use ed25519_dalek::SigningKey;
use keystead_common::{Decode, Encode};
use keystead_wire::offer::{check, Body, Coin, Draft, Network, Offer, SwapMessage, SwapRoom};
use libfuzzer_sys::fuzz_target;

const NOW: u64 = 1_800_000_000;

fn sample() -> Vec<u8> {
    Draft {
        network: Network::Regtest,
        time: NOW,
        body: Body::Offer(Offer {
            maker_gives_kstd: true,
            coin: Coin::Btc,
            kstd_amount: 100 * 100_000_000,
            coin_amount: 214_000,
            maker_key: [2; 33],
            hash: [7; 32],
            maker_window: 1_440,
            taker_window: 72,
            expires: NOW + 86_400,
            fee_txid: [9; 32],
            fee_height: 1_000,
        }),
    }
    .sign(&SigningKey::from_bytes(&[7; 32]))
    .to_bytes()
}

fn checked(bytes: &[u8], room: SwapRoom) {
    if let Ok(message) = check(bytes, Network::Regtest, room, NOW, Some(NOW - 8 * 86_400)) {
        assert_eq!(message.to_bytes(), bytes, "one encoding per message");
        let again = SwapMessage::from_bytes(bytes).expect("checked bytes decode");
        assert_eq!(again.id(), message.id());
        assert_eq!(message.draft.network, Network::Regtest);
        assert_eq!(message.draft.body.room(), room);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let room = SwapRoom::ALL[usize::from(pick) % SwapRoom::ALL.len()];
    checked(rest, room);
    let mut near = sample();
    let mut changed = false;
    for (byte, x) in near.iter_mut().zip(rest) {
        changed |= *x != 0;
        *byte ^= x;
    }
    if changed {
        assert!(
            check(&near, Network::Regtest, SwapRoom::Offers, NOW, None).is_err(),
            "a changed offer must not check"
        );
    }
    checked(&near, room);
});
