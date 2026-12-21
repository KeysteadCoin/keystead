//! Ethereum addresses as the wallet reads them: pasted or scanned. Hostile
//! text.
//!
//! Properties: never panics; an address it accepts prints back (EIP-55) to
//! text that reads to the same 20 bytes with no warning, and to the input
//! itself, modulo surrounding whitespace, whenever the input carried a
//! checksum.
#![no_main]

use keystead_eth::parse_address;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(parsed) = parse_address(text) else {
        return;
    };
    let written = parsed.address.to_string();
    if parsed.warning.is_none() && written[2..].bytes().any(|b| b.is_ascii_alphabetic()) {
        assert_eq!(
            &written[2..],
            &text.trim()[2..],
            "a checksummed input is EIP-55's form"
        );
    }
    let again = parse_address(&written).expect("an address it wrote reads back");
    assert_eq!(again.address, parsed.address);
    // EIP-55's form can come out in one case (its own example
    // 0x52908400098527886E0F7030069857D2E4169EE7): that reads as unchecked
    // and warns, as it should. Mixed case always carries the checksum.
    let letters = || written[2..].bytes().filter(|b| b.is_ascii_alphabetic());
    let mixed =
        letters().any(|b| b.is_ascii_lowercase()) && letters().any(|b| b.is_ascii_uppercase());
    if mixed {
        assert_eq!(
            again.warning, None,
            "EIP-55's mixed-case form carries its checksum"
        );
    }
});
