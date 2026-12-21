//! Finality's data in blocks (`docs/spec/finality.md` §3, §4, §8): the
//! attestations and evidence a block carries, their encodings and merkle
//! leaves, and the checks that need no chain state. What they mean (whose
//! votes they are, justification, burns) is the finality state's, built on
//! top of this.

use crate::bls::{FfgKey, FfgSig};
use crate::error::BlockError;
use crate::Params;
use keystead_common::codec::{write_bytes, write_vec, DecodeError, Reader};
use keystead_common::{Decode, Encode, Hash256};

const TAG_ATTESTATIONS: &str = "KSTD/ffg-attestations/v1";
const TAG_EVIDENCE: &str = "KSTD/ffg-evidence/v1";

/// Decoding ceilings, at least every network's parameter (§11; a test
/// checks), so nothing a peer sends allocates past them. The rules
/// themselves use the network's parameters.
pub const MAX_ATTESTATIONS: usize = 64;
pub const MAX_EVIDENCE: usize = 4;
pub const MAX_EVIDENCE_SIGNERS: usize = 64;
/// `2 × max_evidence_signers` (§8).
pub const MAX_POPS: usize = 2 * MAX_EVIDENCE_SIGNERS;
/// An attestation's bit list: one bit per committee member. Not a rule (the
/// exact length is the committee's), only a bound on what a peer can make
/// a reader allocate, under the block size limit.
pub const MAX_ATTESTATION_BITS_BYTES: usize = crate::block::MAX_BLOCK_SIZE;

/// What a finality vote says (§3): `slot_height:u64 | source_epoch:u64 |
/// source_hash:32 | target_epoch:u64 | target_hash:32`. Ordered field by
/// field, which is the order attestations in a block follow.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct VoteData {
    pub slot_height: u64,
    pub source_epoch: u64,
    pub source_hash: Hash256,
    pub target_epoch: u64,
    pub target_hash: Hash256,
}

impl Encode for VoteData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.slot_height.encode(out);
        self.source_epoch.encode(out);
        self.source_hash.encode(out);
        self.target_epoch.encode(out);
        self.target_hash.encode(out);
    }
}

impl Decode for VoteData {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(VoteData {
            slot_height: r.u64()?,
            source_epoch: r.u64()?,
            source_hash: Hash256::decode(r)?,
            target_epoch: r.u64()?,
            target_hash: Hash256::decode(r)?,
        })
    }
}

/// One committee's aggregated vote (§3): `committee:u32 | data | bits:
/// list<u8> | sig:96`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Attestation {
    pub committee: u32,
    pub data: VoteData,
    /// One bit per committee member in shuffled order, least significant
    /// bit first.
    pub bits: Vec<u8>,
    pub sig: FfgSig,
}

impl Attestation {
    /// The order attestations in a block follow (§4):
    /// `(target_epoch, committee, data)`.
    fn order_key(&self) -> (u64, u32, &VoteData) {
        (self.data.target_epoch, self.committee, &self.data)
    }
}

impl Encode for Attestation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.committee.encode(out);
        self.data.encode(out);
        write_bytes(out, &self.bits);
        self.sig.encode(out);
    }
}

impl Decode for Attestation {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Attestation {
            committee: r.u32()?,
            data: VoteData::decode(r)?,
            bits: r.bytes(MAX_ATTESTATION_BITS_BYTES)?,
            sig: r.array()?,
        })
    }
}

/// A vote by named keys (§8): `keys: list<48 bytes> | data | sig:96`, the
/// keys ascending, `sig` their aggregate over the vote.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IndexedVote {
    pub keys: Vec<FfgKey>,
    pub data: VoteData,
    pub sig: FfgSig,
}

impl Encode for IndexedVote {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.keys);
        self.data.encode(out);
        self.sig.encode(out);
    }
}

impl Decode for IndexedVote {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(IndexedVote {
            keys: r.vec(MAX_EVIDENCE_SIGNERS)?,
            data: VoteData::decode(r)?,
            sig: r.array()?,
        })
    }
}

/// A key and its proof of possession (§8): `key:48 | pop:96`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pop {
    pub key: FfgKey,
    pub pop: FfgSig,
}

impl Encode for Pop {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
        self.pop.encode(out);
    }
}

impl Decode for Pop {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Pop {
            key: r.array()?,
            pop: r.array()?,
        })
    }
}

/// Proof of an equivocation (§8): `IndexedVote | IndexedVote | pops:
/// list<(key | pop)>`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Evidence {
    pub first: IndexedVote,
    pub second: IndexedVote,
    pub pops: Vec<Pop>,
}

impl Encode for Evidence {
    fn encode(&self, out: &mut Vec<u8>) {
        self.first.encode(out);
        self.second.encode(out);
        write_vec(out, &self.pops);
    }
}

impl Decode for Evidence {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Evidence {
            first: IndexedVote::decode(r)?,
            second: IndexedVote::decode(r)?,
            pops: r.vec(MAX_POPS)?,
        })
    }
}

/// The merkle leaf of a block's attestations (§3), present in every block,
/// even with none.
pub fn attestations_leaf(attestations: &[Attestation]) -> Hash256 {
    let mut buf = Vec::new();
    write_vec(&mut buf, attestations);
    Hash256::tagged(TAG_ATTESTATIONS, &buf)
}

/// The merkle leaf of a block's evidence (§3), present in every block, even
/// with none.
pub fn evidence_leaf(evidence: &[Evidence]) -> Hash256 {
    let mut buf = Vec::new();
    write_vec(&mut buf, evidence);
    Hash256::tagged(TAG_EVIDENCE, &buf)
}

/// The BLS verifications a block needs (§11 `max_bls_per_block`): one per
/// attestation, two per evidence, one per inline proof and one per new
/// Stake output's deposit signature. Saturating: anything that large is
/// over the budget anyway.
pub fn bls_checks(block: &crate::Block) -> usize {
    let stakes = block
        .txs
        .iter()
        .flat_map(|tx| &tx.outputs)
        .filter(|o| o.is_stake())
        .count();
    data_checks(&block.attestations, &block.evidence, stakes)
}

/// [`bls_checks`] from a block's parts.
fn data_checks(attestations: &[Attestation], evidence: &[Evidence], new_stakes: usize) -> usize {
    let pops: usize = evidence.iter().map(|e| e.pops.len()).sum();
    attestations
        .len()
        .saturating_add(evidence.len().saturating_mul(2))
        .saturating_add(pops)
        .saturating_add(new_stakes)
}

/// The rules on a block's finality data that need no chain state (§3, §4,
/// §8): the counts and the BLS budget, the attestations' order with no
/// repeats, and each piece of evidence's shape. Signatures, committees and
/// whether the keys are proven are the finality state's to check.
pub fn check_block_data(block: &crate::Block, params: &Params) -> Result<(), BlockError> {
    let new_stakes = block
        .txs
        .iter()
        .flat_map(|tx| &tx.outputs)
        .filter(|o| o.is_stake())
        .count();
    check_data(&block.attestations, &block.evidence, new_stakes, params)
}

/// [`check_block_data`] from a block's parts: its attestations, evidence
/// and count of new Stake outputs. A light client, which has these but not
/// the whole block, runs the same checks (`finality.md` §14).
pub fn check_data(
    attestations: &[Attestation],
    evidence: &[Evidence],
    new_stakes: usize,
    params: &Params,
) -> Result<(), BlockError> {
    let ffg = &params.ffg;
    if attestations.len() > ffg.max_attestations_per_block
        || evidence.len() > ffg.max_evidence_per_block
    {
        return Err(BlockError::BadFinalityData("too many"));
    }
    if data_checks(attestations, evidence, new_stakes) > ffg.max_bls_per_block {
        return Err(BlockError::BadFinalityData("over the signature budget"));
    }
    check_attestation_order(attestations)?;
    for piece in evidence {
        check_evidence_shape(piece, ffg.max_evidence_signers)?;
    }
    Ok(())
}

/// Ascending `(target_epoch, committee, data)` (§4); attestations with the
/// same key may differ in bits, but no two may be identical (§3).
fn check_attestation_order(attestations: &[Attestation]) -> Result<(), BlockError> {
    let mut run_start = 0;
    for i in 1..=attestations.len() {
        let ends_run = i == attestations.len()
            || attestations[i - 1].order_key() != attestations[i].order_key();
        if i < attestations.len() && attestations[i - 1].order_key() > attestations[i].order_key() {
            return Err(BlockError::BadFinalityData("attestations out of order"));
        }
        if ends_run {
            // A run shares one key; at most 64 attestations, so pairwise
            // comparison is cheap.
            let run = &attestations[run_start..i];
            for (j, a) in run.iter().enumerate() {
                if run[j + 1..].contains(a) {
                    return Err(BlockError::BadFinalityData("an attestation repeats"));
                }
            }
            run_start = i;
        }
    }
    Ok(())
}

/// Whether one validator signing both `first` and `second` is
/// equivocation (§8): different votes for the same target epoch (a double
/// vote), or `first` surrounding `second`.
pub fn is_equivocation(first: &VoteData, second: &VoteData) -> bool {
    first != second
        && (first.target_epoch == second.target_epoch
            || (first.source_epoch < second.source_epoch
                && second.target_epoch < first.target_epoch))
}

/// Evidence's shape (§8): each vote names 1 to `max_signers` keys,
/// strictly ascending, at least one shared; the votes are an
/// equivocation; the inline proofs are strictly
/// ascending by key, at most `2 × max_signers`, each for a key one of the
/// votes names. Whether the keys are valid and proven and the signatures
/// hold is checked with the chain's state.
fn check_evidence_shape(evidence: &Evidence, max_signers: usize) -> Result<(), BlockError> {
    let bad = |what| Err(BlockError::BadFinalityData(what));
    for vote in [&evidence.first, &evidence.second] {
        if vote.keys.is_empty() || vote.keys.len() > max_signers {
            return bad("evidence names too few or too many keys");
        }
        if !vote.keys.windows(2).all(|w| w[0] < w[1]) {
            return bad("evidence keys out of order");
        }
    }
    if !is_equivocation(&evidence.first.data, &evidence.second.data) {
        return bad("evidence votes don't conflict");
    }
    // Both lists ascend, so a merge finds a shared key in linear time.
    let (mut i, mut j) = (0, 0);
    let (a, b) = (&evidence.first.keys, &evidence.second.keys);
    let shared = loop {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => break true,
            (Some(x), Some(y)) if x < y => i += 1,
            (Some(_), Some(_)) => j += 1,
            _ => break false,
        }
    };
    if !shared {
        return bad("evidence votes share no key");
    }
    if evidence.pops.len() > 2 * max_signers {
        return bad("too many inline proofs");
    }
    if !evidence.pops.windows(2).all(|w| w[0].key < w[1].key) {
        return bad("inline proofs out of order");
    }
    let named = |key: &FfgKey| {
        evidence.first.keys.binary_search(key).is_ok()
            || evidence.second.keys.binary_search(key).is_ok()
    };
    if !evidence.pops.iter().all(|p| named(&p.key)) {
        return bad("an inline proof for a key the evidence doesn't name");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(target_epoch: u64, slot_height: u64) -> VoteData {
        VoteData {
            slot_height,
            source_epoch: 0,
            source_hash: Hash256([1; 32]),
            target_epoch,
            target_hash: Hash256([2; 32]),
        }
    }

    fn att(committee: u32, data: VoteData, bits: u8) -> Attestation {
        Attestation {
            committee,
            data,
            bits: vec![bits],
            sig: [3; 96],
        }
    }

    fn vote(keys: &[u8], data: VoteData) -> IndexedVote {
        IndexedVote {
            keys: keys.iter().map(|&k| [k; 48]).collect(),
            data,
            sig: [4; 96],
        }
    }

    #[test]
    fn decoding_ceilings_cover_every_network() {
        for network in [
            crate::Network::Mainnet,
            crate::Network::Testnet,
            crate::Network::Regtest,
        ] {
            let params = network.params();
            let ffg = &params.ffg;
            assert!(ffg.max_attestations_per_block <= MAX_ATTESTATIONS);
            assert!(ffg.max_evidence_per_block <= MAX_EVIDENCE);
            assert!(ffg.max_evidence_signers <= MAX_EVIDENCE_SIGNERS);
        }
    }

    #[test]
    fn encodings_round_trip() {
        let a = att(7, data(3, 62), 0b101);
        assert_eq!(Attestation::from_bytes(&a.to_bytes()), Ok(a.clone()));
        let e = Evidence {
            first: vote(&[1, 2], data(3, 62)),
            second: vote(&[2], data(3, 63)),
            pops: vec![Pop {
                key: [1; 48],
                pop: [5; 96],
            }],
        };
        assert_eq!(Evidence::from_bytes(&e.to_bytes()), Ok(e.clone()));
        // committee 4 + data 88 + bits (4 + 1) + sig 96.
        assert_eq!(a.to_bytes().len(), 193);
    }

    #[test]
    fn attestations_ascend_and_never_repeat() {
        let ok = [
            att(0, data(3, 62), 1),
            att(0, data(3, 62), 2),
            att(1, data(3, 63), 1),
            att(0, data(4, 82), 1),
        ];
        assert_eq!(check_attestation_order(&ok), Ok(()));
        assert_eq!(check_attestation_order(&[]), Ok(()));
        // The same key with other bits is fine; the same attestation isn't,
        // even when not next to its twin.
        let twins = [
            att(0, data(3, 62), 1),
            att(0, data(3, 62), 2),
            att(0, data(3, 62), 1),
        ];
        assert!(check_attestation_order(&twins).is_err());
        // Target epoch first, then committee.
        let swapped = [att(1, data(3, 63), 1), att(0, data(3, 62), 1)];
        assert!(check_attestation_order(&swapped).is_err());
        let epochs = [att(0, data(4, 82), 1), att(5, data(3, 67), 1)];
        assert!(check_attestation_order(&epochs).is_err());
    }

    #[test]
    fn double_and_surround_votes() {
        let vote = |source_epoch, target_epoch, slot_height| VoteData {
            source_epoch,
            target_epoch,
            ..data(0, slot_height)
        };
        // Same target, different votes: a double vote, either way round.
        assert!(is_equivocation(&vote(1, 3, 62), &vote(1, 3, 63)));
        assert!(is_equivocation(&vote(1, 3, 63), &vote(1, 3, 62)));
        assert!(!is_equivocation(&vote(1, 3, 62), &vote(1, 3, 62)));
        // `first` surrounds `second`; the evidence names them in that order.
        assert!(is_equivocation(&vote(1, 5, 102), &vote(2, 4, 82)));
        assert!(!is_equivocation(&vote(2, 4, 82), &vote(1, 5, 102)));
        // Equal sources or consecutive votes don't conflict.
        assert!(!is_equivocation(&vote(1, 5, 102), &vote(1, 4, 82)));
        assert!(!is_equivocation(&vote(1, 3, 62), &vote(3, 4, 82)));
    }

    #[test]
    fn counts_and_the_signature_budget() {
        let params = crate::Network::Regtest.params();
        let mut block = params.genesis_block();
        assert_eq!(check_block_data(&block, params), Ok(()));
        assert_eq!(bls_checks(&block), 0);
        let max = params.ffg.max_attestations_per_block;
        block.attestations = (0..=max as u32).map(|c| att(c, data(3, 62), 1)).collect();
        assert!(check_block_data(&block, params).is_err(), "one too many");
        block.attestations.pop();
        assert_eq!(check_block_data(&block, params), Ok(()));
        assert_eq!(bls_checks(&block), max);
        // Evidence counts twice, and each inline proof once.
        let evidence = Evidence {
            first: vote(&[1, 2], data(3, 62)),
            second: vote(&[2], data(3, 63)),
            pops: vec![Pop {
                key: [1; 48],
                pop: [5; 96],
            }],
        };
        block.evidence = vec![evidence; 2];
        assert_eq!(bls_checks(&block), max + 6);
        // New Stake outputs count too: fill the budget with them.
        let stake = crate::tx::TxOut {
            amount: keystead_common::Amount::from_units(1),
            lock: crate::tx::LockHash([0; 32]),
            kind: crate::tx::OutputKind::Stake {
                vote_key: [2; 33],
                reward_lock: crate::tx::LockHash([0; 32]),
                ffg_key: [1; 48],
                deposit_sig: [2; 96],
            },
        };
        let room = params.ffg.max_bls_per_block - bls_checks(&block);
        block.txs[0]
            .outputs
            .extend(std::iter::repeat_n(stake, room));
        assert_eq!(check_block_data(&block, params), Ok(()));
        block.txs[0].outputs.push(stake);
        assert_eq!(
            check_block_data(&block, params),
            Err(BlockError::BadFinalityData("over the signature budget"))
        );
    }

    #[test]
    fn evidence_shape() {
        let good = Evidence {
            first: vote(&[1, 2], data(3, 62)),
            second: vote(&[2], data(3, 63)),
            pops: vec![
                Pop {
                    key: [1; 48],
                    pop: [5; 96],
                },
                Pop {
                    key: [2; 48],
                    pop: [5; 96],
                },
            ],
        };
        assert_eq!(check_evidence_shape(&good, 64), Ok(()));
        let mut e = good.clone();
        e.second = e.first.clone();
        assert!(check_evidence_shape(&e, 64).is_err(), "the same vote twice");
        let mut e = good.clone();
        e.second.keys = vec![[3; 48]];
        assert!(check_evidence_shape(&e, 64).is_err(), "no key in common");
        let mut e = good.clone();
        e.second.data = data(4, 82);
        assert!(check_evidence_shape(&e, 64).is_err(), "no conflict");
        let mut e = good.clone();
        e.first.keys.reverse();
        assert!(check_evidence_shape(&e, 64).is_err(), "keys descending");
        let mut e = good.clone();
        e.second.keys.clear();
        assert!(check_evidence_shape(&e, 64).is_err(), "no keys");
        assert!(
            check_evidence_shape(&good, 1).is_err(),
            "over the signers cap"
        );
        let mut e = good.clone();
        e.pops.reverse();
        assert!(check_evidence_shape(&e, 64).is_err(), "proofs descending");
        let mut e = good.clone();
        e.pops[1].key = [9; 48];
        assert!(
            check_evidence_shape(&e, 64).is_err(),
            "a proof for a stranger"
        );
        let mut e = good;
        e.pops.truncate(1);
        e.pops.push(e.pops[0]);
        assert!(check_evidence_shape(&e, 64).is_err(), "a duplicate proof");
    }
}
