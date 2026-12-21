//! The KSTD side of an atomic swap (ADR 0088, `docs/design/atomic-swaps.md`):
//! the hash lock a swap pays into, and the claim or refund that takes the
//! coin out. Deciding *when* to do which is `keystead-swap`'s job; this
//! only builds and signs.

use keystead_common::{Amount, Hash256};
use keystead_consensus::hashlock::{HashLock, Spend, PREIMAGE_LEN, WITNESS_HASHLOCK};
use keystead_consensus::{
    LockHash, OutPoint, Params, SpendCondition, SpendPath, Tx, TxIn, TxOut, Witness,
    TX_VERSION_EXTENSIONS,
};

use crate::hd::HdRoot;
use crate::keys::{sign_hashlock_input, KeyError, SecretKey};
use crate::swap_note::SwapNote;

/// The hash a swap's secret opens: single SHA-256, as the other chain's
/// script checks it (`consensus.md` §3.7).
pub fn secret_hash(secret: &[u8; PREIMAGE_LEN]) -> [u8; 32] {
    Hash256::sha256(secret).0
}

/// A swap's KSTD lock: `claim` takes it with the secret, `refund` after
/// `refund_after` blocks. Refused if no coin paid to it could ever be
/// spent (too many keys, review M1 of ADR 0088), so nobody pays into one.
pub fn swap_lock(
    hash: [u8; 32],
    claim: [u8; 33],
    refund: [u8; 33],
    refund_after: u32,
) -> Result<HashLock, KeyError> {
    let lock = HashLock {
        hash,
        claim: SpendCondition::single(claim),
        refund_after,
        refund: SpendCondition::single(refund),
    };
    lock.check().map_err(|_| KeyError::BadHashLock)?;
    Ok(lock)
}

/// This wallet's own KSTD lock for swap `n`, as its recovery note
/// describes it (ADR 0090 #3, #4): the other side claims with the secret,
/// this wallet refunds with its swap key after `note.our_timeout` blocks.
pub fn own_lock(root: &HdRoot, n: u32, note: &SwapNote) -> Result<HashLock, KeyError> {
    swap_lock(
        note.hash,
        note.their_key,
        root.swap_key(n)?.public_key(),
        note.our_timeout,
    )
}

/// The secret a claim of a coin at `lock` reveals, if `tx` claims one: an
/// input whose witness opens `lock` through the claim way, with a secret
/// that matches the lock's hash. Works on any transaction, confirmed or
/// still waiting for a block (a claim seen waiting reveals the secret just
/// as well; ADR 0088). Nothing here trusts the transaction: a secret is
/// returned only if it hashes to `lock.hash`.
pub fn revealed_secret(lock: &HashLock, tx: &Tx) -> Option<[u8; PREIMAGE_LEN]> {
    let program = lock.program();
    tx.inputs
        .iter()
        .find_map(|input| match &input.witness.path {
            SpendPath::Reserved {
                version,
                program: p,
                data,
            } if *version == WITNESS_HASHLOCK && *p == program => match Spend::from_data(data) {
                Ok(Spend::Claim { secret, .. }) if secret_hash(&secret) == lock.hash => {
                    Some(secret)
                }
                _ => None,
            },
            _ => None,
        })
}

/// Takes the hash-locked coin `coin` (`spent`) to `to`, less `fee`: a
/// claim when `secret` is given, otherwise a refund (valid only once the
/// coin is `lock.refund_after` blocks old). Signed with `key`.
#[allow(clippy::too_many_arguments)]
pub fn spend_swap_coin(
    coin: OutPoint,
    spent: &TxOut,
    lock: &HashLock,
    to: LockHash,
    fee: Amount,
    secret: Option<[u8; PREIMAGE_LEN]>,
    key: &SecretKey,
    params: &Params,
) -> Result<Tx, KeyError> {
    let amount = spent
        .amount
        .checked_sub(fee)
        .filter(|a| *a > Amount::ZERO)
        .ok_or(KeyError::FeeTooHigh)?;
    let mut tx = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            // Replaced by the signed witness below.
            witness: Witness::direct(lock.claim.clone(), Vec::new()),
        }],
        outputs: vec![TxOut::pay(amount, to)],
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_hashlock_input(&mut tx, 0, spent, lock, secret, &[key], params)?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::validate::{check_tx, check_tx_inputs};
    use keystead_consensus::{MemoryUtxos, Network, TxError, UtxoEntry, UtxoView as _};

    fn coin(lock: &HashLock) -> (MemoryUtxos, OutPoint, TxOut) {
        let mut utxos = MemoryUtxos::default();
        let out = TxOut::pay(Amount::from_units(50_000_000), lock.lock_hash());
        let at = OutPoint {
            txid: Hash256::sha256(b"swap"),
            vout: 0,
        };
        utxos.add(
            at,
            UtxoEntry {
                output: out,
                height: 10,
                coinbase: false,
            },
        );
        (utxos, at, out)
    }

    #[test]
    fn a_claim_and_a_refund_are_valid_when_due() {
        let params = Network::Regtest.params();
        let (maker, taker) = (
            SecretKey::generate().unwrap(),
            SecretKey::generate().unwrap(),
        );
        let secret = [5u8; 32];
        let lock = swap_lock(
            secret_hash(&secret),
            taker.public_key(),
            maker.public_key(),
            30,
        )
        .unwrap();
        let (utxos, at, out) = coin(&lock);
        let to = SpendCondition::single(taker.public_key()).lock_hash();
        let fee = Amount::from_units(1_000);
        let claim =
            spend_swap_coin(at, &out, &lock, to, fee, Some(secret), &taker, params).unwrap();
        assert_eq!(check_tx(&claim), Ok(()));
        assert_eq!(check_tx_inputs(&claim, &utxos, 11, params), Ok(fee));
        let back = SpendCondition::single(maker.public_key()).lock_hash();
        let refund = spend_swap_coin(at, &out, &lock, back, fee, None, &maker, params).unwrap();
        assert_eq!(
            check_tx_inputs(&refund, &utxos, 39, params),
            Err(TxError::TooSoon(0))
        );
        assert_eq!(check_tx_inputs(&refund, &utxos, 40, params), Ok(fee));
        // The claim reveals the secret; the refund doesn't, nor does the
        // claim to a different lock.
        assert_eq!(revealed_secret(&lock, &claim), Some(secret));
        assert_eq!(revealed_secret(&lock, &refund), None);
        let other = swap_lock(
            secret_hash(&secret),
            taker.public_key(),
            maker.public_key(),
            31,
        )
        .unwrap();
        assert_eq!(revealed_secret(&other, &claim), None);
        // The wrong key, a wrong secret, or a fee taking it all: refused
        // before anything is signed.
        assert!(matches!(
            spend_swap_coin(at, &out, &lock, to, fee, Some(secret), &maker, params),
            Err(KeyError::NotEnoughKeys { .. })
        ));
        assert!(matches!(
            spend_swap_coin(at, &out, &lock, to, fee, Some([6; 32]), &taker, params),
            Err(KeyError::WrongSecret)
        ));
        assert!(matches!(
            spend_swap_coin(
                at,
                &out,
                &lock,
                to,
                out.amount,
                Some(secret),
                &taker,
                params
            ),
            Err(KeyError::FeeTooHigh)
        ));
    }
}
