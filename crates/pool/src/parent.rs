//! Parent-format work for the ASIC lanes (docs/plans/asic-lanes.md, parts 3
//! and 4): the Bitcoin-format coinbase and 80-byte header an ASIC hashes,
//! with KSTD's block committed in the coinbase as Namecoin's merged mining
//! does, and the [`AuxPow`] proof a share that meets KSTD's target becomes.
//!
//! The same work serves both kinds of parent:
//! - **standalone** ([`ParentWork::standalone`]): a coinbase and header made
//!   by the pool and carrying only KSTD's commitment. `auxpow.rs` never looks
//!   at the parent chain (it checks the commitment and the header's work),
//!   so these proofs are valid; the miner earns KSTD only.
//! - **a real parent** (`crate::parent_chain`): BTC testnet4 or LTC testnet,
//!   from that chain's block template, so one share can also be a parent
//!   block.
//!
//! Consensus is not changed: every proof made here is checked with
//! `AuxPow::check` before it is handed to the node, which checks it again.

use keystead_common::Hash256;
use keystead_consensus::auxpow::{
    branch_root, expected_slot, AuxPow, AUXPOW_CHAIN_ID, MERGED_MINING_MARKER, PARENT_HEADER_LEN,
};
use keystead_consensus::multi::{SCRYPT, SHA256D};
use keystead_pow_algos::scrypt_1024_1_1;
use primitive_types::U256;

/// The pool's part of the coinbase script, per session, and the miner's.
pub const EXTRANONCE1_LEN: usize = 4;
pub const EXTRANONCE2_LEN: usize = 4;
/// Each sending of a job to a session carries its own tag after the
/// extranonces, so two sendings of one job are different work (the ASIC
/// hour, 2026-12-20: a job re-sent under a new id, as M1's fix sends it,
/// had machines search the same work again and send its shares twice,
/// about a tenth of them refused as duplicates).
pub const SEND_TAG_LEN: usize = 4;

/// The tag for a session's `n`th sending: six bits a byte, so each byte is
/// under 0x40 and none can be part of the merged-mining marker
/// (`fa be 6d 6d`); distinct for 2^24 sendings, far more than are kept.
pub fn send_tag(n: u32) -> [u8; SEND_TAG_LEN] {
    [
        ((n >> 18) & 0x3f) as u8,
        ((n >> 12) & 0x3f) as u8,
        ((n >> 6) & 0x3f) as u8,
        (n & 0x3f) as u8,
    ]
}
/// The chain tree: 8 slots (ADR 0055: both lanes need at least
/// 8, so the extra merge-mined coins never share KSTD's slot), and the
/// nonce that places the chains in it.
pub const TREE_HEIGHT: usize = 3;
pub const TREE_NONCE: u32 = 0;
/// The pool's tag at the end of the coinbase script.
pub const POOL_TAG: &[u8] = b"/kstd-pool/";
/// Bitcoin's coinbase script must be 2 to 100 bytes.
pub const MAX_COINBASE_SCRIPT: usize = 100;
/// The version bits miners may roll (BIP310; the mask Bitcoin pools use,
/// clear of BIP9's signalling bits but for those ASICBoost uses).
pub const VERSION_ROLLING_MASK: u32 = 0x1fff_e000;
/// A standalone parent's header version and bits. Neither is checked by
/// anyone: the work is measured against KSTD's target.
pub const STANDALONE_VERSION: u32 = 0x2000_0000;
pub const STANDALONE_BITS: u32 = 0x1d00_ffff;

/// The merged-mining tree of chain leaves, and KSTD's place in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainTree {
    pub root: Hash256,
    /// KSTD's branch to the root.
    pub branch: Vec<Hash256>,
    pub index: u32,
    pub size: u32,
    pub nonce: u32,
}

impl ChainTree {
    /// KSTD's block `leaf` alone in a tree of `2^TREE_HEIGHT` slots, in the
    /// slot its chain ID calls for; the other slots hold zeros.
    pub fn kstd_only(leaf: Hash256) -> ChainTree {
        let size = 1u32 << TREE_HEIGHT;
        let index = expected_slot(TREE_NONCE, AUXPOW_CHAIN_ID, TREE_HEIGHT);
        let mut level = vec![Hash256::ZERO; size as usize];
        level[index as usize] = leaf;
        let (root, branch) = root_and_branch(level, index);
        ChainTree {
            root,
            branch,
            index,
            size,
            nonce: TREE_NONCE,
        }
    }

    /// What goes in the parent coinbase's script (multi-algo §5): the
    /// marker, the root (byte-reversed, as Namecoin writes it), the tree
    /// size and the nonce.
    pub fn commitment(&self) -> Vec<u8> {
        let mut out = MERGED_MINING_MARKER.to_vec();
        let mut root = self.root.0;
        root.reverse();
        out.extend_from_slice(&root);
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.nonce.to_le_bytes());
        out
    }
}

/// The root of a whole tree of `level` (a power of two long) and the
/// branch from slot `index`, hashed as `auxpow::branch_root` does.
fn root_and_branch(mut level: Vec<Hash256>, mut index: u32) -> (Hash256, Vec<Hash256>) {
    let mut branch = Vec::new();
    while level.len() > 1 {
        branch.push(level[(index ^ 1) as usize]);
        level = level
            .chunks(2)
            .map(|pair| {
                let mut both = [0u8; 64];
                both[..32].copy_from_slice(&pair[0].0);
                both[32..].copy_from_slice(&pair[1].0);
                Hash256::sha256d(&both)
            })
            .collect();
        index >>= 1;
    }
    (level[0], branch)
}

/// The Merkle branch of a block's first transaction (the coinbase) among
/// `txids` (the coinbase's own place is `txids[0]`, any value), and the
/// root, as Bitcoin builds it: an odd level repeats its last hash.
pub fn coinbase_branch(txids: &[Hash256]) -> Vec<Hash256> {
    let mut branch = Vec::new();
    let mut level: Vec<Hash256> = txids.to_vec();
    while level.len() > 1 {
        branch.push(level[1]);
        if level.len() % 2 == 1 {
            let last = level[level.len() - 1];
            level.push(last);
        }
        level = level
            .chunks(2)
            .map(|pair| {
                let mut both = [0u8; 64];
                both[..32].copy_from_slice(&pair[0].0);
                both[32..].copy_from_slice(&pair[1].0);
                Hash256::sha256d(&both)
            })
            .collect();
    }
    branch
}

/// The push of a block height at the start of a coinbase script, as
/// Bitcoin's BIP34 check expects it (`CScript() << height`): OP_0 for 0,
/// OP_1 to OP_16 for 1 to 16, otherwise the minimal little-endian bytes.
pub fn height_push(height: u64) -> Vec<u8> {
    match height {
        0 => vec![0x00],
        1..=16 => vec![0x50 + height as u8],
        _ => {
            let mut bytes = Vec::new();
            let mut n = height;
            while n > 0 {
                bytes.push((n & 0xff) as u8);
                n >>= 8;
            }
            // The top bit is a sign bit in a script number.
            if bytes.last().is_some_and(|b| b & 0x80 != 0) {
                bytes.push(0);
            }
            let mut out = vec![bytes.len() as u8];
            out.extend_from_slice(&bytes);
            out
        }
    }
}

/// Bitcoin's CompactSize.
pub fn write_compact(out: &mut Vec<u8>, n: u64) {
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

/// A coinbase output: its value in the parent's base units and its script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub value: u64,
    pub script: Vec<u8>,
}

/// A coinbase cut around the extranonces, as stratum sends it: `coinb1`,
/// then the pool's and the miner's extranonce, then `coinb2`. Room is kept
/// for a sending's tag at the start of `coinb2` ([`SEND_TAG_LEN`]), which
/// the returned `coinb2` leaves out. In Bitcoin
/// serialization without witness data, as the parent's Merkle tree (and
/// `auxpow.rs`) hashes it.
pub fn split_coinbase(
    tx_version: u32,
    script_head: &[u8],
    script_tail: &[u8],
    outputs: &[Output],
    lock_time: u32,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let script_len =
        script_head.len() + EXTRANONCE1_LEN + EXTRANONCE2_LEN + SEND_TAG_LEN + script_tail.len();
    if !(2..=MAX_COINBASE_SCRIPT).contains(&script_len) {
        return Err(format!(
            "the coinbase script would be {script_len} bytes; Bitcoin allows 2 to {MAX_COINBASE_SCRIPT}"
        ));
    }
    let mut coinb1 = tx_version.to_le_bytes().to_vec();
    coinb1.push(1); // one input
    coinb1.extend_from_slice(&[0u8; 32]);
    coinb1.extend_from_slice(&u32::MAX.to_le_bytes());
    write_compact(&mut coinb1, script_len as u64);
    coinb1.extend_from_slice(script_head);
    let mut coinb2 = script_tail.to_vec();
    coinb2.extend_from_slice(&u32::MAX.to_le_bytes()); // sequence
    write_compact(&mut coinb2, outputs.len() as u64);
    for o in outputs {
        coinb2.extend_from_slice(&o.value.to_le_bytes());
        write_compact(&mut coinb2, o.script.len() as u64);
        coinb2.extend_from_slice(&o.script);
    }
    coinb2.extend_from_slice(&lock_time.to_le_bytes());
    Ok((coinb1, coinb2))
}

/// The start of a coinbase script carrying KSTD's commitment: the height
/// push (BIP34; a standalone parent uses KSTD's height), then the
/// commitment. The extranonces follow it, then the sending's tag, then
/// [`POOL_TAG`].
pub fn script_head(height: u64, tree: &ChainTree) -> Vec<u8> {
    let mut head = height_push(height);
    head.extend_from_slice(&tree.commitment());
    head
}

/// What an ASIC hashes for one job: the parent header's fields, the
/// coinbase around the extranonces, and the coinbase's branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentWork {
    pub version: u32,
    /// The parent's previous block hash, as it sits in the header.
    pub prev_hash: [u8; 32],
    pub bits: u32,
    pub time: u32,
    pub coinb1: Vec<u8>,
    pub coinb2: Vec<u8>,
    pub merkle_branch: Vec<Hash256>,
    /// The parent chain's own target, for a real parent; `None` for a
    /// standalone one, which can never be a parent block.
    pub parent_target: Option<U256>,
}

impl ParentWork {
    /// A standalone parent for KSTD's block at `height`: one coinbase with
    /// one empty `OP_RETURN` output, alone in its block. `prev_hash` and
    /// `time` only vary the header; nothing checks them.
    pub fn standalone(
        height: u64,
        tree: &ChainTree,
        prev_hash: [u8; 32],
        time: u32,
    ) -> Result<ParentWork, String> {
        let (coinb1, coinb2) = split_coinbase(
            1,
            &script_head(height, tree),
            POOL_TAG,
            &[Output {
                value: 0,
                script: vec![0x6a],
            }],
            0,
        )?;
        Ok(ParentWork {
            version: STANDALONE_VERSION,
            prev_hash,
            bits: STANDALONE_BITS,
            time,
            coinb1,
            coinb2,
            merkle_branch: Vec::new(),
            parent_target: None,
        })
    }

    /// The whole coinbase for these extranonces and this sending's tag.
    pub fn coinbase(
        &self,
        extranonce1: &[u8; EXTRANONCE1_LEN],
        extranonce2: &[u8; EXTRANONCE2_LEN],
        tag: &[u8; SEND_TAG_LEN],
    ) -> Vec<u8> {
        let mut tx = self.coinb1.clone();
        tx.extend_from_slice(extranonce1);
        tx.extend_from_slice(extranonce2);
        tx.extend_from_slice(tag);
        tx.extend_from_slice(&self.coinb2);
        tx
    }

    /// `coinb2` as one sending's `mining.notify` carries it: its tag first.
    pub fn coinb2_for(&self, tag: &[u8; SEND_TAG_LEN]) -> Vec<u8> {
        let mut out = tag.to_vec();
        out.extend_from_slice(&self.coinb2);
        out
    }

    /// The 80-byte header a share hashes.
    pub fn header(
        &self,
        coinbase: &[u8],
        ntime: u32,
        nonce: u32,
        version: u32,
    ) -> [u8; PARENT_HEADER_LEN] {
        let root = branch_root(Hash256::sha256d(coinbase), &self.merkle_branch, 0);
        let mut h = [0u8; PARENT_HEADER_LEN];
        h[..4].copy_from_slice(&version.to_le_bytes());
        h[4..36].copy_from_slice(&self.prev_hash);
        h[36..68].copy_from_slice(&root.0);
        h[68..72].copy_from_slice(&ntime.to_le_bytes());
        h[72..76].copy_from_slice(&self.bits.to_le_bytes());
        h[76..80].copy_from_slice(&nonce.to_le_bytes());
        h
    }

    /// The previous hash as stratum's `mining.notify` carries it: each
    /// 4-byte word of the header's bytes reversed (what Bitcoin pools send
    /// and ASIC firmware undoes).
    pub fn notify_prev_hash(&self) -> String {
        let mut out = [0u8; 32];
        for (o, w) in out.chunks_mut(4).zip(self.prev_hash.chunks(4)) {
            o.copy_from_slice(&[w[3], w[2], w[1], w[0]]);
        }
        hex::encode(out)
    }

    /// The merged-mining proof for a share's coinbase and header.
    pub fn auxpow(
        &self,
        coinbase: Vec<u8>,
        header: [u8; PARENT_HEADER_LEN],
        tree: &ChainTree,
    ) -> AuxPow {
        AuxPow {
            parent_coinbase: coinbase,
            // Zero: a format-5 block requires it (ADR 0114), as the
            // node's Namecoin decoding makes it, and no check reads it.
            parent_hash: Hash256::ZERO,
            coinbase_branch: self.merkle_branch.clone(),
            coinbase_index: 0,
            chain_branch: tree.branch.clone(),
            chain_index: tree.index,
            parent_header: header,
        }
    }
}

/// A rolled header version: the job's bits outside the mask, the miner's
/// inside it. `None` if the miner set a bit outside `mask` (BIP310).
pub fn rolled_version(job_version: u32, version_bits: u32, mask: u32) -> Option<u32> {
    if version_bits & !mask != 0 {
        return None;
    }
    Some((job_version & !mask) | (version_bits & mask))
}

/// A parent header's proof-of-work hash (read little-endian against a
/// target, as Bitcoin and `auxpow.rs` do).
pub fn pow_hash(algo: u8, header: &[u8; PARENT_HEADER_LEN]) -> Option<[u8; 32]> {
    match algo {
        SHA256D => Some(Hash256::sha256d(header).0),
        SCRYPT => Some(scrypt_1024_1_1(header)),
        _ => None,
    }
}

/// Whether the merged-mining marker occurs exactly once in a coinbase's
/// script: `auxpow.rs` refuses a second one, which a miner's extranonce
/// could happen to spell. Such a share counts as work but can't be a block.
pub fn marker_once(coinbase: &[u8]) -> bool {
    // The script follows the version, the input count, the outpoint and
    // its length, one byte: [`split_coinbase`] keeps scripts to 100 bytes.
    let start = 4 + 1 + 36;
    let Some(&len) = coinbase.get(start) else {
        return false;
    };
    let Some(script) = coinbase.get(start + 1..start + 1 + usize::from(len)) else {
        return false;
    };
    usize::from(len) <= MAX_COINBASE_SCRIPT
        && script
            .windows(MERGED_MINING_MARKER.len())
            .filter(|w| *w == MERGED_MINING_MARKER)
            .count()
            == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::auxpow::MAX_CHAIN_BRANCH;
    use keystead_consensus::multi::{meets_target, ByteOrder};
    use proptest::prelude::*;

    fn leaf() -> Hash256 {
        Hash256::sha256d(b"a KSTD block header")
    }

    /// Grinds the nonce until the header meets `target`.
    fn grind(
        work: &ParentWork,
        algo: u8,
        en1: [u8; 4],
        en2: [u8; 4],
        version: u32,
        target: U256,
    ) -> (Vec<u8>, [u8; 80]) {
        let coinbase = work.coinbase(&en1, &en2, &[0; SEND_TAG_LEN]);
        for nonce in 0..u32::MAX {
            let header = work.header(&coinbase, work.time, nonce, version);
            let hash = pow_hash(algo, &header).unwrap();
            if meets_target(&hash, ByteOrder::Little, target) {
                return (coinbase, header);
            }
        }
        unreachable!("an easy target is met within a few tries")
    }

    #[test]
    fn kstds_slot_in_an_8_slot_tree_is_5_and_its_branch_leads_to_the_root() {
        let tree = ChainTree::kstd_only(leaf());
        // Namecoin's slot formula for 0x4B53 at nonce 0 in 8 slots.
        assert_eq!((tree.size, tree.index, tree.nonce), (8, 5, 0));
        // The coins ADR 0055 checks, by the same formula: no lane's
        // coins share a slot (Scrypt: DOGE 98, PEP 63, BELLS 16; SHA-256:
        // ELA 1,224, FB 8,228).
        let slot = |id| expected_slot(TREE_NONCE, id, TREE_HEIGHT);
        assert_eq!([slot(98), slot(63), slot(16)], [0, 1, 6]);
        assert_eq!([slot(1_224), slot(8_228)], [6, 2]);
        assert_eq!(tree.branch.len(), TREE_HEIGHT);
        assert!(tree.branch.len() <= MAX_CHAIN_BRANCH);
        assert_eq!(branch_root(leaf(), &tree.branch, tree.index), tree.root);
        // Every other slot is zero: the first sibling is a zero leaf.
        assert_eq!(tree.branch[0], Hash256::ZERO);
    }

    #[test]
    fn heights_are_pushed_as_bitcoins_bip34_check_expects() {
        assert_eq!(height_push(0), vec![0x00]);
        assert_eq!(height_push(1), vec![0x51]);
        assert_eq!(height_push(16), vec![0x60]);
        assert_eq!(height_push(17), vec![0x01, 17]);
        assert_eq!(height_push(127), vec![0x01, 0x7f]);
        // 128 needs a zero byte, or it would read as negative.
        assert_eq!(height_push(128), vec![0x02, 0x80, 0x00]);
        assert_eq!(height_push(0x01_2345), vec![0x03, 0x45, 0x23, 0x01]);
        assert_eq!(height_push(840_000), vec![0x03, 0x40, 0xd1, 0x0c]);
    }

    #[test]
    fn the_coinbase_branch_is_bitcoins() {
        let ids: Vec<Hash256> = (0..5u8).map(|i| Hash256::sha256d(&[i])).collect();
        let pair = |a: Hash256, b: Hash256| {
            let mut both = [0u8; 64];
            both[..32].copy_from_slice(&a.0);
            both[32..].copy_from_slice(&b.0);
            Hash256::sha256d(&both)
        };
        // Bitcoin's root of five: the fifth repeated at each odd level.
        let l1 = [
            pair(ids[0], ids[1]),
            pair(ids[2], ids[3]),
            pair(ids[4], ids[4]),
        ];
        let l2 = [pair(l1[0], l1[1]), pair(l1[2], l1[2])];
        let root = pair(l2[0], l2[1]);
        let branch = coinbase_branch(&ids);
        assert_eq!(branch, vec![ids[1], l1[1], l2[1]]);
        assert_eq!(branch_root(ids[0], &branch, 0), root);
        assert!(coinbase_branch(&ids[..1]).is_empty());
    }

    #[test]
    fn notify_prev_hash_reverses_each_word() {
        let mut prev = [0u8; 32];
        for (i, b) in prev.iter_mut().enumerate() {
            *b = i as u8;
        }
        let work = ParentWork::standalone(5, &ChainTree::kstd_only(leaf()), prev, 0).unwrap();
        assert!(work
            .notify_prev_hash()
            .starts_with("03020100070605040b0a0908"));
        // What ASIC firmware does: reverse each word back.
        let sent = hex::decode(work.notify_prev_hash()).unwrap();
        let back: Vec<u8> = sent
            .chunks(4)
            .flat_map(|w| w.iter().rev().copied())
            .collect();
        assert_eq!(back, prev);
    }

    #[test]
    fn version_rolling_stays_inside_the_mask() {
        assert_eq!(
            rolled_version(0x2000_0000, 0x0000_2000, VERSION_ROLLING_MASK),
            Some(0x2000_2000)
        );
        assert_eq!(
            rolled_version(0x2000_0000, 0x1fff_e000, VERSION_ROLLING_MASK),
            Some(0x3fff_e000)
        );
        assert_eq!(
            rolled_version(0x2000_0000, 0x0000_0001, VERSION_ROLLING_MASK),
            None
        );
        assert_eq!(
            rolled_version(0x2000_0000, 0x4000_0000, VERSION_ROLLING_MASK),
            None
        );
    }

    #[test]
    fn a_script_over_100_bytes_is_refused() {
        let head = vec![0u8; MAX_COINBASE_SCRIPT];
        assert!(split_coinbase(1, &head, POOL_TAG, &[], 0).is_err());
    }

    #[test]
    fn a_second_marker_from_the_extranonce_is_seen() {
        let tree = ChainTree::kstd_only(leaf());
        let work = ParentWork::standalone(9, &tree, [0; 32], 0).unwrap();
        let once = work.coinbase(&[1, 2, 3, 4], &[5, 6, 7, 8], &send_tag(9));
        assert!(marker_once(&once));
        let twice = work.coinbase(&[1, 2, 3, 4], &MERGED_MINING_MARKER, &send_tag(9));
        assert!(!marker_once(&twice));
        // No tag can make a second marker, with any extranonce around it.
        for n in [0, 1, 0x3f, 0xfff_fff, u32::MAX] {
            let tag = send_tag(n);
            assert!(tag.iter().all(|b| *b < 0x40));
            for en2 in [
                [0xfa, 0xbe, 0x6d, 0x6d],
                [0, 0xfa, 0xbe, 0x6d],
                [0, 0, 0xfa, 0xbe],
                [0, 0, 0, 0xfa],
            ] {
                assert!(
                    marker_once(&work.coinbase(&[0; 4], &en2, &tag))
                        == (en2 != MERGED_MINING_MARKER)
                );
            }
        }
    }

    /// The round trip the plan asks for: a pool-built proof, for both
    /// algorithms, rolled version and all, passes consensus's own check,
    /// in both encodings.
    #[test]
    fn a_pool_built_proof_validates_under_consensus() {
        for algo in [SHA256D, SCRYPT] {
            let tree = ChainTree::kstd_only(leaf());
            let work = ParentWork::standalone(1234, &tree, [7; 32], 1_790_000_000).unwrap();
            let target = U256::MAX >> 4;
            let version = rolled_version(work.version, 0x0012_4000, VERSION_ROLLING_MASK).unwrap();
            let (coinbase, header) = grind(&work, algo, [0xaa; 4], [0, 0, 0, 9], version, target);
            assert!(marker_once(&coinbase));
            let proof = work.auxpow(coinbase, header, &tree);
            proof.check(&leaf(), AUXPOW_CHAIN_ID, algo, target).unwrap();
            // Namecoin's serialization, as submitauxblock takes it.
            let bytes = proof.to_namecoin();
            let mut r = keystead_common::Reader::new(&bytes);
            let back = AuxPow::from_namecoin(&mut r).unwrap();
            assert_eq!(r.remaining(), 0);
            assert_eq!(back, proof);
            // KSTD's own encoding, as a block carries it.
            let mut kstd = Vec::new();
            keystead_common::Encode::encode(&proof, &mut kstd);
            let decoded: AuxPow = keystead_common::Decode::from_bytes(&kstd).unwrap();
            decoded
                .check(&leaf(), AUXPOW_CHAIN_ID, algo, target)
                .unwrap();
            // Not for another block, and not for another chain.
            assert!(proof
                .check(&Hash256::ZERO, AUXPOW_CHAIN_ID, algo, target)
                .is_err());
            assert!(proof.check(&leaf(), 98, algo, target).is_err());
        }
    }

    /// A real parent's coinbase has a branch: the proof still validates.
    #[test]
    fn a_proof_with_a_coinbase_branch_validates() {
        let tree = ChainTree::kstd_only(leaf());
        let mut work = ParentWork::standalone(77, &tree, [3; 32], 5).unwrap();
        let mut ids = vec![Hash256::ZERO];
        ids.extend((1..7u8).map(|i| Hash256::sha256d(&[i])));
        work.merkle_branch = coinbase_branch(&ids);
        let target = U256::MAX >> 3;
        let (coinbase, header) = grind(&work, SHA256D, [1; 4], [2; 4], work.version, target);
        work.auxpow(coinbase, header, &tree)
            .check(&leaf(), AUXPOW_CHAIN_ID, SHA256D, target)
            .unwrap();
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        /// Any extranonces, time and rolled bits: the proof checks, or
        /// only the work falls short, never the proof's shape (but for a
        /// second marker, which `marker_once` catches first).
        #[test]
        fn any_share_makes_a_well_formed_proof(
            en1 in any::<[u8; 4]>(),
            en2 in any::<[u8; 4]>(),
            ntime in any::<u32>(),
            nonce in any::<u32>(),
            bits in any::<u32>(),
            leaf_bytes in any::<[u8; 32]>(),
        ) {
            let leaf = Hash256(leaf_bytes);
            let tree = ChainTree::kstd_only(leaf);
            let work = ParentWork::standalone(500_000, &tree, [1; 32], 0).unwrap();
            let version = rolled_version(work.version, bits & VERSION_ROLLING_MASK, VERSION_ROLLING_MASK).unwrap();
            let coinbase = work.coinbase(&en1, &en2, &send_tag(en1[0].into()));
            let header = work.header(&coinbase, ntime, nonce, version);
            let proof = work.auxpow(coinbase.clone(), header, &tree);
            let result = proof.check(&leaf, AUXPOW_CHAIN_ID, SHA256D, U256::MAX);
            if marker_once(&coinbase) {
                prop_assert!(result.is_ok(), "{result:?}");
            } else {
                prop_assert!(result.is_err());
            }
        }

        /// Mainnet's ASIC lanes run on this standalone parent (owner,
        /// 2026-12-20). At mainnet's real starting targets, on both lanes,
        /// any share's proof is refused only for its work, never for its
        /// shape: the work is all that stands between a share and a block.
        #[test]
        fn at_mainnets_targets_only_the_work_can_fall_short(
            en1 in any::<[u8; 4]>(),
            en2 in any::<[u8; 4]>(),
            ntime in any::<u32>(),
            nonce in any::<u32>(),
            bits in any::<u32>(),
            leaf_bytes in any::<[u8; 32]>(),
            height in 1u64..10_000_000,
            scrypt in any::<bool>(),
        ) {
            use keystead_consensus::error::BlockError;
            use keystead_consensus::pow::compact_to_target;
            let algo = if scrypt { SCRYPT } else { SHA256D };
            let mainnet = keystead_consensus::Network::Mainnet.params();
            let target = compact_to_target(mainnet.start_bits[usize::from(algo)]).unwrap();
            let leaf = Hash256(leaf_bytes);
            let tree = ChainTree::kstd_only(leaf);
            let work = ParentWork::standalone(height, &tree, [9; 32], ntime).unwrap();
            let version = rolled_version(work.version, bits & VERSION_ROLLING_MASK, VERSION_ROLLING_MASK).unwrap();
            let coinbase = work.coinbase(&en1, &en2, &send_tag(en1[0].into()));
            prop_assume!(marker_once(&coinbase));
            let header = work.header(&coinbase, ntime, nonce, version);
            let proof = work.auxpow(coinbase, header, &tree);
            match proof.check(&leaf, AUXPOW_CHAIN_ID, algo, target) {
                Ok(_) | Err(BlockError::InsufficientWork) => {}
                Err(e) => prop_assert!(false, "a malformed proof at mainnet's target: {e:?}"),
            }
            // The same proof at the easiest target passes: nothing but the
            // work was short.
            prop_assert!(proof.check(&leaf, AUXPOW_CHAIN_ID, algo, U256::MAX).is_ok());
        }
    }
}
