//! Solana addresses as the wallet reads them: pasted or scanned. Hostile
//! text.
//!
//! Properties: never panics; an address it accepts prints back to the same
//! text it reads (modulo surrounding whitespace) and to the same 32 bytes;
//! the on-curve check never panics.
#![no_main]

use keystead_sol::parse_address;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(address) = parse_address(text) else {
        return;
    };
    let _ = address.is_on_curve();
    let written = address.to_string();
    assert_eq!(written, text.trim(), "base58 is canonical: one text per address");
    let again = parse_address(&written).expect("an address it wrote reads back");
    assert_eq!(again, address);
});
