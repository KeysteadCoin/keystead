//! A block filter from an untrusted node, matched against the wallet's
//! queries. A light wallet matches every filter it is sent (after checking
//! it against the header), so a hostile filter must never crash or hang it.
//!
//! Property: never panics; a filter built from items matches each of them.
#![no_main]

use std::collections::BTreeSet;

use keystead_common::{Decode, Hash256};
use keystead_consensus::filter::BlockFilter;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 32 {
        return;
    }
    let (key, rest) = data.split_at(32);
    let key = Hash256(key.try_into().expect("32 bytes"));
    // Hostile filter bytes, queried with slices of the same input.
    if let Ok(filter) = BlockFilter::from_bytes(rest) {
        let queries: Vec<&[u8]> = rest.chunks(20).collect();
        let _ = filter.matches_any(&key, queries.iter().copied());
    }
    // An honest filter over items taken from the input matches each one.
    let items: BTreeSet<Vec<u8>> = rest.chunks(7).take(64).map(<[u8]>::to_vec).collect();
    let filter = BlockFilter::build(&key, &items);
    for item in &items {
        assert!(
            filter.matches_any(&key, [item.as_slice()]),
            "a filter missed its own item"
        );
    }
});
