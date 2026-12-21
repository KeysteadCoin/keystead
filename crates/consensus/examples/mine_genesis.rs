//! Finds the genesis nonce for each network. Run after changing any genesis
//! input, then paste the nonces into `params.rs`:
//!
//! ```text
//! cargo run --release -p keystead-consensus --example mine_genesis
//! ```

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use keystead_consensus::pow::check_pow;
use keystead_consensus::Network;

fn main() {
    let threads = thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    for network in Network::ALL {
        let params = network.params();
        let genesis = params.genesis_block();
        let found = AtomicBool::new(false);
        let winner = AtomicU64::new(0);
        thread::scope(|scope| {
            for t in 0..threads {
                let (found, winner) = (&found, &winner);
                let mut header = genesis.header;
                scope.spawn(move || {
                    // Each thread walks its own residue class of nonces.
                    header.nonce = t;
                    while !found.load(Ordering::Relaxed) {
                        if check_pow(&header.commitment(), header.bits, params).is_ok() {
                            winner.store(header.nonce, Ordering::Relaxed);
                            found.store(true, Ordering::Relaxed);
                            return;
                        }
                        header.nonce += threads;
                    }
                });
            }
        });
        let mut header = genesis.header;
        header.nonce = winner.load(Ordering::Relaxed);
        println!(
            "{}: genesis_nonce = {}, hash = {}",
            network.name(),
            header.nonce,
            header.commitment()
        );
    }
}
