//! Monero's formats and hashes, as Monero merged mining needs them
//! (`docs/spec/multi-algo.md` §8.3, ADR 0071): the miner transaction, its
//! hash, the transaction tree and the block hashing blob that RandomX runs
//! on. Keccak-256 comes from RustCrypto's `sha3`; nothing here is Monero
//! cryptography of our own.
//!
//! Parsing is pinned to the miner-transaction format Monero uses today
//! ([`MinerTx::parse`]): a Monero hard fork that changes it needs a matching
//! KSTD update (§11). Everything here is hostile input: lengths are checked
//! before use, and nothing is allocated from a length the input claims.

use std::ops::Range;

use keystead_common::codec::{write_len, Decode, DecodeError, Encode, Reader};
use keystead_common::Hash256;
use primitive_types::U256;
use sha3::{Digest, Keccak256};

use crate::error::BlockError;
use crate::multi::{meets_target, ByteOrder};

/// Monero's `cn_fast_hash`.
pub fn keccak256(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

/// Caps (§2, §8.3): the Monero block header, the miner transaction, the
/// block's transaction count and the transaction branch.
pub const MAX_MONERO_HEADER: usize = 256;
pub const MAX_MONERO_COINBASE: usize = 100_000;
pub const MAX_TX_COUNT: u64 = 1 << 20;
pub const MAX_TX_BRANCH: usize = 32;

/// Reads Monero's varint (7 bits a byte, low first). Refuses a non-minimal
/// encoding (a final zero byte after the first, as Monero does) and
/// anything over 64 bits.
pub fn read_varint(bytes: &[u8], at: &mut usize) -> Result<u64, &'static str> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*at).ok_or("truncated")?;
        *at += 1;
        if byte == 0 && shift > 0 {
            return Err("a non-minimal varint");
        }
        let low = u64::from(byte & 0x7f);
        if shift == 63 && low > 1 {
            return Err("a varint over 64 bits");
        }
        value |= low << shift;
        if byte < 0x80 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            return Err("a varint over 64 bits");
        }
    }
}

/// Writes Monero's varint.
pub fn write_varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push((n as u8 & 0x7f) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take<'a>(bytes: &'a [u8], at: &mut usize, n: usize) -> Result<&'a [u8], &'static str> {
    let end = at.checked_add(n).ok_or("truncated")?;
    let out = bytes.get(*at..end).ok_or("truncated")?;
    *at = end;
    Ok(out)
}

/// The format table (§8.3 rule 1): the only miner-transaction shape
/// accepted. Version 2; one input, the generating input (tag 0xff); outputs
/// to a key (tag 2, a 32-byte key) or to a tagged key (tag 3, a key and a
/// view tag); RingCT type 0 (none), so nothing follows it.
const TX_VERSION: u64 = 2;
const INPUT_GEN: u8 = 0xff;
const OUTPUT_TO_KEY: u8 = 2;
const OUTPUT_TO_TAGGED_KEY: u8 = 3;
const RCT_TYPE_NULL: u8 = 0;

/// A Monero miner transaction, parsed against the format table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MinerTx {
    /// The transaction prefix: everything up to and including `extra`.
    pub prefix: Range<usize>,
    /// The `tx_extra` bytes, within the transaction.
    pub extra: Range<usize>,
    /// The Monero height in the generating input.
    pub height: u64,
}

impl MinerTx {
    /// Parses a whole miner transaction; any byte left over is refused.
    pub fn parse(tx: &[u8]) -> Result<MinerTx, &'static str> {
        let (parsed, len) = MinerTx::parse_prefix(tx)?;
        if len != tx.len() {
            return Err("bytes after the miner transaction");
        }
        Ok(parsed)
    }

    /// Parses the miner transaction at the start of `bytes` and returns it
    /// with its length (a Monero block carries more after it).
    pub fn parse_prefix(tx: &[u8]) -> Result<(MinerTx, usize), &'static str> {
        let mut at = 0;
        if read_varint(tx, &mut at)? != TX_VERSION {
            return Err("a miner transaction version other than 2");
        }
        read_varint(tx, &mut at)?; // unlock time
        if read_varint(tx, &mut at)? != 1 {
            return Err("a miner transaction without exactly one input");
        }
        if take(tx, &mut at, 1)?[0] != INPUT_GEN {
            return Err("a miner transaction's input isn't a generating input");
        }
        let height = read_varint(tx, &mut at)?;
        let outputs = read_varint(tx, &mut at)?;
        for _ in 0..outputs {
            read_varint(tx, &mut at)?; // amount
            match take(tx, &mut at, 1)?[0] {
                OUTPUT_TO_KEY => take(tx, &mut at, 32)?,
                OUTPUT_TO_TAGGED_KEY => take(tx, &mut at, 33)?,
                _ => return Err("an output type not in the format table"),
            };
        }
        let extra_len = read_varint(tx, &mut at)?;
        let extra_len = usize::try_from(extra_len).map_err(|_| "truncated")?;
        let start = at;
        take(tx, &mut at, extra_len)?;
        let extra = start..at;
        let prefix = 0..at;
        if take(tx, &mut at, 1)?[0] != RCT_TYPE_NULL {
            return Err("a miner transaction with a RingCT type other than 0");
        }
        Ok((
            MinerTx {
                prefix,
                extra,
                height,
            },
            at,
        ))
    }

    /// The transaction's hash (version 2): the hash of the prefix's hash,
    /// the RingCT base's hash (the type byte 0) and 32 zero bytes for the
    /// empty prunable part.
    pub fn hash(&self, tx: &[u8]) -> [u8; 32] {
        let mut parts = [0u8; 96];
        parts[..32].copy_from_slice(&keccak256(&tx[self.prefix.clone()]));
        parts[32..64].copy_from_slice(&keccak256(&[RCT_TYPE_NULL]));
        keccak256(&parts)
    }
}

/// The length of the branch from leaf 0 to the root of Monero's
/// transaction tree (`tree_hash`) over `count` leaves: none for one leaf;
/// otherwise the levels above the largest power of two below `count`, plus
/// one when `count` is itself a power of two (leaf 0 is then paired first).
pub fn tx_branch_len(count: u64) -> Result<usize, &'static str> {
    if count == 0 || count > MAX_TX_COUNT {
        return Err("a transaction count out of range");
    }
    if count == 1 {
        return Ok(0);
    }
    if count == 2 {
        return Ok(1);
    }
    // Monero's tree_hash_cnt: the largest power of two below `count`.
    let mut pow = 2u64;
    while pow < count {
        pow <<= 1;
    }
    let cnt = pow >> 1;
    let levels = cnt.trailing_zeros() as usize;
    Ok(levels + usize::from(2 * cnt == count))
}

/// The root of Monero's Merkle tree (`tree_hash`, the same tree P2Pool
/// uses for aux chains) over `count` leaves, from the leaf at `index` and
/// its branch: a port of P2Pool's `get_root_from_proof`. The branch's shape
/// comes from `(index, count)`, never from the prover, and its length must
/// be exactly what that shape needs. Pairs are hashed left then right.
pub fn tree_root(leaf: [u8; 32], branch: &[[u8; 32]], index: u64, count: u64) -> Option<[u8; 32]> {
    // Every caller's count is at most 2^20; above 2^32 the loop below
    // could overflow (review L1).
    if index >= count || count > 1 << 32 {
        return None;
    }
    let pair = |left: &[u8; 32], right: &[u8; 32]| {
        let mut both = [0u8; 64];
        both[..32].copy_from_slice(left);
        both[32..].copy_from_slice(right);
        keccak256(&both)
    };
    let step = |hash: [u8; 32], sibling: &[u8; 32], index: u64| {
        if index & 1 == 1 {
            pair(sibling, &hash)
        } else {
            pair(&hash, sibling)
        }
    };
    if count == 1 {
        return branch.is_empty().then_some(leaf);
    }
    if count == 2 {
        return (branch.len() == 1).then(|| step(leaf, &branch[0], index));
    }
    // The largest power of two at most `count`; the last `count - cnt`
    // pairs are combined first, so `cnt` nodes remain.
    let mut cnt: u64 = 1;
    while cnt <= count {
        cnt <<= 1;
    }
    cnt >>= 1;
    let k = 2 * cnt - count;
    let mut hash = leaf;
    let mut index = index;
    let mut used = 0;
    if index >= k {
        hash = step(hash, branch.first()?, index - k);
        index = ((index - k) >> 1) + k;
        used = 1;
    }
    while cnt >= 2 {
        hash = step(hash, branch.get(used)?, index);
        used += 1;
        index >>= 1;
        cnt >>= 1;
    }
    (used == branch.len()).then_some(hash)
}

/// The transaction tree's root from the miner transaction's hash (always
/// leaf 0) and its branch, whose length must match `count`.
pub fn tx_root(leaf: [u8; 32], branch: &[[u8; 32]], count: u64) -> Result<[u8; 32], &'static str> {
    if branch.len() != tx_branch_len(count)? {
        return Err("a transaction branch the wrong length for the count");
    }
    tree_root(leaf, branch, 0, count).ok_or("a transaction branch the wrong length for the count")
}

/// The branch from leaf 0 to the root of Monero's tree over `leaves`
/// (bottom up), as [`tree_root`] takes it: what a node building a proof
/// from a whole Monero block needs. Leaves are at most [`MAX_TX_COUNT`].
pub fn coinbase_branch(leaves: &[[u8; 32]]) -> Vec<[u8; 32]> {
    let pair = |l: &[u8; 32], r: &[u8; 32]| {
        let mut both = [0u8; 64];
        both[..32].copy_from_slice(l);
        both[32..].copy_from_slice(r);
        keccak256(&both)
    };
    let count = leaves.len();
    let mut branch = Vec::new();
    if count <= 1 {
        return branch;
    }
    // The largest power of two at most `count`; the last pairs are
    // combined first so that many nodes remain. `k` is at least 1 (count
    // is below 2 * cnt), so leaf 0 is always carried up as it is.
    let mut cnt = 1;
    while cnt <= count {
        cnt <<= 1;
    }
    cnt >>= 1;
    let k = 2 * cnt - count;
    let mut level: Vec<[u8; 32]> = leaves[..k].to_vec();
    let mut i = k;
    while level.len() < cnt {
        level.push(pair(&leaves[i], &leaves[i + 1]));
        i += 2;
    }
    while level.len() > 1 {
        branch.push(level[1]);
        level = level.chunks(2).map(|p| pair(&p[0], &p[1])).collect();
    }
    branch
}

/// A whole Monero block (as P2Pool submits it): its header, its miner
/// transaction, and the hashes of its other transactions.
pub struct MoneroBlock {
    pub header: Vec<u8>,
    pub coinbase: Vec<u8>,
    pub coinbase_tx: MinerTx,
    pub tx_hashes: Vec<[u8; 32]>,
}

impl MoneroBlock {
    /// Splits a Monero block blob. The header's fields are read only to
    /// find its end (versions, timestamp, previous block, nonce).
    pub fn parse(blob: &[u8]) -> Result<MoneroBlock, &'static str> {
        let mut at = 0;
        read_varint(blob, &mut at)?; // major version
        read_varint(blob, &mut at)?; // minor version
        read_varint(blob, &mut at)?; // timestamp
        take(blob, &mut at, 32 + 4)?; // previous block, nonce
        if at > MAX_MONERO_HEADER {
            return Err("a Monero header over 256 bytes");
        }
        let header = blob[..at].to_vec();
        let (coinbase_tx, len) = MinerTx::parse_prefix(&blob[at..])?;
        if len > MAX_MONERO_COINBASE {
            return Err("a miner transaction over 100,000 bytes");
        }
        let coinbase = blob[at..at + len].to_vec();
        at += len;
        let n = read_varint(blob, &mut at)?;
        if n >= MAX_TX_COUNT {
            return Err("a transaction count out of range");
        }
        // Checked against what's left before anything is allocated.
        let n = usize::try_from(n).map_err(|_| "truncated")?;
        if blob.len() - at != n * 32 {
            return Err("the transaction hashes don't fill the block");
        }
        let tx_hashes = blob[at..]
            .chunks(32)
            .map(|c| c.try_into().map_err(|_| "truncated"))
            .collect::<Result<_, _>>()?;
        Ok(MoneroBlock {
            header,
            coinbase,
            coinbase_tx,
            tx_hashes,
        })
    }

    /// The transaction count, the miner transaction included.
    pub fn tx_count(&self) -> u64 {
        self.tx_hashes.len() as u64 + 1
    }

    /// The miner transaction's branch in the transaction tree.
    pub fn tx_branch(&self) -> Vec<[u8; 32]> {
        let mut leaves = Vec::with_capacity(self.tx_hashes.len() + 1);
        leaves.push(self.coinbase_tx.hash(&self.coinbase));
        leaves.extend_from_slice(&self.tx_hashes);
        coinbase_branch(&leaves)
    }
}

/// Monero's block hashing blob (`get_block_hashing_blob`): the header, the
/// transaction tree's root, and the transaction count. RandomX runs on it.
pub fn hashing_blob(header: &[u8], root: &[u8; 32], count: u64) -> Vec<u8> {
    let mut blob = Vec::with_capacity(header.len() + 32 + 10);
    blob.extend_from_slice(header);
    blob.extend_from_slice(root);
    write_varint(&mut blob, count);
    blob
}

/// Monero's block ID from its hashing blob. Only for checking vectors:
/// merged mining never needs it.
pub fn block_id(blob: &[u8]) -> [u8; 32] {
    let mut data = Vec::with_capacity(blob.len() + 10);
    write_varint(&mut data, blob.len() as u64);
    data.extend_from_slice(blob);
    keccak256(&data)
}

/// `tx_extra` field tags Monero defines (`tx_extra.h`). A field of any
/// other tag refuses the transaction: the format is pinned (§8.3 rule 1).
const EXTRA_PADDING: u8 = 0x00;
const EXTRA_PUBKEY: u8 = 0x01;
const EXTRA_NONCE: u8 = 0x02;
const EXTRA_MERGE_MINING: u8 = 0x03;
const EXTRA_ADDITIONAL_PUBKEYS: u8 = 0x04;
const EXTRA_MYSTERIOUS_MINERGATE: u8 = 0xde;
/// Monero's caps: padding and an extra nonce are at most 255 bytes.
const MAX_EXTRA_PADDING: usize = 255;
const MAX_EXTRA_NONCE: usize = 255;

/// The merge-mining tag (P2Pool's `docs/MERGE_MINING.MD`): the aux tree's
/// size, its nonce, and its root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeMiningTag {
    pub n_aux_chains: u32,
    pub aux_nonce: u32,
    pub root: [u8; 32],
}

/// Parses `tx_extra` field by field, never scanning for bytes, and returns
/// the one merge-mining tag it must hold (§8.3 rule 1).
pub fn merge_mining_tag(extra: &[u8]) -> Result<MergeMiningTag, &'static str> {
    let mut at = 0;
    let mut tag = None;
    while at < extra.len() {
        let field = extra[at];
        at += 1;
        match field {
            EXTRA_PADDING => {
                // Padding runs to the end, all zeros.
                let rest = &extra[at..];
                if rest.len() + 1 > MAX_EXTRA_PADDING || rest.iter().any(|&b| b != 0) {
                    return Err("tx_extra padding that isn't zeros to the end");
                }
                at = extra.len();
            }
            EXTRA_PUBKEY => {
                take(extra, &mut at, 32)?;
            }
            EXTRA_NONCE | EXTRA_MYSTERIOUS_MINERGATE => {
                let n = usize::try_from(read_varint(extra, &mut at)?).map_err(|_| "truncated")?;
                if field == EXTRA_NONCE && n > MAX_EXTRA_NONCE {
                    return Err("a tx_extra nonce over 255 bytes");
                }
                take(extra, &mut at, n)?;
            }
            EXTRA_ADDITIONAL_PUBKEYS => {
                let n = read_varint(extra, &mut at)?;
                let n = usize::try_from(n)
                    .ok()
                    .and_then(|n| n.checked_mul(32))
                    .ok_or("truncated")?;
                take(extra, &mut at, n)?;
            }
            EXTRA_MERGE_MINING => {
                let n = usize::try_from(read_varint(extra, &mut at)?).map_err(|_| "truncated")?;
                let body = take(extra, &mut at, n)?;
                if tag.is_some() {
                    return Err("two merge-mining tags");
                }
                tag = Some(parse_tag_body(body)?);
            }
            _ => return Err("a tx_extra field not in the format table"),
        }
    }
    tag.ok_or("no merge-mining tag")
}

/// A tag's body: the tree parameters (a varint) then the 32-byte root,
/// and nothing else (the size byte must be exactly their length).
fn parse_tag_body(body: &[u8]) -> Result<MergeMiningTag, &'static str> {
    let mut at = 0;
    let data = read_varint(body, &mut at)?;
    let root: [u8; 32] = take(body, &mut at, 32)?
        .try_into()
        .map_err(|_| "truncated")?;
    if at != body.len() {
        return Err("a merge-mining tag's size doesn't match its contents");
    }
    // Bits 0-2: N-1; the next N bits: n_aux_chains-1; the next 32: the
    // nonce; higher bits ignored, as P2Pool reads them.
    let n = 1 + (data & 7) as u32;
    let chains_minus_one = ((data >> 3) & ((1u64 << n) - 1)) as u32;
    // N must be the smallest width that holds n_aux_chains-1 (at least 1).
    let minimal = (32 - chains_minus_one.leading_zeros()).max(1);
    if n != minimal {
        return Err("a merge-mining tag's tree size isn't minimally encoded");
    }
    Ok(MergeMiningTag {
        n_aux_chains: chains_minus_one + 1,
        aux_nonce: (data >> (3 + n)) as u32,
        root,
    })
}

/// KSTD's ID among aux chains (§8.3 rule 2): `Tagged("KSTD/monero-chain/v1",
/// magic)`, so each network has its own.
pub fn unique_id(magic: [u8; 4]) -> Hash256 {
    Hash256::tagged("KSTD/monero-chain/v1", &magic)
}

/// P2Pool's `get_aux_slot`: `SHA256(unique_id || nonce LE || "m")`, its
/// first 4 bytes read little-endian, mod the chain count (0 for one chain).
pub fn aux_slot(unique_id: &Hash256, nonce: u32, n_aux_chains: u32) -> u32 {
    if n_aux_chains <= 1 {
        return 0;
    }
    let mut buf = [0u8; 37];
    buf[..32].copy_from_slice(&unique_id.0);
    buf[32..36].copy_from_slice(&nonce.to_le_bytes());
    buf[36] = b'm';
    let h = Hash256::sha256(&buf).0;
    u32::from_le_bytes([h[0], h[1], h[2], h[3]]) % n_aux_chains
}

/// Most aux chains a tag can name (N is at most 8 bits).
pub const MAX_AUX_CHAINS: u32 = 256;
/// The aux branch: at most 8 levels for 256 chains; capped like any branch.
pub const MAX_AUX_BRANCH: usize = 32;
/// A whole proof in a block, KSTD's encoding with its tag byte (§2).
pub const MAX_MONERO_PROOF: usize = 101_000;

/// A Monero merge-mining proof (§8.3).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MoneroProof {
    /// The Monero block header, opaque (at most 256 bytes).
    pub monero_header: Vec<u8>,
    /// The Monero miner transaction holding the merge-mining tag.
    pub coinbase: Vec<u8>,
    /// Transactions in the Monero block, the miner transaction included.
    pub tx_count: u64,
    /// The miner transaction's branch in the transaction tree.
    pub tx_branch: Vec<[u8; 32]>,
    pub aux_index: u32,
    pub aux_count: u32,
    /// KSTD's block hash's branch in the aux tree.
    pub aux_branch: Vec<[u8; 32]>,
}

fn write_hashes(out: &mut Vec<u8>, hashes: &[[u8; 32]]) {
    write_len(out, hashes.len());
    for h in hashes {
        out.extend_from_slice(h);
    }
}

fn read_hashes(r: &mut Reader<'_>, max: usize) -> Result<Vec<[u8; 32]>, DecodeError> {
    let n = r.len(max)?;
    (0..n).map(|_| r.array()).collect()
}

impl Encode for MoneroProof {
    fn encode(&self, out: &mut Vec<u8>) {
        write_len(out, self.monero_header.len());
        out.extend_from_slice(&self.monero_header);
        write_len(out, self.coinbase.len());
        out.extend_from_slice(&self.coinbase);
        self.tx_count.encode(out);
        write_hashes(out, &self.tx_branch);
        self.aux_index.encode(out);
        self.aux_count.encode(out);
        write_hashes(out, &self.aux_branch);
    }
}

impl Decode for MoneroProof {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let proof = MoneroProof {
            monero_header: r.bytes(MAX_MONERO_HEADER)?,
            coinbase: r.bytes(MAX_MONERO_COINBASE)?,
            tx_count: r.u64()?,
            tx_branch: read_hashes(r, MAX_TX_BRANCH)?,
            aux_index: r.u32()?,
            aux_count: r.u32()?,
            aux_branch: read_hashes(r, MAX_AUX_BRANCH)?,
        };
        let len = proof.proof_len();
        if len > MAX_MONERO_PROOF {
            return Err(DecodeError::TooLong {
                len,
                max: MAX_MONERO_PROOF,
            });
        }
        Ok(proof)
    }
}

impl MoneroProof {
    /// The proof's size in a block: KSTD's encoding plus the tag byte.
    pub fn proof_len(&self) -> usize {
        1 + self.to_bytes().len()
    }

    /// Checks everything but the work (§8.3 rules 1-3) and returns the
    /// Monero hashing blob that RandomX runs on: the tag in the coinbase
    /// commits to `block_hash` at KSTD's slot (for `unique_id`), and the
    /// coinbase is in the Monero block the blob describes.
    pub fn hashing_blob(
        &self,
        block_hash: &Hash256,
        unique_id: &Hash256,
    ) -> Result<Vec<u8>, BlockError> {
        let bad = BlockError::BadMoneroProof;
        if self.proof_len() > MAX_MONERO_PROOF {
            return Err(bad("the proof is over 101,000 bytes"));
        }
        if self.monero_header.len() > MAX_MONERO_HEADER
            || self.coinbase.len() > MAX_MONERO_COINBASE
            || self.tx_branch.len() > MAX_TX_BRANCH
            || self.aux_branch.len() > MAX_AUX_BRANCH
        {
            return Err(bad("a part of the proof is over its cap"));
        }
        // 1. The tag, from the miner transaction's fields.
        let tx = MinerTx::parse(&self.coinbase).map_err(bad)?;
        let tag = merge_mining_tag(&self.coinbase[tx.extra.clone()]).map_err(bad)?;
        // 2. KSTD's slot, and its branch to the tag's root.
        if self.aux_count != tag.n_aux_chains {
            return Err(bad("the aux count isn't the tag's"));
        }
        if self.aux_index != aux_slot(unique_id, tag.aux_nonce, tag.n_aux_chains) {
            return Err(bad("the block isn't in KSTD's slot of the aux tree"));
        }
        let root = tree_root(
            block_hash.0,
            &self.aux_branch,
            u64::from(self.aux_index),
            u64::from(self.aux_count),
        )
        .ok_or(bad("an aux branch the wrong length for its slot"))?;
        if root != tag.root {
            return Err(bad("the tag doesn't commit to this block"));
        }
        // 3. The Monero block: the miner transaction in its tree, and the
        // hashing blob.
        let tx_root =
            tx_root(tx.hash(&self.coinbase), &self.tx_branch, self.tx_count).map_err(bad)?;
        Ok(hashing_blob(&self.monero_header, &tx_root, self.tx_count))
    }

    /// The whole check (§8.3 rules 1-4) with RandomX keyed by `seed`, its
    /// result read little-endian against `target`. The seed rule (rule 5)
    /// is the caller's.
    pub fn check(
        &self,
        block_hash: &Hash256,
        unique_id: &Hash256,
        randomx: &mut keystead_pow_algos::RandomX,
        target: U256,
    ) -> Result<(), BlockError> {
        let blob = self.hashing_blob(block_hash, unique_id)?;
        if meets_target(&randomx.hash(&blob), ByteOrder::Little, target) {
            Ok(())
        } else {
            Err(BlockError::InsufficientWork)
        }
    }
}

/// Builds a Monero merge-mining proof for `block_hash` (one aux chain, a
/// one-transaction Monero block) and grinds the Monero header's nonce until
/// RandomX keyed by `seed` meets `target`. For regtest, tests and tooling
/// only: real merged mining happens in P2Pool and monerod.
pub fn mine_monero(
    block_hash: &Hash256,
    unique_id: &Hash256,
    randomx: &mut keystead_pow_algos::RandomX,
    target: U256,
) -> Result<MoneroProof, BlockError> {
    // One chain: the slot is 0 whatever the ID, and the root is the block
    // hash itself.
    let mut extra = vec![EXTRA_PUBKEY];
    extra.extend_from_slice(&[0x11; 32]);
    extra.push(EXTRA_MERGE_MINING);
    extra.push(33);
    extra.push(0); // N = 1, one chain, nonce 0
    extra.extend_from_slice(&block_hash.0);
    let mut coinbase = Vec::new();
    write_varint(&mut coinbase, TX_VERSION);
    write_varint(&mut coinbase, 60);
    write_varint(&mut coinbase, 1);
    coinbase.push(INPUT_GEN);
    write_varint(&mut coinbase, 1);
    write_varint(&mut coinbase, 1);
    write_varint(&mut coinbase, 600_000_000_000);
    coinbase.push(OUTPUT_TO_TAGGED_KEY);
    coinbase.extend_from_slice(&[0x22; 33]);
    write_varint(&mut coinbase, extra.len() as u64);
    coinbase.extend_from_slice(&extra);
    coinbase.push(RCT_TYPE_NULL);
    // A Monero header: major and minor version 16, a timestamp, the
    // previous block, and the 4-byte nonce last.
    let mut monero_header = vec![16, 16];
    write_varint(&mut monero_header, 1_700_000_000);
    monero_header.extend_from_slice(&[0x33; 32]);
    let nonce_at = monero_header.len();
    monero_header.extend_from_slice(&[0; 4]);
    let mut proof = MoneroProof {
        monero_header,
        coinbase,
        tx_count: 1,
        tx_branch: Vec::new(),
        aux_index: 0,
        aux_count: 1,
        aux_branch: Vec::new(),
    };
    for nonce in 0..=u32::MAX {
        proof.monero_header[nonce_at..nonce_at + 4].copy_from_slice(&nonce.to_le_bytes());
        match proof.check(block_hash, unique_id, randomx, target) {
            Ok(()) => return Ok(proof),
            Err(BlockError::InsufficientWork) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(BlockError::InsufficientWork)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(bytes: &[u8]) -> Result<u64, &'static str> {
        let mut at = 0;
        let v = read_varint(bytes, &mut at)?;
        assert_eq!(at, bytes.len());
        Ok(v)
    }

    #[test]
    fn varints_are_minimal_and_at_most_64_bits() {
        assert_eq!(varint(&[0]), Ok(0));
        assert_eq!(varint(&[0x7f]), Ok(127));
        assert_eq!(varint(&[0x80, 0x01]), Ok(128));
        assert_eq!(varint(&[0x80, 0x00]), Err("a non-minimal varint"));
        let max = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(varint(&max), Ok(u64::MAX));
        let over = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02];
        assert_eq!(varint(&over), Err("a varint over 64 bits"));
        let long = [0x80; 11];
        assert!(varint(&long).is_err());
        assert_eq!(varint(&[0x80]), Err("truncated"));
        for n in [0, 1, 127, 128, 300, 1 << 35, u64::MAX] {
            let mut out = Vec::new();
            write_varint(&mut out, n);
            assert_eq!(varint(&out), Ok(n));
        }
    }

    /// A miner transaction: version, unlock time, one gen input, `outputs`,
    /// `extra`, then `rct`.
    fn miner_tx(version: u8, inputs: &[u8], outputs: &[u8], extra: &[u8], rct: &[u8]) -> Vec<u8> {
        let mut tx = vec![version, 0x3c];
        tx.extend_from_slice(inputs);
        tx.extend_from_slice(outputs);
        write_varint(&mut tx, extra.len() as u64);
        tx.extend_from_slice(extra);
        tx.extend_from_slice(rct);
        tx
    }

    #[test]
    fn the_miner_transaction_format_is_pinned() {
        let gen = [1, 0xff, 0x05];
        let key = {
            let mut o = vec![1, 0x0a, OUTPUT_TO_KEY];
            o.extend_from_slice(&[7; 32]);
            o
        };
        let tagged = {
            let mut o = vec![1, 0x0a, OUTPUT_TO_TAGGED_KEY];
            o.extend_from_slice(&[7; 33]);
            o
        };
        let good = miner_tx(2, &gen, &key, b"extra", &[0]);
        let parsed = MinerTx::parse(&good).unwrap();
        assert_eq!(&good[parsed.extra.clone()], b"extra");
        assert_eq!(parsed.prefix, 0..good.len() - 1);
        assert!(MinerTx::parse(&miner_tx(2, &gen, &tagged, b"", &[0])).is_ok());

        let refused = |tx: Vec<u8>, why: &str| match MinerTx::parse(&tx) {
            Err(m) => assert!(m.contains(why), "{m} (wanted {why})"),
            Ok(_) => panic!("accepted (wanted {why})"),
        };
        refused(miner_tx(1, &gen, &key, b"", &[0]), "version");
        refused(miner_tx(3, &gen, &key, b"", &[0]), "version");
        refused(
            miner_tx(2, &[2, 0xff, 5, 0xff, 5], &key, b"", &[0]),
            "one input",
        );
        refused(miner_tx(2, &[1, 0x02, 5], &key, b"", &[0]), "generating");
        let mut odd = key.clone();
        odd[2] = 4;
        refused(miner_tx(2, &gen, &odd, b"", &[0]), "output type");
        refused(miner_tx(2, &gen, &key, b"", &[5]), "RingCT");
        refused(miner_tx(2, &gen, &key, b"", &[0, 0]), "after");
        refused(miner_tx(2, &gen, &key, b"", &[]), "truncated");
        let mut long_extra = miner_tx(2, &gen, &key, b"", &[0]);
        long_extra.truncate(long_extra.len() - 2);
        long_extra.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x0f]);
        refused(long_extra, "truncated");
        // A non-minimal varint anywhere refuses the whole transaction.
        let mut wide = miner_tx(2, &gen, &key, b"", &[0]);
        wide[1] = 0xbc;
        wide.insert(2, 0x00);
        refused(wide, "non-minimal");
    }

    #[test]
    fn the_branch_length_follows_the_count() {
        let expect = [
            (1, 0),
            (2, 1),
            (3, 1),
            (4, 2),
            (5, 2),
            (7, 2),
            (8, 3),
            (9, 3),
            (16, 4),
            (17, 4),
            (1 << 20, 20),
        ];
        for (count, len) in expect {
            assert_eq!(tx_branch_len(count), Ok(len), "{count}");
        }
        assert!(tx_branch_len(0).is_err());
        assert!(tx_branch_len((1 << 20) + 1).is_err());
        assert!(tx_root([0; 32], &[[0; 32]], 1).is_err());
        assert!(tx_root([0; 32], &[], 2).is_err());
    }
}
