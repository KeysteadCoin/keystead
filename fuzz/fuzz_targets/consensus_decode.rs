//! The consensus types that arrive from the network: blocks, headers,
//! transactions, block filters and votes. The first byte picks the type.
//!
//! Property: decoding never panics, and the encoding is unique: anything
//! that decodes from a buffer re-encodes to exactly that buffer. A second
//! encoding of the same value would let one block or transaction travel
//! under different bytes.
#![no_main]

use keystead_common::{Decode, Encode};
use keystead_consensus::filter::BlockFilter;
use keystead_consensus::vote::Vote;
use keystead_consensus::{Block, BlockHeader, Tx};
use libfuzzer_sys::fuzz_target;

fn round_trip<T: Decode + Encode>(bytes: &[u8]) {
    if let Ok(value) = T::from_bytes(bytes) {
        assert_eq!(value.to_bytes(), bytes, "a second encoding decodes");
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&kind, bytes)) = data.split_first() else {
        return;
    };
    match kind % 5 {
        0 => round_trip::<Block>(bytes),
        1 => round_trip::<BlockHeader>(bytes),
        2 => round_trip::<Tx>(bytes),
        3 => round_trip::<BlockFilter>(bytes),
        _ => round_trip::<Vote>(bytes),
    }
});
