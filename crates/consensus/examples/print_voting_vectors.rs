//! Prints the contents of `tests/vectors/voting.json`. Run after a
//! deliberate change to the voter draw or the vote message, and review the
//! diff:
//!
//! ```text
//! cargo run -q -p keystead-consensus --example print_voting_vectors
//! ```

use keystead_common::{Amount, Hash256};
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::{Snapshot, Vote};
use keystead_consensus::{LockHash, Network, OutPoint};

fn main() {
    let params = Network::Mainnet.params();
    // Six stakes of 10, 20, ... 60 KSTD with easily reproduced outpoints.
    let stakes: Vec<Stake> = (1u8..=6)
        .map(|n| Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&[n]),
                vout: u32::from(n),
            },
            amount: Amount::from_units(u64::from(n) * 10 * 100_000_000),
            lock: LockHash([7; 32]),
            vote_key: [2; 33],
            reward_lock: LockHash([n; 32]),
            height: 0,
            voter_key: [2; 33],
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        })
        .collect();
    let snapshot = Snapshot::at_period_start(stakes.clone(), 10_000, params);
    let block = Hash256::sha256(b"keystead voting vector");
    let order: Vec<String> = snapshot
        .ranking(&block, 6)
        .iter()
        .map(|s| s.outpoint.vout.to_string())
        .collect();
    let digest = Vote::digest(params.magic, &stakes[0].outpoint, &block, true, 0);
    let reject = Vote::digest(params.magic, &stakes[0].outpoint, &block, false, 0);

    println!("{{");
    println!("  \"description\": \"Keystead voting vectors. Stakes n = 1..6 have outpoint (SHA256([n]), vout n) and amount n*10 KSTD. Produced by the implementation and pinned: a change here is a consensus change.\",");
    println!("  \"block\": \"{block}\",");
    println!("  \"voting_order_by_vout\": [{}],", order.join(", "));
    println!("  \"mainnet_vote_digest_stake1_approve\": \"{digest}\",");
    println!("  \"mainnet_vote_digest_stake1_reject\": \"{reject}\"");
    println!("}}");
}
