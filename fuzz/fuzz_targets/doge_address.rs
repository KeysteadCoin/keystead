//! Dogecoin addresses as the wallet reads them: pasted or scanned. Hostile
//! text.
//!
//! Properties: never panics; an address it accepts on a network writes
//! back, on that network, to text that reads to the same script.
#![no_main]

use keystead_btc::{doge_address, parse_doge_address, DogecoinNetwork};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for network in [
        DogecoinNetwork::Mainnet,
        DogecoinNetwork::Testnet,
        DogecoinNetwork::Regtest,
    ] {
        let Ok(script) = parse_doge_address(text, network) else {
            continue;
        };
        let written = doge_address(&script, network).expect("a parsed script has an address");
        assert_eq!(parse_doge_address(&written, network), Ok(script));
    }
});
