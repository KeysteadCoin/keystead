use keystead_common::address::{self, AddressError};
use keystead_common::Hash256;
use keystead_consensus::hashlock::{self, HashLock};
use keystead_consensus::{
    Branch, IndexedSig, LockHash, Params, Policy, SpendCondition, SpendPath, Tx, TxOut, Witness,
    TX_VERSION_EXTENSIONS,
};
use secp256k1::{Message, PublicKey, SECP256K1};
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("the operating system's random number generator failed")]
    Rng,
    #[error("not a valid secret key")]
    InvalidSecret,
    #[error("could not derive a key from the recovery phrase")]
    Derivation,
    #[error("input index {0} is out of range")]
    BadInputIndex(usize),
    #[error("have {have} of the {need} keys needed to sign")]
    NotEnoughKeys { have: usize, need: usize },
    #[error("spend condition does not match the coin being spent")]
    WrongCondition,
    #[error("a policy has no such branch, or isn't well formed")]
    BadPolicy,
    #[error("spending through a policy needs a version 3 transaction")]
    NeedsVersion3,
    #[error("a hash lock nobody could ever spend: a malformed condition, or too many keys")]
    BadHashLock,
    #[error("that secret doesn't match the hash lock")]
    WrongSecret,
    #[error("the fee is as large as the coin")]
    FeeTooHigh,
}

/// A secp256k1 secret key. Deliberately has no `Display`, and its `Debug`
/// output is redacted, so it cannot end up in a log by accident. It is not
/// `Clone` (copies are harder to track) and is wiped from memory on drop.
pub struct SecretKey(secp256k1::SecretKey);

impl Drop for SecretKey {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretKey(<redacted>)")
    }
}

impl SecretKey {
    /// Generates a key from the operating system's CSPRNG.
    pub fn generate() -> Result<Self, KeyError> {
        // A random 32-byte string is a valid key except with probability
        // ~2^-128; retry a few times rather than loop forever on a broken RNG.
        for _ in 0..8 {
            let mut bytes = [0u8; 32];
            getrandom::getrandom(&mut bytes).map_err(|_| KeyError::Rng)?;
            let key = secp256k1::SecretKey::from_slice(&bytes);
            bytes.zeroize();
            if let Ok(key) = key {
                return Ok(SecretKey(key));
            }
        }
        Err(KeyError::Rng)
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Result<Self, KeyError> {
        secp256k1::SecretKey::from_slice(bytes)
            .map(SecretKey)
            .map_err(|_| KeyError::InvalidSecret)
    }

    pub fn from_hex(s: &str) -> Result<Self, KeyError> {
        let mut bytes = [0u8; 32];
        let decoded = hex::decode_to_slice(s.trim(), &mut bytes);
        let key = decoded
            .map_err(|_| KeyError::InvalidSecret)
            .and_then(|()| Self::from_bytes(&bytes));
        bytes.zeroize();
        key
    }

    /// Exports the raw key. Callers must never print or log the result.
    /// The returned string wipes itself when dropped.
    pub fn to_hex(&self) -> Zeroizing<String> {
        let mut bytes = self.0.secret_bytes();
        let hex = Zeroizing::new(hex::encode(bytes));
        bytes.zeroize();
        hex
    }

    /// Lends the raw 32-byte key to `f`, wiped afterwards: for handing a
    /// swap key to another chain's signer in this process (`keystead-btc`'s
    /// `HtlcKey::from_bytes`, ADR 0090 #3). Never log it or send it across
    /// the interface boundary.
    pub fn with_secret_bytes<R>(&self, f: impl FnOnce(&[u8; 32]) -> R) -> R {
        let bytes = Zeroizing::new(self.0.secret_bytes());
        f(&bytes)
    }

    /// Compressed public key.
    pub fn public_key(&self) -> [u8; 33] {
        PublicKey::from_secret_key(SECP256K1, &self.0).serialize()
    }

    /// Deterministic (RFC 6979), low-S ECDSA signature.
    pub(crate) fn sign(&self, digest: &Hash256) -> [u8; 64] {
        SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &self.0)
            .serialize_compact()
    }
}

/// The address that pays to `lock` on the given network.
pub fn address_for(lock: &LockHash, params: &Params) -> Result<String, AddressError> {
    address::encode(params.hrp, &lock.0)
}

/// Signs input `index` of `tx`, which spends `spent` under `condition`.
///
/// `keys` may hold more keys than needed, in any order; the first
/// `threshold` that belong to the condition are used. All of the
/// transaction's inputs and outputs must be final before signing, because
/// every signature commits to them.
pub fn sign_input(
    tx: &mut Tx,
    index: usize,
    spent: &TxOut,
    condition: &SpendCondition,
    keys: &[&SecretKey],
    params: &Params,
) -> Result<(), KeyError> {
    if index >= tx.inputs.len() {
        return Err(KeyError::BadInputIndex(index));
    }
    if condition.lock_hash() != spent.lock {
        return Err(KeyError::WrongCondition);
    }
    let digest = tx.sighash(params.magic, &tx.txid(), index as u32, spent);
    let sigs = signatures(condition, &digest, keys)?;
    tx.inputs[index].witness = Witness::direct(condition.clone(), sigs);
    Ok(())
}

/// An inheritance policy (ADR 0050): `owner` may spend any time; `heir`
/// once the coin has sat unmoved for `after` blocks. Any spend by the owner
/// makes new coins, so the wait starts again by itself. A plan with no wait,
/// or with the owner as their own heir, is refused: it would be two copies
/// of one branch.
pub fn inheritance_policy(
    owner: SpendCondition,
    heir: SpendCondition,
    after: u32,
) -> Result<Policy, KeyError> {
    if after == 0 || owner == heir {
        return Err(KeyError::BadPolicy);
    }
    Policy::new(vec![
        Branch {
            condition: owner,
            after: 0,
        },
        Branch {
            condition: heir,
            after,
        },
    ])
    .map_err(|_| KeyError::BadPolicy)
}

/// Signs input `index` of `tx`, which spends `spent` (locked to `policy`)
/// through branch `branch`. The transaction must be version 3, and final,
/// as for [`sign_input`]; the signatures also commit to the branch.
pub fn sign_policy_input(
    tx: &mut Tx,
    index: usize,
    spent: &TxOut,
    policy: &Policy,
    branch: usize,
    keys: &[&SecretKey],
    params: &Params,
) -> Result<(), KeyError> {
    if index >= tx.inputs.len() {
        return Err(KeyError::BadInputIndex(index));
    }
    if tx.version != TX_VERSION_EXTENSIONS {
        return Err(KeyError::NeedsVersion3);
    }
    if policy.lock_hash() != spent.lock {
        return Err(KeyError::WrongCondition);
    }
    let (chosen, path) = policy.path(branch).ok_or(KeyError::BadPolicy)?;
    let SpendPath::Branch { index: b, .. } = &path else {
        return Err(KeyError::BadPolicy);
    };
    let digest = tx.sighash_branch(params.magic, &tx.txid(), index as u32, spent, *b);
    let sigs = signatures(&chosen.condition, &digest, keys)?;
    tx.inputs[index].witness = Witness {
        condition: chosen.condition.clone(),
        sigs,
        path,
    };
    Ok(())
}

/// Signs input `index` of `tx`, which spends `spent` (locked to `lock`):
/// a claim with `secret` when it is given, otherwise a refund (which is
/// valid only once the coin has waited `lock.refund_after` blocks). The
/// transaction must be version 3, and final, as for [`sign_input`].
pub fn sign_hashlock_input(
    tx: &mut Tx,
    index: usize,
    spent: &TxOut,
    lock: &HashLock,
    secret: Option<[u8; hashlock::PREIMAGE_LEN]>,
    keys: &[&SecretKey],
    params: &Params,
) -> Result<(), KeyError> {
    if index >= tx.inputs.len() {
        return Err(KeyError::BadInputIndex(index));
    }
    if tx.version != TX_VERSION_EXTENSIONS {
        return Err(KeyError::NeedsVersion3);
    }
    if lock.lock_hash() != spent.lock {
        return Err(KeyError::WrongCondition);
    }
    // Never sign a spend that can't be valid (review L4).
    lock.check().map_err(|_| KeyError::BadHashLock)?;
    if secret.is_some_and(|s| Hash256::sha256(&s).0 != lock.hash) {
        return Err(KeyError::WrongSecret);
    }
    let (condition, way) = match secret {
        Some(_) => (&lock.claim, hashlock::CLAIM),
        None => (&lock.refund, hashlock::REFUND),
    };
    let digest = hashlock::sighash(params.magic, &tx.txid(), index as u32, spent, way);
    let sigs = signatures(condition, &digest, keys)?;
    tx.inputs[index].witness = match secret {
        Some(secret) => lock.claim_witness(secret, &sigs),
        None => lock.refund_witness(&sigs),
    };
    Ok(())
}

/// `condition.threshold` signatures over `digest` by the first of `keys`
/// that belong to it, in the condition's key order.
fn signatures(
    condition: &SpendCondition,
    digest: &Hash256,
    keys: &[&SecretKey],
) -> Result<Vec<IndexedSig>, KeyError> {
    let need = condition.threshold as usize;
    let mut sigs = Vec::with_capacity(need);
    // Walk the condition's keys in order so signatures come out sorted.
    for (key_index, pubkey) in condition.pubkeys.iter().enumerate() {
        if sigs.len() == need {
            break;
        }
        if let Some(key) = keys.iter().find(|k| &k.public_key() == pubkey) {
            sigs.push(IndexedSig {
                // Conditions hold at most 15 keys.
                key_index: key_index as u8,
                sig: key.sign(digest),
            });
        }
    }
    if sigs.len() < need {
        return Err(KeyError::NotEnoughKeys {
            have: sigs.len(),
            need,
        });
    }
    Ok(sigs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::validate::{check_tx, check_tx_inputs};
    use keystead_consensus::{
        MemoryUtxos, Network, OutPoint, OutputKind, TxIn, UtxoEntry, UtxoView,
    };

    fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32]).unwrap()
    }

    fn spend_of(condition: &SpendCondition) -> (Tx, TxOut, MemoryUtxos) {
        let spent = TxOut {
            amount: Amount::from_units(1_000),
            lock: condition.lock_hash(),
            kind: OutputKind::Pay,
        };
        let prevout = OutPoint {
            txid: Hash256::sha256(b"funding"),
            vout: 0,
        };
        let mut utxos = MemoryUtxos::default();
        utxos.add(
            prevout,
            UtxoEntry {
                output: spent,
                height: 1,
                coinbase: false,
            },
        );
        let tx = Tx {
            version: 2,
            inputs: vec![TxIn {
                prevout,
                witness: Witness {
                    condition: condition.clone(),
                    sigs: vec![],
                    path: keystead_consensus::SpendPath::Direct,
                },
            }],
            outputs: vec![TxOut {
                amount: Amount::from_units(900),
                lock: LockHash([1u8; 32]),
                kind: OutputKind::Pay,
            }],
            lock_time: 0,
            extensions: Vec::new(),
        };
        (tx, spent, utxos)
    }

    #[test]
    fn generated_keys_are_distinct_and_never_print() {
        let (a, b) = (
            SecretKey::generate().unwrap(),
            SecretKey::generate().unwrap(),
        );
        assert_ne!(a.public_key(), b.public_key());
        assert_eq!(format!("{a:?}"), "SecretKey(<redacted>)");
        assert_eq!(
            SecretKey::from_hex(&a.to_hex()).unwrap().public_key(),
            a.public_key()
        );
    }

    #[test]
    fn single_key_spend_validates() {
        let p = Network::Regtest.params();
        let k = key(1);
        let cond = SpendCondition::single(k.public_key());
        let (mut tx, spent, utxos) = spend_of(&cond);
        sign_input(&mut tx, 0, &spent, &cond, &[&k], p).unwrap();
        assert_eq!(check_tx(&tx), Ok(()));
        assert_eq!(
            check_tx_inputs(&tx, &utxos, 10, p),
            Ok(Amount::from_units(100))
        );
    }

    #[test]
    fn two_of_three_needs_two_keys() {
        let p = Network::Regtest.params();
        let (k1, k2, k3) = (key(1), key(2), key(3));
        let cond =
            SpendCondition::multisig(2, vec![k1.public_key(), k2.public_key(), k3.public_key()])
                .unwrap();
        let (mut tx, spent, utxos) = spend_of(&cond);

        assert!(matches!(
            sign_input(&mut tx, 0, &spent, &cond, &[&k1], p),
            Err(KeyError::NotEnoughKeys { have: 1, need: 2 })
        ));
        // Any two of the three work, in any order, with spares ignored.
        for keys in [vec![&k1, &k2], vec![&k3, &k1], vec![&k3, &k2, &k1]] {
            sign_input(&mut tx, 0, &spent, &cond, &keys, p).unwrap();
            assert_eq!(check_tx(&tx), Ok(()));
            assert!(check_tx_inputs(&tx, &utxos, 10, p).is_ok());
        }
        // A key outside the set cannot help.
        assert!(sign_input(&mut tx, 0, &spent, &cond, &[&k1, &key(9)], p).is_err());
    }

    #[test]
    fn signature_is_bound_to_network_and_outputs() {
        let p = Network::Regtest.params();
        let k = key(1);
        let cond = SpendCondition::single(k.public_key());
        let (mut tx, spent, utxos) = spend_of(&cond);
        sign_input(&mut tx, 0, &spent, &cond, &[&k], p).unwrap();

        // Replayed on another network: invalid.
        assert!(check_tx_inputs(&tx, &utxos, 10, Network::Testnet.params()).is_err());
        // Output redirected after signing: invalid.
        let mut tampered = tx.clone();
        tampered.outputs[0].lock = LockHash([2u8; 32]);
        assert!(check_tx_inputs(&tampered, &utxos, 10, p).is_err());
    }

    #[test]
    fn inheritance_spends_sign_for_their_branch() {
        let p = Network::Regtest.params();
        let (owner, heir) = (key(1), key(2));
        let policy = inheritance_policy(
            SpendCondition::single(owner.public_key()),
            SpendCondition::single(heir.public_key()),
            100,
        )
        .unwrap();
        let (mut tx, mut spent, _) = spend_of(&SpendCondition::single(owner.public_key()));
        spent.lock = policy.lock_hash();
        let mut utxos = MemoryUtxos::default();
        utxos.add(
            tx.inputs[0].prevout,
            UtxoEntry {
                output: spent,
                height: 1,
                coinbase: false,
            },
        );
        // Version 2 has no policy spends.
        assert!(matches!(
            sign_policy_input(&mut tx, 0, &spent, &policy, 0, &[&owner], p),
            Err(KeyError::NeedsVersion3)
        ));
        tx.version = TX_VERSION_EXTENSIONS;
        // The owner, at once.
        sign_policy_input(&mut tx, 0, &spent, &policy, 0, &[&owner], p).unwrap();
        assert_eq!(check_tx(&tx), Ok(()));
        assert!(check_tx_inputs(&tx, &utxos, 2, p).is_ok());
        // The heir: the owner's key can't sign their branch, and the wait holds.
        assert!(matches!(
            sign_policy_input(&mut tx, 0, &spent, &policy, 1, &[&owner], p),
            Err(KeyError::NotEnoughKeys { have: 0, need: 1 })
        ));
        sign_policy_input(&mut tx, 0, &spent, &policy, 1, &[&heir], p).unwrap();
        assert!(check_tx_inputs(&tx, &utxos, 100, p).is_err());
        assert!(check_tx_inputs(&tx, &utxos, 101, p).is_ok());
        // No third branch; and another policy's coin is refused.
        assert!(matches!(
            sign_policy_input(&mut tx, 0, &spent, &policy, 2, &[&heir], p),
            Err(KeyError::BadPolicy)
        ));
        let other = inheritance_policy(
            SpendCondition::single(owner.public_key()),
            SpendCondition::single(heir.public_key()),
            101,
        )
        .unwrap();
        assert!(matches!(
            sign_policy_input(&mut tx, 0, &spent, &other, 0, &[&owner], p),
            Err(KeyError::WrongCondition)
        ));
        // No wait, or the owner as heir: two copies of one branch.
        let me = SpendCondition::single(owner.public_key());
        let them = SpendCondition::single(heir.public_key());
        assert!(matches!(
            inheritance_policy(me.clone(), them, 0),
            Err(KeyError::BadPolicy)
        ));
        assert!(matches!(
            inheritance_policy(me.clone(), me, 100),
            Err(KeyError::BadPolicy)
        ));
    }
}
