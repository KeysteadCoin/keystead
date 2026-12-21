//! Hash-locked coins, witness version 2 (spec §3.7, ADR 0088).

use keystead_common::{Amount, Decode as _, Encode as _, Hash256};
use keystead_consensus::error::TxError;
use keystead_consensus::hashlock::{self, HashLock, CLAIM, REFUND, WITNESS_HASHLOCK};
use keystead_consensus::validate::{check_tx, check_tx_inputs};
use keystead_consensus::{
    IndexedSig, LockHash, MemoryUtxos, Network, OutPoint, OutputKind, Params, SpendCondition,
    SpendPath, Tx, TxIn, TxOut, UtxoEntry, UtxoView as _, Witness, TX_VERSION_EXTENSIONS,
};
use proptest::prelude::*;
use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};

const KSTD: u64 = 100_000_000;
/// The coin's height; refunds below wait from here.
const CREATED: u64 = 10;
const WAIT: u32 = 50;

fn params() -> &'static Params {
    Network::Regtest.params()
}

fn key(n: u8) -> SecretKey {
    SecretKey::from_slice(&[n; 32]).unwrap()
}

fn condition(n: u8) -> SpendCondition {
    SpendCondition::single(PublicKey::from_secret_key(SECP256K1, &key(n)).serialize())
}

const SECRET: [u8; 32] = [7; 32];

/// Claim by key 1 with `SECRET`; refund to key 2 after `WAIT` blocks.
fn swap_lock() -> HashLock {
    HashLock {
        hash: Hash256::sha256(&SECRET).0,
        claim: condition(1),
        refund_after: WAIT,
        refund: condition(2),
    }
}

fn coin(utxos: &mut MemoryUtxos, lock: &HashLock, kind: OutputKind) -> (OutPoint, TxOut) {
    let output = TxOut {
        amount: Amount::from_units(20 * KSTD),
        lock: lock.lock_hash(),
        kind,
    };
    let outpoint = OutPoint {
        txid: Hash256::sha256(b"hash-locked"),
        vout: 0,
    };
    utxos.add(
        outpoint,
        UtxoEntry {
            output,
            height: CREATED,
            coinbase: false,
        },
    );
    (outpoint, output)
}

/// An unsigned spend of `coin` to key `to`, `witness` not yet filled in.
fn spend(coin: OutPoint, to: u8) -> Tx {
    Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness::direct(condition(to), Vec::new()),
        }],
        outputs: vec![TxOut::pay(
            Amount::from_units(19 * KSTD),
            condition(to).lock_hash(),
        )],
        lock_time: 0,
        extensions: Vec::new(),
    }
}

/// Key `n`'s signature over input 0 for `way`, under `magic`.
fn sign(tx: &Tx, spent: &TxOut, way: u8, n: u8, magic: [u8; 4]) -> IndexedSig {
    let digest = hashlock::sighash(magic, &tx.txid(), 0, spent, way);
    IndexedSig {
        key_index: 0,
        sig: SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &key(n))
            .serialize_compact(),
    }
}

fn claim(lock: &HashLock, coin: &(OutPoint, TxOut), secret: [u8; 32], signer: u8) -> Tx {
    let mut tx = spend(coin.0, 3);
    // The txid doesn't cover witnesses, so signing before filling is fine.
    let sig = sign(&tx, &coin.1, CLAIM, signer, params().magic);
    tx.inputs[0].witness = lock.claim_witness(secret, &[sig]);
    tx
}

fn refund(lock: &HashLock, coin: &(OutPoint, TxOut), signer: u8) -> Tx {
    let mut tx = spend(coin.0, 2);
    let sig = sign(&tx, &coin.1, REFUND, signer, params().magic);
    tx.inputs[0].witness = lock.refund_witness(&[sig]);
    tx
}

fn result(tx: &Tx, utxos: &MemoryUtxos, height: u64, params: &Params) -> Result<Amount, TxError> {
    check_tx(tx)?;
    check_tx_inputs(tx, utxos, height, params)
}

#[test]
fn the_claim_key_with_the_secret_takes_the_coin() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let tx = claim(&lock, &coin, SECRET, 1);
    assert_eq!(
        result(&tx, &utxos, CREATED + 1, params()),
        Ok(Amount::from_units(KSTD))
    );
    // Encodes and decodes as itself.
    assert_eq!(Tx::from_bytes(&tx.to_bytes()), Ok(tx.clone()));
    // The wrong secret, or the right secret signed by the refund key.
    let wrong = claim(&lock, &coin, [8; 32], 1);
    assert_eq!(
        result(&wrong, &utxos, CREATED + 1, params()),
        Err(TxError::WrongSecret(0))
    );
    let thief = claim(&lock, &coin, SECRET, 2);
    assert_eq!(
        result(&thief, &utxos, CREATED + 1, params()),
        Err(TxError::BadSignature(0))
    );
}

#[test]
fn the_refund_key_takes_the_coin_back_only_after_the_wait() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let tx = refund(&lock, &coin, 2);
    let due = CREATED + u64::from(WAIT);
    assert_eq!(
        result(&tx, &utxos, due - 1, params()),
        Err(TxError::TooSoon(0))
    );
    assert!(result(&tx, &utxos, due, params()).is_ok());
    // The claim key can't refund, even after the wait.
    let thief = refund(&lock, &coin, 1);
    assert_eq!(
        result(&thief, &utxos, due, params()),
        Err(TxError::BadSignature(0))
    );
}

/// The claim and refund keys may be the same (or the signatures moved
/// between ways): the digest names the way, so a refund signature doesn't
/// claim and a claim signature doesn't refund.
#[test]
fn a_signature_is_bound_to_its_way_and_network() {
    let lock = HashLock {
        refund: condition(1),
        ..swap_lock()
    };
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let due = CREATED + u64::from(WAIT);
    let mut tx = spend(coin.0, 3);
    let refund_sig = sign(&tx, &coin.1, REFUND, 1, params().magic);
    tx.inputs[0].witness = lock.claim_witness(SECRET, &[refund_sig]);
    assert_eq!(
        result(&tx, &utxos, due, params()),
        Err(TxError::BadSignature(0))
    );
    let claim_sig = sign(&tx, &coin.1, CLAIM, 1, params().magic);
    tx.inputs[0].witness = lock.refund_witness(&[claim_sig]);
    assert_eq!(
        result(&tx, &utxos, due, params()),
        Err(TxError::BadSignature(0))
    );
    // Another network's claim signature.
    let testnet = Network::Testnet.params().magic;
    let elsewhere = sign(&tx, &coin.1, CLAIM, 1, testnet);
    tx.inputs[0].witness = lock.claim_witness(SECRET, &[elsewhere]);
    assert_eq!(
        result(&tx, &utxos, due, params()),
        Err(TxError::BadSignature(0))
    );
    // A direct-form (sighash v1) signature.
    let digest = tx.sighash(params().magic, &tx.txid(), 0, &coin.1);
    let v1 = IndexedSig {
        key_index: 0,
        sig: SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &key(1))
            .serialize_compact(),
    };
    tx.inputs[0].witness = lock.claim_witness(SECRET, &[v1]);
    assert_eq!(
        result(&tx, &utxos, due, params()),
        Err(TxError::BadSignature(0))
    );
}

/// Before activation version 2 is still reserved: its program opens the
/// lock and nothing else is checked (§3.6). That is what makes the rule a
/// soft fork.
#[test]
fn before_activation_version_2_is_still_reserved() {
    let mut late = params().clone();
    late.hashlock_height = 100;
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let mut tx = spend(coin.0, 3);
    tx.inputs[0].witness = Witness {
        condition: SpendCondition {
            threshold: 0,
            pubkeys: Vec::new(),
        },
        sigs: Vec::new(),
        path: SpendPath::Reserved {
            version: WITNESS_HASHLOCK,
            program: lock.program(),
            data: Vec::new(),
        },
    };
    assert!(result(&tx, &utxos, 99, &late).is_ok());
    assert_eq!(result(&tx, &utxos, 100, &late), Err(TxError::BadHashLock));
}

#[test]
fn only_the_one_layout_of_program_and_data_is_valid() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let good = claim(&lock, &coin, SECRET, 1);
    let SpendPath::Reserved { program, data, .. } = good.inputs[0].witness.path.clone() else {
        unreachable!()
    };
    let with = |program: Vec<u8>, data: Vec<Vec<u8>>| {
        let mut tx = good.clone();
        tx.inputs[0].witness.path = SpendPath::Reserved {
            version: WITNESS_HASHLOCK,
            program,
            data,
        };
        tx
    };
    let mut bad_data = Vec::new();
    // An extra item, a missing one, an unknown way, a short secret, and
    // trailing bytes after the signature list.
    let mut extra = data.clone();
    extra.push(Vec::new());
    bad_data.push(extra);
    bad_data.push(data[..2].to_vec());
    let mut way = data.clone();
    way[0] = vec![2];
    bad_data.push(way);
    let mut short = data.clone();
    short[1].pop();
    bad_data.push(short);
    let mut trailing = data.clone();
    trailing[2].push(0);
    bad_data.push(trailing);
    for data in bad_data {
        assert_eq!(
            result(&with(program.clone(), data), &utxos, CREATED + 1, params()),
            Err(TxError::BadHashLock)
        );
    }
    // A program that doesn't decode exactly, or holds a malformed condition,
    // makes every spend invalid. (Its lock differs, so the coin is paid to
    // the bad program to reach the check.)
    let mut trailing = program.clone();
    trailing.push(0);
    let no_keys = HashLock {
        claim: SpendCondition {
            threshold: 1,
            pubkeys: Vec::new(),
        },
        ..swap_lock()
    }
    .program();
    for bad in [trailing, no_keys] {
        let mut utxos = MemoryUtxos::default();
        let lock_hash = LockHash(Hash256::tagged("KSTD/lock/v2", &bad).0);
        let output = TxOut::pay(Amount::from_units(20 * KSTD), lock_hash);
        utxos.add(
            coin.0,
            UtxoEntry {
                output,
                height: CREATED,
                coinbase: false,
            },
        );
        assert_eq!(
            result(&with(bad, data.clone()), &utxos, CREATED + 1, params()),
            Err(TxError::BadHashLock)
        );
    }
}

#[test]
fn a_multisig_side_needs_exactly_its_threshold_in_key_order() {
    let pubkeys = vec![condition(1).pubkeys[0], condition(4).pubkeys[0]];
    let both = SpendCondition::multisig(2, pubkeys).unwrap();
    let lock = HashLock {
        claim: both.clone(),
        ..swap_lock()
    };
    let mut utxos = MemoryUtxos::default();
    let coin = coin(&mut utxos, &lock, OutputKind::Pay);
    let mut tx = spend(coin.0, 3);
    let digest = hashlock::sighash(params().magic, &tx.txid(), 0, &coin.1, CLAIM);
    let sig_by = |n: u8| {
        SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &key(n))
            .serialize_compact()
    };
    let index_of = |n: u8| {
        let pk = condition(n).pubkeys[0];
        both.pubkeys.iter().position(|k| *k == pk).unwrap() as u8
    };
    let mut sigs = vec![
        IndexedSig {
            key_index: index_of(1),
            sig: sig_by(1),
        },
        IndexedSig {
            key_index: index_of(4),
            sig: sig_by(4),
        },
    ];
    sigs.sort_by_key(|s| s.key_index);
    tx.inputs[0].witness = lock.claim_witness(SECRET, &sigs);
    assert!(result(&tx, &utxos, CREATED + 1, params()).is_ok());
    for bad in [
        sigs[..1].to_vec(),
        vec![sigs[1], sigs[0]],
        vec![sigs[0], sigs[0]],
    ] {
        tx.inputs[0].witness = lock.claim_witness(SECRET, &bad);
        assert_eq!(
            result(&tx, &utxos, CREATED + 1, params()),
            Err(TxError::BadSignatureList)
        );
    }
}

/// A refund waits, so a staked hash-locked coin unstakes through it only
/// back to its own lock, as a policy branch with a wait (§3.6).
#[test]
fn a_waited_refund_unstakes_only_to_the_same_lock() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let voter = PublicKey::from_secret_key(SECP256K1, &key(5)).serialize();
    let kind = keystead_consensus::bls::sign::stake_kind(
        params(),
        9,
        &lock.lock_hash(),
        voter,
        lock.lock_hash(),
        Amount::from_units(20 * KSTD),
    );
    let coin = coin(&mut utxos, &lock, kind);
    let due = CREATED + u64::from(WAIT);
    let unstake = |to: LockHash| {
        let mut tx = spend(coin.0, 2);
        tx.outputs = vec![TxOut {
            amount: Amount::from_units(20 * KSTD - 1_000),
            lock: to,
            kind: OutputKind::Unbonding,
        }];
        let sig = sign(&tx, &coin.1, REFUND, 2, params().magic);
        tx.inputs[0].witness = lock.refund_witness(&[sig]);
        tx
    };
    assert!(result(&unstake(lock.lock_hash()), &utxos, due, params()).is_ok());
    assert_eq!(
        result(&unstake(condition(2).lock_hash()), &utxos, due, params()),
        Err(TxError::UnstakeLeavesPolicy(0))
    );
}

/// The program must fit a reserved witness's 1,024 bytes, so 15 keys a
/// side can't be spent at all: `check` refuses such a lock before anyone
/// pays to it (review M1).
#[test]
fn a_lock_too_big_to_spend_is_refused_by_check() {
    let keys = |from: u8| {
        SpendCondition::multisig(
            1,
            (from..from + 15).map(|n| condition(n).pubkeys[0]).collect(),
        )
        .unwrap()
    };
    let huge = HashLock {
        claim: keys(1),
        refund: keys(16),
        ..swap_lock()
    };
    assert!(huge.program().len() > 1_024);
    assert_eq!(huge.check(), Err(TxError::BadHashLock));
    assert_eq!(
        HashLock::from_program(&huge.program()),
        Err(TxError::BadHashLock)
    );
    // 29 keys between the two sides fit.
    let fits = HashLock {
        claim: keys(1),
        refund: SpendCondition::multisig(1, (16..30).map(|n| condition(n).pubkeys[0]).collect())
            .unwrap(),
        ..swap_lock()
    };
    assert_eq!(fits.check(), Ok(()));
}

/// A signature names its input: one made for input 0 doesn't spend a
/// second coin with the same lock at input 1.
#[test]
fn a_claim_signature_does_not_move_to_another_input() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let first = coin(&mut utxos, &lock, OutputKind::Pay);
    let second = OutPoint {
        txid: Hash256::sha256(b"another hash-locked"),
        vout: 0,
    };
    utxos.add(
        second,
        UtxoEntry {
            output: first.1,
            height: CREATED,
            coinbase: false,
        },
    );
    let mut tx = spend(first.0, 3);
    tx.inputs.push(TxIn {
        prevout: second,
        witness: Witness::direct(condition(3), Vec::new()),
    });
    let sig = sign(&tx, &first.1, CLAIM, 1, params().magic);
    tx.inputs[0].witness = lock.claim_witness(SECRET, &[sig]);
    tx.inputs[1].witness = lock.claim_witness(SECRET, &[sig]);
    assert_eq!(
        result(&tx, &utxos, CREATED + 1, params()),
        Err(TxError::BadSignature(1))
    );
}

/// An Extension coin is exempt (§3.5): it is anyone's until an upgrade
/// gives its kind rules, whatever witness spends it.
#[test]
fn an_extension_coin_is_exempt() {
    let lock = swap_lock();
    let mut utxos = MemoryUtxos::default();
    let kind = OutputKind::Extension(keystead_consensus::ExtensionOutput::new(9, &[]).unwrap());
    let coin = coin(&mut utxos, &lock, kind);
    let mut tx = spend(coin.0, 3);
    tx.inputs[0].witness = lock.refund_witness(&[]);
    assert!(result(&tx, &utxos, CREATED, params()).is_ok());
}

/// A refund with no wait is an ordinary spend: it may unstake to any
/// lock, as a policy branch with no wait (§3.6).
#[test]
fn a_refund_with_no_wait_unstakes_to_any_lock() {
    let lock = HashLock {
        refund_after: 0,
        ..swap_lock()
    };
    let mut utxos = MemoryUtxos::default();
    let voter = PublicKey::from_secret_key(SECP256K1, &key(5)).serialize();
    let kind = keystead_consensus::bls::sign::stake_kind(
        params(),
        9,
        &lock.lock_hash(),
        voter,
        lock.lock_hash(),
        Amount::from_units(20 * KSTD),
    );
    let coin = coin(&mut utxos, &lock, kind);
    let mut tx = spend(coin.0, 2);
    tx.outputs = vec![TxOut {
        amount: Amount::from_units(20 * KSTD - 1_000),
        lock: condition(2).lock_hash(),
        kind: OutputKind::Unbonding,
    }];
    let sig = sign(&tx, &coin.1, REFUND, 2, params().magic);
    tx.inputs[0].witness = lock.refund_witness(&[sig]);
    assert!(result(&tx, &utxos, CREATED, params()).is_ok());
}

proptest! {
    /// Only the secret behind the hash claims.
    #[test]
    fn only_the_hash_s_secret_claims(secret in any::<[u8; 32]>()) {
        let lock = swap_lock();
        let mut utxos = MemoryUtxos::default();
        let coin = coin(&mut utxos, &lock, OutputKind::Pay);
        let tx = claim(&lock, &coin, secret, 1);
        let got = result(&tx, &utxos, CREATED + 1, params());
        if secret == SECRET {
            prop_assert!(got.is_ok());
        } else {
            prop_assert_eq!(got, Err(TxError::WrongSecret(0)));
        }
    }

    /// A refund is valid exactly from `refund_after` blocks after the coin.
    #[test]
    fn a_refund_is_valid_exactly_from_its_wait(wait in 0u32..500, age in 0u64..1_000) {
        let lock = HashLock { refund_after: wait, ..swap_lock() };
        let mut utxos = MemoryUtxos::default();
        let coin = coin(&mut utxos, &lock, OutputKind::Pay);
        let tx = refund(&lock, &coin, 2);
        let got = result(&tx, &utxos, CREATED + age, params());
        if age >= u64::from(wait) {
            prop_assert!(got.is_ok());
        } else {
            prop_assert_eq!(got, Err(TxError::TooSoon(0)));
        }
    }
}
