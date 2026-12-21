//! Compact block filters, committed in every block header.
//!
//! A filter is a small probabilistic summary of what a block touches: every
//! output lock it creates and every outpoint it spends. A light wallet
//! downloads headers and filters, checks each filter against the header's
//! `filter_root`, and fetches in full every block whose filter matches one
//! of its addresses. Because the filter is committed under proof of work, a
//! server cannot hide a coin by leaving it out: the filter would no longer
//! hash to the header's commitment.
//!
//! The construction is the Golomb-coded set of Bitcoin's BIP158, with the
//! same parameters. A filter never misses an item it contains; it reports
//! an item it does not contain about once in 784,931 lookups, which costs a
//! wallet only an unnecessary block download.

use std::collections::BTreeSet;
use std::hash::Hasher;

use keystead_common::codec::write_bytes;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};
use siphasher::sip::SipHasher24;

use crate::block::{Block, MAX_BLOCK_SIZE};
use crate::tx::{LockHash, OutPoint};

/// Golomb-Rice parameter: the low 19 bits of each delta are stored verbatim.
pub const FILTER_P: u32 = 19;
/// Inverse false-positive rate.
pub const FILTER_M: u64 = 784_931;

const TAG_FILTER: &str = "KSTD/filter/v1";
const TAG_FILTER_HEADER: &str = "KSTD/filter-header/v1";
const TAG_FILTER_KEY: &str = "KSTD/filter-key/v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockFilter {
    /// Number of items in the set.
    count: u32,
    /// Golomb-Rice coded, sorted deltas. Bits are packed most significant
    /// first; unused bits in the last byte are zero.
    data: Vec<u8>,
}

/// Every item a block's filter covers, deduplicated and in a fixed order:
/// each output's 32-byte lock (coinbase included) and each spent outpoint
/// (`txid || vout`, 36 bytes). Wallets match on locks to find payments to
/// them and on outpoints to see their own coins being spent.
pub fn block_items(block: &Block) -> BTreeSet<Vec<u8>> {
    let mut items = BTreeSet::new();
    for tx in &block.txs {
        // A data output has no lock, and is nobody's (ADR 0047).
        for output in tx.outputs.iter().filter(|o| !o.is_data()) {
            items.insert(output.lock.0.to_vec());
        }
        for input in &tx.inputs {
            items.insert(input.prevout.to_bytes());
        }
    }
    items
}

/// The value a block header must carry in `filter_root`: this block's filter
/// hash chained onto the parent's `filter_root`. Chaining means one header
/// vouches for every filter before it. Genesis chains onto 32 zero bytes.
pub fn filter_root(block: &Block, parent_filter_root: &Hash256) -> Hash256 {
    chain_filter_hash(&BlockFilter::for_block(block).hash(), parent_filter_root)
}

/// `Tagged(filter-header, filter_hash || parent_filter_root)`.
pub fn chain_filter_hash(filter_hash: &Hash256, parent_filter_root: &Hash256) -> Hash256 {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(filter_hash.as_bytes());
    buf[32..].copy_from_slice(parent_filter_root.as_bytes());
    Hash256::tagged(TAG_FILTER_HEADER, &buf)
}

/// SipHash-2-4 of `item`, mapped uniformly onto `[0, range)`.
///
/// The key is derived from the block's `prev_hash`. Bitcoin keys by the
/// block's own hash, but here the filter is committed inside that hash, so
/// it cannot be. The parent hash is fixed before the block is built and
/// known to anyone holding the headers, which is all the key needs to be.
///
/// The parent hash is passed through a tagged hash first rather than used
/// directly: its leading bytes are the proof-of-work zeros, so taking them
/// raw would leave most of the key constant from block to block.
fn hash_to_range(key: &Hash256, item: &[u8], range: u64) -> u64 {
    let derived = Hash256::tagged(TAG_FILTER_KEY, key.as_bytes());
    let bytes = derived.as_bytes();
    let k0 = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let k1 = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let mut hasher = SipHasher24::new_with_keys(k0, k1);
    hasher.write(item);
    // Multiply-shift instead of modulo: unbiased enough and division-free.
    ((u128::from(hasher.finish()) * u128::from(range)) >> 64) as u64
}

impl BlockFilter {
    pub fn for_block(block: &Block) -> Self {
        Self::build(&block.header.prev_hash, &block_items(block))
    }

    pub fn build(key: &Hash256, items: &BTreeSet<Vec<u8>>) -> Self {
        // A block cannot hold anywhere near u32::MAX items.
        let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let range = u64::from(count) * FILTER_M;
        let mut values: Vec<u64> = items
            .iter()
            .map(|item| hash_to_range(key, item, range))
            .collect();
        values.sort_unstable();

        let mut bits = BitWriter::default();
        let mut previous = 0u64;
        for value in values {
            let delta = value - previous;
            previous = value;
            // Quotient in unary (that many 1s, then a 0), remainder in P bits.
            for _ in 0..(delta >> FILTER_P) {
                bits.push(true);
            }
            bits.push(false);
            for shift in (0..FILTER_P).rev() {
                bits.push((delta >> shift) & 1 == 1);
            }
        }
        BlockFilter {
            count,
            data: bits.bytes,
        }
    }

    /// The hash chained into block headers.
    pub fn hash(&self) -> Hash256 {
        Hash256::tagged(TAG_FILTER, &self.to_bytes())
    }

    pub fn len(&self) -> usize {
        self.count as usize
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Decodes the sorted values. `None` if the data is malformed. Filters
    /// arrive from untrusted servers, so nothing here trusts `count`.
    fn values(&self) -> Option<Vec<u64>> {
        let count = self.count as usize;
        // Each value takes at least P + 1 bits, so a count the data cannot
        // hold is rejected before anything is allocated.
        if count > self.data.len() * 8 / (FILTER_P as usize + 1) {
            return None;
        }
        let mut bits = BitReader {
            bytes: &self.data,
            position: 0,
        };
        let mut values = Vec::with_capacity(count);
        let mut previous = 0u64;
        for _ in 0..count {
            let mut quotient = 0u64;
            while bits.next()? {
                quotient += 1;
            }
            let mut remainder = 0u64;
            for _ in 0..FILTER_P {
                remainder = (remainder << 1) | u64::from(bits.next()?);
            }
            // The quotient is bounded by the data length (at most a few
            // million bits), so the shift cannot overflow; the sum is checked.
            let delta = (quotient << FILTER_P) | remainder;
            previous = previous.checked_add(delta)?;
            values.push(previous);
        }
        Some(values)
    }

    /// True if any of `queries` is (probably) in the block. `key` is the
    /// block's `prev_hash`. A malformed filter matches nothing; callers
    /// must have checked the filter against the header commitment first.
    pub fn matches_any<'a>(
        &self,
        key: &Hash256,
        queries: impl IntoIterator<Item = &'a [u8]>,
    ) -> bool {
        let Some(values) = self.values() else {
            return false;
        };
        let range = u64::from(self.count) * FILTER_M;
        queries.into_iter().any(|query| {
            values
                .binary_search(&hash_to_range(key, query, range))
                .is_ok()
        })
    }

    pub fn matches_lock(&self, key: &Hash256, lock: &LockHash) -> bool {
        self.matches_any(key, [lock.0.as_slice()])
    }

    pub fn matches_outpoint(&self, key: &Hash256, outpoint: &OutPoint) -> bool {
        self.matches_any(key, [outpoint.to_bytes().as_slice()])
    }
}

impl Encode for BlockFilter {
    fn encode(&self, out: &mut Vec<u8>) {
        self.count.encode(out);
        write_bytes(out, &self.data);
    }
}

impl Decode for BlockFilter {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(BlockFilter {
            count: r.u32()?,
            // A filter is far smaller than the block it describes.
            data: r.bytes(MAX_BLOCK_SIZE)?,
        })
    }
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    /// Bits already used in the last byte (0 means start a new byte).
    used: u8,
}

impl BitWriter {
    fn push(&mut self, bit: bool) {
        if self.used == 0 {
            self.bytes.push(0);
        }
        if bit {
            if let Some(last) = self.bytes.last_mut() {
                *last |= 0x80 >> self.used;
            }
        }
        self.used = (self.used + 1) % 8;
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl BitReader<'_> {
    fn next(&mut self) -> Option<bool> {
        let byte = *self.bytes.get(self.position / 8)?;
        let bit = byte & (0x80 >> (self.position % 8)) != 0;
        self.position += 1;
        Some(bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn items(n: u32) -> BTreeSet<Vec<u8>> {
        (0..n)
            .map(|i| Hash256::sha256(&i.to_le_bytes()).0.to_vec())
            .collect()
    }

    #[test]
    fn siphash_matches_the_reference_vector() {
        // From the SipHash paper: key 00..0f, message 00..0e.
        let key: Vec<u8> = (0u8..16).collect();
        let message: Vec<u8> = (0u8..15).collect();
        let k0 = u64::from_le_bytes(key[..8].try_into().unwrap());
        let k1 = u64::from_le_bytes(key[8..].try_into().unwrap());
        let mut hasher = SipHasher24::new_with_keys(k0, k1);
        hasher.write(&message);
        assert_eq!(hasher.finish(), 0xa129_ca61_49be_45e5);
    }

    #[test]
    fn every_member_matches_and_strangers_do_not() {
        let key = Hash256::sha256(b"parent");
        let members = items(500);
        let filter = BlockFilter::build(&key, &members);
        assert_eq!(filter.len(), 500);
        for item in &members {
            assert!(filter.matches_any(&key, [item.as_slice()]));
        }
        // 2,000 non-members at a 1-in-784,931 false-positive rate: seeing
        // even one would be suspicious, and this input is fixed anyway.
        let strangers: Vec<Vec<u8>> = (1_000u32..3_000)
            .map(|i| Hash256::sha256(&i.to_le_bytes()).0.to_vec())
            .collect();
        assert!(!filter.matches_any(&key, strangers.iter().map(Vec::as_slice)));
    }

    #[test]
    fn filter_depends_on_the_key() {
        let members = items(20);
        let a = BlockFilter::build(&Hash256::sha256(b"a"), &members);
        let b = BlockFilter::build(&Hash256::sha256(b"b"), &members);
        assert_ne!(a, b);
        assert_ne!(a.hash(), b.hash());
    }

    #[test]
    fn empty_filter() {
        let key = Hash256::ZERO;
        let filter = BlockFilter::build(&key, &BTreeSet::new());
        assert!(filter.is_empty());
        assert_eq!(filter.to_bytes(), vec![0u8; 8]);
        assert!(!filter.matches_any(&key, [[1u8; 32].as_slice()]));
    }

    #[test]
    fn size_is_about_21_bits_per_item() {
        let filter = BlockFilter::build(&Hash256::ZERO, &items(1_000));
        let bits_per_item = filter.data.len() * 8 / 1_000;
        assert!((20..=23).contains(&bits_per_item), "{bits_per_item}");
    }

    #[test]
    fn malformed_filters_match_nothing_and_do_not_panic() {
        let key = Hash256::ZERO;
        let query = [1u8; 32];
        // Claims four billion items with no data behind them.
        let lying = BlockFilter {
            count: u32::MAX,
            data: vec![],
        };
        assert!(!lying.matches_any(&key, [query.as_slice()]));
        // Endless unary run.
        let runaway = BlockFilter {
            count: 1,
            data: vec![0xff; 64],
        };
        assert!(!runaway.matches_any(&key, [query.as_slice()]));
        // Truncated mid-value.
        let mut cut = BlockFilter::build(&key, &items(10));
        cut.data.truncate(3);
        assert!(!cut.matches_any(&key, [query.as_slice()]));
    }

    #[test]
    fn chained_root_commits_to_history() {
        let (a, b) = (Hash256::sha256(b"filter a"), Hash256::sha256(b"filter b"));
        let root = Hash256::sha256(b"parent root");
        assert_ne!(chain_filter_hash(&a, &root), chain_filter_hash(&b, &root));
        assert_ne!(
            chain_filter_hash(&a, &root),
            chain_filter_hash(&a, &Hash256::ZERO)
        );
    }

    proptest! {
        #[test]
        fn no_false_negatives_and_round_trip(
            key: [u8; 32],
            raw in proptest::collection::btree_set(proptest::collection::vec(any::<u8>(), 1..40), 0..200),
        ) {
            let key = Hash256(key);
            let filter = BlockFilter::build(&key, &raw);
            for item in &raw {
                prop_assert!(filter.matches_any(&key, [item.as_slice()]));
            }
            let decoded = BlockFilter::from_bytes(&filter.to_bytes()).unwrap();
            prop_assert_eq!(&decoded, &filter);
            prop_assert_eq!(filter.values().map(|v| v.len()), Some(raw.len()));
        }
    }
}
