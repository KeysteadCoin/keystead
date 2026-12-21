//! Merged-mining proofs (multi-algo §5), hostile input from peers and from
//! pool software through the aux-block RPC. The first byte picks the mode:
//! below 0x80, its low bit picks the encoding to parse, KSTD's own (in
//! blocks) or Namecoin's (the RPC); from 0x80, the rest builds a proof that
//! commits to a KSTD header, from fields the fuzzer chooses.
//!
//! Properties when parsing: parsing and checking never panic and never
//! allocate past the caps; each encoding is unique (whatever decodes
//! re-encodes to exactly the bytes it used, but for Namecoin's `hashBlock`,
//! dropped and re-encoded as zeros); and a proof Namecoin's parser accepts
//! round-trips through KSTD's encoding.
//!
//! Properties when building (ADR 0114: the success path, which parsing
//! random bytes never reaches because it needs matching hashes): the block
//! check (`multi::check_proof`) accepts the proof exactly when its marker
//! is unique and the parent's work meets the target. Its work output, the
//! draw seed's input, is the parent header's SHA-256d or scrypt and nothing
//! else. A format-5 header's seed is then bound to that work, and its id to
//! the proof's canonical encoding. A nonzero `parent_hash` is refused in
//! format 5 and ignored in format 4.
#![no_main]

use keystead_common::{Decode, Encode, Hash256, Reader};
use keystead_consensus::auxpow::{
    branch_root, expected_slot, AuxPow, AUXPOW_CHAIN_ID, MAX_POW_PROOF, MERGED_MINING_MARKER,
    PARENT_HEADER_LEN,
};
use keystead_consensus::block::{block_id, BlockHeader, PowProof, ID_FORMAT};
use keystead_consensus::multi::{check_proof, meets_target, ByteOrder, PowCache, SCRYPT, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::seeds::MergedSeeds;
use keystead_consensus::vote::draw_seed;
use keystead_consensus::{BlockError, Network};
use libfuzzer_sys::fuzz_target;
use primitive_types::U256;

fn exercise(proof: &AuxPow, leaf: &Hash256) {
    assert!(proof.to_bytes().len() <= MAX_POW_PROOF);
    for algo in 0..4 {
        let _ = proof.check(leaf, AUXPOW_CHAIN_ID, algo, U256::MAX);
    }
}

/// Reads the fuzzer's choices, zeros once they run out.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0u8; N];
        let n = N.min(self.0.len());
        out[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        out
    }
    fn byte(&mut self) -> u8 {
        self.take::<1>()[0]
    }
    fn some(&mut self, max: usize) -> Vec<u8> {
        let n = usize::from(self.byte()) % (max + 1);
        let n = n.min(self.0.len());
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        head.to_vec()
    }
}

fn compact(out: &mut Vec<u8>, n: usize) {
    // Scripts here stay under 0xfd bytes.
    out.push(u8::try_from(n).expect("a short script"));
}

fn build(b: &mut Bytes<'_>) {
    let params = Network::Regtest.params();
    let algo = if b.byte() & 1 == 0 { SHA256D } else { SCRYPT };
    let format = if b.byte() & 1 == 0 { ID_FORMAT } else { ID_FORMAT - 1 };
    let header = BlockHeader {
        version: (u32::from_le_bytes(b.take()) & !0xff) | format,
        prev_hash: Hash256(b.take()),
        merkle_root: Hash256(b.take()),
        filter_root: Hash256(b.take()),
        stake_root: Hash256(b.take()),
        reserved: Hash256(b.take()),
        time: u64::from_le_bytes(b.take()),
        bits: params.pow_limits[usize::from(algo)],
        algo,
        // Merged blocks carry no nonce of their own (§5).
        nonce: 0,
        extra: Hash256(b.take()),
    };
    let leaf = header.commitment();

    // The chain tree: KSTD's leaf in its slot, siblings from the fuzzer.
    let height = usize::from(b.byte() % 5);
    let tree_nonce = u32::from_le_bytes(b.take());
    let chain_index = expected_slot(tree_nonce, AUXPOW_CHAIN_ID, height);
    let chain_branch: Vec<Hash256> = (0..height).map(|_| Hash256(b.take())).collect();
    let root = branch_root(leaf, &chain_branch, chain_index);
    let mut reversed = root.0;
    reversed.reverse();

    // The coinbase script: anything around the commitment, under
    // Bitcoin's 100-byte coinbase script limit.
    let before = b.some(24);
    let after = b.some(24);
    let mut script = before.clone();
    script.extend_from_slice(&MERGED_MINING_MARKER);
    script.extend_from_slice(&reversed);
    script.extend_from_slice(&(1u32 << height).to_le_bytes());
    script.extend_from_slice(&tree_nonce.to_le_bytes());
    script.extend_from_slice(&after);
    let markers = script
        .windows(MERGED_MINING_MARKER.len())
        .filter(|w| *w == MERGED_MINING_MARKER)
        .count();
    // The fuzzer's bytes could hold the root before the marker: the check
    // takes the first occurrence, so that's a refusal too.
    let root_first = script
        .windows(32)
        .position(|w| w == reversed)
        .is_some_and(|at| at == before.len() + 4);
    let well_formed = markers == 1 && root_first;

    let mut coinbase = Vec::new();
    coinbase.extend_from_slice(&1u32.to_le_bytes());
    coinbase.push(1);
    coinbase.extend_from_slice(&[0u8; 32]);
    coinbase.extend_from_slice(&u32::MAX.to_le_bytes());
    compact(&mut coinbase, script.len());
    coinbase.extend_from_slice(&script);
    coinbase.extend_from_slice(&u32::MAX.to_le_bytes());
    coinbase.push(1);
    coinbase.extend_from_slice(&0u64.to_le_bytes());
    coinbase.push(0);
    coinbase.extend_from_slice(&0u32.to_le_bytes());

    // The parent's own tree: the coinbase at index 0, then the header.
    let coinbase_branch: Vec<Hash256> = (0..b.byte() % 4).map(|_| Hash256(b.take())).collect();
    let mut parent_header: [u8; PARENT_HEADER_LEN] = b.take();
    let parent_root = branch_root(Hash256::sha256d(&coinbase), &coinbase_branch, 0);
    parent_header[36..68].copy_from_slice(&parent_root.0);

    let proof = AuxPow {
        parent_coinbase: coinbase,
        parent_hash: Hash256::ZERO,
        coinbase_branch,
        coinbase_index: 0,
        chain_branch,
        chain_index,
        parent_header,
    };
    let expected_work = match algo {
        SHA256D => Hash256::sha256d(&parent_header).0,
        _ => keystead_pow_algos::scrypt_1024_1_1(&parent_header),
    };
    let target = compact_to_target(header.bits).expect("regtest's limit is a valid target");
    let meets = meets_target(&expected_work, ByteOrder::Little, target);

    let check = |proof: &AuxPow| {
        check_proof(
            &header,
            &PowProof::AuxPow(Box::new(proof.clone())),
            1,
            &Hash256::ZERO,
            &MergedSeeds::default(),
            &mut PowCache::default(),
            params,
        )
    };
    match check(&proof) {
        Ok(work) => {
            assert!(well_formed && meets, "a proof accepted that shouldn't be");
            // The seed's input is the parent's work, nothing the header or
            // the coinbase could choose without new work.
            let work = work.expect("AuxPoW is checked at once, never deferred");
            assert_eq!(work.0, expected_work);
            let seed = draw_seed(&header, &work);
            if header.has_proof_bound_id() {
                assert_ne!(seed.as_hash(), &leaf);
                assert_ne!(seed, draw_seed(&header, &Hash256::sha256(&work.0)));
            } else {
                assert_eq!(seed.as_hash(), &leaf);
            }
            // The id is taken over the canonical encoding, and the decoded
            // proof re-encodes to it.
            let digest = PowProof::AuxPow(Box::new(proof.clone())).digest();
            let again = AuxPow::from_bytes(&proof.to_bytes()).expect("its own encoding decodes");
            assert_eq!(PowProof::AuxPow(Box::new(again)).digest(), digest);
            let id = block_id(&header, &digest);
            // The one field the check ignores: a block rule in format 5, so
            // it can't make a second id for the same work.
            let mut loose = proof.clone();
            loose.parent_hash = Hash256([1; 32]);
            let loose_digest = PowProof::AuxPow(Box::new(loose.clone())).digest();
            if header.has_proof_bound_id() {
                assert_eq!(
                    check(&loose),
                    Err(BlockError::BadAuxPow("parent_hash must be zero"))
                );
                assert_ne!(block_id(&header, &loose_digest), id);
            } else {
                assert_eq!(check(&loose).ok().flatten(), Some(work));
                assert_eq!(block_id(&header, &loose_digest), id);
                assert_eq!(id, leaf);
            }
        }
        Err(BlockError::InsufficientWork) => assert!(well_formed && !meets),
        Err(BlockError::BadAuxPow(_)) => assert!(!well_formed, "a well-formed proof refused"),
        Err(e) => panic!("an unexpected refusal: {e:?}"),
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&kind, bytes)) = data.split_first() else {
        return;
    };
    if kind >= 0x80 {
        build(&mut Bytes(bytes));
        return;
    }
    let leaf = Hash256::sha256d(bytes);
    if kind % 2 == 0 {
        if let Ok(proof) = AuxPow::from_bytes(bytes) {
            assert_eq!(proof.to_bytes(), bytes, "a second KSTD encoding decodes");
            // Not the other way round here: in KSTD's encoding the coinbase
            // is any bytes, which needn't parse as a Bitcoin transaction.
            exercise(&proof, &leaf);
        }
    } else {
        let mut r = Reader::new(bytes);
        if let Ok(proof) = AuxPow::from_namecoin(&mut r) {
            let used = bytes.len() - r.remaining();
            // Unique except `hashBlock`, which is read and dropped (ADR
            // 0114: a format-5 block requires it zero), so it re-encodes as
            // zeros; it sits right after the coinbase.
            let mut expected = bytes[..used].to_vec();
            let at = proof.parent_coinbase.len();
            expected[at..at + 32].fill(0);
            assert_eq!(proof.to_namecoin(), expected, "a second Namecoin encoding parses");
            assert_eq!(proof.parent_hash, Hash256::ZERO);
            assert_eq!(AuxPow::from_bytes(&proof.to_bytes()).as_ref(), Ok(&proof));
            exercise(&proof, &leaf);
        }
    }
});
