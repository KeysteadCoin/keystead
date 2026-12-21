//! A swap's recovery note as a restored wallet reads it from the chain
//! (ADR 0090 #4): 80 bytes in a data output, written by anyone. Hostile.
//!
//! Properties: never panics; a plaintext that parses writes back to the
//! same 80 bytes; scanning a data output for notes under many counters
//! never panics, and every note it finds decrypts again under its counter.
#![no_main]

use std::sync::OnceLock;

use keystead_consensus::Network;
use keystead_wallet_core::hd::HdRoot;
use keystead_wallet_core::swap_note::{find_notes, SwapNote, NOTE_LEN};
use keystead_wallet_core::RecoveryPhrase;
use libfuzzer_sys::fuzz_target;

fn root() -> &'static HdRoot {
    static ROOT: OnceLock<HdRoot> = OnceLock::new();
    ROOT.get_or_init(|| {
        let phrase = RecoveryPhrase::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .expect("the BIP-39 test phrase parses");
        HdRoot::new(&phrase, Network::Regtest)
    })
}

fuzz_target!(|data: &[u8]| {
    if let Some(note) = SwapNote::from_bytes(data) {
        let written = note.to_bytes().expect("a parsed amount fits");
        assert_eq!(&written[..], data);
    }
    // Restore scans counters up to the highest known plus twice the
    // lookahead; 64 keeps each run quick.
    for (n, note) in find_notes(root(), data, 0..64) {
        assert_eq!(data.len(), NOTE_LEN);
        assert_eq!(SwapNote::decrypt(root(), n, data), Some(note));
    }
});
