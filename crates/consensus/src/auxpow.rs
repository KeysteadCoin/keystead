//! AuxPoW: merged mining of SHA-256d and Scrypt blocks under a Bitcoin- or
//! Litecoin-format parent (`docs/spec/multi-algo.md` §5), in the
//! Namecoin/Dogecoin format, so existing pool software merge-mines KSTD as
//! it does Namecoin and Dogecoin. The checks are Namecoin's
//! `CAuxPow::check`, without the legacy marker-less form.
//!
//! Everything here is hostile input: every length is capped before it is
//! used, and nothing is allocated from a length the input claims.

use keystead_common::codec::{write_len, Decode, DecodeError, Encode, Reader};
use keystead_common::Hash256;
use keystead_pow_algos::scrypt_1024_1_1;
use primitive_types::U256;

use crate::error::BlockError;
use crate::multi::{meets_target, ByteOrder, SCRYPT, SHA256D};

/// KSTD's AuxPoW chain ID, "KS", on every network (ADR 0055).
pub const AUXPOW_CHAIN_ID: u32 = 0x4B53;
/// The merged-mining marker before the chain root in the parent coinbase.
pub const MERGED_MINING_MARKER: [u8; 4] = [0xfa, 0xbe, 0x6d, 0x6d];
/// Caps (§2): the parent coinbase, the two Merkle branches, a whole proof.
pub const MAX_PARENT_COINBASE: usize = 100_000;
pub const MAX_COINBASE_BRANCH: usize = 32;
pub const MAX_CHAIN_BRANCH: usize = 30;
/// A whole proof in a block, measured in KSTD's encoding with its tag byte
/// ([`AuxPow::proof_len`]): a validity rule however the block arrives.
pub const MAX_POW_PROOF: usize = 101_000;
/// A Bitcoin-format block header.
pub const PARENT_HEADER_LEN: usize = 80;

/// A merged-mining proof (§5).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AuxPow {
    /// The parent's coinbase, in Bitcoin serialization without witness.
    pub parent_coinbase: Vec<u8>,
    /// Ignored; kept for format compatibility (Namecoin's `hashBlock`).
    pub parent_hash: Hash256,
    pub coinbase_branch: Vec<Hash256>,
    pub coinbase_index: u32,
    pub chain_branch: Vec<Hash256>,
    pub chain_index: u32,
    pub parent_header: [u8; PARENT_HEADER_LEN],
}

/// In a block, the proof uses KSTD's own encoding (u32 lengths, each capped);
/// [`AuxPow::from_namecoin`] reads Namecoin's for the RPC and real vectors.
impl Encode for AuxPow {
    fn encode(&self, out: &mut Vec<u8>) {
        write_len(out, self.parent_coinbase.len());
        out.extend_from_slice(&self.parent_coinbase);
        self.parent_hash.encode(out);
        write_len(out, self.coinbase_branch.len());
        for h in &self.coinbase_branch {
            h.encode(out);
        }
        self.coinbase_index.encode(out);
        write_len(out, self.chain_branch.len());
        for h in &self.chain_branch {
            h.encode(out);
        }
        self.chain_index.encode(out);
        out.extend_from_slice(&self.parent_header);
    }
}

impl Decode for AuxPow {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let proof = AuxPow {
            parent_coinbase: r.bytes(MAX_PARENT_COINBASE)?,
            parent_hash: Hash256::decode(r)?,
            coinbase_branch: r.vec(MAX_COINBASE_BRANCH)?,
            coinbase_index: r.u32()?,
            chain_branch: r.vec(MAX_CHAIN_BRANCH)?,
            chain_index: r.u32()?,
            parent_header: r.array()?,
        };
        proof.within_cap()?;
        Ok(proof)
    }
}

impl AuxPow {
    /// Reads a proof in Namecoin's serialization (`CAuxPow`: the coinbase
    /// as a Bitcoin transaction, `hashBlock`, the coinbase branch and index,
    /// the chain branch and index, the 80-byte parent header), as pool
    /// software submits it and as Namecoin and Dogecoin blocks carry it.
    /// The same caps apply.
    pub fn from_namecoin(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let start = r.remaining();
        let parent_coinbase = {
            // The transaction's length is only known by parsing it.
            let rest = r.take(r.remaining())?;
            let len = bitcoin_tx_len(rest).map_err(DecodeError::Invalid)?;
            if len > MAX_PARENT_COINBASE {
                return Err(DecodeError::TooLong {
                    len,
                    max: MAX_PARENT_COINBASE,
                });
            }
            *r = Reader::new(&rest[len..]);
            rest[..len].to_vec()
        };
        // `hashBlock`: read and dropped, for every block. The check never
        // uses it, a format-5 block requires it zero (ADR 0114) and a
        // format-4 one ignores it, so a pool's proof stays valid whatever
        // it put there.
        let _ = Hash256::decode(r)?;
        let parent_hash = Hash256::ZERO;
        let coinbase_branch = compact_hashes(r, MAX_COINBASE_BRANCH)?;
        let coinbase_index = r.u32()?;
        let chain_branch = compact_hashes(r, MAX_CHAIN_BRANCH)?;
        let chain_index = r.u32()?;
        let parent_header = r.array()?;
        // Refused early when even this form is over the cap; the cap
        // itself is on KSTD's encoding, checked below.
        let used = start - r.remaining();
        if used > MAX_POW_PROOF {
            return Err(DecodeError::TooLong {
                len: used,
                max: MAX_POW_PROOF,
            });
        }
        let proof = AuxPow {
            parent_coinbase,
            parent_hash,
            coinbase_branch,
            coinbase_index,
            chain_branch,
            chain_index,
            parent_header,
        };
        // In a block the proof is KSTD's encoding, a few bytes longer: a
        // proof that fits only in Namecoin's form would make a block no
        // node can decode.
        proof.within_cap()?;
        Ok(proof)
    }

    /// The proof's size in a block: KSTD's encoding plus the tag byte.
    pub fn proof_len(&self) -> usize {
        1 + self.to_bytes().len()
    }

    fn within_cap(&self) -> Result<(), DecodeError> {
        let len = self.proof_len();
        if len > MAX_POW_PROOF {
            return Err(DecodeError::TooLong {
                len,
                max: MAX_POW_PROOF,
            });
        }
        Ok(())
    }

    /// Writes the proof in Namecoin's serialization.
    pub fn to_namecoin(&self) -> Vec<u8> {
        let mut out = self.parent_coinbase.clone();
        self.parent_hash.encode(&mut out);
        write_compact(&mut out, self.coinbase_branch.len() as u64);
        for h in &self.coinbase_branch {
            h.encode(&mut out);
        }
        self.coinbase_index.encode(&mut out);
        write_compact(&mut out, self.chain_branch.len() as u64);
        for h in &self.chain_branch {
            h.encode(&mut out);
        }
        self.chain_index.encode(&mut out);
        out.extend_from_slice(&self.parent_header);
        out
    }

    /// Checks that this proof commits to `block_hash` (the merged block's
    /// commitment, `BlockHeader::commitment`) for `chain_id`, and that its
    /// parent's work, by `algo`'s hash (SHA-256d or scrypt of the 80 bytes)
    /// read little-endian, meets `target` (§5, rules 1 to 5). Returns that
    /// work output, which seeds the block's draws (ADR 0114).
    pub fn check(
        &self,
        block_hash: &Hash256,
        chain_id: u32,
        algo: u8,
        target: U256,
    ) -> Result<Hash256, BlockError> {
        let bad = BlockError::BadAuxPow;
        // 1. The parent coinbase, at index 0 of the parent's Merkle tree.
        if self.coinbase_index != 0 {
            return Err(bad("the parent coinbase isn't at index 0"));
        }
        if self.coinbase_branch.len() > MAX_COINBASE_BRANCH {
            return Err(bad("the coinbase branch is too long"));
        }
        let script = first_input_script(&self.parent_coinbase).map_err(bad)?;
        let coinbase_hash = Hash256::sha256d(&self.parent_coinbase);
        let parent_root = branch_root(coinbase_hash, &self.coinbase_branch, 0);
        if parent_root.0[..] != self.parent_header[36..68] {
            return Err(bad("the coinbase isn't in the parent header's Merkle tree"));
        }
        // 2. The chain tree, with KSTD's block hash as the leaf.
        let height = self.chain_branch.len();
        if height > MAX_CHAIN_BRANCH {
            return Err(bad("the chain branch is too long"));
        }
        let size = 1u32 << height;
        if self.chain_index >= size {
            return Err(bad("the chain index is outside the chain tree"));
        }
        let root = branch_root(*block_hash, &self.chain_branch, self.chain_index);
        // 3. The marker, immediately before the first occurrence of the
        // root (written reversed), and nowhere else; then size and nonce.
        let mut reversed = root.0;
        reversed.reverse();
        let at =
            find(script, &reversed).ok_or(bad("the chain root isn't in the parent coinbase"))?;
        let markers = script
            .windows(MERGED_MINING_MARKER.len())
            .filter(|w| *w == MERGED_MINING_MARKER)
            .count();
        if markers != 1 {
            return Err(bad(if markers == 0 {
                "the parent coinbase has no merged-mining marker"
            } else {
                "the merged-mining marker occurs more than once"
            }));
        }
        if at < 4 || script[at - 4..at] != MERGED_MINING_MARKER {
            return Err(bad("the marker isn't immediately before the chain root"));
        }
        let tail = &script[at + 32..];
        if tail.len() < 8 {
            return Err(bad(
                "the tree size and nonce are missing after the chain root",
            ));
        }
        let tree_size = u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]);
        let nonce = u32::from_le_bytes([tail[4], tail[5], tail[6], tail[7]]);
        if tree_size != size {
            return Err(bad("the tree size doesn't match the chain branch"));
        }
        // 4. KSTD's slot in the chain tree.
        if self.chain_index != expected_slot(nonce, chain_id, height) {
            return Err(bad("the block isn't in KSTD's slot of the chain tree"));
        }
        // 5. The parent's work, read little-endian.
        let work = match algo {
            SHA256D => Hash256::sha256d(&self.parent_header).0,
            SCRYPT => scrypt_1024_1_1(&self.parent_header),
            _ => return Err(bad("merged mining is for SHA-256d and Scrypt only")),
        };
        if !meets_target(&work, ByteOrder::Little, target) {
            return Err(BlockError::InsufficientWork);
        }
        Ok(Hash256(work))
    }
}

/// Namecoin's slot for a chain in a tree of `2^height` leaves (§5, rule 4).
pub fn expected_slot(nonce: u32, chain_id: u32, height: usize) -> u32 {
    let mut r = nonce.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    r = r.wrapping_add(chain_id);
    r = r.wrapping_mul(1_103_515_245).wrapping_add(12_345);
    // `height` is at most MAX_CHAIN_BRANCH (30), so the tree size fits.
    r % (1u32 << height.min(MAX_CHAIN_BRANCH))
}

/// Bitcoin's Merkle branch: SHA256d of pairs, the index's bits choosing the
/// side at each level (Namecoin's `CheckMerkleBranch`).
pub fn branch_root(leaf: Hash256, branch: &[Hash256], index: u32) -> Hash256 {
    let mut hash = leaf;
    let mut index = index;
    for other in branch {
        let mut pair = [0u8; 64];
        if index & 1 == 1 {
            pair[..32].copy_from_slice(&other.0);
            pair[32..].copy_from_slice(&hash.0);
        } else {
            pair[..32].copy_from_slice(&hash.0);
            pair[32..].copy_from_slice(&other.0);
        }
        hash = Hash256::sha256d(&pair);
        index >>= 1;
    }
    hash
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Reads a Bitcoin CompactSize, refusing non-canonical encodings as
/// Bitcoin does.
fn read_compact(r: &mut Reader<'_>) -> Result<u64, &'static str> {
    let eof = |_| "the parent coinbase is truncated";
    let first = r.u8().map_err(eof)?;
    let (value, min) = match first {
        0xfd => (u64::from(u16::from_le_bytes(r.array().map_err(eof)?)), 0xfd),
        0xfe => (u64::from(r.u32().map_err(eof)?), 0x1_0000),
        0xff => (r.u64().map_err(eof)?, 0x1_0000_0000),
        n => return Ok(u64::from(n)),
    };
    if value < min {
        return Err("a non-canonical length in the parent coinbase");
    }
    Ok(value)
}

fn write_compact(out: &mut Vec<u8>, n: u64) {
    match n {
        0..=0xfc => out.push(n as u8),
        0xfd..=0xffff => {
            out.push(0xfd);
            out.extend_from_slice(&(n as u16).to_le_bytes());
        }
        0x1_0000..=0xffff_ffff => {
            out.push(0xfe);
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        _ => {
            out.push(0xff);
            out.extend_from_slice(&n.to_le_bytes());
        }
    }
}

fn compact_hashes(r: &mut Reader<'_>, max: usize) -> Result<Vec<Hash256>, DecodeError> {
    let n = read_compact(r).map_err(DecodeError::Invalid)?;
    if n > max as u64 {
        return Err(DecodeError::TooLong {
            len: usize::try_from(n).unwrap_or(usize::MAX),
            max,
        });
    }
    (0..n).map(|_| Hash256::decode(r)).collect()
}

/// The parts of a Bitcoin transaction this needs: where its first input's
/// script is, and its length. Refuses the segwit serialization, no inputs,
/// and anything that doesn't parse exactly.
struct ParsedTx {
    first_script: std::ops::Range<usize>,
    len: usize,
}

fn parse_bitcoin_tx(bytes: &[u8]) -> Result<ParsedTx, &'static str> {
    let eof = |_| "the parent coinbase is truncated";
    let mut r = Reader::new(bytes);
    r.u32().map_err(eof)?; // version
                           // A segwit serialization starts its inputs with the marker 0x00 then
                           // the flag; a transaction with no inputs would also start with 0x00.
                           // Either way it's refused (§5, rule 1).
    let inputs = read_compact(&mut r)?;
    if inputs == 0 {
        return Err("the parent coinbase has no inputs (or is in segwit serialization)");
    }
    let mut first_script = 0..0;
    for i in 0..inputs {
        r.take(36).map_err(eof)?; // outpoint
        let n = read_compact(&mut r)?;
        let n = usize::try_from(n).map_err(|_| "the parent coinbase is truncated")?;
        let start = bytes.len() - r.remaining();
        r.take(n).map_err(eof)?;
        if i == 0 {
            first_script = start..start + n;
        }
        r.u32().map_err(eof)?; // sequence
    }
    let outputs = read_compact(&mut r)?;
    for _ in 0..outputs {
        r.u64().map_err(eof)?; // value
        let n = read_compact(&mut r)?;
        let n = usize::try_from(n).map_err(|_| "the parent coinbase is truncated")?;
        r.take(n).map_err(eof)?;
    }
    r.u32().map_err(eof)?; // lock time
    Ok(ParsedTx {
        first_script,
        len: bytes.len() - r.remaining(),
    })
}

/// The length of the Bitcoin transaction at the start of `bytes`.
fn bitcoin_tx_len(bytes: &[u8]) -> Result<usize, &'static str> {
    Ok(parse_bitcoin_tx(bytes)?.len)
}

/// The first input's script of a whole Bitcoin transaction.
fn first_input_script(tx: &[u8]) -> Result<&[u8], &'static str> {
    let parsed = parse_bitcoin_tx(tx)?;
    if parsed.len != tx.len() {
        return Err("bytes after the parent coinbase");
    }
    Ok(&tx[parsed.first_script])
}

/// Builds a merged-mining proof for `block_hash` with a one-chain tree and
/// grinds the parent header until it meets `target`. For regtest, tests and
/// tooling only: real merged mining happens in pool software.
pub fn mine_auxpow(
    block_hash: &Hash256,
    chain_id: u32,
    algo: u8,
    target: U256,
) -> Result<AuxPow, BlockError> {
    let mut script = vec![0x03, 0x01, 0x00, 0x00]; // a height push, as BIP34
    script.extend_from_slice(&MERGED_MINING_MARKER);
    let mut root = block_hash.0; // a one-leaf tree's root is the leaf
    root.reverse();
    script.extend_from_slice(&root);
    script.extend_from_slice(&1u32.to_le_bytes()); // tree size
    script.extend_from_slice(&0u32.to_le_bytes()); // nonce
                                                   // A one-leaf tree: the slot is 0 whatever the chain ID and nonce.
    debug_assert_eq!(expected_slot(0, chain_id, 0), 0);
    let mut coinbase = Vec::new();
    coinbase.extend_from_slice(&1u32.to_le_bytes());
    coinbase.push(1);
    coinbase.extend_from_slice(&[0u8; 32]);
    coinbase.extend_from_slice(&u32::MAX.to_le_bytes());
    write_compact(&mut coinbase, script.len() as u64);
    coinbase.extend_from_slice(&script);
    coinbase.extend_from_slice(&u32::MAX.to_le_bytes());
    coinbase.push(1);
    coinbase.extend_from_slice(&0u64.to_le_bytes());
    coinbase.push(0);
    coinbase.extend_from_slice(&0u32.to_le_bytes());

    let mut parent_header = [0u8; PARENT_HEADER_LEN];
    parent_header[..4].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    parent_header[36..68].copy_from_slice(&Hash256::sha256d(&coinbase).0);
    let mut proof = AuxPow {
        parent_coinbase: coinbase,
        parent_hash: Hash256::ZERO,
        coinbase_branch: Vec::new(),
        coinbase_index: 0,
        chain_branch: Vec::new(),
        chain_index: 0,
        parent_header,
    };
    for nonce in 0..=u32::MAX {
        proof.parent_header[76..80].copy_from_slice(&nonce.to_le_bytes());
        match proof.check(block_hash, chain_id, algo, target) {
            Ok(_) => return Ok(proof),
            Err(BlockError::InsufficientWork) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(BlockError::InsufficientWork)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The check without its work output, as these tests compare it.
    fn check_ok(
        p: &AuxPow,
        block: &Hash256,
        chain: u32,
        algo: u8,
        target: U256,
    ) -> Result<(), BlockError> {
        p.check(block, chain, algo, target).map(|_| ())
    }

    const ID: u32 = AUXPOW_CHAIN_ID;

    fn leaf() -> Hash256 {
        Hash256::sha256d(b"a KSTD block header")
    }

    /// The chain-tree part of a coinbase script: marker, root (reversed),
    /// tree size, nonce.
    fn commitment(root: Hash256, size: u32, nonce: u32) -> Vec<u8> {
        let mut reversed = root.0;
        reversed.reverse();
        let mut s = MERGED_MINING_MARKER.to_vec();
        s.extend_from_slice(&reversed);
        s.extend_from_slice(&size.to_le_bytes());
        s.extend_from_slice(&nonce.to_le_bytes());
        s
    }

    fn coinbase(script: &[u8]) -> Vec<u8> {
        let mut tx = 1u32.to_le_bytes().to_vec();
        tx.push(1);
        tx.extend_from_slice(&[0u8; 32]);
        tx.extend_from_slice(&u32::MAX.to_le_bytes());
        write_compact(&mut tx, script.len() as u64);
        tx.extend_from_slice(script);
        tx.extend_from_slice(&u32::MAX.to_le_bytes());
        tx.push(0); // no outputs
        tx.extend_from_slice(&0u32.to_le_bytes());
        tx
    }

    /// A proof around `coinbase_tx`, its parent header committing to it.
    fn proof(coinbase_tx: Vec<u8>, chain_branch: Vec<Hash256>, chain_index: u32) -> AuxPow {
        let mut parent_header = [0u8; PARENT_HEADER_LEN];
        parent_header[36..68].copy_from_slice(&Hash256::sha256d(&coinbase_tx).0);
        AuxPow {
            parent_coinbase: coinbase_tx,
            parent_hash: Hash256::ZERO,
            coinbase_branch: Vec::new(),
            coinbase_index: 0,
            chain_branch,
            chain_index,
            parent_header,
        }
    }

    /// A one-chain proof with `before` and `after` around the commitment.
    fn simple(before: &[u8], after: &[u8]) -> AuxPow {
        let mut script = before.to_vec();
        script.extend(commitment(leaf(), 1, 0));
        script.extend_from_slice(after);
        proof(coinbase(&script), Vec::new(), 0)
    }

    fn check(p: &AuxPow) -> Result<(), BlockError> {
        check_ok(p, &leaf(), ID, SHA256D, U256::MAX)
    }

    fn refused(p: &AuxPow, why: &str) {
        match check(p) {
            Err(BlockError::BadAuxPow(m)) => assert!(m.contains(why), "{m} (wanted {why})"),
            other => panic!("{other:?} (wanted {why})"),
        }
    }

    #[test]
    fn a_mined_proof_passes_and_round_trips_in_both_encodings() {
        let target = U256::MAX >> 2;
        for algo in [SHA256D, SCRYPT] {
            let p = mine_auxpow(&leaf(), ID, algo, target).unwrap();
            assert_eq!(check_ok(&p, &leaf(), ID, algo, target), Ok(()));
            assert_eq!(AuxPow::from_bytes(&p.to_bytes()).unwrap(), p);
            let bytes = p.to_namecoin();
            let mut r = Reader::new(&bytes);
            assert_eq!(AuxPow::from_namecoin(&mut r).unwrap(), p);
            assert_eq!(r.remaining(), 0);
            // Another block's hash isn't committed to.
            assert!(check_ok(&p, &Hash256::ZERO, ID, algo, target).is_err());
        }
    }

    #[test]
    fn the_parents_work_is_read_little_endian_and_must_meet_the_target() {
        let p = simple(&[], &[]);
        let value = U256::from_little_endian(&Hash256::sha256d(&p.parent_header).0);
        assert_eq!(check_ok(&p, &leaf(), ID, SHA256D, value), Ok(()));
        assert_eq!(
            check_ok(&p, &leaf(), ID, SHA256D, value - 1),
            Err(BlockError::InsufficientWork)
        );
        let scrypt = U256::from_little_endian(&scrypt_1024_1_1(&p.parent_header));
        assert_eq!(check_ok(&p, &leaf(), ID, SCRYPT, scrypt), Ok(()));
        assert_eq!(
            check_ok(&p, &leaf(), ID, SCRYPT, scrypt - 1),
            Err(BlockError::InsufficientWork)
        );
        assert!(matches!(
            check_ok(&p, &leaf(), ID, 2, U256::MAX),
            Err(BlockError::BadAuxPow(_))
        ));
    }

    #[test]
    fn the_marker_must_be_once_and_right_before_the_first_root() {
        assert_eq!(check(&simple(b"\x03\x01\x00\x00", b"pool tag")), Ok(()));
        // Twice: before the commitment and again after it.
        refused(&simple(&[], &MERGED_MINING_MARKER), "more than once");
        // The legacy form: the root without any marker.
        let mut legacy = commitment(leaf(), 1, 0);
        legacy.drain(..4);
        refused(
            &proof(coinbase(&legacy), Vec::new(), 0),
            "no merged-mining marker",
        );
        // The root not first: a bare copy of the root earlier in the script.
        let mut bare = commitment(leaf(), 1, 0)[4..36].to_vec();
        bare.push(0);
        refused(&simple(&bare, &[]), "immediately before");
        // Fewer than 8 bytes after the root.
        let mut short = commitment(leaf(), 1, 0);
        short.truncate(short.len() - 1);
        refused(&proof(coinbase(&short), Vec::new(), 0), "missing after");
    }

    #[test]
    fn the_chain_tree_and_the_slot() {
        // A tree of two: KSTD's slot at nonce 0 is 1 (§5's table).
        assert_eq!(expected_slot(0, ID, 1), 1);
        let other = Hash256::sha256d(b"another chain");
        let root = branch_root(leaf(), &[other], 1);
        let good = proof(coinbase(&commitment(root, 2, 0)), vec![other], 1);
        assert_eq!(check(&good), Ok(()));
        // The wrong slot (with the root that goes with it).
        let root0 = branch_root(leaf(), &[other], 0);
        refused(
            &proof(coinbase(&commitment(root0, 2, 0)), vec![other], 0),
            "slot",
        );
        // The index outside the tree.
        refused(
            &proof(coinbase(&commitment(root, 2, 0)), vec![other], 3),
            "outside",
        );
        // The tree size not matching the branch.
        refused(
            &proof(coinbase(&commitment(root, 4, 0)), vec![other], 1),
            "tree size",
        );
        // A branch too long: refused by the check and by both decoders.
        let long = vec![other; MAX_CHAIN_BRANCH + 1];
        refused(
            &proof(coinbase(&commitment(root, 2, 0)), long.clone(), 1),
            "too long",
        );
        let mut p = good.clone();
        p.chain_branch = long;
        assert!(AuxPow::from_bytes(&p.to_bytes()).is_err());
        let bytes = p.to_namecoin();
        assert!(AuxPow::from_namecoin(&mut Reader::new(&bytes)).is_err());
    }

    #[test]
    fn the_parent_coinbase() {
        // Not at index 0.
        let mut p = simple(&[], &[]);
        p.coinbase_index = 1;
        refused(&p, "index 0");
        // Not in the parent header's tree.
        let mut p = simple(&[], &[]);
        p.parent_header[36] ^= 1;
        refused(&p, "Merkle tree");
        // A segwit serialization: marker 0x00, flag 0x01 after the version.
        // The parser reads the marker as an input count of zero, so this is
        // the no-inputs path; the case is kept to pin that down.
        let plain = simple(&[], &[]).parent_coinbase;
        let mut segwit = plain[..4].to_vec();
        segwit.extend_from_slice(&[0x00, 0x01]);
        segwit.extend_from_slice(&plain[4..]);
        refused(&proof(segwit, Vec::new(), 0), "segwit");
        // No inputs.
        let mut none = 1u32.to_le_bytes().to_vec();
        none.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        refused(&proof(none, Vec::new(), 0), "no inputs");
        // Bytes after the transaction.
        let mut trailing = plain.clone();
        trailing.push(0);
        refused(&proof(trailing, Vec::new(), 0), "after the parent coinbase");
        // A non-canonical length (1 input written as 0xfd 0x0001).
        let mut wide = plain[..4].to_vec();
        wide.extend_from_slice(&[0xfd, 0x01, 0x00]);
        wide.extend_from_slice(&plain[5..]);
        refused(&proof(wide, Vec::new(), 0), "non-canonical");
        // Truncated.
        refused(
            &proof(plain[..plain.len() - 1].to_vec(), Vec::new(), 0),
            "truncated",
        );
    }

    /// The whole-proof cap is on KSTD's encoding, 11 bytes longer here
    /// than Namecoin's: a proof that fits only in Namecoin's form is
    /// refused when it arrives through the RPC, not stored and then
    /// undecodable (review H1).
    #[test]
    fn the_whole_proof_cap_is_measured_in_a_blocks_encoding() {
        let branch = vec![Hash256::ZERO; 28];
        // A coinbase of 99,972 bytes: 55 bytes around its script (whose
        // length takes 5 bytes).
        let script = vec![0u8; 99_972 - 55];
        let mut p = proof(coinbase(&script), Vec::new(), 0);
        assert_eq!(p.parent_coinbase.len(), 99_972);
        p.coinbase_branch = branch;
        assert_eq!(p.proof_len(), MAX_POW_PROOF + 1);
        let namecoin = p.to_namecoin();
        assert_eq!(namecoin.len(), MAX_POW_PROOF - 10);
        assert!(matches!(
            AuxPow::from_namecoin(&mut Reader::new(&namecoin)),
            Err(DecodeError::TooLong { .. })
        ));
        assert!(AuxPow::from_bytes(&p.to_bytes()).is_err());
        // One byte less fits, in both.
        p.parent_coinbase = coinbase(&script[1..]);
        assert_eq!(p.proof_len(), MAX_POW_PROOF);
        assert_eq!(AuxPow::from_bytes(&p.to_bytes()).unwrap(), p);
        let namecoin = p.to_namecoin();
        assert_eq!(
            AuxPow::from_namecoin(&mut Reader::new(&namecoin)).unwrap(),
            p
        );
    }

    #[test]
    fn oversize_parts_are_refused_before_allocating() {
        let mut p = simple(&[], &[]);
        p.parent_coinbase = vec![0; MAX_PARENT_COINBASE + 1];
        assert!(AuxPow::from_bytes(&p.to_bytes()).is_err());
        // A Namecoin-format list claiming 2^64 - 1 hashes.
        let mut bytes = simple(&[], &[]).parent_coinbase;
        bytes.extend_from_slice(&[0; 32]);
        bytes.push(0xff);
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(AuxPow::from_namecoin(&mut Reader::new(&bytes)).is_err());
    }
}
