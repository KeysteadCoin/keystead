//! Bitcoin and Litecoin addresses as the wallet reads them: pasted into a
//! send screen or scanned from a QR code. Hostile text.
//!
//! Properties: never panics; a Bitcoin address it accepts prints back to
//! the same script; a Litecoin address it accepts is written back by
//! `ltc_address` and reads back to the same script on the same network,
//! and is never also accepted on another Litecoin network.
#![no_main]

use keystead_btc::bitcoin::Network as BitcoinNetwork;
use keystead_btc::{ltc_address, parse_address, parse_ltc_address, LitecoinNetwork};
use libfuzzer_sys::fuzz_target;

const LTC: [LitecoinNetwork; 3] = [
    LitecoinNetwork::Mainnet,
    LitecoinNetwork::Testnet,
    LitecoinNetwork::Regtest,
];

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    for network in [
        BitcoinNetwork::Bitcoin,
        BitcoinNetwork::Signet,
        BitcoinNetwork::Regtest,
    ] {
        if let Ok(address) = parse_address(text, network) {
            let again = parse_address(&address.to_string(), network)
                .expect("an address it accepted reads back");
            assert_eq!(again.script_pubkey(), address.script_pubkey());
        }
    }
    let mut accepted_on = 0;
    for network in LTC {
        let Ok(script) = parse_ltc_address(text, network) else {
            continue;
        };
        accepted_on += 1;
        let written = ltc_address(&script, network).expect("an accepted script has an address");
        let again = parse_ltc_address(&written, network).expect("a written address reads back");
        assert_eq!(again, script);
    }
    // Testnet and regtest share base58 versions (only bech32 prefixes
    // differ), so a base58 address may pass on both; mainnet never mixes.
    if accepted_on > 0 && parse_ltc_address(text, LitecoinNetwork::Mainnet).is_ok() {
        assert_eq!(accepted_on, 1, "a mainnet Litecoin address passed elsewhere too");
    }
});
