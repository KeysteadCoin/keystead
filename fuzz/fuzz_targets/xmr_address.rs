//! Monero addresses as the wallet reads them: pasted or scanned. Hostile
//! text.
//!
//! Properties: never panics; an address it accepts on a network writes
//! back to the text it read (modulo surrounding whitespace), which reads to
//! the same address.
#![no_main]

use keystead_xmr::{parse_address, MoneroNetwork};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for network in [
        MoneroNetwork::Mainnet,
        MoneroNetwork::Stagenet,
        MoneroNetwork::Testnet,
    ] {
        let Ok(address) = parse_address(text, network) else {
            continue;
        };
        let written = address.to_string();
        assert_eq!(written, text.trim(), "Monero's base58 is canonical");
        assert_eq!(parse_address(&written, network), Ok(address));
    }
});
