//! The public API's request handling (`kstd-public-api`,
//! docs/design/public-api.md): a request head from anyone on the internet,
//! then its target parsed for the testnet API and for mainnet's
//! "not launched yet" answers, with every query parameter (`limit`,
//! `before`, `algo`).
//!
//! Property: nothing panics; whatever parses came from a target within the
//! size and character limits, and its parameters are within their bounds.
#![no_main]

use keystead_explorer::http::parse_head;
use keystead_explorer::route::{parse, Parsed, Route, MAX_LIMIT, MAX_TARGET};
use libfuzzer_sys::fuzz_target;

fn check(target: &str, prefix: &str, hrp: &str) {
    let Parsed::Route(route) = parse(target, prefix, hrp) else {
        return;
    };
    assert!(target.len() <= MAX_TARGET, "{target:?}");
    assert!(
        target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/?=&-_".contains(&b)),
        "{target:?}"
    );
    assert!(!target.contains("//"), "{target:?}");
    // A bare-number route is one of the longer-cached listing figures.
    assert!(!route.is_text() || route.is_stats(), "{route:?}");
    match route {
        Route::Blocks { limit, .. } | Route::Address { limit, .. } => {
            assert!((1..=MAX_LIMIT).contains(&limit), "{target:?}");
        }
        Route::Block { height } => assert!(height < 10_000_000_000, "{target:?}"),
        Route::BlockHash { hash } | Route::Tx { txid: hash } | Route::Search { hash } => {
            assert!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            assert_eq!(hash, hash.to_ascii_lowercase());
        }
        Route::Difficulty { algo: Some(a) } | Route::NetworkHashps { algo: Some(a) } => {
            assert!(a < 4, "{target:?}");
        }
        _ => {}
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    // As a whole request head: its target goes on to the routes.
    if let Ok(req) = parse_head(text) {
        check(&req.target, "/testnet/v1", "tkstd");
        check(&req.target, "/mainnet/v1", "kstd");
    }
    // As a target alone, so short inputs reach the routes directly.
    check(text, "/testnet/v1", "tkstd");
    check(text, "/mainnet/v1", "kstd");
});
