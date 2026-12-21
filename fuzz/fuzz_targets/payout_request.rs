//! `kstd-payout`'s request decoding (payout plan §2.13): JSON-RPC calls and
//! batches from pool software, params by position or by name, `sendmany`'s
//! amounts object (duplicate keys seen) and each amount read from its JSON
//! text, never through a float.
//!
//! Properties: nothing panics; a batch gives at most 16 calls; every amount
//! decoded is within the 21,000,000 KSTD supply and prints back to itself;
//! no decoded `sendmany` names an address twice.
#![no_main]

use std::collections::BTreeSet;

use keystead_common::amount::MAX_SUPPLY;
use keystead_pool::payout_service::amount;
use keystead_pool::payout_service::rpc::decode_for_fuzz;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let calls = decode_for_fuzz(data);
    assert!(calls.len() <= 16);
    for (_, decoded) in calls {
        let Ok(outputs) = decoded else { continue };
        let mut seen = BTreeSet::new();
        for (address, units) in outputs {
            assert!(units <= MAX_SUPPLY.units());
            assert_eq!(amount::parse_decimal(&amount::format(units)), Ok(units));
            assert!(seen.insert(address));
        }
    }
    // The amount parser alone, on any text.
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(units) = amount::parse_decimal(text) {
            assert!(units <= MAX_SUPPLY.units());
            assert_eq!(amount::parse_decimal(&amount::format(units)), Ok(units));
        }
    }
});
