//! Payment links (`keystead:` requests) as the wallet reads them: pasted,
//! clicked, or decoded from a scanned QR code. Hostile text.
//!
//! Property: never panics; a request it read, written as a link again and
//! read back, is the same request.
#![no_main]

use keystead_wallet_core::link;
use libfuzzer_sys::fuzz_target;

const HRP: &str = "rkstd";

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = link::is_link(text);
    let _ = link::display_safe(text);
    let Ok(request) = link::parse(HRP, text) else {
        return;
    };
    // The message read back is already made safe to show, which may be
    // longer than a link allows: only a link that can be written is checked.
    let Ok(rebuilt) = link::build(
        HRP,
        &request.address,
        request.amount,
        request.message.as_deref(),
    ) else {
        return;
    };
    let again = link::parse(HRP, &rebuilt).expect("a link it wrote reads back");
    assert_eq!(again, request);
});
