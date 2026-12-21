use keystead_common::codec::write_vec;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};

use crate::auxpow::{AuxPow, MAX_POW_PROOF};
use crate::monero::MoneroProof;
use crate::tx::Tx;
use crate::vote::{Vote, MAX_VOTES};

/// The header format: the low 8 bits of `version` (spec §4). The high 24
/// bits are signal bits for upgrades ([`crate::activation`]).
pub const BLOCK_VERSION: u32 = 4;
/// At most this many extensions in a block's extension area (spec §4.2
/// rule 7, ADR 0053).
pub const MAX_BLOCK_EXTENSIONS: usize = 8;
/// At most this many data bytes across a block's extensions. A soft fork can
/// never raise it, so it is sized for finality data arriving later (a BLS
/// checkpoint record for 100,000 stakers is about 12.5 KB; ADR 0053). It
/// counts toward the block size limit.
pub const MAX_BLOCK_EXTENSION_BYTES: usize = 65_536;
/// Encoded header size in bytes (header v4).
pub const HEADER_SIZE: usize = 217;
/// At most this many entries in each list of a block's stake-change leaf
/// (spec §4.1): more than a 1,000,000-byte block can hold.
pub const MAX_STAKE_CHANGES: usize = 27_000;
pub const MAX_BLOCK_SIZE: usize = 1_000_000;
/// Smallest possible encoded transaction (version, two list lengths,
/// lock time). Bounds how many transactions a block can claim to hold.
const MIN_TX_SIZE: usize = 16;
const MAX_BLOCK_TXS: usize = MAX_BLOCK_SIZE / MIN_TX_SIZE;

const TAG_MERKLE_LEAF: &str = "KSTD/merkle/leaf";
const TAG_MERKLE_NODE: &str = "KSTD/merkle/node";
const TAG_VOTES: &str = "KSTD/votes/v1";
const TAG_BLOCK_EXT: &str = "KSTD/block-ext/v1";
const TAG_STAKE_CHANGE: &str = "KSTD/stake-change/v2";

/// The header format a `version` field names (its low 8 bits).
pub fn header_format(version: u32) -> u32 {
    version & 0xff
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BlockHeader {
    pub version: u32,
    pub prev_hash: Hash256,
    pub merkle_root: Hash256,
    /// Chained commitment to this block's compact filter and every filter
    /// before it. See [`crate::filter`].
    pub filter_root: Hash256,
    /// The stake root fixed at the first block of this block's voter
    /// period: the next period's stakes (spec §4.10).
    pub stake_root: Hash256,
    /// Reserved for a future UTXO-set commitment, so adding one will not
    /// need another header format. Any value is valid until a soft fork
    /// defines it (ADR 0081); templates set it to zero.
    pub reserved: Hash256,
    /// Unix seconds.
    pub time: u64,
    /// Difficulty target in Bitcoin's compact form.
    pub bits: u32,
    /// The proof-of-work algorithm. Must be 0 (SHA-256d) until the
    /// multi-algorithm rules are adopted.
    pub algo: u8,
    pub nonce: u64,
    /// Reserved for KawPow's mix hash and RandomX's seed. Must be all zero
    /// until the multi-algorithm rules are adopted.
    pub extra: Hash256,
}

impl BlockHeader {
    /// Double SHA-256 of the header (ADR 0114): what native SHA-256d work
    /// covers, what the merged proofs commit to (the AuxPoW chain-tree
    /// leaf, the Monero tag), and a format-4 block's id. Not a format-5
    /// block's id, which covers its proof too ([`block_id`]): only
    /// [`Block::id`] and [`ProvenHeader::id`] name a block.
    pub fn commitment(&self) -> Hash256 {
        Hash256::sha256d(&self.to_bytes())
    }

    /// Whether this header follows ADR 0114's rules (format 5 and later):
    /// its id covers its proof and its draws are seeded by its work.
    pub fn has_proof_bound_id(&self) -> bool {
        header_format(self.version) >= ID_FORMAT
    }
}

/// The first header format whose block id covers its proof and whose draws
/// are seeded by its work (ADR 0114).
pub const ID_FORMAT: u32 = 5;
const TAG_BLOCK_ID: &str = "KSTD/block-id/v1";

/// A block's id from its header and its proof's digest
/// ([`PowProof::digest`]), as bare headers carry it (ADR 0114): for format
/// 5, `Tagged("KSTD/block-id/v1", commitment || digest)`, so two proofs of
/// one header are two blocks; for format 4, the commitment alone.
pub fn block_id(header: &BlockHeader, proof_digest: &Hash256) -> Hash256 {
    block_id_from_commitment(
        &header.commitment(),
        header_format(header.version),
        proof_digest,
    )
}

/// [`block_id`] for a caller holding a header's commitment and format but
/// not the header: a merged-mining pool, which is handed the commitment
/// (`createauxblock`) and builds the proof.
pub fn block_id_from_commitment(
    commitment: &Hash256,
    format: u32,
    proof_digest: &Hash256,
) -> Hash256 {
    if header_format(format) >= ID_FORMAT {
        let mut buf = [0u8; 64];
        buf[..32].copy_from_slice(commitment.as_bytes());
        buf[32..].copy_from_slice(proof_digest.as_bytes());
        Hash256::tagged(TAG_BLOCK_ID, &buf)
    } else {
        *commitment
    }
}

impl PowProof {
    /// SHA-256 of the proof's canonical encoding (ADR 0114): taken over the
    /// decoded proof re-encoded, never over bytes as received.
    pub fn digest(&self) -> Hash256 {
        Hash256::sha256(&self.to_bytes())
    }
}

impl Encode for BlockHeader {
    fn encode(&self, out: &mut Vec<u8>) {
        self.version.encode(out);
        self.prev_hash.encode(out);
        self.merkle_root.encode(out);
        self.filter_root.encode(out);
        self.stake_root.encode(out);
        self.reserved.encode(out);
        self.time.encode(out);
        self.bits.encode(out);
        out.push(self.algo);
        self.nonce.encode(out);
        self.extra.encode(out);
    }
}

impl Decode for BlockHeader {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(BlockHeader {
            version: r.u32()?,
            prev_hash: Hash256::decode(r)?,
            merkle_root: Hash256::decode(r)?,
            filter_root: Hash256::decode(r)?,
            stake_root: Hash256::decode(r)?,
            reserved: Hash256::decode(r)?,
            time: r.u64()?,
            bits: r.u32()?,
            algo: r.u8()?,
            nonce: r.u64()?,
            extra: Hash256::decode(r)?,
        })
    }
}

/// How a block proves its header's work (multi-algo §2). It isn't covered
/// by the block hash and doesn't count toward the block's size: everything
/// consensus remembers about a block comes from its header and body, so two
/// valid proofs for one header leave every node in the same state.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum PowProof {
    /// The header's own work (tag 0x00).
    #[default]
    Native,
    /// Merged mining under a Bitcoin- or Litecoin-format parent (tag 0x01;
    /// SHA-256d and Scrypt blocks only, §5).
    AuxPow(Box<AuxPow>),
    /// Merged mining with Monero (tag 0x02; RandomX blocks only, §8.3).
    Monero(Box<MoneroProof>),
}

/// The tags of the proofs.
pub const POW_PROOF_NATIVE: u8 = 0x00;
pub const POW_PROOF_AUXPOW: u8 = 0x01;
pub const POW_PROOF_MONERO: u8 = 0x02;

impl Encode for PowProof {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            PowProof::Native => out.push(POW_PROOF_NATIVE),
            PowProof::AuxPow(aux) => {
                out.push(POW_PROOF_AUXPOW);
                aux.encode(out);
            }
            PowProof::Monero(proof) => {
                out.push(POW_PROOF_MONERO);
                proof.encode(out);
            }
        }
    }
}

impl Decode for PowProof {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let start = r.remaining();
        let proof = match r.u8()? {
            POW_PROOF_NATIVE => PowProof::Native,
            POW_PROOF_AUXPOW => PowProof::AuxPow(Box::new(AuxPow::decode(r)?)),
            POW_PROOF_MONERO => PowProof::Monero(Box::new(MoneroProof::decode(r)?)),
            _ => return Err(DecodeError::Invalid("unsupported proof-of-work proof")),
        };
        // Each part has its own cap; the whole proof has one too (§2).
        let len = start - r.remaining();
        if len > MAX_POW_PROOF {
            return Err(DecodeError::TooLong {
                len,
                max: MAX_POW_PROOF,
            });
        }
        Ok(proof)
    }
}

/// A header with the proof of its work, as a `Headers` message carries it
/// (multi-algo §2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProvenHeader {
    pub header: BlockHeader,
    pub proof: PowProof,
}

impl Encode for ProvenHeader {
    fn encode(&self, out: &mut Vec<u8>) {
        self.header.encode(out);
        self.proof.encode(out);
    }
}

impl ProvenHeader {
    /// The block's id (ADR 0114).
    pub fn id(&self) -> Hash256 {
        block_id(&self.header, &self.proof.digest())
    }

    /// The header with its proof's digest, without the proof itself.
    pub fn digested(&self) -> DigestedHeader {
        DigestedHeader {
            header: self.header,
            proof_digest: self.proof.digest(),
        }
    }
}

/// A header with its proof's digest ([`PowProof::digest`]): enough to name
/// the block (ADR 0114) without carrying the proof, which can be 101,000
/// bytes. What bare-header messages and wallet chain sources give.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DigestedHeader {
    pub header: BlockHeader,
    pub proof_digest: Hash256,
}

impl DigestedHeader {
    /// The block's id (ADR 0114).
    pub fn id(&self) -> Hash256 {
        block_id(&self.header, &self.proof_digest)
    }
}

impl Encode for DigestedHeader {
    fn encode(&self, out: &mut Vec<u8>) {
        self.header.encode(out);
        self.proof_digest.encode(out);
    }
}

impl Decode for DigestedHeader {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(DigestedHeader {
            header: BlockHeader::decode(r)?,
            proof_digest: Hash256::decode(r)?,
        })
    }
}

impl Block {
    /// The block's header with its proof's digest.
    pub fn digested_header(&self) -> DigestedHeader {
        DigestedHeader {
            header: self.header,
            proof_digest: self.pow_proof.digest(),
        }
    }
}

impl Decode for ProvenHeader {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(ProvenHeader {
            header: BlockHeader::decode(r)?,
            proof: PowProof::decode(r)?,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Block {
    pub header: BlockHeader,
    /// The proof of the header's work (multi-algo §2).
    pub pow_proof: PowProof,
    pub txs: Vec<Tx>,
    /// Stake votes on this block's parent. See [`crate::vote`].
    pub votes: Vec<Vote>,
    /// The extension area (ADR 0053): reserved for soft forks, which give
    /// a type rules of its own. Today's rules check only its limits.
    pub extensions: Vec<BlockExtension>,
    /// Finality attestations (`finality.md` §3).
    pub attestations: Vec<crate::ffg::Attestation>,
    /// Proofs of finality equivocation (`finality.md` §8).
    pub evidence: Vec<crate::ffg::Evidence>,
}

/// One entry of a block's extension area.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BlockExtension {
    pub kind: u32,
    pub data: Vec<u8>,
}

impl Encode for BlockExtension {
    fn encode(&self, out: &mut Vec<u8>) {
        self.kind.encode(out);
        keystead_common::codec::write_bytes(out, &self.data);
    }
}

impl Decode for BlockExtension {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(BlockExtension {
            kind: r.u32()?,
            data: r.bytes(MAX_BLOCK_EXTENSION_BYTES)?,
        })
    }
}

impl Block {
    /// The block's id (ADR 0114): what `prev_hash`, votes, finality
    /// checkpoints, the index and the network name it by.
    pub fn id(&self) -> Hash256 {
        block_id(&self.header, &self.pow_proof.digest())
    }

    /// The root the header commits to: every transaction, then the
    /// stake-change leaf, then a leaf for the extension area when it isn't
    /// empty, then the attestations and evidence leaves (always, so a tail
    /// leaf's place names its kind, `finality.md` §3), then one final leaf
    /// for the votes. Putting the votes under
    /// the same root means proof of work covers them, and a light client
    /// can be shown a block's votes with an ordinary merkle branch.
    pub fn compute_merkle_root(&self) -> Hash256 {
        merkle_root(&self.merkle_leaves())
    }

    /// [`Block::compute_merkle_root`] with the block's stake changes
    /// already computed, so a caller that needs both computes them once.
    pub fn merkle_root_with(&self, changes: &StakeChanges) -> Hash256 {
        merkle_root(&self.merkle_leaves_with(changes))
    }

    /// The merkle leaves in order; the votes leaf is always last.
    fn merkle_leaves(&self) -> Vec<Hash256> {
        self.merkle_leaves_with(&self.stake_changes())
    }

    fn merkle_leaves_with(&self, changes: &StakeChanges) -> Vec<Hash256> {
        let mut leaves: Vec<Hash256> = self.txs.iter().map(Tx::wtxid).collect();
        leaves.push(stake_change_leaf(changes));
        // Only when present, so an empty area adds nothing.
        if !self.extensions.is_empty() {
            leaves.push(extensions_leaf(&self.extensions));
        }
        leaves.push(crate::ffg::attestations_leaf(&self.attestations));
        leaves.push(crate::ffg::evidence_leaf(&self.evidence));
        leaves.push(votes_leaf(&self.votes));
        leaves
    }
}

/// A block's stake changes (spec §4.1, header-v4 §1): every outpoint its
/// transactions spend as stakes, and every Stake output they create, each
/// list sorted by outpoint. A function of the body alone: a transaction
/// spends stakes exactly when it has an Unbonding output (§3.4 rules 2 and
/// 3), so no UTXO lookup is needed. `records` lists, in block order, every
/// transaction carrying a delegation or service-node record
/// (`docs/spec/delegation.md` §5), so a light client learns of each one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StakeChanges {
    pub spent: Vec<crate::tx::OutPoint>,
    pub created: Vec<crate::tx::OutPoint>,
    pub records: Vec<Hash256>,
}

impl Block {
    /// This block's stake changes.
    pub fn stake_changes(&self) -> StakeChanges {
        let mut changes = StakeChanges::default();
        for tx in &self.txs {
            if tx.is_coinbase() {
                continue;
            }
            if tx.extensions.iter().any(|e| {
                e.kind == crate::delegation::NODE_RECORD
                    || e.kind == crate::delegation::DELEGATION_RECORD
            }) {
                changes.records.push(tx.txid());
            }
            if tx
                .outputs
                .iter()
                .any(|o| o.kind == crate::tx::OutputKind::Unbonding)
            {
                changes.spent.extend(tx.inputs.iter().map(|i| i.prevout));
            }
            // Hashed only for a transaction that creates a stake.
            if !tx.outputs.iter().any(|o| o.is_stake()) {
                continue;
            }
            let txid = tx.txid();
            for (vout, output) in tx.outputs.iter().enumerate() {
                if output.is_stake() {
                    changes.created.push(crate::tx::OutPoint {
                        txid,
                        // At most 2,000 outputs (§3.2), so it fits.
                        vout: vout as u32,
                    });
                }
            }
        }
        changes.spent.sort_unstable();
        changes.created.sort_unstable();
        changes
    }
}

impl Encode for StakeChanges {
    fn encode(&self, out: &mut Vec<u8>) {
        write_vec(out, &self.spent);
        write_vec(out, &self.created);
        write_vec(out, &self.records);
    }
}

impl Decode for StakeChanges {
    /// Each list's count is checked against [`MAX_STAKE_CHANGES`] before
    /// anything is allocated (header-v4 §5). Not checked: the order, which
    /// a reader compares with the leaf the proof commits to.
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(StakeChanges {
            spent: r.vec(MAX_STAKE_CHANGES)?,
            created: r.vec(MAX_STAKE_CHANGES)?,
            records: r.vec(MAX_STAKE_CHANGES)?,
        })
    }
}

/// The merkle leaf of a block's stake changes:
/// `Tagged("KSTD/stake-change/v2", spent: list<OutPoint> | created:
/// list<OutPoint> | records: list<txid>)`. Present in every block, even
/// when all are empty.
pub fn stake_change_leaf(changes: &StakeChanges) -> Hash256 {
    let mut buf = Vec::new();
    write_vec(&mut buf, &changes.spent);
    write_vec(&mut buf, &changes.created);
    write_vec(&mut buf, &changes.records);
    Hash256::tagged(TAG_STAKE_CHANGE, &buf)
}

/// The merkle leaf of a block's extension area.
pub fn extensions_leaf(extensions: &[BlockExtension]) -> Hash256 {
    let mut buf = Vec::new();
    write_vec(&mut buf, extensions);
    Hash256::tagged(TAG_BLOCK_EXT, &buf)
}

/// The last merkle leaf of every block: a hash of the votes it carries
/// (of the empty list, when it carries none).
pub fn votes_leaf(votes: &[Vote]) -> Hash256 {
    let mut buf = Vec::new();
    write_vec(&mut buf, votes);
    Hash256::tagged(TAG_VOTES, &buf)
}

impl Block {
    /// The block's size for the 1,000,000-byte limit: everything but its
    /// proof of work, which has its own caps (multi-algo §2).
    pub fn size_without_proof(&self) -> usize {
        self.to_bytes().len() - self.pow_proof.to_bytes().len()
    }
}

impl Encode for Block {
    fn encode(&self, out: &mut Vec<u8>) {
        self.header.encode(out);
        self.pow_proof.encode(out);
        write_vec(out, &self.txs);
        write_vec(out, &self.votes);
        write_vec(out, &self.extensions);
        write_vec(out, &self.attestations);
        write_vec(out, &self.evidence);
    }
}

impl Decode for Block {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Block {
            header: BlockHeader::decode(r)?,
            pow_proof: PowProof::decode(r)?,
            txs: r.vec(MAX_BLOCK_TXS)?,
            votes: r.vec(MAX_VOTES)?,
            extensions: r.vec(MAX_BLOCK_EXTENSIONS)?,
            attestations: r.vec(crate::ffg::MAX_ATTESTATIONS)?,
            evidence: r.vec(crate::ffg::MAX_EVIDENCE)?,
        })
    }
}

/// Merkle root over transaction hashes.
///
/// Leaves and inner nodes are hashed under different tags, and an unpaired
/// node is carried up unchanged rather than duplicated. Together these rule
/// out Bitcoin's duplicate-transaction mutation (CVE-2012-2459), where two
/// different transaction lists share one root.
pub fn merkle_root(leaves: &[Hash256]) -> Hash256 {
    if leaves.is_empty() {
        return Hash256::ZERO;
    }
    let mut level: Vec<Hash256> = leaves
        .iter()
        .map(|h| Hash256::tagged(TAG_MERKLE_LEAF, h.as_bytes()))
        .collect();
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => {
                    let mut buf = [0u8; 64];
                    buf[..32].copy_from_slice(left.as_bytes());
                    buf[32..].copy_from_slice(right.as_bytes());
                    Hash256::tagged(TAG_MERKLE_NODE, &buf)
                }
                // chunks(2) yields one or two items; a lone item is carried up.
                _ => pair[0],
            })
            .collect();
    }
    level[0]
}

fn merkle_node(left: &Hash256, right: &Hash256) -> Hash256 {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(left.as_bytes());
    buf[32..].copy_from_slice(right.as_bytes());
    Hash256::tagged(TAG_MERKLE_NODE, &buf)
}

/// The sibling hashes linking leaf `index` to [`merkle_root`]`(leaves)`,
/// bottom up. A level where the node has no sibling (it is carried up
/// alone) contributes nothing, exactly as `merkle_root` builds the tree.
/// Not a consensus rule: it lets a light client check a leaf (the votes)
/// against a header. `None` if `index` is out of range.
pub fn merkle_branch(leaves: &[Hash256], index: usize) -> Option<Vec<Hash256>> {
    if index >= leaves.len() {
        return None;
    }
    let mut level: Vec<Hash256> = leaves
        .iter()
        .map(|h| Hash256::tagged(TAG_MERKLE_LEAF, h.as_bytes()))
        .collect();
    let mut position = index;
    let mut branch = Vec::new();
    while level.len() > 1 {
        let sibling = position ^ 1;
        if sibling < level.len() {
            branch.push(level[sibling]);
        }
        level = level
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => merkle_node(left, right),
                _ => pair[0],
            })
            .collect();
        position /= 2;
    }
    Some(branch)
}

/// The root that leaf `leaf` at `index` of `count` leaves implies, given
/// its `branch` from [`merkle_branch`]. `None` if the shape is impossible
/// (index out of range, or too many or too few branch hashes), so a wrong
/// proof can never be mistaken for a right one.
pub fn merkle_root_from_branch(
    leaf: &Hash256,
    index: usize,
    count: usize,
    branch: &[Hash256],
) -> Option<Hash256> {
    if index >= count {
        return None;
    }
    let mut hash = Hash256::tagged(TAG_MERKLE_LEAF, leaf.as_bytes());
    let mut position = index;
    let mut width = count;
    let mut used = 0;
    while width > 1 {
        let sibling = position ^ 1;
        if sibling < width {
            let other = branch.get(used)?;
            used += 1;
            hash = if position.is_multiple_of(2) {
                merkle_node(&hash, other)
            } else {
                merkle_node(other, &hash)
            };
        }
        position /= 2;
        width = width.div_ceil(2);
    }
    (used == branch.len()).then_some(hash)
}

/// At most this many hashes in a tail proof: one per tree level, and a
/// block has far fewer than 2^32 leaves.
pub const MAX_TAIL_PROOF: usize = 32;

/// The proof of a block's last leaves (header-v4 §5, `finality.md` §14): its
/// stake changes, its extension, attestations and evidence leaves when it
/// has those, and its votes, with the multiproof tying them to the header's
/// `merkle_root`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailProof {
    pub changes: StakeChanges,
    /// Present exactly when the block carries extensions.
    pub extensions_leaf: Option<Hash256>,
    /// Always present (`finality.md` §3): a light client fetches the lists
    /// and checks them against these.
    pub attestations_leaf: Hash256,
    pub evidence_leaf: Hash256,
    pub proof: Vec<Hash256>,
    /// The block's merkle leaf count.
    pub leaves: u32,
}

/// The hashes proving the last `tail` of `leaves` (header-v4 §5): level by
/// level from the leaves, for each known node in ascending position whose
/// sibling exists and isn't known, that sibling. Not a consensus rule. `None`
/// if `tail` is zero or more than the leaves.
pub fn tail_proof(leaves: &[Hash256], tail: usize) -> Option<Vec<Hash256>> {
    if tail == 0 || tail > leaves.len() {
        return None;
    }
    let mut level: Vec<Hash256> = leaves
        .iter()
        .map(|h| Hash256::tagged(TAG_MERKLE_LEAF, h.as_bytes()))
        .collect();
    let mut first = leaves.len() - tail;
    let mut proof = Vec::new();
    while level.len() > 1 {
        // The known nodes are always `first..level.len()`: a tail stays a
        // tail. Only the first one's left sibling can be missing.
        if first % 2 == 1 {
            proof.push(level[first - 1]);
        }
        level = level
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => merkle_node(left, right),
                _ => pair[0],
            })
            .collect();
        first /= 2;
    }
    Some(proof)
}

/// The root that `tail`, the last leaves of a tree of `count` leaves,
/// implies with `proof` from [`tail_proof`]. `None` if the shape is
/// impossible or the proof has a hash too many or too few, so a wrong
/// proof is never taken for a right one. The proof doesn't pin `count`:
/// an unpaired node moves up unchanged, so one proof fits a family of tree
/// sizes. What it does establish is that the leaves are the block's last
/// ones (header-v4 §5, "The leaf count is not pinned").
pub fn root_from_tail_proof(tail: &[Hash256], count: usize, proof: &[Hash256]) -> Option<Hash256> {
    if tail.is_empty() || tail.len() > count || proof.len() > MAX_TAIL_PROOF {
        return None;
    }
    let mut known: Vec<Hash256> = tail
        .iter()
        .map(|h| Hash256::tagged(TAG_MERKLE_LEAF, h.as_bytes()))
        .collect();
    let mut first = count - tail.len();
    let mut width = count;
    let mut used = 0;
    while width > 1 {
        if first % 2 == 1 {
            known.insert(0, *proof.get(used)?);
            used += 1;
            first -= 1;
        }
        // `known` now starts at an even position and runs to the level's end.
        known = known
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => merkle_node(left, right),
                _ => pair[0],
            })
            .collect();
        first /= 2;
        width = width.div_ceil(2);
    }
    (used == proof.len() && known.len() == 1).then(|| known[0])
}

impl Block {
    /// The proof of this block's stake changes, extension, attestations
    /// and evidence leaves, and votes against its header (header-v4 §5).
    pub fn tail_proof(&self) -> TailProof {
        let changes = self.stake_changes();
        let leaves = self.merkle_leaves_with(&changes);
        let extensions_leaf =
            (!self.extensions.is_empty()).then(|| extensions_leaf(&self.extensions));
        let attestations_leaf = crate::ffg::attestations_leaf(&self.attestations);
        let evidence_leaf = crate::ffg::evidence_leaf(&self.evidence);
        let tail = 4 + usize::from(extensions_leaf.is_some());
        // In range: every block has at least one transaction, the
        // stake-change leaf and the votes leaf.
        let proof = tail_proof(&leaves, tail).unwrap_or_default();
        TailProof {
            changes,
            extensions_leaf,
            attestations_leaf,
            evidence_leaf,
            proof,
            // At most MAX_BLOCK_TXS + 5 leaves, far inside u32.
            leaves: u32::try_from(leaves.len()).unwrap_or(u32::MAX),
        }
    }
}

impl Encode for TailProof {
    fn encode(&self, out: &mut Vec<u8>) {
        self.changes.encode(out);
        match &self.extensions_leaf {
            None => out.push(0),
            Some(leaf) => {
                out.push(1);
                leaf.encode(out);
            }
        }
        self.attestations_leaf.encode(out);
        self.evidence_leaf.encode(out);
        write_vec(out, &self.proof);
        self.leaves.encode(out);
    }
}

impl Decode for TailProof {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(TailProof {
            changes: StakeChanges::decode(r)?,
            extensions_leaf: optional_leaf(r)?,
            attestations_leaf: Hash256::decode(r)?,
            evidence_leaf: Hash256::decode(r)?,
            proof: r.vec(MAX_TAIL_PROOF)?,
            leaves: r.u32()?,
        })
    }
}

/// A flag and, when it is 1, a leaf.
fn optional_leaf(r: &mut Reader<'_>) -> Result<Option<Hash256>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(Hash256::decode(r)?)),
        // One encoding per value.
        _ => Err(DecodeError::Invalid("flag")),
    }
}

impl Block {
    /// The merkle branch of transaction `index` and the block's leaf count,
    /// for a light client's proof that the transaction is in the block
    /// (`StakeDiff`, header-v4 §5). `None` past the last transaction.
    pub fn tx_branch(&self, index: usize) -> Option<(Vec<Hash256>, u32)> {
        if index >= self.txs.len() {
            return None;
        }
        let leaves = self.merkle_leaves();
        let branch = merkle_branch(&leaves, index)?;
        Some((branch, u32::try_from(leaves.len()).ok()?))
    }
}

/// Whether `votes` and `tail`'s stake changes and optional leaves are the
/// ones the block with `header` carries. Proof of work covers the header,
/// so a server can't invent them without mining.
pub fn tail_matches_header(header: &BlockHeader, votes: &[Vote], tail: &TailProof) -> bool {
    let Ok(count) = usize::try_from(tail.leaves) else {
        return false;
    };
    let mut leaves = vec![stake_change_leaf(&tail.changes)];
    leaves.extend(tail.extensions_leaf);
    leaves.push(tail.attestations_leaf);
    leaves.push(tail.evidence_leaf);
    leaves.push(votes_leaf(votes));
    // At least one transaction leaf comes before the tail.
    count > leaves.len()
        && root_from_tail_proof(&leaves, count, &tail.proof) == Some(header.merkle_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> Hash256 {
        Hash256::sha256(&[n])
    }

    proptest::proptest! {
        /// Every leaf's branch leads back to the same root as
        /// `merkle_root`, for every tree shape, and a branch only works for
        /// its own leaf, position and tree size.
        #[test]
        fn branches_prove_exactly_their_leaf(count in 1usize..70, pick in 0usize..70) {
            let leaves: Vec<Hash256> = (0..count).map(|i| Hash256::sha256(&i.to_le_bytes())).collect();
            let root = merkle_root(&leaves);
            let index = pick % count;
            let branch = merkle_branch(&leaves, index).unwrap();
            proptest::prop_assert_eq!(
                merkle_root_from_branch(&leaves[index], index, count, &branch),
                Some(root)
            );
            // Another leaf, position or size does not give the root.
            let other = Hash256::sha256(b"not a leaf");
            proptest::prop_assert_ne!(
                merkle_root_from_branch(&other, index, count, &branch),
                Some(root)
            );
            if count > 1 {
                let moved = (index + 1) % count;
                proptest::prop_assert_ne!(
                    merkle_root_from_branch(&leaves[index], moved, count, &branch),
                    Some(root)
                );
            }
            // (A branch can also fit a slightly different tree size: the
            // path for leaf 0 of 3 leaves is the same as of 4. That is
            // harmless: leaves, inner nodes, transactions and the votes
            // leaf are all hashed under different tags, so a proof can only
            // ever show that its own leaf is in the block.)
            // Out of range or a wrong-length branch is refused outright.
            proptest::prop_assert_eq!(merkle_branch(&leaves, count), None);
            proptest::prop_assert_eq!(merkle_root_from_branch(&leaves[index], count, count, &branch), None);
            let mut long = branch.clone();
            long.push(other);
            proptest::prop_assert_eq!(merkle_root_from_branch(&leaves[index], index, count, &long), None);
        }
    }

    #[test]
    fn a_blocks_votes_are_proven_against_its_header() {
        use crate::vote::Vote;
        let block = |txs: usize, votes: Vec<Vote>| {
            let mut b = Block {
                pow_proof: crate::block::PowProof::Native,
                header: BlockHeader {
                    version: BLOCK_VERSION,
                    prev_hash: h(1),
                    merkle_root: Hash256::ZERO,
                    filter_root: h(3),
                    reserved: Hash256::ZERO,
                    stake_root: Hash256::ZERO,
                    algo: 0,
                    extra: Hash256::ZERO,
                    time: 1,
                    bits: 0x207fffff,
                    nonce: 0,
                },
                txs: (0..txs)
                    .map(|i| crate::Tx {
                        version: crate::tx::TX_VERSION,
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        lock_time: i as u32,
                        extensions: Vec::new(),
                    })
                    .collect(),
                votes,
                extensions: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            };
            b.header.merkle_root = b.compute_merkle_root();
            b
        };
        let vote = |n: u8| Vote {
            stake: crate::OutPoint {
                txid: h(n),
                vout: 0,
            },
            block: h(1),
            approve: n.is_multiple_of(2),
            signals: 0,
            sig: [n; 64],
        };
        for txs in 1..9 {
            let b = block(txs, vec![vote(1), vote(2), vote(3)]);
            let tail = b.tail_proof();
            // The txs, the stake-change leaf, the two finality leaves, the
            // votes.
            assert_eq!(tail.leaves as usize, txs + 4);
            assert_eq!(tail.extensions_leaf, None);
            assert!(tail_matches_header(&b.header, &b.votes, &tail));
            // Other votes, an empty list, a wrong leaf count, other stake
            // changes, or a claimed extension leaf fail.
            assert!(!tail_matches_header(&b.header, &[vote(1)], &tail));
            assert!(!tail_matches_header(&b.header, &[], &tail));
            for leaves in [0, 1, 2, 3, 4, tail.leaves + 1] {
                let wrong = TailProof {
                    leaves,
                    ..tail.clone()
                };
                assert!(!tail_matches_header(&b.header, &b.votes, &wrong));
            }
            let mut more = tail.clone();
            more.changes.spent.push(crate::OutPoint {
                txid: h(7),
                vout: 0,
            });
            assert!(!tail_matches_header(&b.header, &b.votes, &more));
            let claimed = TailProof {
                extensions_leaf: Some(h(8)),
                ..tail.clone()
            };
            assert!(!tail_matches_header(&b.header, &b.votes, &claimed));
            let mut bad = tail.clone();
            if let Some(first) = bad.proof.first_mut() {
                *first = h(9);
                assert!(!tail_matches_header(&b.header, &b.votes, &bad));
            }
            let mut long = tail.clone();
            long.proof.push(h(9));
            assert!(!tail_matches_header(&b.header, &b.votes, &long));
            // With an extension area: five tail leaves, the extension leaf
            // after the stake changes, the votes still last; leaving it out
            // fails.
            let mut b = block(txs, vec![vote(1), vote(2), vote(3)]);
            b.extensions = vec![BlockExtension {
                kind: 1,
                data: vec![1, 2],
            }];
            b.header.merkle_root = b.compute_merkle_root();
            let tail = b.tail_proof();
            assert_eq!(tail.leaves as usize, txs + 5);
            assert_eq!(tail.extensions_leaf, Some(extensions_leaf(&b.extensions)));
            assert!(tail_matches_header(&b.header, &b.votes, &tail));
            let hidden = TailProof {
                extensions_leaf: None,
                ..tail.clone()
            };
            assert!(!tail_matches_header(&b.header, &b.votes, &hidden));
        }
    }

    /// header-v4 §5, "The leaf count is not pinned": the ambiguity the B5
    /// review found, pinned down so a later change notices if it shifts.
    #[test]
    fn leaf_counts_and_indices_are_not_pinned_but_membership_is() {
        let leaves: Vec<Hash256> = (0..11u32)
            .map(|i| Hash256::sha256(&i.to_le_bytes()))
            .collect();
        let root = merkle_root(&leaves);
        // One tail proof fits a family of sizes.
        let small: Vec<Hash256> = leaves[..4].to_vec();
        let proof = tail_proof(&small, 2).unwrap();
        let small_root = merkle_root(&small);
        for size in [4, 6, 10, 18] {
            assert_eq!(
                root_from_tail_proof(&small[2..], size, &proof),
                Some(small_root)
            );
        }
        // A transaction's branch: index 8 of 11 also proves as index 4 of 7.
        let branch = merkle_branch(&leaves, 8).unwrap();
        assert_eq!(
            merkle_root_from_branch(&leaves[8], 8, 11, &branch),
            Some(root)
        );
        assert_eq!(
            merkle_root_from_branch(&leaves[8], 4, 7, &branch),
            Some(root)
        );
        // But nothing that isn't a leaf of the tree proves under any index
        // or size: membership holds.
        let stranger = Hash256::sha256(b"not a leaf");
        for size in 1..=40 {
            for index in 0..size {
                assert_ne!(
                    merkle_root_from_branch(&stranger, index, size, &branch),
                    Some(root)
                );
            }
        }
    }

    proptest::proptest! {
        /// A tail proof of any length, on any tree size, gives back the
        /// tree's root, needs at most one hash per level, and only works
        /// for its own leaves and tree size.
        #[test]
        fn tail_proofs_prove_exactly_their_tail(count in 1usize..300, pick in 1usize..4) {
            let leaves: Vec<Hash256> = (0..count).map(|i| Hash256::sha256(&i.to_le_bytes())).collect();
            let tail = pick.min(count);
            let root = merkle_root(&leaves);
            let proof = tail_proof(&leaves, tail).unwrap();
            let levels = usize::BITS - (count - 1).leading_zeros();
            proptest::prop_assert!(proof.len() <= levels as usize);
            let ends = &leaves[count - tail..];
            proptest::prop_assert_eq!(root_from_tail_proof(ends, count, &proof), Some(root));
            // Leaves just before the tail can't pose as it, under any tree
            // size. (The size itself isn't pinned, header-v4 §5: the true
            // tail can fit other sizes too.)
            if count > tail {
                let shifted = &leaves[count - tail - 1..count - 1];
                for size in tail..=2 * count + 2 {
                    proptest::prop_assert_ne!(root_from_tail_proof(shifted, size, &proof), Some(root));
                }
            }
            let mut other = ends.to_vec();
            other[0] = Hash256::sha256(b"not a leaf");
            proptest::prop_assert_ne!(root_from_tail_proof(&other, count, &proof), Some(root));
        }
    }

    #[test]
    fn extensions_are_committed_only_when_present() {
        let tx = crate::Tx {
            version: crate::tx::TX_VERSION,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lock_time: 0,
            extensions: Vec::new(),
        };
        let mut b = Block {
            pow_proof: crate::block::PowProof::Native,
            header: BlockHeader {
                version: BLOCK_VERSION,
                prev_hash: h(1),
                merkle_root: Hash256::ZERO,
                filter_root: h(3),
                reserved: Hash256::ZERO,
                stake_root: Hash256::ZERO,
                algo: 0,
                extra: Hash256::ZERO,
                time: 1,
                bits: 0x207fffff,
                nonce: 0,
            },
            txs: vec![tx.clone()],
            votes: Vec::new(),
            extensions: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        };
        // Without extensions: no extension leaf; the finality leaves are
        // always there (finality.md §3).
        let changes = stake_change_leaf(&b.stake_changes());
        let att = crate::ffg::attestations_leaf(&[]);
        let ev = crate::ffg::evidence_leaf(&[]);
        assert_eq!(
            b.compute_merkle_root(),
            merkle_root(&[tx.wtxid(), changes, att, ev, votes_leaf(&[])])
        );
        b.extensions = vec![BlockExtension {
            kind: 2,
            data: vec![9],
        }];
        assert_eq!(
            b.compute_merkle_root(),
            merkle_root(&[
                tx.wtxid(),
                changes,
                extensions_leaf(&b.extensions),
                att,
                ev,
                votes_leaf(&[])
            ])
        );
        // The area round-trips with the block, and a different payload
        // changes the root.
        let back = Block::from_bytes(&b.to_bytes()).unwrap();
        assert_eq!(back, b);
        let root = b.compute_merkle_root();
        b.extensions[0].data = vec![8];
        assert_ne!(b.compute_merkle_root(), root);
    }

    #[test]
    fn header_round_trips_at_fixed_size() {
        let header = BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: h(1),
            merkle_root: h(2),
            filter_root: h(3),
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo: 0,
            extra: Hash256::ZERO,
            time: 1_791_849_600,
            bits: 0x1d00ffff,
            nonce: 42,
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_SIZE);
        assert_eq!(BlockHeader::from_bytes(&bytes), Ok(header));
    }

    #[test]
    fn merkle_root_depends_on_every_leaf_and_on_order() {
        assert_eq!(merkle_root(&[]), Hash256::ZERO);
        assert_ne!(merkle_root(&[h(1)]), h(1));
        assert_ne!(merkle_root(&[h(1), h(2)]), merkle_root(&[h(2), h(1)]));
        assert_ne!(
            merkle_root(&[h(1), h(2), h(3)]),
            merkle_root(&[h(1), h(2), h(4)])
        );
    }

    #[test]
    fn duplicating_the_last_leaf_changes_the_root() {
        // In Bitcoin these two lists share a root. Here they must not.
        assert_ne!(
            merkle_root(&[h(1), h(2), h(3)]),
            merkle_root(&[h(1), h(2), h(3), h(3)])
        );
    }
}
