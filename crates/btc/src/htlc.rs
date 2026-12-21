//! The hash time-locked contract for KSTD<->BTC atomic swaps (ADR 0088).
//!
//! One P2WSH output, written as a miniscript descriptor:
//!
//! ```text
//! wsh(andor(pk(CLAIM),sha256(H),and_v(v:pk(REFUND),LOCK)))
//! ```
//!
//! where LOCK is `after(height)` or `older(blocks)`. It compiles to
//!
//! ```text
//! <CLAIM> OP_CHECKSIG OP_NOTIF
//!     <REFUND> OP_CHECKSIGVERIFY <LOCK> OP_CHECKLOCKTIMEVERIFY | OP_CHECKSEQUENCEVERIFY
//! OP_ELSE
//!     OP_SIZE 32 OP_EQUALVERIFY OP_SHA256 <H> OP_EQUAL
//! OP_ENDIF
//! ```
//!
//! - **Claim:** the claim key's signature and a secret `S` of exactly 32
//!   bytes with `SHA256(S) = H`. The `OP_SIZE 32 OP_EQUALVERIFY` matters for
//!   swaps: without it a secret of another length could satisfy one chain's
//!   script and not the other's, so one side could claim while the other
//!   could not.
//! - **Refund:** the refund key's signature, once the timelock has passed.
//!
//! Miniscript proves the script is sound (every path needs a signature, no
//! third-party malleability) and builds the witnesses, so no witness is
//! assembled by hand here.

use std::str::FromStr;

use bitcoin::hashes::{sha256, Hash};
use bitcoin::secp256k1::{self, Message, Secp256k1};
use bitcoin::sighash::{EcdsaSighashType, SighashCache};
use bitcoin::{
    absolute, ecdsa, relative, transaction, Address, Amount, FeeRate, Network as BitcoinNetwork,
    OutPoint, PublicKey, Script, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Weight, Witness,
};
use miniscript::{Descriptor, Preimage32, Satisfier};
use zeroize::Zeroizing;

use crate::address::{parse_address, AddressError};
use crate::fee::{
    check_fee, fee_rate_of, next_bump, HighFee, INCREMENTAL_RELAY_FEE_RATE, MAX_FEE_RATE,
    MIN_FEE_RATE,
};

/// The only secret length the script accepts.
pub const SECRET_LEN: usize = 32;

/// nLockTime values below this are block heights; at or above, Unix times.
/// Only heights are allowed (see [`HtlcTimelock`]).
const LOCKTIME_THRESHOLD: u32 = 500_000_000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum HtlcError {
    #[error("the swap secret must be exactly 32 bytes, not {0}")]
    SecretLength(usize),
    #[error("the secret does not match this contract's hash")]
    SecretMismatch,
    #[error("the timelock must be a block height from 1 to 499,999,999, or 1 to 65,535 blocks")]
    BadTimelock,
    #[error("the claim and refund keys must differ")]
    SameKeys,
    #[error("this key is not the contract's {0} key")]
    WrongKey(&'static str),
    #[error("not a valid secp256k1 secret key")]
    InvalidKey,
    #[error("the fee rate must be between 1 and 1000 sat/vB")]
    FeeRateOutOfRange,
    #[error("the fee of {fee} is more than {limit} allowed for this payment")]
    FeeTooHigh { fee: Amount, limit: Amount },
    #[error("the locked amount is too small to pay the fee and leave a spendable output")]
    ValueTooSmall,
    #[error("the transaction has no output paying this contract")]
    NotFunded,
    #[error("the transaction pays this contract more than once")]
    AmbiguousFunding,
    #[error("the contract holds {found}, not the agreed {expected}")]
    FundingMismatch { expected: Amount, found: Amount },
    #[error("this funding output belongs to another contract")]
    WrongFunding,
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error("could not build the contract script")]
    Script,
    #[error("could not sign the contract spend")]
    Sign,
    #[error("that transaction is not a spend of this contract's funding to be replaced")]
    NotAReplacement,
    #[error("a replacement must pay at least {} sat/vB and more fee than the one it replaces", .minimum.to_sat_per_vb_ceil())]
    BumpTooSmall { minimum: FeeRate },
}

/// When the refund opens.
///
/// Recommendation: [`HtlcTimelock::AfterHeight`] (absolute, `after()`, BIP
/// 65), as BIP 199 and the established swap tools use. The deadline is one
/// fixed number, known before either side funds, so each party can check
/// the other chain's deadline against its own and the ordering cannot drift
/// with how long a funding transaction waits to confirm. A relative lock
/// (`older()`, BIP 112) starts counting only when the funding confirms, so
/// the real deadline is unknown until then. It is offered because Keystead's
/// own spend conditions have relative locks only (Open Decision #13), and a
/// protocol may want both legs alike. [`Htlc::refund_first_block`] gives the
/// exact first block for either kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HtlcTimelock {
    /// `after(h)`: the refund carries nLockTime = h, and a transaction is
    /// final only in a block whose height is greater than its nLockTime
    /// (Bitcoin Core `IsFinalTx`). So the refund can first be mined in block
    /// **h + 1**, and enters mempools once the tip is at height h.
    AfterHeight(u32),
    /// `older(n)`: the refund carries nSequence = n (blocks; Bitcoin's
    /// 16-bit field). By BIP 68 it can first be mined in the block at height
    /// **F + n**, where F is the height of the block holding the funding.
    OlderBlocks(u16),
}

/// The 32-byte swap secret. Redacted in `Debug`, wiped on drop.
pub struct HtlcSecret(Zeroizing<[u8; SECRET_LEN]>);

impl std::fmt::Debug for HtlcSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HtlcSecret(<redacted>)")
    }
}

impl HtlcSecret {
    /// Refuses any length but 32: the script would refuse it on-chain.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, HtlcError> {
        let mut secret = Zeroizing::new([0u8; SECRET_LEN]);
        if bytes.len() != SECRET_LEN {
            return Err(HtlcError::SecretLength(bytes.len()));
        }
        secret.copy_from_slice(bytes);
        Ok(HtlcSecret(secret))
    }

    /// `SHA256(secret)`, the contract's hash lock.
    pub fn hash(&self) -> [u8; 32] {
        sha256::Hash::hash(self.0.as_ref()).to_byte_array()
    }

    /// The secret's bytes, for the swap layer to use on the other chain.
    /// Never log or display them.
    pub fn expose(&self) -> &[u8; SECRET_LEN] {
        &self.0
    }
}

/// A key that signs a contract spend. Redacted in `Debug`, wiped on drop.
///
/// Where swap keys come from (which derivation path under the recovery
/// seed) is for the swap protocol to settle; this type only signs.
pub struct HtlcKey(secp256k1::SecretKey);

impl Drop for HtlcKey {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}

impl std::fmt::Debug for HtlcKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HtlcKey(<redacted>)")
    }
}

impl HtlcKey {
    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, HtlcError> {
        secp256k1::SecretKey::from_slice(bytes)
            .map(HtlcKey)
            .map_err(|_| HtlcError::InvalidKey)
    }

    pub fn public_key(&self) -> secp256k1::PublicKey {
        secp256k1::PublicKey::from_secret_key(&Secp256k1::signing_only(), &self.0)
    }
}

/// What a contract is made of. Everything here is public.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HtlcParams {
    /// `SHA256(secret)`.
    pub hash: [u8; 32],
    /// Who can claim with the secret.
    pub claim: secp256k1::PublicKey,
    /// Who can take the coins back after the timelock.
    pub refund: secp256k1::PublicKey,
    pub timelock: HtlcTimelock,
}

/// One output that pays a contract, with its value as the funding
/// transaction itself states it. Only [`Htlc::funding_in`] makes one, so a
/// spend can never be signed for a value the chain does not hold (a segwit
/// signature commits to the value, and a wrong one is simply invalid).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HtlcFunding {
    outpoint: OutPoint,
    value: Amount,
    script_pubkey: ScriptBuf,
}

impl HtlcFunding {
    pub fn outpoint(&self) -> OutPoint {
        self.outpoint
    }

    pub fn value(&self) -> Amount {
        self.value
    }
}

#[derive(Clone, Debug)]
pub struct Htlc {
    params: HtlcParams,
    network: BitcoinNetwork,
    descriptor: Descriptor<PublicKey>,
}

enum SpendPath<'a> {
    Claim(&'a HtlcSecret),
    Refund,
}

impl Htlc {
    pub fn new(params: HtlcParams, network: BitcoinNetwork) -> Result<Self, HtlcError> {
        if params.claim == params.refund {
            return Err(HtlcError::SameKeys);
        }
        let lock = match params.timelock {
            HtlcTimelock::AfterHeight(h) if h > 0 && h < LOCKTIME_THRESHOLD => {
                format!("after({h})")
            }
            HtlcTimelock::OlderBlocks(n) if n > 0 => format!("older({n})"),
            _ => return Err(HtlcError::BadTimelock),
        };
        // Every part is a typed value printed in its canonical form, so the
        // string cannot carry anything but this one contract.
        let text = format!(
            "wsh(andor(pk({}),sha256({}),and_v(v:pk({}),{lock})))",
            PublicKey::new(params.claim),
            sha256::Hash::from_byte_array(params.hash),
            PublicKey::new(params.refund),
        );
        let descriptor = Descriptor::<PublicKey>::from_str(&text).map_err(|_| HtlcError::Script)?;
        descriptor.sanity_check().map_err(|_| HtlcError::Script)?;
        Ok(Htlc {
            params,
            network,
            descriptor,
        })
    }

    pub fn params(&self) -> &HtlcParams {
        &self.params
    }

    pub fn network(&self) -> BitcoinNetwork {
        self.network
    }

    /// The descriptor, with its checksum, for the other party to check.
    pub fn descriptor(&self) -> String {
        self.descriptor.to_string()
    }

    /// The script the P2WSH output commits to.
    pub fn witness_script(&self) -> Result<ScriptBuf, HtlcError> {
        self.descriptor
            .explicit_script()
            .map_err(|_| HtlcError::Script)
    }

    pub fn script_pubkey(&self) -> ScriptBuf {
        self.descriptor.script_pubkey()
    }

    /// The address to fund.
    pub fn address(&self) -> Result<Address, HtlcError> {
        self.descriptor
            .address(self.network)
            .map_err(|_| HtlcError::Script)
    }

    /// Finds the one output of `tx` that pays this contract, and checks it
    /// holds exactly `expected` (the agreed swap amount). Whether `tx` is
    /// confirmed, and how deeply, is for the caller to check.
    pub fn funding_in(&self, tx: &Transaction, expected: Amount) -> Result<HtlcFunding, HtlcError> {
        let script = self.script_pubkey();
        let mut found = tx
            .output
            .iter()
            .enumerate()
            .filter(|(_, out)| out.script_pubkey == script);
        let (vout, out) = found.next().ok_or(HtlcError::NotFunded)?;
        if found.next().is_some() {
            return Err(HtlcError::AmbiguousFunding);
        }
        if out.value != expected {
            return Err(HtlcError::FundingMismatch {
                expected,
                found: out.value,
            });
        }
        // At most a few thousand outputs fit in a block, far below u32.
        let vout = u32::try_from(vout).map_err(|_| HtlcError::NotFunded)?;
        Ok(HtlcFunding {
            outpoint: OutPoint::new(tx.compute_txid(), vout),
            value: out.value,
            script_pubkey: script,
        })
    }

    /// The first block height in which the refund can be mined. For an
    /// absolute lock that is `h + 1`; for a relative one it is the funding
    /// block's height plus `n`, so `None` until the funding is confirmed
    /// (`funding_height`). Also `None` on overflow (heights near u32::MAX
    /// never occur).
    pub fn refund_first_block(&self, funding_height: Option<u32>) -> Option<u32> {
        match self.params.timelock {
            HtlcTimelock::AfterHeight(h) => h.checked_add(1),
            HtlcTimelock::OlderBlocks(n) => funding_height?.checked_add(u32::from(n)),
        }
    }

    /// Builds and signs the claim of `funding`, paying everything but the
    /// fee to `to`.
    pub fn claim(
        &self,
        funding: &HtlcFunding,
        to: &str,
        fee_rate: FeeRate,
        high_fee: HighFee,
        secret: &HtlcSecret,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        if secret.hash() != self.params.hash {
            return Err(HtlcError::SecretMismatch);
        }
        if key.public_key() != self.params.claim {
            return Err(HtlcError::WrongKey("claim"));
        }
        self.spend(
            funding,
            to,
            fee_rate,
            high_fee,
            key,
            SpendPath::Claim(secret),
        )
    }

    /// Builds and signs the refund. The transaction carries the timelock
    /// itself (nLockTime or nSequence), so the network accepts it only from
    /// [`Htlc::refund_first_block`] on; broadcasting earlier is refused.
    pub fn refund(
        &self,
        funding: &HtlcFunding,
        to: &str,
        fee_rate: FeeRate,
        high_fee: HighFee,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        if key.public_key() != self.params.refund {
            return Err(HtlcError::WrongKey("refund"));
        }
        self.spend(funding, to, fee_rate, high_fee, key, SpendPath::Refund)
    }

    /// [`Htlc::claim`], paying `to`, an output script, rather than an
    /// address: for a chain whose addresses rust-bitcoin can't write
    /// (Litecoin's `ltc1…`), where the caller has checked the script is its
    /// own wallet's. The contract, the checks and the signature are the
    /// same as [`Htlc::claim`]'s.
    pub fn claim_to_script(
        &self,
        funding: &HtlcFunding,
        to: &Script,
        fee_rate: FeeRate,
        high_fee: HighFee,
        secret: &HtlcSecret,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        if secret.hash() != self.params.hash {
            return Err(HtlcError::SecretMismatch);
        }
        if key.public_key() != self.params.claim {
            return Err(HtlcError::WrongKey("claim"));
        }
        self.spend_to(
            funding,
            to,
            fee_rate,
            high_fee,
            key,
            SpendPath::Claim(secret),
        )
    }

    /// [`Htlc::refund`], paying the output script `to` (see
    /// [`Htlc::claim_to_script`]).
    pub fn refund_to_script(
        &self,
        funding: &HtlcFunding,
        to: &Script,
        fee_rate: FeeRate,
        high_fee: HighFee,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        if key.public_key() != self.params.refund {
            return Err(HtlcError::WrongKey("refund"));
        }
        self.spend_to(funding, to, fee_rate, high_fee, key, SpendPath::Refund)
    }

    /// The secret revealed by a claim of this contract in `tx`, if `tx` is
    /// one. Every input whose witness ends in this contract's script is
    /// searched for a 32-byte item hashing to `H`, so the result is always
    /// the right secret, whatever else the witness holds.
    pub fn extract_secret(&self, tx: &Transaction) -> Option<HtlcSecret> {
        let script = self.witness_script().ok()?;
        tx.input
            .iter()
            .filter(|input| input.witness.last() == Some(script.as_bytes()))
            .flat_map(|input| input.witness.iter())
            .filter(|item| item.len() == SECRET_LEN)
            .filter_map(|item| HtlcSecret::from_slice(item).ok())
            .find(|secret| secret.hash() == self.params.hash)
    }

    /// The unsigned spend's nLockTime and nSequence for a path.
    fn locks(&self, path: &SpendPath) -> Result<(absolute::LockTime, Sequence), HtlcError> {
        Ok(match (path, self.params.timelock) {
            // Not final-sequence, so the transaction may be replaced by fee.
            (SpendPath::Claim(_), _) => {
                (absolute::LockTime::ZERO, Sequence::ENABLE_RBF_NO_LOCKTIME)
            }
            (SpendPath::Refund, HtlcTimelock::AfterHeight(h)) => (
                absolute::LockTime::from_height(h).map_err(|_| HtlcError::BadTimelock)?,
                // A non-final sequence, or nLockTime would be ignored.
                Sequence::ENABLE_RBF_NO_LOCKTIME,
            ),
            (SpendPath::Refund, HtlcTimelock::OlderBlocks(n)) => {
                (absolute::LockTime::ZERO, Sequence::from_height(n))
            }
        })
    }

    pub(crate) fn sighash(&self, tx: &Transaction, value: Amount) -> Result<Message, HtlcError> {
        let script = self.witness_script()?;
        let hash = SighashCache::new(tx)
            .p2wsh_signature_hash(0, &script, value, EcdsaSighashType::All)
            .map_err(|_| HtlcError::Sign)?;
        Ok(Message::from_digest(hash.to_byte_array()))
    }

    /// Rebuilds `prev`, an unconfirmed claim of `funding` this wallet made,
    /// at `new_rate`: the same input, the same destination, the same locks,
    /// a higher fee (replace-by-fee). `new_rate` must be at least
    /// [`next_bump`] of `prev`'s own rate, and the result must pay more than
    /// `prev` by at least the incremental relay fee (BIP125 rules 3 and 4).
    /// The fee guard applies as for any claim.
    pub fn bump_claim(
        &self,
        prev: &Transaction,
        funding: &HtlcFunding,
        new_rate: FeeRate,
        high_fee: HighFee,
        secret: &HtlcSecret,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        let to = self.replaced_destination(prev, funding)?;
        if secret.hash() != self.params.hash {
            return Err(HtlcError::SecretMismatch);
        }
        if key.public_key() != self.params.claim {
            return Err(HtlcError::WrongKey("claim"));
        }
        let tx = self.spend_to(
            funding,
            &to.script_pubkey(),
            new_rate,
            high_fee,
            key,
            SpendPath::Claim(secret),
        )?;
        Self::check_replacement(prev, &tx, funding, new_rate)?;
        Ok(tx)
    }

    /// Rebuilds `prev`, an unconfirmed refund of `funding`, at `new_rate`,
    /// as [`Htlc::bump_claim`] does. The refund keeps the nLockTime or
    /// nSequence its timelock needs (both come from the contract, not from
    /// `prev`), and its non-final sequence keeps it replaceable.
    pub fn bump_refund(
        &self,
        prev: &Transaction,
        funding: &HtlcFunding,
        new_rate: FeeRate,
        high_fee: HighFee,
        key: &HtlcKey,
    ) -> Result<Transaction, HtlcError> {
        let to = self.replaced_destination(prev, funding)?;
        if key.public_key() != self.params.refund {
            return Err(HtlcError::WrongKey("refund"));
        }
        let tx = self.spend_to(
            funding,
            &to.script_pubkey(),
            new_rate,
            high_fee,
            key,
            SpendPath::Refund,
        )?;
        Self::check_replacement(prev, &tx, funding, new_rate)?;
        Ok(tx)
    }

    /// The destination of `prev`, checked to be a spend of `funding` of the
    /// shape this crate builds (one input, one output).
    fn replaced_destination(
        &self,
        prev: &Transaction,
        funding: &HtlcFunding,
    ) -> Result<Address, HtlcError> {
        if funding.script_pubkey != self.script_pubkey() {
            return Err(HtlcError::WrongFunding);
        }
        match (prev.input.as_slice(), prev.output.as_slice()) {
            ([input], [output]) if input.previous_output == funding.outpoint => {
                Address::from_script(&output.script_pubkey, self.network)
                    .map_err(|_| HtlcError::NotAReplacement)
            }
            _ => Err(HtlcError::NotAReplacement),
        }
    }

    /// Refuses a replacement that relay rules would refuse, or that does
    /// not follow ADR 0090's bump step.
    fn check_replacement(
        prev: &Transaction,
        new: &Transaction,
        funding: &HtlcFunding,
        new_rate: FeeRate,
    ) -> Result<(), HtlcError> {
        let fee_of = |tx: &Transaction| {
            let out: Option<Amount> = tx
                .output
                .iter()
                .try_fold(Amount::ZERO, |sum, o| sum.checked_add(o.value));
            out.and_then(|out| funding.value.checked_sub(out))
        };
        let prev_fee = fee_of(prev).ok_or(HtlcError::NotAReplacement)?;
        let prev_rate = fee_rate_of(prev_fee, prev.weight()).ok_or(HtlcError::NotAReplacement)?;
        let minimum = next_bump(prev_rate);
        let new_fee = fee_of(new).ok_or(HtlcError::NotAReplacement)?;
        // BIP125: more absolute fee, by at least the incremental relay fee
        // for the replacement's own size.
        let step = INCREMENTAL_RELAY_FEE_RATE
            .fee_wu(new.weight())
            .ok_or(HtlcError::NotAReplacement)?;
        let needed = prev_fee
            .checked_add(step)
            .ok_or(HtlcError::NotAReplacement)?;
        if new_rate < minimum || new_fee < needed {
            return Err(HtlcError::BumpTooSmall { minimum });
        }
        Ok(())
    }

    fn spend(
        &self,
        funding: &HtlcFunding,
        to: &str,
        fee_rate: FeeRate,
        high_fee: HighFee,
        key: &HtlcKey,
        path: SpendPath,
    ) -> Result<Transaction, HtlcError> {
        let to = parse_address(to, self.network)?;
        self.spend_to(funding, &to.script_pubkey(), fee_rate, high_fee, key, path)
    }

    fn spend_to(
        &self,
        funding: &HtlcFunding,
        to: &Script,
        fee_rate: FeeRate,
        high_fee: HighFee,
        key: &HtlcKey,
        path: SpendPath,
    ) -> Result<Transaction, HtlcError> {
        if funding.script_pubkey != self.script_pubkey() {
            return Err(HtlcError::WrongFunding);
        }
        if fee_rate < MIN_FEE_RATE || fee_rate > MAX_FEE_RATE {
            return Err(HtlcError::FeeRateOutOfRange);
        }
        let (lock_time, sequence) = self.locks(&path)?;
        let mut tx = Transaction {
            version: transaction::Version::TWO, // BIP 68 needs version 2
            lock_time,
            input: vec![TxIn {
                previous_output: funding.outpoint,
                script_sig: ScriptBuf::new(),
                sequence,
                witness: Witness::new(),
            }],
            output: vec![TxOut {
                value: Amount::ZERO,
                script_pubkey: to.to_owned(),
            }],
        };

        // Fee from the largest witness this script can have, so the rate is
        // never below the one asked for: the unsigned weight, plus 2 for the
        // segwit marker and flag, 1 for the witness item count, and the
        // satisfaction itself.
        let satisfaction = self
            .descriptor
            .max_weight_to_satisfy()
            .map_err(|_| HtlcError::Script)?;
        let weight = tx.weight() + Weight::from_wu(3) + satisfaction;
        let fee = fee_rate.fee_wu(weight).ok_or(HtlcError::ValueTooSmall)?;
        let out = funding
            .value
            .checked_sub(fee)
            .ok_or(HtlcError::ValueTooSmall)?;
        if out < tx.output[0].script_pubkey.minimal_non_dust() {
            return Err(HtlcError::ValueTooSmall);
        }
        check_fee(fee, out, high_fee).map_err(|limit| HtlcError::FeeTooHigh { fee, limit })?;
        tx.output[0].value = out;

        let msg = self.sighash(&tx, funding.value)?;
        let signature = Secp256k1::signing_only().sign_ecdsa_low_r(&msg, &key.0);
        let satisfier = HtlcSatisfier {
            key: PublicKey::new(key.public_key()),
            signature: ecdsa::Signature {
                signature,
                sighash_type: EcdsaSighashType::All,
            },
            hash: sha256::Hash::from_byte_array(self.params.hash),
            preimage: match path {
                SpendPath::Claim(secret) => Some(Zeroizing::new(*secret.0)),
                SpendPath::Refund => None,
            },
            lock_time,
            sequence,
        };
        self.descriptor
            .satisfy(&mut tx.input[0], &satisfier)
            .map_err(|_| HtlcError::Sign)?;
        Ok(tx)
    }
}

/// Hands miniscript exactly what one spend path needs: one signature, the
/// preimage on a claim, and the transaction's own locks for the timelock
/// check (so it never claims a lock the transaction does not carry).
struct HtlcSatisfier {
    key: PublicKey,
    signature: ecdsa::Signature,
    hash: sha256::Hash,
    preimage: Option<Zeroizing<Preimage32>>,
    lock_time: absolute::LockTime,
    sequence: Sequence,
}

impl Satisfier<PublicKey> for HtlcSatisfier {
    fn lookup_ecdsa_sig(&self, pk: &PublicKey) -> Option<ecdsa::Signature> {
        (*pk == self.key).then_some(self.signature)
    }

    fn lookup_sha256(&self, hash: &sha256::Hash) -> Option<Preimage32> {
        if *hash != self.hash {
            return None;
        }
        self.preimage.as_ref().map(|p| **p)
    }

    fn check_older(&self, n: relative::LockTime) -> bool {
        <Sequence as Satisfier<PublicKey>>::check_older(&self.sequence, n)
    }

    fn check_after(&self, n: absolute::LockTime) -> bool {
        <absolute::LockTime as Satisfier<PublicKey>>::check_after(&self.lock_time, n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::Txid;

    const CLAIM: [u8; 32] = [0x11; 32];
    const REFUND: [u8; 32] = [0x22; 32];
    const SECRET: [u8; 32] = [0x5e; 32];
    const VALUE: Amount = Amount::from_sat(100_000);

    fn rate() -> FeeRate {
        FeeRate::from_sat_per_vb_u32(2)
    }

    fn destination() -> String {
        let key = PublicKey::new(HtlcKey::from_bytes(&[0x33; 32]).unwrap().public_key());
        Address::p2wpkh(&key.try_into().unwrap(), BitcoinNetwork::Regtest).to_string()
    }

    fn htlc(timelock: HtlcTimelock) -> Htlc {
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        Htlc::new(
            HtlcParams {
                hash: secret.hash(),
                claim: HtlcKey::from_bytes(&CLAIM).unwrap().public_key(),
                refund: HtlcKey::from_bytes(&REFUND).unwrap().public_key(),
                timelock,
            },
            BitcoinNetwork::Regtest,
        )
        .unwrap()
    }

    /// A transaction paying `value` to the contract (output 1, after an
    /// unrelated output 0).
    fn funding_tx(h: &Htlc, value: Amount) -> Transaction {
        Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([0xf0; 32]), 0),
                ..Default::default()
            }],
            output: vec![
                TxOut {
                    value: Amount::from_sat(5_000),
                    script_pubkey: ScriptBuf::new_op_return([1u8; 4]),
                },
                TxOut {
                    value,
                    script_pubkey: h.script_pubkey(),
                },
            ],
        }
    }

    fn fund(h: &Htlc) -> HtlcFunding {
        h.funding_in(&funding_tx(h, VALUE), VALUE).unwrap()
    }

    /// Bitcoin Core's script interpreter (libbitcoinconsensus) on input 0,
    /// against an output paying `h` with `VALUE`, with every pre-taproot
    /// rule including CLTV and CSV.
    fn verify(h: &Htlc, tx: &Transaction) -> bool {
        let spent = TxOut {
            value: VALUE,
            script_pubkey: h.script_pubkey(),
        };
        let prev = tx.input[0].previous_output;
        tx.verify(|op| (*op == prev).then(|| spent.clone())).is_ok()
    }

    fn claim_tx(h: &Htlc) -> Transaction {
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        let key = HtlcKey::from_bytes(&CLAIM).unwrap();
        h.claim(
            &fund(h),
            &destination(),
            rate(),
            HighFee::Refuse,
            &secret,
            &key,
        )
        .unwrap()
    }

    fn refund_tx(h: &Htlc) -> Transaction {
        let key = HtlcKey::from_bytes(&REFUND).unwrap();
        h.refund(&fund(h), &destination(), rate(), HighFee::Refuse, &key)
            .unwrap()
    }

    /// Re-signs input 0 of `tx` with `key` (for forging tests), keeping the
    /// rest of the witness.
    fn resign(h: &Htlc, tx: &mut Transaction, key: [u8; 32], position: usize) {
        let msg = h.sighash(tx, VALUE).unwrap();
        let sk = secp256k1::SecretKey::from_slice(&key).unwrap();
        let sig = ecdsa::Signature {
            signature: Secp256k1::new().sign_ecdsa_low_r(&msg, &sk),
            sighash_type: EcdsaSighashType::All,
        };
        let mut items: Vec<Vec<u8>> = tx.input[0].witness.iter().map(|i| i.to_vec()).collect();
        items[position] = sig.to_vec();
        tx.input[0].witness = Witness::from_slice(&items);
    }

    #[test]
    fn script_is_exactly_the_documented_one() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let claim = PublicKey::new(HtlcKey::from_bytes(&CLAIM).unwrap().public_key());
        let refund = PublicKey::new(HtlcKey::from_bytes(&REFUND).unwrap().public_key());
        let hash = HtlcSecret::from_slice(&SECRET).unwrap().hash();
        let expected = bitcoin::script::Builder::new()
            .push_key(&claim)
            .push_opcode(bitcoin::opcodes::all::OP_CHECKSIG)
            .push_opcode(bitcoin::opcodes::all::OP_NOTIF)
            .push_key(&refund)
            .push_opcode(bitcoin::opcodes::all::OP_CHECKSIGVERIFY)
            .push_int(1_000)
            .push_opcode(bitcoin::opcodes::all::OP_CLTV)
            .push_opcode(bitcoin::opcodes::all::OP_ELSE)
            .push_opcode(bitcoin::opcodes::all::OP_SIZE)
            .push_int(32)
            .push_opcode(bitcoin::opcodes::all::OP_EQUALVERIFY)
            .push_opcode(bitcoin::opcodes::all::OP_SHA256)
            .push_slice(hash)
            .push_opcode(bitcoin::opcodes::all::OP_EQUAL)
            .push_opcode(bitcoin::opcodes::all::OP_ENDIF)
            .into_script();
        assert_eq!(h.witness_script().unwrap(), expected);
        assert_eq!(
            h.script_pubkey(),
            ScriptBuf::new_p2wsh(&expected.wscript_hash())
        );
        assert!(h.address().unwrap().to_string().starts_with("bcrt1q"));
        assert!(h.descriptor().starts_with("wsh(andor(pk("));

        let rel = htlc(HtlcTimelock::OlderBlocks(144));
        let asm = rel.witness_script().unwrap().to_asm_string();
        assert!(asm.contains("OP_CSV"), "{asm}");
        assert!(!asm.contains("OP_CLTV"), "{asm}");
    }

    #[test]
    fn claim_with_the_right_secret_validates() {
        for lock in [
            HtlcTimelock::AfterHeight(1_000),
            HtlcTimelock::OlderBlocks(144),
        ] {
            let h = htlc(lock);
            let tx = claim_tx(&h);
            assert!(verify(&h, &tx), "{lock:?}");
            assert_eq!(tx.input[0].previous_output, fund(&h).outpoint());
            assert_eq!(fund(&h).outpoint().vout, 1);
            // The secret is on-chain in the witness: that is how the other
            // side learns it.
            assert!(tx.input[0].witness.iter().any(|w| w == SECRET));
            // The fee pays at least the asked rate, and value is conserved.
            let fee = VALUE - tx.output[0].value;
            assert!(fee >= rate().fee_wu(tx.weight()).unwrap());
        }
    }

    /// Paying an output script (a Litecoin wallet's own) builds exactly the
    /// spend paying its address does, with the same checks.
    #[test]
    fn spends_to_a_script_match_spends_to_its_address() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        let claim_key = HtlcKey::from_bytes(&CLAIM).unwrap();
        let refund_key = HtlcKey::from_bytes(&REFUND).unwrap();
        let script = parse_address(&destination(), BitcoinNetwork::Regtest)
            .unwrap()
            .script_pubkey();
        let no = HighFee::Refuse;
        let claim = h
            .claim_to_script(&fund(&h), &script, rate(), no, &secret, &claim_key)
            .unwrap();
        assert_eq!(claim, claim_tx(&h));
        assert!(verify(&h, &claim));
        let refund = h
            .refund_to_script(&fund(&h), &script, rate(), no, &refund_key)
            .unwrap();
        assert_eq!(refund, refund_tx(&h));
        assert!(verify(&h, &refund));
        // The same key and secret checks.
        let wrong = HtlcSecret::from_slice(&[0x5f; 32]).unwrap();
        assert_eq!(
            h.claim_to_script(&fund(&h), &script, rate(), no, &wrong, &claim_key)
                .unwrap_err(),
            HtlcError::SecretMismatch
        );
        assert_eq!(
            h.claim_to_script(&fund(&h), &script, rate(), no, &secret, &refund_key)
                .unwrap_err(),
            HtlcError::WrongKey("claim")
        );
        assert_eq!(
            h.refund_to_script(&fund(&h), &script, rate(), no, &claim_key)
                .unwrap_err(),
            HtlcError::WrongKey("refund")
        );
    }

    #[test]
    fn the_secret_can_be_read_back_from_a_claim_only() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let found = h.extract_secret(&claim_tx(&h)).unwrap();
        assert_eq!(found.expose(), &SECRET);
        // A refund reveals nothing; nor does an unrelated transaction, nor
        // a claim of another contract with another secret.
        assert!(h.extract_secret(&refund_tx(&h)).is_none());
        assert!(h.extract_secret(&funding_tx(&h, VALUE)).is_none());
        let mut other = *h.params();
        other.hash = sha256::Hash::hash(&[9u8; 32]).to_byte_array();
        let other = Htlc::new(other, BitcoinNetwork::Regtest).unwrap();
        assert!(other.extract_secret(&claim_tx(&h)).is_none());
    }

    #[test]
    fn wrong_secret_is_refused_and_fails_on_chain() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let key = HtlcKey::from_bytes(&CLAIM).unwrap();
        let wrong = HtlcSecret::from_slice(&[0x5f; 32]).unwrap();
        assert_eq!(
            h.claim(
                &fund(&h),
                &destination(),
                rate(),
                HighFee::Refuse,
                &wrong,
                &key
            )
            .unwrap_err(),
            HtlcError::SecretMismatch
        );
        // Forged: a valid claim with its preimage swapped.
        let mut tx = claim_tx(&h);
        let mut items: Vec<Vec<u8>> = tx.input[0].witness.iter().map(|i| i.to_vec()).collect();
        assert_eq!(items[0], SECRET); // [preimage, signature, script]
        items[0] = vec![0x5f; 32];
        tx.input[0].witness = Witness::from_slice(&items);
        assert!(!verify(&h, &tx));
    }

    #[test]
    fn secrets_of_any_other_length_are_refused() {
        for len in [0usize, 1, 16, 31, 33, 64] {
            assert_eq!(
                HtlcSecret::from_slice(&vec![7u8; len]).unwrap_err(),
                HtlcError::SecretLength(len)
            );
        }
        // And the script itself refuses them: a contract locked to the hash
        // of a 33-byte value cannot be claimed with that value.
        let long = [0x5e; 33];
        let mut params = *htlc(HtlcTimelock::AfterHeight(1_000)).params();
        params.hash = sha256::Hash::hash(&long).to_byte_array();
        let h = Htlc::new(params, BitcoinNetwork::Regtest).unwrap();
        let mut tx = claim_tx(&htlc(HtlcTimelock::AfterHeight(1_000)));
        // Re-sign for this contract's script, then swap in the long value.
        resign(&h, &mut tx, CLAIM, 1);
        let mut items: Vec<Vec<u8>> = tx.input[0].witness.iter().map(|i| i.to_vec()).collect();
        items[0] = long.to_vec();
        items[2] = h.witness_script().unwrap().to_bytes();
        tx.input[0].witness = Witness::from_slice(&items);
        assert!(!verify(&h, &tx));
        // The same forged structure with the right 32-byte secret passes,
        // so it is the length check that refused it.
        let ok = htlc(HtlcTimelock::AfterHeight(1_000));
        let mut tx = claim_tx(&ok);
        resign(&ok, &mut tx, CLAIM, 1);
        assert!(verify(&ok, &tx));
    }

    #[test]
    fn refund_validates_after_the_timelock_only() {
        // Absolute: nLockTime is the lock height.
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let tx = refund_tx(&h);
        assert_eq!(
            tx.lock_time,
            absolute::LockTime::from_height(1_000).unwrap()
        );
        assert!(verify(&h, &tx));
        // nLockTime 1,000 is final in block 1,001 and later (IsFinalTx).
        // rust-bitcoin's check takes the current tip, whose next block is
        // the one that could include it: tip 1,000 yes, tip 999 no.
        assert!(tx.is_absolute_timelock_satisfied(
            absolute::Height::from_consensus(1_000).unwrap(),
            absolute::Time::MIN
        ));
        assert!(!tx.is_absolute_timelock_satisfied(
            absolute::Height::from_consensus(999).unwrap(),
            absolute::Time::MIN
        ));
        assert_eq!(h.refund_first_block(None), Some(1_001));
        assert_eq!(h.refund_first_block(Some(5)), Some(1_001));
        let mut early = tx.clone();
        early.lock_time = absolute::LockTime::from_height(999).unwrap();
        resign(&h, &mut early, REFUND, 0);
        assert!(!verify(&h, &early));
        // A final sequence switches nLockTime off, so CLTV fails too.
        let mut final_seq = tx.clone();
        final_seq.input[0].sequence = Sequence::MAX;
        resign(&h, &mut final_seq, REFUND, 0);
        assert!(!verify(&h, &final_seq));

        // Relative: nSequence is the lock; first block is funding + n.
        let h = htlc(HtlcTimelock::OlderBlocks(144));
        let tx = refund_tx(&h);
        assert_eq!(tx.input[0].sequence, Sequence::from_height(144));
        assert!(verify(&h, &tx));
        assert_eq!(h.refund_first_block(None), None);
        assert_eq!(h.refund_first_block(Some(800_000)), Some(800_144));
        assert_eq!(h.refund_first_block(Some(u32::MAX)), None);
        let mut early = tx.clone();
        early.input[0].sequence = Sequence::from_height(143);
        resign(&h, &mut early, REFUND, 0);
        assert!(!verify(&h, &early));
    }

    #[test]
    fn wrong_keys_are_refused_and_fail_on_chain() {
        let h = htlc(HtlcTimelock::OlderBlocks(10));
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        let claim = HtlcKey::from_bytes(&CLAIM).unwrap();
        let refund = HtlcKey::from_bytes(&REFUND).unwrap();
        let other = HtlcKey::from_bytes(&[0x44; 32]).unwrap();
        let to = destination();
        let f = fund(&h);
        let no = HighFee::Refuse;
        assert_eq!(
            h.claim(&f, &to, rate(), no, &secret, &refund).unwrap_err(),
            HtlcError::WrongKey("claim")
        );
        assert_eq!(
            h.refund(&f, &to, rate(), no, &claim).unwrap_err(),
            HtlcError::WrongKey("refund")
        );
        assert_eq!(
            h.refund(&f, &to, rate(), no, &other).unwrap_err(),
            HtlcError::WrongKey("refund")
        );
        // Forged: the claim signed by the refund key, the claim signed by a
        // stranger, the refund signed by the claim key.
        let mut tx = claim_tx(&h);
        resign(&h, &mut tx, REFUND, 1);
        assert!(!verify(&h, &tx));
        let mut tx = claim_tx(&h);
        resign(&h, &mut tx, [0x44; 32], 1);
        assert!(!verify(&h, &tx));
        let mut tx = refund_tx(&h);
        resign(&h, &mut tx, CLAIM, 0);
        assert!(!verify(&h, &tx));
        // And the refund with its signature removed.
        let mut tx = refund_tx(&h);
        let mut items: Vec<Vec<u8>> = tx.input[0].witness.iter().map(|i| i.to_vec()).collect();
        items[0] = Vec::new();
        tx.input[0].witness = Witness::from_slice(&items);
        assert!(!verify(&h, &tx));
    }

    #[test]
    fn funding_must_be_this_contract_with_the_agreed_value() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        // Too little, or too much.
        assert_eq!(
            h.funding_in(&funding_tx(&h, Amount::from_sat(90_000)), VALUE)
                .unwrap_err(),
            HtlcError::FundingMismatch {
                expected: VALUE,
                found: Amount::from_sat(90_000)
            }
        );
        assert!(matches!(
            h.funding_in(&funding_tx(&h, Amount::from_sat(100_001)), VALUE),
            Err(HtlcError::FundingMismatch { .. })
        ));
        // No output pays it; two outputs pay it.
        let other = htlc(HtlcTimelock::AfterHeight(1_001));
        assert_eq!(
            h.funding_in(&funding_tx(&other, VALUE), VALUE).unwrap_err(),
            HtlcError::NotFunded
        );
        let mut twice = funding_tx(&h, VALUE);
        twice.output.push(twice.output[1].clone());
        assert_eq!(
            h.funding_in(&twice, VALUE).unwrap_err(),
            HtlcError::AmbiguousFunding
        );
        // Another contract's funding cannot be spent through this one.
        let key = HtlcKey::from_bytes(&REFUND).unwrap();
        assert_eq!(
            h.refund(&fund(&other), &destination(), rate(), HighFee::Refuse, &key)
                .unwrap_err(),
            HtlcError::WrongFunding
        );
        // A spend signed for a value the chain does not hold is invalid:
        // segwit signatures commit to the value.
        let wrong_value = HtlcFunding {
            value: Amount::from_sat(90_000),
            ..fund(&h)
        };
        let tx = h
            .refund(&wrong_value, &destination(), rate(), HighFee::Refuse, &key)
            .unwrap();
        assert!(!verify(&h, &tx));
    }

    #[test]
    fn a_fee_above_the_limit_is_refused_unless_allowed() {
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let key = HtlcKey::from_bytes(&REFUND).unwrap();
        let top = FeeRate::from_sat_per_vb_u32(1_000);
        // At 1,000 sat/vB the fee on a 200,000-sat contract is over half
        // of it: more than what would be left to the refund, so refused.
        let small = h
            .funding_in(
                &funding_tx(&h, Amount::from_sat(200_000)),
                Amount::from_sat(200_000),
            )
            .unwrap();
        assert!(matches!(
            h.refund(&small, &destination(), top, HighFee::Refuse, &key),
            Err(HtlcError::FeeTooHigh { .. })
        ));
        let tx = h
            .refund(&small, &destination(), top, HighFee::Allow, &key)
            .unwrap();
        assert!(tx.output[0].value < Amount::from_sat(100_000));
    }

    fn fee_of(tx: &Transaction) -> Amount {
        VALUE - tx.output[0].value
    }

    fn rate_of(tx: &Transaction) -> FeeRate {
        fee_rate_of(fee_of(tx), tx.weight()).unwrap()
    }

    #[test]
    fn claims_and_refunds_bump_by_replacement() {
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        let claim_key = HtlcKey::from_bytes(&CLAIM).unwrap();
        let refund_key = HtlcKey::from_bytes(&REFUND).unwrap();
        let no = HighFee::Refuse;
        for lock in [
            HtlcTimelock::AfterHeight(1_000),
            HtlcTimelock::OlderBlocks(144),
        ] {
            let h = htlc(lock);
            let f = fund(&h);
            let prev_claim = claim_tx(&h);
            let prev_refund = refund_tx(&h);
            for (prev, is_claim) in [(prev_claim, true), (prev_refund, false)] {
                let bump = |prev: &Transaction, rate| {
                    if is_claim {
                        h.bump_claim(prev, &f, rate, no, &secret, &claim_key)
                    } else {
                        h.bump_refund(prev, &f, rate, no, &refund_key)
                    }
                };
                let first = bump(&prev, next_bump(rate_of(&prev))).unwrap();
                // Twice: each bump replaces the one before.
                let second = bump(&first, next_bump(rate_of(&first))).unwrap();
                for (old, new) in [(&prev, &first), (&first, &second)] {
                    assert!(verify(&h, new), "{lock:?} claim={is_claim}");
                    // Same input, same destination, same locks; strictly
                    // more fee, by at least 1 sat/vB of its size (BIP125).
                    assert_eq!(new.input[0].previous_output, f.outpoint());
                    assert_eq!(new.input[0].sequence, old.input[0].sequence);
                    assert!(new.input[0].sequence.is_rbf());
                    assert_eq!(new.lock_time, old.lock_time);
                    assert_eq!(new.output.len(), 1);
                    assert_eq!(new.output[0].script_pubkey, old.output[0].script_pubkey);
                    assert!(
                        fee_of(new) >= fee_of(old) + Amount::from_sat(new.vsize() as u64),
                        "{} vs {}",
                        fee_of(new),
                        fee_of(old)
                    );
                    assert!(rate_of(new) >= next_bump(rate_of(old)));
                    assert_ne!(new.compute_txid(), old.compute_txid());
                }
                // The secret still reads back from a bumped claim.
                assert_eq!(
                    h.extract_secret(&second).map(|s| *s.expose()),
                    is_claim.then_some(SECRET)
                );
                // Too small a step, or no step at all, is refused.
                let min = next_bump(rate_of(&first));
                for rate in [
                    rate_of(&first),
                    FeeRate::from_sat_per_kwu(min.to_sat_per_kwu() - 1),
                ] {
                    assert_eq!(
                        bump(&first, rate).unwrap_err(),
                        HtlcError::BumpTooSmall { minimum: min }
                    );
                }
            }
        }

        // Only a spend of this funding can be replaced.
        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let f = fund(&h);
        let funding = funding_tx(&h, VALUE);
        assert_eq!(
            h.bump_refund(
                &funding,
                &f,
                FeeRate::from_sat_per_vb_u32(50),
                no,
                &refund_key
            )
            .unwrap_err(),
            HtlcError::NotAReplacement
        );
        let mut two_outputs = refund_tx(&h);
        two_outputs.output.push(two_outputs.output[0].clone());
        assert_eq!(
            h.bump_refund(
                &two_outputs,
                &f,
                FeeRate::from_sat_per_vb_u32(50),
                no,
                &refund_key
            )
            .unwrap_err(),
            HtlcError::NotAReplacement
        );
        // Keys are still checked on a bump.
        let prev = refund_tx(&h);
        assert_eq!(
            h.bump_refund(&prev, &f, FeeRate::from_sat_per_vb_u32(50), no, &claim_key)
                .unwrap_err(),
            HtlcError::WrongKey("refund")
        );

        // The fee guard caps bumping: on a 200,000-sat contract, bumping to
        // the top rate is refused without the override, and at the top of
        // the range there is no further bump.
        let small_value = Amount::from_sat(200_000);
        let small = h
            .funding_in(&funding_tx(&h, small_value), small_value)
            .unwrap();
        let prev = h
            .refund(&small, &destination(), rate(), no, &refund_key)
            .unwrap();
        assert!(matches!(
            h.bump_refund(&prev, &small, MAX_FEE_RATE, no, &refund_key),
            Err(HtlcError::FeeTooHigh { .. })
        ));
        let top = h
            .bump_refund(&prev, &small, MAX_FEE_RATE, HighFee::Allow, &refund_key)
            .unwrap();
        assert_eq!(next_bump(MAX_FEE_RATE), MAX_FEE_RATE);
        assert!(matches!(
            h.bump_refund(&top, &small, MAX_FEE_RATE, HighFee::Allow, &refund_key),
            Err(HtlcError::BumpTooSmall { .. })
        ));
    }

    #[test]
    fn bad_parameters_are_refused() {
        let params = *htlc(HtlcTimelock::AfterHeight(1)).params();
        let with = |timelock| {
            Htlc::new(HtlcParams { timelock, ..params }, BitcoinNetwork::Regtest).map(|_| ())
        };
        assert_eq!(
            with(HtlcTimelock::AfterHeight(0)),
            Err(HtlcError::BadTimelock)
        );
        assert_eq!(
            with(HtlcTimelock::AfterHeight(LOCKTIME_THRESHOLD)),
            Err(HtlcError::BadTimelock)
        );
        assert_eq!(
            with(HtlcTimelock::OlderBlocks(0)),
            Err(HtlcError::BadTimelock)
        );
        assert_eq!(
            with(HtlcTimelock::AfterHeight(LOCKTIME_THRESHOLD - 1)),
            Ok(())
        );
        assert_eq!(with(HtlcTimelock::OlderBlocks(u16::MAX)), Ok(()));
        assert_eq!(
            Htlc::new(
                HtlcParams {
                    refund: params.claim,
                    ..params
                },
                BitcoinNetwork::Regtest
            )
            .unwrap_err(),
            HtlcError::SameKeys
        );

        let h = htlc(HtlcTimelock::AfterHeight(1_000));
        let secret = HtlcSecret::from_slice(&SECRET).unwrap();
        let key = HtlcKey::from_bytes(&CLAIM).unwrap();
        let no = HighFee::Refuse;
        // Dust after fees, a mainnet destination, an absurd fee rate.
        let dust = h
            .funding_in(
                &funding_tx(&h, Amount::from_sat(500)),
                Amount::from_sat(500),
            )
            .unwrap();
        assert_eq!(
            h.claim(&dust, &destination(), rate(), no, &secret, &key)
                .unwrap_err(),
            HtlcError::ValueTooSmall
        );
        assert!(matches!(
            h.claim(
                &fund(&h),
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu",
                rate(),
                no,
                &secret,
                &key
            ),
            Err(HtlcError::Address(AddressError::WrongNetwork { .. }))
        ));
        assert_eq!(
            h.claim(
                &fund(&h),
                &destination(),
                FeeRate::from_sat_per_vb_u32(5_000),
                no,
                &secret,
                &key
            )
            .unwrap_err(),
            HtlcError::FeeRateOutOfRange
        );
        assert_eq!(
            format!("{secret:?} {key:?}"),
            "HtlcSecret(<redacted>) HtlcKey(<redacted>)"
        );
        assert_eq!(
            HtlcKey::from_bytes(&[0u8; 32]).unwrap_err(),
            HtlcError::InvalidKey
        );
    }
}
