//! Monero blocks, transactions and their extra field as a node sends them
//! (XMR stage 2): hostile bytes, parsed by monero-oxide. Its review asked
//! for these parsers to be fuzzed (its maintainers handled denial-of-service
//! reports privately, with no advisory published).
//!
//! Property: never panics, whatever the bytes; a block that parses writes
//! back to bytes that parse to the same block.
#![no_main]

use libfuzzer_sys::fuzz_target;
use monero_wallet::block::Block;
use monero_wallet::extra::Extra;
use monero_wallet::transaction::{NotPruned, Pruned, Transaction};

fuzz_target!(|data: &[u8]| {
    if let Ok(block) = Block::read(&mut &data[..]) {
        let again = Block::read(&mut &block.serialize()[..]).expect("a written block reads back");
        assert_eq!(again, block);
        let _ = block.hash();
    }
    let _ = Transaction::<NotPruned>::read(&mut &data[..]);
    let _ = Transaction::<Pruned>::read(&mut &data[..]);
    let _ = Extra::read(&mut &data[..]);
});
