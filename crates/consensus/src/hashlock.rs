//! Hash-locked coins: witness version 2 (spec §3.7, ADR 0088).
//!
//! A coin either side of an atomic swap can take: the claim key with the
//! secret behind `hash`, or the refund key once the coin has waited
//! `refund_after` blocks. The other chain's side (BTC, LTC) locks its coin
//! to the same SHA-256 hash, so a claim on one chain reveals the secret
//! that claims on the other.
//!
//! Before `hashlock_height` version 2 is still a reserved version (§3.6):
//! its program opens the lock and nothing else is checked. From that
//! height these rules add checks, so this is a soft fork.

use keystead_common::codec::{write_vec, Decode, Encode, Reader};
use keystead_common::Hash256;
use secp256k1::{ecdsa::Signature, Message, PublicKey, SECP256K1};

use crate::error::TxError;
use crate::tx::{
    IndexedSig, LockHash, SpendCondition, SpendPath, TxOut, Witness, MAX_MULTISIG_KEYS,
    MAX_RESERVED_PROGRAM_BYTES,
};

/// The witness version a hash-locked coin is spent with.
pub const WITNESS_HASHLOCK: u8 = 2;
/// The secret is exactly this long. Bitcoin-style swap scripts check the
/// size too (`OP_SIZE 32`): without it a secret of a length one chain
/// accepts and the other refuses would let one side claim and the other not.
pub const PREIMAGE_LEN: usize = 32;
/// `data[0]` of a claim.
pub const CLAIM: u8 = 0;
/// `data[0]` of a refund.
pub const REFUND: u8 = 1;

const TAG_SIGHASH_HASHLOCK: &str = "KSTD/sighash/v3";
const TAG_LOCK_HASHLOCK: &str = "KSTD/lock/v2";

/// What a hash-locked coin's lock commits to: its program.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HashLock {
    /// `SHA256(secret)`, single SHA-256 as Bitcoin's `OP_SHA256`.
    pub hash: [u8; 32],
    /// Spends with the secret, at any time.
    pub claim: SpendCondition,
    /// Spends without the secret once the coin is this many blocks old
    /// (a relative wait, as a policy branch's, §3.6).
    pub refund_after: u32,
    pub refund: SpendCondition,
}

impl Encode for HashLock {
    fn encode(&self, out: &mut Vec<u8>) {
        self.hash.encode(out);
        self.claim.encode(out);
        self.refund_after.encode(out);
        self.refund.encode(out);
    }
}

impl HashLock {
    /// Reads a program. It must decode exactly and both conditions be well
    /// formed (§3.1), or no spend of the coin is valid. A wallet runs this
    /// on any lock a counterparty proposes before paying to it.
    pub fn from_program(program: &[u8]) -> Result<Self, TxError> {
        let lock = Self::decode_program(program)?;
        lock.check()?;
        Ok(lock)
    }

    /// The program's layout only, no key checks: the cheap part, so a
    /// wrong secret or an early refund is refused before any point is
    /// decompressed.
    fn decode_program(program: &[u8]) -> Result<Self, TxError> {
        let mut r = Reader::new(program);
        let lock = (|| {
            Ok::<_, keystead_common::codec::DecodeError>(HashLock {
                hash: r.array()?,
                claim: SpendCondition::decode(&mut r)?,
                refund_after: r.u32()?,
                refund: SpendCondition::decode(&mut r)?,
            })
        })()
        .map_err(|_| TxError::BadHashLock)?;
        r.finish().map_err(|_| TxError::BadHashLock)?;
        Ok(lock)
    }

    /// Whether a coin paid to this lock can ever be spent: both conditions
    /// well formed (§3.1), and the program within a reserved witness's
    /// 1,024 bytes (§3.6), which holds at most 29 keys between the two
    /// sides. A lock past that takes coins nobody can ever move, so wallets
    /// check it before paying to one (review M1).
    pub fn check(&self) -> Result<(), TxError> {
        if self.program().len() > MAX_RESERVED_PROGRAM_BYTES {
            return Err(TxError::BadHashLock);
        }
        self.claim.check().map_err(|_| TxError::BadHashLock)?;
        self.refund.check().map_err(|_| TxError::BadHashLock)
    }

    pub fn program(&self) -> Vec<u8> {
        self.to_bytes()
    }

    /// The lock to pay to: `Tagged("KSTD/lock/v2", program)`, what any
    /// reserved version 2 witness opens (§3.6).
    pub fn lock_hash(&self) -> LockHash {
        LockHash(Hash256::tagged(TAG_LOCK_HASHLOCK, &self.program()).0)
    }

    /// A claim witness: the secret and the claim condition's signatures.
    pub fn claim_witness(&self, secret: [u8; PREIMAGE_LEN], sigs: &[IndexedSig]) -> Witness {
        self.witness(vec![vec![CLAIM], secret.to_vec(), sig_list(sigs)])
    }

    /// A refund witness: the refund condition's signatures.
    pub fn refund_witness(&self, sigs: &[IndexedSig]) -> Witness {
        self.witness(vec![vec![REFUND], sig_list(sigs)])
    }

    fn witness(&self, data: Vec<Vec<u8>>) -> Witness {
        Witness {
            condition: SpendCondition {
                threshold: 0,
                pubkeys: Vec::new(),
            },
            sigs: Vec::new(),
            path: SpendPath::Reserved {
                version: WITNESS_HASHLOCK,
                program: self.program(),
                data,
            },
        }
    }
}

fn sig_list(sigs: &[IndexedSig]) -> Vec<u8> {
    let mut out = Vec::new();
    write_vec(&mut out, sigs);
    out
}

/// Which way a witness spends, read from its data.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Spend {
    Claim {
        secret: [u8; PREIMAGE_LEN],
        sigs: Vec<IndexedSig>,
    },
    Refund {
        sigs: Vec<IndexedSig>,
    },
}

impl Spend {
    /// `data` is `[CLAIM], secret, signatures` or `[REFUND], signatures`,
    /// nothing more: one layout per spend, so nobody can pad it.
    pub fn from_data(data: &[Vec<u8>]) -> Result<Self, TxError> {
        let sigs = |item: &[u8]| {
            let mut r = Reader::new(item);
            let sigs = r.vec(MAX_MULTISIG_KEYS).map_err(|_| TxError::BadHashLock)?;
            r.finish().map_err(|_| TxError::BadHashLock)?;
            Ok::<Vec<IndexedSig>, TxError>(sigs)
        };
        match data {
            [kind, secret, list] if kind.as_slice() == [CLAIM] => Ok(Spend::Claim {
                secret: secret
                    .as_slice()
                    .try_into()
                    .map_err(|_| TxError::BadHashLock)?,
                sigs: sigs(list)?,
            }),
            [kind, list] if kind.as_slice() == [REFUND] => Ok(Spend::Refund { sigs: sigs(list)? }),
            _ => Err(TxError::BadHashLock),
        }
    }
}

/// The message signatures on input `index` sign when it spends a
/// hash-locked coin: as a policy branch's (§3.3 rule 5), with `CLAIM` or
/// `REFUND` in the branch's place, under its own tag, so a signature for
/// one way is no use for the other and none moves to another kind of spend.
pub fn sighash(magic: [u8; 4], txid: &Hash256, index: u32, spent: &TxOut, way: u8) -> Hash256 {
    let mut buf = Vec::with_capacity(4 + 32 + 4 + 106 + 1);
    buf.extend_from_slice(&magic);
    txid.encode(&mut buf);
    index.encode(&mut buf);
    spent.encode(&mut buf);
    way.encode(&mut buf);
    Hash256::tagged(TAG_SIGHASH_HASHLOCK, &buf)
}

/// What a valid spend did, for the rules that look at it afterwards.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spent {
    Claim,
    /// Through the refund, which had a wait of this many blocks.
    Refund {
        after: u32,
    },
}

/// The rules of §3.7 for input `index`, spending `spent` (created at
/// `created`) in a block at `height`. The caller has already checked that
/// the program opens the coin's lock, and calls this only from
/// `hashlock_height` and for a coin that isn't an Extension coin.
#[allow(clippy::too_many_arguments)]
pub fn verify(
    txid: &Hash256,
    index: usize,
    spent: &TxOut,
    created: u64,
    height: u64,
    magic: [u8; 4],
    program: &[u8],
    data: &[Vec<u8>],
) -> Result<Spent, TxError> {
    // Layout first; the keys (up to 29 point decompressions) only after
    // the secret or the wait has passed (review L3). Either way an invalid
    // spend is refused: only the cost of refusing changes.
    let lock = HashLock::decode_program(program)?;
    let spend = Spend::from_data(data)?;
    match &spend {
        Spend::Claim { secret, .. } if Hash256::sha256(secret).0 != lock.hash => {
            return Err(TxError::WrongSecret(index));
        }
        Spend::Refund { .. } if height.saturating_sub(created) < u64::from(lock.refund_after) => {
            return Err(TxError::TooSoon(index));
        }
        _ => {}
    }
    lock.check()?;
    let (condition, sigs, way, result) = match spend {
        Spend::Claim { sigs, .. } => (lock.claim, sigs, CLAIM, Spent::Claim),
        Spend::Refund { sigs } => {
            let after = lock.refund_after;
            (lock.refund, sigs, REFUND, Spent::Refund { after })
        }
    };
    // The same form as every signed witness (§3.2 rule 4): exactly
    // `threshold` signatures, key indexes strictly ascending.
    if sigs.len() != usize::from(condition.threshold)
        || !sigs.windows(2).all(|w| w[0].key_index < w[1].key_index)
        || sigs
            .iter()
            .any(|s| usize::from(s.key_index) >= condition.pubkeys.len())
    {
        return Err(TxError::BadSignatureList);
    }
    // index < MAX_TX_INPUTS, so it fits in u32.
    let digest = sighash(magic, txid, index as u32, spent, way);
    let message = Message::from_digest(digest.0);
    for indexed in &sigs {
        let key = condition
            .pubkeys
            .get(usize::from(indexed.key_index))
            .ok_or(TxError::BadSignatureList)?;
        let pubkey = PublicKey::from_slice(key).map_err(|_| TxError::BadPubkey(index))?;
        let sig =
            Signature::from_compact(&indexed.sig).map_err(|_| TxError::BadSignature(index))?;
        SECP256K1
            .verify_ecdsa(&message, &sig, &pubkey)
            .map_err(|_| TxError::BadSignature(index))?;
    }
    Ok(result)
}
