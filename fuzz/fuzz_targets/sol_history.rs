//! A Solana server's answers about an address's history (phase 8): a page
//! of `getSignaturesForAddress` and a `getTransaction` result, as the
//! wallet reads them before two operators' answers are compared. Hostile
//! JSON.
//!
//! Property: never panics; an accepted page is within its bound and every
//! id is 64 bytes; an accepted transaction moves money one way at most, and
//! a failed one never counts as a plain transfer.
#![no_main]

use keystead_sol::history::{read_signatures, read_transaction, MAX_PAGE};
use keystead_sol::SolAddress;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) else {
        return;
    };
    if let Ok(page) = read_signatures(&value) {
        assert!(page.len() <= MAX_PAGE);
        for sig in &page {
            assert_eq!(bs58::decode(&sig.id).into_vec().map(|b| b.len()).ok(), Some(64));
        }
    }
    // The seeds name addresses made of one repeated byte.
    for byte in [1u8, 7] {
        if let Ok(effect) = read_transaction(&value, &SolAddress::from_bytes([byte; 32])) {
            assert!(effect.sent == 0 || effect.received == 0);
            assert!(!(effect.failed && effect.plain_transfer));
        }
    }
});
