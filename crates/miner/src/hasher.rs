//! SHA-256d header hashing, arranged for speed.
//!
//! A header is 217 bytes and only the 8-byte nonce changes between tries;
//! in header v4 it sits before the 32-byte `extra` field, not at the end.
//! SHA-256 works in 64-byte blocks, so the first 128 bytes (which end
//! before the nonce) are absorbed once ("midstate") and each try only
//! processes the remaining 89 bytes plus the second hash: three
//! compressions instead of five.
//!
//! This must produce exactly `BlockHeader::hash()`; a test pins that.

use keystead_common::Encode;
use keystead_consensus::block::HEADER_SIZE;
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::BlockHeader;
use sha2::{Digest, Sha256};

/// Bytes of the header absorbed once per job.
const PREFIX: usize = 128;
/// The rest: the end of the reserved field, time, bits, algo, the nonce,
/// then `extra`.
const TAIL: usize = HEADER_SIZE - PREFIX;
/// Where the nonce starts within the tail: it is followed only by the
/// 32-byte `extra` field (spec §4).
const NONCE_AT: usize = TAIL - 32 - 8;

#[derive(Clone)]
pub struct HeaderHasher {
    midstate: Sha256,
    tail: [u8; TAIL],
    /// Target as big-endian bytes; a hash wins if it is `<=` this.
    target: [u8; 32],
}

impl HeaderHasher {
    /// `None` if the header's difficulty bits are malformed.
    pub fn new(header: &BlockHeader) -> Option<Self> {
        let bytes = header.to_bytes();
        debug_assert_eq!(bytes.len(), HEADER_SIZE);
        let mut midstate = Sha256::new();
        midstate.update(&bytes[..PREFIX]);
        let mut tail = [0u8; TAIL];
        tail.copy_from_slice(&bytes[PREFIX..]);
        let mut target = [0u8; 32];
        compact_to_target(header.bits)?.to_big_endian(&mut target);
        Some(HeaderHasher {
            midstate,
            tail,
            target,
        })
    }

    /// The same hasher, winning at `target` instead (a pool's share target,
    /// never harder than the header's own).
    pub fn with_target(mut self, target: primitive_types::U256) -> Self {
        let mut own = [0u8; 32];
        target.to_big_endian(&mut own);
        // Big-endian bytes compare like the numbers: the easier one wins.
        self.target = self.target.max(own);
        self
    }

    /// The header's hash with `nonce` in place.
    pub fn hash(&mut self, nonce: u64) -> [u8; 32] {
        self.tail[NONCE_AT..NONCE_AT + 8].copy_from_slice(&nonce.to_le_bytes());
        let mut first = self.midstate.clone();
        first.update(self.tail);
        Sha256::digest(first.finalize()).into()
    }

    /// True if `nonce` makes the header meet its target.
    pub fn wins(&mut self, nonce: u64) -> bool {
        // Big-endian byte arrays compare like the numbers they encode.
        self.hash(nonce) <= self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::pow::check_pow;
    use keystead_consensus::Network;

    #[test]
    fn matches_the_consensus_hash_for_any_nonce() {
        let mut header = Network::Mainnet.params().genesis_block().header;
        // Every byte after the nonce set, so writing the nonce anywhere but
        // its own place shows.
        header.extra = keystead_common::Hash256([0xa5; 32]);
        let mut hasher = HeaderHasher::new(&header).unwrap();
        for nonce in [0, 1, 0xff, 0x0102_0304_0506_0708, u64::MAX, header.nonce] {
            header.nonce = nonce;
            assert_eq!(hasher.hash(nonce), header.commitment().0, "nonce {nonce}");
        }
    }

    #[test]
    fn agrees_with_consensus_about_what_wins() {
        for network in Network::ALL {
            let params = network.params();
            let mut header = params.genesis_block().header;
            let mut hasher = HeaderHasher::new(&header).unwrap();
            // The genesis nonce is a known winner.
            assert!(hasher.wins(header.nonce));
            for nonce in 0..200u64 {
                header.nonce = nonce;
                let consensus = check_pow(&header.commitment(), header.bits, params).is_ok();
                assert_eq!(
                    hasher.wins(nonce),
                    consensus,
                    "{} nonce {nonce}",
                    network.name()
                );
            }
        }
    }

    #[test]
    fn rejects_malformed_difficulty() {
        let mut header = Network::Regtest.params().genesis_block().header;
        header.bits = 0;
        assert!(HeaderHasher::new(&header).is_none());
    }
}
