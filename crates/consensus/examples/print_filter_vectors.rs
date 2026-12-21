//! Prints the contents of `tests/vectors/block_filter.json`. Run after a
//! deliberate change to the filter construction, and review the diff:
//!
//! ```text
//! cargo run -q -p keystead-consensus --example print_filter_vectors
//! ```

use std::collections::BTreeSet;

use keystead_common::{Encode, Hash256};
use keystead_consensus::filter::{chain_filter_hash, BlockFilter};

fn main() {
    let key = Hash256::sha256(b"keystead filter vector");
    let mut items: BTreeSet<Vec<u8>> = (0u32..5)
        .map(|i| Hash256::sha256(&i.to_le_bytes()).0.to_vec())
        .collect();
    // One 36-byte item shaped like a spent outpoint: txid, then vout = 7
    // as a little-endian u32.
    let mut outpoint = Hash256::sha256(b"spent txid").0.to_vec();
    outpoint.extend_from_slice(&7u32.to_le_bytes());
    items.insert(outpoint);
    let filter = BlockFilter::build(&key, &items);
    let empty = BlockFilter::build(&Hash256::ZERO, &BTreeSet::new());

    let item_list: Vec<String> = items.iter().map(|i| format!("\"{}\"", hex(i))).collect();
    println!("{{");
    println!("  \"description\": \"Keystead block-filter vectors (BIP158 Golomb-coded set, P=19, M=784931, SipHash-2-4 keyed by the first 16 bytes of Tagged(KSTD/filter-key/v1, key)). Items are five 32-byte locks and one 36-byte outpoint. Produced by the implementation and pinned: a change here is a consensus change.\",");
    println!("  \"key\": \"{key}\",");
    println!("  \"items\": [{}],", item_list.join(", "));
    println!("  \"filter\": \"{}\",", hex(&filter.to_bytes()));
    println!("  \"filter_hash\": \"{}\",", filter.hash());
    println!(
        "  \"filter_root_on_zero_parent\": \"{}\",",
        chain_filter_hash(&filter.hash(), &Hash256::ZERO)
    );
    println!("  \"empty_filter\": \"{}\",", hex(&empty.to_bytes()));
    println!("  \"empty_filter_hash\": \"{}\",", empty.hash());
    println!(
        "  \"genesis_filter_root\": \"{}\"",
        chain_filter_hash(&empty.hash(), &Hash256::ZERO)
    );
    println!("}}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
