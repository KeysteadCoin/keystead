use keystead_common::codec::{write_len, write_vec};
use keystead_common::{Amount, Decode, DecodeError, Encode, Hash256, Reader};

use secp256k1::PublicKey;

use crate::error::TxError;

pub const TX_VERSION: u32 = 2;
/// A transaction that carries extensions (ADR 0047). Version 2 never does,
/// and is unchanged.
pub const TX_VERSION_EXTENSIONS: u32 = 3;
/// Extensions on one transaction at most, and their bytes in all.
pub const MAX_TX_EXTENSIONS: usize = 8;
pub const MAX_EXTENSION_BYTES: usize = 1_024;
/// A data output's bytes at most (ADR 0017, item 12).
pub const MAX_DATA_BYTES: usize = 80;
/// What an extension output may carry for the rules that will give it a
/// meaning.
pub const MAX_EXTENSION_OUTPUT_BYTES: usize = 64;
pub const MAX_TX_SIZE: usize = 100_000;
pub const MAX_TX_INPUTS: usize = 2_000;
pub const MAX_TX_OUTPUTS: usize = 2_000;
pub const MAX_MULTISIG_KEYS: usize = 15;

const TAG_TXID: &str = "KSTD/txid/v1";
const TAG_WTXID: &str = "KSTD/wtxid/v1";
const TAG_LOCK: &str = "KSTD/lock/v0";
const TAG_SIGHASH: &str = "KSTD/sighash/v1";
/// A policy spend's signatures also commit to the branch used (ADR 0050).
const TAG_SIGHASH_BRANCH: &str = "KSTD/sighash/v2";
const TAG_POLICY_LOCK: &str = "KSTD/lock/v1";
const TAG_BRANCH: &str = "KSTD/branch/v1";

/// Witness versions of a version 3 transaction (ADR 0050): 0 is today's
/// m-of-n condition, 1 a policy branch; 2 to 255 are reserved.
pub const WITNESS_DIRECT: u8 = 0;
pub const WITNESS_POLICY: u8 = 1;
/// Branches in one policy at most.
pub const MAX_POLICY_BRANCHES: usize = 4;
/// A reserved witness version's program at most: what its lock commits to.
pub const MAX_RESERVED_PROGRAM_BYTES: usize = 1_024;
/// A reserved witness's data at most: items, and bytes in all. Data is
/// what changes from spend to spend (signatures, say), so it is not part
/// of the lock; a later upgrade gives it meaning (ADR 0050 review).
pub const MAX_RESERVED_DATA_ITEMS: usize = 16;
pub const MAX_RESERVED_DATA_BYTES: usize = 4_096;

/// What an output is locked to: the hash of the [`SpendCondition`] that may
/// spend it. Single-key and multisig coins look identical until spent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LockHash(pub [u8; 32]);

impl Encode for LockHash {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

impl Decode for LockHash {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(LockHash(r.array()?))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct OutPoint {
    pub txid: Hash256,
    pub vout: u32,
}

impl Encode for OutPoint {
    fn encode(&self, out: &mut Vec<u8>) {
        self.txid.encode(out);
        self.vout.encode(out);
    }
}

impl Decode for OutPoint {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(OutPoint {
            txid: Hash256::decode(r)?,
            vout: r.u32()?,
        })
    }
}

/// What kind of coin an output is. Every kind is owned through `lock`; the
/// kind adds rules about when and how the coin may be spent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputKind {
    /// An ordinary coin.
    Pay,
    /// Coins locked for staking. They still belong to `lock`'s owner, but
    /// can only be spent into [`OutputKind::Unbonding`] outputs.
    Stake {
        /// Key that signs this stake's block votes. Deliberately separate
        /// from the keys in `lock`: it can vote but can never move the
        /// coins, which is what later allows delegating votes to a service
        /// node without handing over funds.
        vote_key: [u8; 33],
        /// Where this stake's rewards are paid.
        reward_lock: LockHash,
        /// The finality key that signs for this stake's weight
        /// (`finality.md` §2), its owner's own even when its block votes are
        /// delegated (owner decision E1).
        ffg_key: [u8; 48],
        /// `ffg_key`'s signature over [`deposit_root`]: proves possession of
        /// the key and binds it to this stake's owner, amount and reward lock.
        deposit_sig: [u8; 96],
    },
    /// Coins on their way out of staking. Spendable like ordinary coins,
    /// but only after the unbonding delay.
    Unbonding,
    /// Up to [`MAX_DATA_BYTES`] of data, and no coin: amount zero, an
    /// all-zero lock, at most one per transaction. Never spendable, and kept
    /// out of the coin set and the block filter (ADR 0047).
    Data(DataBytes),
    /// A kind today's rules don't know (codes 4 to 255): reserved for later
    /// upgrades, which give it rules of their own. Until one does, anyone
    /// may spend it (no signature is checked), and node policy refuses to
    /// relay or mine a transaction that creates or spends one, so nobody's
    /// coins are put there by mistake (ADR 0017, ADR 0047).
    Extension(ExtensionOutput),
}

/// The data a Stake output's `deposit_sig` signs (`finality.md` §2):
/// `ffg_key | lock | reward_lock | amount:u64`, under the "deposit" domain
/// ([`crate::Params::ffg_root`]).
pub fn deposit_data(
    ffg_key: &[u8; 48],
    lock: &LockHash,
    reward_lock: &LockHash,
    amount: Amount,
) -> Vec<u8> {
    let mut data = Vec::with_capacity(48 + 32 + 32 + 8);
    data.extend_from_slice(ffg_key);
    lock.encode(&mut data);
    reward_lock.encode(&mut data);
    amount.encode(&mut data);
    data
}

/// The first code of [`OutputKind::Extension`].
pub const FIRST_EXTENSION_KIND: u8 = 4;

/// A data output's bytes. Made only through [`DataBytes::new`], so the
/// length is in range and nothing past it is set: equal values have equal
/// encodings, and every one encodes and decodes back to itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DataBytes {
    len: u8,
    bytes: [u8; MAX_DATA_BYTES],
}

impl DataBytes {
    /// `None` past [`MAX_DATA_BYTES`].
    pub fn new(data: &[u8]) -> Option<Self> {
        let mut bytes = [0u8; MAX_DATA_BYTES];
        bytes.get_mut(..data.len())?.copy_from_slice(data);
        Some(DataBytes {
            len: u8::try_from(data.len()).ok()?,
            bytes,
        })
    }

    pub fn as_slice(&self) -> &[u8] {
        // `len` is at most MAX_DATA_BYTES, by construction.
        &self.bytes[..usize::from(self.len).min(MAX_DATA_BYTES)]
    }
}

/// An extension output's code and payload, made only through
/// [`ExtensionOutput::new`]: a code of [`FIRST_EXTENSION_KIND`] or more, and
/// nothing set past the payload, as for [`DataBytes`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExtensionOutput {
    kind: u8,
    len: u8,
    payload: [u8; MAX_EXTENSION_OUTPUT_BYTES],
}

impl ExtensionOutput {
    /// `None` for a code below [`FIRST_EXTENSION_KIND`] or a payload past
    /// [`MAX_EXTENSION_OUTPUT_BYTES`].
    pub fn new(kind: u8, data: &[u8]) -> Option<Self> {
        if kind < FIRST_EXTENSION_KIND {
            return None;
        }
        let mut payload = [0u8; MAX_EXTENSION_OUTPUT_BYTES];
        payload.get_mut(..data.len())?.copy_from_slice(data);
        Some(ExtensionOutput {
            kind,
            len: u8::try_from(data.len()).ok()?,
            payload,
        })
    }

    pub fn kind(&self) -> u8 {
        self.kind
    }

    pub fn payload(&self) -> &[u8] {
        // `len` is at most MAX_EXTENSION_OUTPUT_BYTES, by construction.
        &self.payload[..usize::from(self.len).min(MAX_EXTENSION_OUTPUT_BYTES)]
    }
}

impl OutputKind {
    /// A data output's kind with `bytes` (`None` past [`MAX_DATA_BYTES`]).
    pub fn data(bytes: &[u8]) -> Option<Self> {
        DataBytes::new(bytes).map(OutputKind::Data)
    }

    /// An extension output's kind (`None` for a code below
    /// [`FIRST_EXTENSION_KIND`] or a payload past its limit).
    pub fn extension(kind: u8, payload: &[u8]) -> Option<Self> {
        ExtensionOutput::new(kind, payload).map(OutputKind::Extension)
    }

    /// A data output's bytes.
    pub fn data_bytes(&self) -> Option<&[u8]> {
        match self {
            OutputKind::Data(data) => Some(data.as_slice()),
            _ => None,
        }
    }
}

impl Encode for OutputKind {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            OutputKind::Pay => 0u8.encode(out),
            OutputKind::Stake {
                vote_key,
                reward_lock,
                ffg_key,
                deposit_sig,
            } => {
                1u8.encode(out);
                vote_key.encode(out);
                reward_lock.encode(out);
                ffg_key.encode(out);
                deposit_sig.encode(out);
            }
            OutputKind::Unbonding => 2u8.encode(out),
            OutputKind::Data(data) => {
                3u8.encode(out);
                keystead_common::codec::write_bytes(out, data.as_slice());
            }
            OutputKind::Extension(ext) => {
                ext.kind().encode(out);
                keystead_common::codec::write_bytes(out, ext.payload());
            }
        }
    }
}

impl Decode for OutputKind {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match r.u8()? {
            0 => Ok(OutputKind::Pay),
            1 => Ok(OutputKind::Stake {
                vote_key: r.array()?,
                reward_lock: LockHash::decode(r)?,
                ffg_key: r.array()?,
                deposit_sig: r.array()?,
            }),
            2 => Ok(OutputKind::Unbonding),
            3 => {
                let bytes = r.bytes(MAX_DATA_BYTES)?;
                OutputKind::data(&bytes).ok_or(DecodeError::Invalid("data output"))
            }
            kind => {
                let payload = r.bytes(MAX_EXTENSION_OUTPUT_BYTES)?;
                OutputKind::extension(kind, &payload)
                    .ok_or(DecodeError::Invalid("extension output"))
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TxOut {
    pub amount: Amount,
    pub lock: LockHash,
    pub kind: OutputKind,
}

impl TxOut {
    /// An ordinary payment.
    pub fn pay(amount: Amount, lock: LockHash) -> Self {
        TxOut {
            amount,
            lock,
            kind: OutputKind::Pay,
        }
    }

    pub fn is_stake(&self) -> bool {
        matches!(self.kind, OutputKind::Stake { .. })
    }

    /// A data output carrying `bytes`: amount zero, no lock. `None` past
    /// [`MAX_DATA_BYTES`].
    pub fn data(bytes: &[u8]) -> Option<Self> {
        Some(TxOut {
            amount: Amount::ZERO,
            lock: LockHash([0; 32]),
            kind: OutputKind::data(bytes)?,
        })
    }

    pub fn is_data(&self) -> bool {
        matches!(self.kind, OutputKind::Data(_))
    }

    pub fn is_extension(&self) -> bool {
        matches!(self.kind, OutputKind::Extension(_))
    }

    /// A coin held under its lock: what an address's balance, a fund's
    /// total or proof of reserves counts. A data output is no coin, and an
    /// extension output is anyone's to spend until an upgrade gives it rules
    /// (ADR 0047), whatever lock it names.
    pub fn is_held(&self) -> bool {
        matches!(
            self.kind,
            OutputKind::Pay | OutputKind::Stake { .. } | OutputKind::Unbonding
        )
    }
}

impl Encode for TxOut {
    fn encode(&self, out: &mut Vec<u8>) {
        self.amount.encode(out);
        self.lock.encode(out);
        self.kind.encode(out);
    }
}

impl Decode for TxOut {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(TxOut {
            amount: Amount::decode(r)?,
            lock: LockHash::decode(r)?,
            kind: OutputKind::decode(r)?,
        })
    }
}

/// `threshold`-of-`pubkeys.len()` signatures are required to spend.
/// A normal single-key address is simply 1-of-1.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpendCondition {
    pub threshold: u8,
    /// Compressed secp256k1 public keys in strictly ascending byte order.
    /// The ordering makes the encoding (and so the address) unique per key set.
    pub pubkeys: Vec<[u8; 33]>,
}

impl SpendCondition {
    pub fn single(pubkey: [u8; 33]) -> Self {
        SpendCondition {
            threshold: 1,
            pubkeys: vec![pubkey],
        }
    }

    /// Builds an m-of-n condition, sorting the keys into canonical order.
    pub fn multisig(threshold: u8, mut pubkeys: Vec<[u8; 33]>) -> Result<Self, TxError> {
        pubkeys.sort_unstable();
        let cond = SpendCondition { threshold, pubkeys };
        cond.check()?;
        Ok(cond)
    }

    pub fn check(&self) -> Result<(), TxError> {
        let n = self.pubkeys.len();
        let m = self.threshold as usize;
        if n == 0 || n > MAX_MULTISIG_KEYS || m == 0 || m > n {
            return Err(TxError::BadCondition);
        }
        if !self.pubkeys.windows(2).all(|w| w[0] < w[1]) {
            return Err(TxError::BadCondition);
        }
        // Every key must be a real curve point, including keys that do not
        // sign this spend. Otherwise a "2-of-3" could hide a junk key that
        // can never sign and silently be a 2-of-2.
        if self
            .pubkeys
            .iter()
            .any(|key| PublicKey::from_slice(key).is_err())
        {
            return Err(TxError::BadCondition);
        }
        Ok(())
    }

    pub fn lock_hash(&self) -> LockHash {
        LockHash(Hash256::tagged(TAG_LOCK, &self.to_bytes()).0)
    }
}

impl Encode for SpendCondition {
    fn encode(&self, out: &mut Vec<u8>) {
        self.threshold.encode(out);
        write_vec(out, &self.pubkeys);
    }
}

impl Decode for SpendCondition {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SpendCondition {
            threshold: r.u8()?,
            pubkeys: r.vec(MAX_MULTISIG_KEYS)?,
        })
    }
}

/// A compact ECDSA signature made by `condition.pubkeys[key_index]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IndexedSig {
    pub key_index: u8,
    pub sig: [u8; 64],
}

impl Encode for IndexedSig {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key_index.encode(out);
        self.sig.encode(out);
    }
}

impl Decode for IndexedSig {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(IndexedSig {
            key_index: r.u8()?,
            sig: r.array()?,
        })
    }
}

/// One branch of a [`Policy`]: an m-of-n key set, and how many blocks the
/// coin must sit unmoved before this branch may spend it (0: any time).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Branch {
    pub condition: SpendCondition,
    pub after: u32,
}

impl Branch {
    pub fn hash(&self) -> [u8; 32] {
        let mut buf = Vec::with_capacity(4 + 1 + 4 + 33 * self.condition.pubkeys.len());
        self.after.encode(&mut buf);
        self.condition.encode(&mut buf);
        Hash256::tagged(TAG_BRANCH, &buf).0
    }
}

/// A typed spend condition (ADR 0017 item 11, ADR 0050): 1 to
/// [`MAX_POLICY_BRANCHES`] branches, any one of which may spend. A coin
/// is locked to the hash of the branches' hashes, in order; spending reveals
/// only the branch used and the others' hashes. Inheritance is two
/// branches: the owner's key any time, and the heir's after N blocks.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Policy {
    pub branches: Vec<Branch>,
}

impl Policy {
    /// A policy of `branches`, each well formed.
    pub fn new(branches: Vec<Branch>) -> Result<Self, TxError> {
        if branches.is_empty() || branches.len() > MAX_POLICY_BRANCHES {
            return Err(TxError::BadCondition);
        }
        for b in &branches {
            b.condition.check()?;
        }
        Ok(Policy { branches })
    }

    pub fn lock_hash(&self) -> LockHash {
        let hashes: Vec<[u8; 32]> = self.branches.iter().map(Branch::hash).collect();
        policy_lock(&hashes)
    }

    /// The witness path that spends through branch `index`, and that branch:
    /// `None` past the last branch.
    pub fn path(&self, index: usize) -> Option<(&Branch, SpendPath)> {
        let branch = self.branches.get(index)?;
        let others = self
            .branches
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, b)| b.hash())
            .collect();
        Some((
            branch,
            SpendPath::Branch {
                index: u8::try_from(index).ok()?,
                after: branch.after,
                others,
            },
        ))
    }
}

/// The lock of a policy whose branches hash to `hashes`, in order.
fn policy_lock(hashes: &[[u8; 32]]) -> LockHash {
    let mut buf = Vec::with_capacity(1 + 32 * hashes.len());
    // At most MAX_POLICY_BRANCHES, far inside u8.
    buf.push(u8::try_from(hashes.len()).unwrap_or(u8::MAX));
    for h in hashes {
        buf.extend_from_slice(h);
    }
    LockHash(Hash256::tagged(TAG_POLICY_LOCK, &buf).0)
}

/// How a witness's condition relates to the coin's lock (ADR 0050).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SpendPath {
    /// Witness version 0 (and every version 2 transaction): the condition
    /// itself hashes to the lock.
    Direct,
    /// Version 1: the condition is branch `index` of a policy, which may
    /// spend once the coin is `after` blocks old; `others` are the other
    /// branches' hashes, in order.
    Branch {
        index: u8,
        after: u32,
        others: Vec<[u8; 32]>,
    },
    /// Versions 2 to 255, reserved for upgrades: `program` hashes to the
    /// lock under its version, and nothing else is checked today (the
    /// condition is empty and there are no signatures; `data` is bounded
    /// but free, so an upgrade can put per-spend proofs there). Node policy
    /// refuses to relay or mine such a spend.
    Reserved {
        version: u8,
        program: Vec<u8>,
        data: Vec<Vec<u8>>,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Witness {
    pub condition: SpendCondition,
    pub sigs: Vec<IndexedSig>,
    /// Version 3 only; [`SpendPath::Direct`] otherwise.
    pub path: SpendPath,
}

impl Witness {
    /// Today's kind of witness: `condition` itself is the coin's.
    pub fn direct(condition: SpendCondition, sigs: Vec<IndexedSig>) -> Self {
        Witness {
            condition,
            sigs,
            path: SpendPath::Direct,
        }
    }

    /// The lock this witness opens.
    pub fn lock_hash(&self) -> LockHash {
        match &self.path {
            SpendPath::Direct => self.condition.lock_hash(),
            SpendPath::Branch {
                index,
                after,
                others,
            } => {
                let mine = Branch {
                    condition: self.condition.clone(),
                    after: *after,
                }
                .hash();
                let mut hashes = others.clone();
                // An index past the others is refused by `check_structure`;
                // clamped here all the same.
                let at = usize::from(*index).min(hashes.len());
                hashes.insert(at, mine);
                policy_lock(&hashes)
            }
            SpendPath::Reserved {
                version, program, ..
            } => LockHash(Hash256::tagged(&format!("KSTD/lock/v{version}"), program).0),
        }
    }

    /// Structural rules that need no chain state: a well-formed condition and
    /// exactly `threshold` signatures from distinct keys, in ascending key
    /// order. Exact count and fixed order leave one valid layout per signer
    /// set, so nobody can pad a transaction with extra signatures. A policy
    /// branch names a place among at most [`MAX_POLICY_BRANCHES`]; a
    /// reserved version carries only its body.
    pub fn check_structure(&self) -> Result<(), TxError> {
        match &self.path {
            SpendPath::Direct => {}
            SpendPath::Branch { index, others, .. } => {
                if others.len() >= MAX_POLICY_BRANCHES || usize::from(*index) > others.len() {
                    return Err(TxError::BadWitness);
                }
            }
            SpendPath::Reserved {
                version,
                program,
                data,
            } => {
                let data_bytes = data
                    .iter()
                    .map(Vec::len)
                    .fold(0usize, usize::saturating_add);
                if *version <= WITNESS_POLICY
                    || program.len() > MAX_RESERVED_PROGRAM_BYTES
                    || data.len() > MAX_RESERVED_DATA_ITEMS
                    || data_bytes > MAX_RESERVED_DATA_BYTES
                    || self.condition.threshold != 0
                    || !self.condition.pubkeys.is_empty()
                    || !self.sigs.is_empty()
                {
                    return Err(TxError::BadWitness);
                }
                return Ok(());
            }
        }
        self.condition.check()?;
        if self.sigs.len() != self.condition.threshold as usize {
            return Err(TxError::BadSignatureList);
        }
        if !self
            .sigs
            .windows(2)
            .all(|w| w[0].key_index < w[1].key_index)
        {
            return Err(TxError::BadSignatureList);
        }
        if self
            .sigs
            .iter()
            .any(|s| s.key_index as usize >= self.condition.pubkeys.len())
        {
            return Err(TxError::BadSignatureList);
        }
        Ok(())
    }
}

impl Witness {
    /// The witness as a transaction of `version` carries it: version 3
    /// starts with the witness version (ADR 0050); version 2 is today's
    /// form, condition and signatures (a path other than direct is refused
    /// by `check_tx`, so its encoding is never ambiguous).
    fn encode_for(&self, version: u32, out: &mut Vec<u8>) {
        if version != TX_VERSION_EXTENSIONS {
            self.encode_direct(out);
            return;
        }
        match &self.path {
            SpendPath::Direct => {
                WITNESS_DIRECT.encode(out);
                self.encode_direct(out);
            }
            SpendPath::Branch {
                index,
                after,
                others,
            } => {
                WITNESS_POLICY.encode(out);
                index.encode(out);
                after.encode(out);
                write_vec(out, others);
                self.encode_direct(out);
            }
            SpendPath::Reserved {
                version,
                program,
                data,
            } => {
                version.encode(out);
                keystead_common::codec::write_bytes(out, program);
                keystead_common::codec::write_len(out, data.len());
                for item in data {
                    keystead_common::codec::write_bytes(out, item);
                }
            }
        }
    }

    fn decode_for(version: u32, r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        if version != TX_VERSION_EXTENSIONS {
            return Witness::decode_direct(r);
        }
        match r.u8()? {
            WITNESS_DIRECT => Witness::decode_direct(r),
            WITNESS_POLICY => {
                let index = r.u8()?;
                let after = r.u32()?;
                let others = r.vec(MAX_POLICY_BRANCHES - 1)?;
                let rest = Witness::decode_direct(r)?;
                Ok(Witness {
                    path: SpendPath::Branch {
                        index,
                        after,
                        others,
                    },
                    ..rest
                })
            }
            reserved => {
                let program = r.bytes(MAX_RESERVED_PROGRAM_BYTES)?;
                let items = r.len(MAX_RESERVED_DATA_ITEMS)?;
                let mut data = Vec::with_capacity(items);
                let mut left = MAX_RESERVED_DATA_BYTES;
                for _ in 0..items {
                    let item = r.bytes(left)?;
                    left -= item.len();
                    data.push(item);
                }
                Ok(Witness {
                    condition: SpendCondition {
                        threshold: 0,
                        pubkeys: Vec::new(),
                    },
                    sigs: Vec::new(),
                    path: SpendPath::Reserved {
                        version: reserved,
                        program,
                        data,
                    },
                })
            }
        }
    }
}

/// The direct form, condition and signatures: what a version 2 transaction
/// carries, and what follows the witness version in version 3. Not a
/// public `Encode`, because it leaves out the path: a branch witness
/// written this way would read back as a direct one (ADR 0050 review).
impl Witness {
    /// Writes the condition and signatures only. For a witness whose path is
    /// not direct, the result does not describe it.
    pub fn encode_direct(&self, out: &mut Vec<u8>) {
        self.condition.encode(out);
        write_vec(out, &self.sigs);
    }

    /// Reads a direct witness: condition and signatures.
    pub fn decode_direct(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Witness {
            condition: SpendCondition::decode(r)?,
            sigs: r.vec(MAX_MULTISIG_KEYS)?,
            path: SpendPath::Direct,
        })
    }
}

/// One extension of a version 3 transaction (ADR 0047): a type and its
/// bytes, covered by the txid. Today's rules give no type a meaning; a later
/// upgrade gives one its rules. Node policy refuses to relay or mine a
/// transaction carrying a type it doesn't know.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TxExtension {
    pub kind: u32,
    pub data: Vec<u8>,
}

impl Encode for TxExtension {
    fn encode(&self, out: &mut Vec<u8>) {
        self.kind.encode(out);
        keystead_common::codec::write_bytes(out, &self.data);
    }
}

impl Decode for TxExtension {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(TxExtension {
            kind: r.u32()?,
            data: r.bytes(MAX_EXTENSION_BYTES)?,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TxIn {
    pub prevout: OutPoint,
    pub witness: Witness,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Tx {
    pub version: u32,
    /// Empty for a coinbase.
    pub inputs: Vec<TxIn>,
    pub outputs: Vec<TxOut>,
    /// Coinbase: must equal the block height (keeps every coinbase txid
    /// unique). Otherwise: the first block height that may include this tx.
    pub lock_time: u32,
    /// Version 3 only (empty otherwise): see [`TxExtension`].
    pub extensions: Vec<TxExtension>,
}

impl Tx {
    pub fn is_coinbase(&self) -> bool {
        self.inputs.is_empty()
    }

    /// Everything except signatures. The txid commits to this, so signing
    /// (or re-signing) never changes a transaction's id.
    fn encode_stripped(&self, out: &mut Vec<u8>) {
        self.version.encode(out);
        write_len(out, self.inputs.len());
        for input in &self.inputs {
            input.prevout.encode(out);
        }
        write_vec(out, &self.outputs);
        self.lock_time.encode(out);
        // Only version 3 has them; a version 2 transaction with any is
        // refused by `check_tx`, so its encoding is never ambiguous.
        if self.version == TX_VERSION_EXTENSIONS {
            write_vec(out, &self.extensions);
        }
    }

    pub fn txid(&self) -> Hash256 {
        let mut buf = Vec::new();
        self.encode_stripped(&mut buf);
        Hash256::tagged(TAG_TXID, &buf)
    }

    /// Hash of the full transaction including signatures. Blocks commit to
    /// this so the signatures are covered by proof of work.
    pub fn wtxid(&self) -> Hash256 {
        Hash256::tagged(TAG_WTXID, &self.to_bytes())
    }

    pub fn encoded_len(&self) -> usize {
        self.to_bytes().len()
    }

    /// The message each signature on input `index` signs. It commits to the
    /// network (so a testnet signature is useless on mainnet), the whole
    /// transaction via its txid, and the coin being spent.
    pub fn sighash(&self, magic: [u8; 4], txid: &Hash256, index: u32, spent: &TxOut) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 32 + 4 + 106);
        buf.extend_from_slice(&magic);
        txid.encode(&mut buf);
        index.encode(&mut buf);
        spent.encode(&mut buf);
        Hash256::tagged(TAG_SIGHASH, &buf)
    }

    /// The message signatures on input `index` sign when it spends through
    /// branch `branch` of a policy (ADR 0050): as [`Self::sighash`], and the
    /// branch, so a signature made for one branch is no use in another.
    pub fn sighash_branch(
        &self,
        magic: [u8; 4],
        txid: &Hash256,
        index: u32,
        spent: &TxOut,
        branch: u8,
    ) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 32 + 4 + 106 + 1);
        buf.extend_from_slice(&magic);
        txid.encode(&mut buf);
        index.encode(&mut buf);
        spent.encode(&mut buf);
        branch.encode(&mut buf);
        Hash256::tagged(TAG_SIGHASH_BRANCH, &buf)
    }
}

impl Encode for Tx {
    fn encode(&self, out: &mut Vec<u8>) {
        self.encode_stripped(out);
        for input in &self.inputs {
            input.witness.encode_for(self.version, out);
        }
    }
}

impl Decode for Tx {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let version = r.u32()?;
        let prevouts: Vec<OutPoint> = r.vec(MAX_TX_INPUTS)?;
        let outputs = r.vec(MAX_TX_OUTPUTS)?;
        let lock_time = r.u32()?;
        let extensions = if version == TX_VERSION_EXTENSIONS {
            r.vec(MAX_TX_EXTENSIONS)?
        } else {
            Vec::new()
        };
        let mut inputs = Vec::with_capacity(prevouts.len());
        for prevout in prevouts {
            inputs.push(TxIn {
                prevout,
                witness: Witness::decode_for(version, r)?,
            });
        }
        Ok(Tx {
            version,
            inputs,
            outputs,
            lock_time,
            extensions,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real public key, derived from a throwaway secret.
    fn pk(n: u8) -> [u8; 33] {
        let secret = secp256k1::SecretKey::from_slice(&[n; 32]).unwrap();
        PublicKey::from_secret_key(secp256k1::SECP256K1, &secret).serialize()
    }

    fn sample() -> Tx {
        Tx {
            version: TX_VERSION,
            inputs: vec![TxIn {
                prevout: OutPoint {
                    txid: Hash256::sha256(b"prev"),
                    vout: 1,
                },
                witness: Witness {
                    condition: SpendCondition::single([2u8; 33]),
                    sigs: vec![IndexedSig {
                        key_index: 0,
                        sig: [9u8; 64],
                    }],
                    path: SpendPath::Direct,
                },
            }],
            outputs: vec![TxOut {
                amount: Amount::from_units(5),
                lock: LockHash([3u8; 32]),
                kind: OutputKind::Pay,
            }],
            lock_time: 0,
            extensions: Vec::new(),
        }
    }

    #[test]
    fn round_trips() {
        let tx = sample();
        assert_eq!(Tx::from_bytes(&tx.to_bytes()), Ok(tx));
    }

    #[test]
    fn txid_ignores_signatures_but_wtxid_does_not() {
        let a = sample();
        let mut b = a.clone();
        b.inputs[0].witness.sigs[0].sig = [8u8; 64];
        assert_eq!(a.txid(), b.txid());
        assert_ne!(a.wtxid(), b.wtxid());
    }

    #[test]
    fn multisig_is_order_independent() {
        let (k1, k2, k3) = (pk(1), pk(2), pk(3));
        let a = SpendCondition::multisig(2, vec![k1, k2, k3]).unwrap();
        let b = SpendCondition::multisig(2, vec![k3, k1, k2]).unwrap();
        assert_eq!(a.lock_hash(), b.lock_hash());
        // A different threshold over the same keys is a different address.
        let c = SpendCondition::multisig(3, vec![k1, k2, k3]).unwrap();
        assert_ne!(a.lock_hash(), c.lock_hash());
    }

    #[test]
    fn rejects_malformed_conditions() {
        assert!(SpendCondition::multisig(1, vec![pk(1)]).is_ok());
        assert!(SpendCondition::multisig(0, vec![pk(1)]).is_err());
        assert!(SpendCondition::multisig(2, vec![pk(1)]).is_err());
        assert!(SpendCondition::multisig(1, vec![pk(1), pk(1)]).is_err());
        assert!(SpendCondition::multisig(1, vec![]).is_err());
        let mut descending = vec![pk(1), pk(2)];
        descending.sort_unstable();
        descending.reverse();
        let unsorted = SpendCondition {
            threshold: 1,
            pubkeys: descending,
        };
        assert_eq!(unsorted.check(), Err(TxError::BadCondition));
    }

    #[test]
    fn rejects_keys_that_are_not_curve_points() {
        // 0x04 is not a valid prefix for a 33-byte key, and an all-zero key
        // is not a point either.
        assert!(SpendCondition::multisig(1, vec![[4u8; 33]]).is_err());
        assert!(SpendCondition::multisig(1, vec![[0u8; 33]]).is_err());
        // A junk key hidden beside good ones is caught too.
        assert!(SpendCondition::multisig(2, vec![pk(1), pk(2), [4u8; 33]]).is_err());
    }

    #[test]
    fn rejects_bad_signature_lists() {
        let cond = SpendCondition::multisig(2, vec![pk(1), pk(2), pk(3)]).unwrap();
        let sig = |i| IndexedSig {
            key_index: i,
            sig: [0u8; 64],
        };
        let w = |sigs| Witness {
            condition: cond.clone(),
            sigs,
            path: SpendPath::Direct,
        };
        assert!(w(vec![sig(0), sig(2)]).check_structure().is_ok());
        assert!(w(vec![sig(0)]).check_structure().is_err());
        assert!(w(vec![sig(0), sig(1), sig(2)]).check_structure().is_err());
        assert!(w(vec![sig(1), sig(1)]).check_structure().is_err());
        assert!(w(vec![sig(2), sig(0)]).check_structure().is_err());
        assert!(w(vec![sig(0), sig(3)]).check_structure().is_err());
    }
}
