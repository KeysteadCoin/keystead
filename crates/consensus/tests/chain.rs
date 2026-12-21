//! Block-level consensus tests: reward split enforcement, spending rules,
//! and connect/disconnect symmetry.

use keystead_common::{Amount, Hash256};
use keystead_consensus::block::{Block, BlockHeader, BLOCK_VERSION};
use keystead_consensus::error::{BlockError, TxError};
use keystead_consensus::filter::{filter_root, BlockFilter};
use keystead_consensus::pow::{mine, HeaderInfo};
use keystead_consensus::reward::{vote_pay, PaidVote, StakingPayouts};
use keystead_consensus::subsidy::{coinbase_split, subsidy_parts};
use keystead_consensus::validate::{
    check_block, check_header_contextual, check_tx, check_tx_inputs, connect_block,
    disconnect_block,
};
use keystead_consensus::{
    IndexedSig, LockHash, MemoryUtxos, Network, OutPoint, OutputKind, Params, SpendCondition, Tx,
    TxIn, TxOut, UtxoEntry, UtxoView, Witness,
};
use proptest::prelude::*;
use secp256k1::{Message, PublicKey, SecretKey, SECP256K1};

fn params() -> &'static Params {
    Network::Regtest.params()
}

struct Key(SecretKey);

impl Key {
    fn new(n: u8) -> Self {
        Key(SecretKey::from_slice(&[n; 32]).unwrap())
    }

    fn condition(&self) -> SpendCondition {
        SpendCondition::single(PublicKey::from_secret_key(SECP256K1, &self.0).serialize())
    }

    fn lock(&self) -> LockHash {
        self.condition().lock_hash()
    }

    fn sign(&self, tx: &mut Tx, index: usize, spent: &TxOut) {
        let digest = tx.sighash(params().magic, &tx.txid(), index as u32, spent);
        let sig = SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &self.0)
            .serialize_compact();
        tx.inputs[index].witness = Witness {
            condition: self.condition(),
            sigs: vec![IndexedSig { key_index: 0, sig }],
            path: keystead_consensus::SpendPath::Direct,
        };
    }
}

fn coinbase(height: u64, fees: Amount, finder: LockHash) -> Tx {
    let total = subsidy_parts(height, params())
        .pow
        .checked_add(fees)
        .unwrap();
    let split = coinbase_split(total);
    Tx {
        version: 2,
        inputs: vec![],
        outputs: vec![
            TxOut {
                amount: split.dev_fund,
                lock: params().dev_fund_lock,
                kind: OutputKind::Pay,
            },
            TxOut {
                amount: split.liquidity_pool,
                lock: params().lp_lock,
                kind: OutputKind::Pay,
            },
            TxOut {
                amount: split.finder,
                lock: finder,
                kind: OutputKind::Pay,
            },
        ],
        lock_time: height as u32,
        extensions: Vec::new(),
    }
}

fn block(txs: Vec<Tx>) -> Block {
    let mut block = Block {
        pow_proof: keystead_consensus::block::PowProof::Native,
        header: BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: Hash256::ZERO,
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo: 0,
            extra: Hash256::ZERO,
            time: params().genesis_time + 60,
            bits: params().pow_limit_bits,
            nonce: 0,
        },
        txs,
        votes: Vec::new(),
        extensions: Vec::new(),
        attestations: Vec::new(),
        evidence: Vec::new(),
    };
    block.header.merkle_root = block.compute_merkle_root();
    block.header.filter_root = filter_root(&block, &Hash256::ZERO);
    mine(&mut block.header, params()).unwrap();
    block
}

/// A coin owned by `key`, already in `utxos`, plus a transaction spending it.
fn funded_spend(key: &Key, utxos: &mut MemoryUtxos, value: u64, fee: u64, coinbase: bool) -> Tx {
    let spent = TxOut {
        amount: Amount::from_units(value),
        lock: key.lock(),
        kind: OutputKind::Pay,
    };
    let prevout = OutPoint {
        txid: Hash256::sha256(&value.to_le_bytes()),
        vout: 0,
    };
    utxos.add(
        prevout,
        UtxoEntry {
            output: spent,
            height: 1,
            coinbase,
        },
    );
    let mut tx = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout,
            witness: Witness {
                condition: key.condition(),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: Amount::from_units(value - fee),
            lock: Key::new(9).lock(),
            kind: OutputKind::Pay,
        }],
        lock_time: 0,
        extensions: Vec::new(),
    };
    key.sign(&mut tx, 0, &spent);
    tx
}

#[test]
fn valid_block_pays_finder_dev_fund_and_lp() {
    let miner = Key::new(1);
    let b = block(vec![coinbase(5, Amount::ZERO, miner.lock())]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));

    let mut utxos = MemoryUtxos::default();
    let outcome = connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    assert_eq!(outcome.minted.units(), 349_600_456);
    assert_eq!(outcome.reserved.units(), 149_828_767);
    assert_eq!(outcome.fees, Amount::ZERO);

    let txid = b.txs[0].txid();
    let get = |vout| utxos.get(&OutPoint { txid, vout }).unwrap();
    assert_eq!(get(0).output.amount.units(), 1_748_002);
    assert_eq!(get(0).output.lock, params().dev_fund_lock);
    assert_eq!(get(1).output.amount.units(), 1_748_002);
    assert_eq!(get(1).output.lock, params().lp_lock);
    assert_eq!(get(2).output.amount.units(), 346_104_452);
    assert!(get(2).coinbase);
}

#[test]
fn coinbase_that_shortchanges_or_redirects_a_fund_is_invalid() {
    let miner = Key::new(1);
    let good = coinbase(5, Amount::ZERO, miner.lock());
    let try_block = |cb: Tx| {
        let b = block(vec![cb]);
        connect_block(
            &b,
            5,
            &mut MemoryUtxos::default(),
            params(),
            &StakingPayouts::none(),
        )
    };
    let one = Amount::from_units(1);

    // Dev fund one unit short (finder keeps it).
    let mut cb = good.clone();
    cb.outputs[0].amount = cb.outputs[0].amount.checked_sub(one).unwrap();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_add(one).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadDevFundOutput);

    // Dev fund overpaid is "not exact" too.
    let mut cb = good.clone();
    cb.outputs[0].amount = cb.outputs[0].amount.checked_add(one).unwrap();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_sub(one).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadDevFundOutput);

    // Dev fund paid to the miner's own address.
    let mut cb = good.clone();
    cb.outputs[0].lock = miner.lock();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadDevFundOutput);

    // LP one unit short.
    let mut cb = good.clone();
    cb.outputs[1].amount = cb.outputs[1].amount.checked_sub(one).unwrap();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_add(one).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadLpOutput);

    // Dev and LP outputs swapped.
    let mut cb = good.clone();
    cb.outputs.swap(0, 1);
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadDevFundOutput);

    // Fund outputs missing entirely.
    let mut cb = good.clone();
    cb.outputs.drain(0..2);
    assert!(try_block(cb).is_err());
    let mut cb = good.clone();
    cb.outputs.clear();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::MissingFundOutputs);
}

#[test]
fn finder_must_claim_exactly_their_share() {
    let miner = Key::new(1);
    let good = coinbase(5, Amount::ZERO, miner.lock());
    let try_block = |cb: Tx| {
        let b = block(vec![cb]);
        connect_block(
            &b,
            5,
            &mut MemoryUtxos::default(),
            params(),
            &StakingPayouts::none(),
        )
    };
    let one = Amount::from_units(1);

    let mut cb = good.clone();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_add(one).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadFinderOutputs);

    let mut cb = good.clone();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_sub(one).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadFinderOutputs);

    // Splitting the finder's share across several outputs is fine.
    let mut cb = good.clone();
    cb.outputs[2].amount = cb.outputs[2].amount.checked_sub(one).unwrap();
    cb.outputs.push(TxOut {
        amount: one,
        lock: Key::new(2).lock(),
        kind: OutputKind::Pay,
    });
    assert!(try_block(cb).is_ok());

    // Wrong height tag.
    let mut cb = good;
    cb.lock_time = 6;
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadCoinbaseHeight);
}

#[test]
fn fees_are_split_the_same_way_as_the_subsidy() {
    let (miner, alice) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let fee = 12_345;
    let spend = funded_spend(&alice, &mut utxos, 1_000_000, fee, false);

    // A coinbase that ignores the fee underpays everyone: invalid.
    let b = block(vec![coinbase(5, Amount::ZERO, miner.lock()), spend.clone()]);
    assert!(connect_block(&b, 5, &mut utxos.clone(), params(), &StakingPayouts::none()).is_err());

    let b = block(vec![
        coinbase(5, Amount::from_units(fee), miner.lock()),
        spend,
    ]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
    let outcome = connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    assert_eq!(outcome.fees.units(), fee);
    let txid = b.txs[0].txid();
    let amount = |vout| {
        utxos
            .get(&OutPoint { txid, vout })
            .unwrap()
            .output
            .amount
            .units()
    };
    // Vector: total 349,612,801 -> 1,748,064 / 1,748,064 / 346,116,673.
    assert_eq!(
        (amount(0), amount(1), amount(2)),
        (1_748_064, 1_748_064, 346_116_673)
    );
}

#[test]
fn spending_rules() {
    let (miner, alice) = (Key::new(1), Key::new(2));
    let connect = |txs: Vec<Tx>, utxos: &MemoryUtxos, height: u64| {
        let mut all = vec![coinbase(height, Amount::ZERO, miner.lock())];
        all.extend(txs);
        connect_block(
            &block(all),
            height,
            &mut utxos.clone(),
            params(),
            &StakingPayouts::none(),
        )
    };
    let tx_err = |r: Result<_, BlockError>| match r {
        Err(BlockError::Tx { source, .. }) => source,
        other => panic!("expected a transaction error, got {other:?}"),
    };

    // Immature mining reward: rejected until 100 blocks have passed.
    let mut utxos = MemoryUtxos::default();
    let spend = funded_spend(&alice, &mut utxos, 5_000, 100, true);
    assert_eq!(
        tx_err(connect(vec![spend.clone()], &utxos, 100)),
        TxError::ImmatureCoinbase(0)
    );
    // (Passes maturity at height 101, then fails only on the fee mismatch.)
    assert_eq!(
        connect(vec![spend], &utxos, 101).unwrap_err(),
        BlockError::BadFinderOutputs
    );

    // Same coin spent twice in one block.
    let mut utxos = MemoryUtxos::default();
    let spend = funded_spend(&alice, &mut utxos, 5_000, 100, false);
    let mut again = spend.clone();
    again.outputs[0].amount = Amount::from_units(4_800);
    alice.sign(
        &mut again,
        0,
        &utxos.get(&spend.inputs[0].prevout).unwrap().output,
    );
    assert_eq!(
        tx_err(connect(vec![spend.clone(), again], &utxos, 5)),
        TxError::MissingInput(0)
    );

    // Coin that does not exist.
    assert_eq!(
        tx_err(connect(vec![spend.clone()], &MemoryUtxos::default(), 5)),
        TxError::MissingInput(0)
    );

    // Signed by the wrong key.
    let mallory = Key::new(3);
    let mut forged = spend.clone();
    let coin = utxos.get(&spend.inputs[0].prevout).unwrap().output;
    mallory.sign(&mut forged, 0, &coin);
    assert_eq!(
        tx_err(connect(vec![forged], &utxos, 5)),
        TxError::WrongCondition(0)
    );

    // Right key revealed, but the signature is someone else's.
    let mut forged = spend.clone();
    mallory.sign(&mut forged, 0, &coin);
    forged.inputs[0].witness.condition = alice.condition();
    assert_eq!(
        tx_err(connect(vec![forged], &utxos, 5)),
        TxError::BadSignature(0)
    );

    // Outputs worth more than inputs.
    let mut greedy = spend.clone();
    greedy.outputs[0].amount = Amount::from_units(5_001);
    alice.sign(&mut greedy, 0, &coin);
    assert_eq!(tx_err(connect(vec![greedy], &utxos, 5)), TxError::Overspend);

    // Locked until a later height.
    let mut locked = spend;
    locked.lock_time = 6;
    alice.sign(&mut locked, 0, &coin);
    assert_eq!(tx_err(connect(vec![locked], &utxos, 5)), TxError::NotFinal);
}

#[test]
fn check_block_rejects_structural_problems() {
    let miner = Key::new(1);
    let cb = coinbase(5, Amount::ZERO, miner.lock());

    let mut b = block(vec![cb.clone()]);
    b.header.merkle_root = Hash256::ZERO;
    assert_eq!(
        check_block(&b, &Hash256::ZERO),
        Err(BlockError::BadMerkleRoot)
    );

    let b = block(vec![]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Err(BlockError::Empty));

    // Two coinbases.
    let b = block(vec![cb.clone(), cb.clone()]);
    assert!(matches!(
        check_block(&b, &Hash256::ZERO),
        Err(BlockError::Tx {
            index: 1,
            source: TxError::UnexpectedCoinbase,
            ..
        })
    ));

    // First transaction is not a coinbase.
    let mut utxos = MemoryUtxos::default();
    let spend = funded_spend(&Key::new(2), &mut utxos, 5_000, 100, false);
    let b = block(vec![spend]);
    assert_eq!(
        check_block(&b, &Hash256::ZERO),
        Err(BlockError::MissingCoinbase)
    );
}

#[test]
fn header_context_rules() {
    let p = params();
    let parent = Hash256::sha256(b"parent");
    let recent: Vec<HeaderInfo> = (0..11)
        .map(|i| HeaderInfo {
            time: 1_000 + i * 60,
            bits: p.pow_limit_bits,
            algo: 0,
        })
        .collect();
    let now = 2_000;
    let header = |time: u64, bits: u32, prev: Hash256| {
        let mut h = BlockHeader {
            // The format due at height 12 (ADR 0114: 5 on regtest).
            version: p.header_format_at(12),
            prev_hash: prev,
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo: 0,
            extra: Hash256::ZERO,
            time,
            bits,
            nonce: 0,
        };
        // Ignore failure: some cases use deliberately invalid bits.
        let _ = mine(&mut h, p);
        h
    };
    let ancestry = keystead_consensus::multi::Ancestry {
        height: 12,
        ..Default::default()
    };
    let check = |h: &BlockHeader| {
        let context = keystead_consensus::validate::HeaderContext {
            recent: &recent,
            ancestry: &ancestry,
            native_seed: Hash256::ZERO,
        };
        let mut engines = keystead_consensus::multi::PowCache::default();
        check_header_contextual(
            h,
            &keystead_consensus::block::PowProof::Native,
            &parent,
            &context,
            &mut engines,
            now,
            p,
        )
        .map(|_| ())
    };

    assert_eq!(check(&header(1_700, p.pow_limit_bits, parent)), Ok(()));
    assert_eq!(
        check(&header(1_700, p.pow_limit_bits, Hash256::ZERO)),
        Err(BlockError::WrongParent)
    );
    // ADR 0114: only the format due at the height; format 4 is refused once
    // format 5 applies, so no block is ever named by the wrong id rule.
    let mut old = header(1_700, p.pow_limit_bits, parent);
    old.version = BLOCK_VERSION;
    let _ = mine(&mut old, p);
    assert_eq!(check(&old), Err(BlockError::BadVersion(BLOCK_VERSION)));
    // Median of the 11 ancestors is 1,300: must be strictly later.
    assert_eq!(
        check(&header(1_300, p.pow_limit_bits, parent)),
        Err(BlockError::TimeTooOld)
    );
    assert_eq!(check(&header(1_301, p.pow_limit_bits, parent)), Ok(()));
    // At most max_future_secs ahead of the local clock.
    assert_eq!(
        check(&header(now + p.max_future_secs, p.pow_limit_bits, parent)),
        Ok(())
    );
    assert_eq!(
        check(&header(
            now + p.max_future_secs + 1,
            p.pow_limit_bits,
            parent
        )),
        Err(BlockError::TimeTooNew)
    );
    // Claiming a different difficulty than the chain requires.
    assert!(matches!(
        check(&header(1_700, 0x1f00ffff, parent)),
        Err(BlockError::WrongBits { .. })
    ));
    let mut bad_version = header(1_700, p.pow_limit_bits, parent);
    // The pre-filter header format (version 1) is no longer accepted.
    bad_version.version = 2;
    assert_eq!(check(&bad_version), Err(BlockError::BadVersion(2)));
    // Four algorithms (multi-algo §1): a fifth is refused. `extra` is
    // RandomX's seed or KawPow's mix; SHA-256d and Scrypt have none.
    let mut bad_algo = header(1_700, p.pow_limit_bits, parent);
    bad_algo.algo = 4;
    assert_eq!(check(&bad_algo), Err(BlockError::BadAlgo(4)));
    let mut bad_extra = header(1_700, p.pow_limit_bits, parent);
    bad_extra.extra.0[31] = 1;
    assert_eq!(check(&bad_extra), Err(BlockError::BadExtraField));
    let mut scrypt_extra = header(1_700, p.pow_limit_bits, parent);
    scrypt_extra.algo = 1;
    scrypt_extra.extra.0[0] = 1;
    assert_eq!(check(&scrypt_extra), Err(BlockError::BadExtraField));
    // Any value in the reserved field (ADR 0081): the header passes every
    // field rule and gets as far as its (unmined) proof of work. Regtest's
    // target is easy enough that some values meet it by chance, so the
    // test takes the first value whose header doesn't: it must fail on the
    // work, after every field rule.
    let mut any_reserved = header(1_700, p.pow_limit_bits, parent);
    let missed = (1..=u8::MAX).find(|v| {
        any_reserved.reserved.0[0] = *v;
        check(&any_reserved) != Ok(())
    });
    assert!(missed.is_some(), "every reserved value met the target");
    assert_eq!(check(&any_reserved), Err(BlockError::InsufficientWork));
}

#[test]
fn disconnect_restores_the_exact_previous_state() {
    let (miner, alice) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let first = funded_spend(&alice, &mut utxos, 50_000, 500, false);

    // A second transaction spends the first one's output inside the same block.
    let bob = Key::new(9);
    let mid = first.outputs[0];
    let mut second = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: OutPoint {
                txid: first.txid(),
                vout: 0,
            },
            witness: Witness {
                condition: bob.condition(),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: Amount::from_units(49_000),
            lock: alice.lock(),
            kind: OutputKind::Pay,
        }],
        lock_time: 0,
        extensions: Vec::new(),
    };
    bob.sign(&mut second, 0, &mid);

    let before = utxos.clone();
    let b = block(vec![
        coinbase(5, Amount::from_units(1_000), miner.lock()),
        first,
        second,
    ]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
    let outcome = connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    assert_eq!(outcome.spent.len(), 2);
    assert_ne!(utxos, before);

    disconnect_block(&b, &outcome.spent, &mut utxos);
    assert_eq!(utxos, before);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// For any fee, only the exact 99 / 0.5 / 0.5 coinbase is accepted, and
    /// moving a single unit between any two recipients is rejected.
    #[test]
    fn only_the_exact_split_is_valid(fee in 0u64..=10_000_000_000, from in 0usize..3, to in 0usize..3) {
        let (miner, alice) = (Key::new(1), Key::new(2));
        let mut utxos = MemoryUtxos::default();
        let spend = funded_spend(&alice, &mut utxos, 20_000_000_000, fee, false);
        let cb = coinbase(7, Amount::from_units(fee), miner.lock());

        let b = block(vec![cb.clone(), spend.clone()]);
        prop_assert!(connect_block(&b, 7, &mut utxos.clone(), params(), &StakingPayouts::none()).is_ok());

        if from != to && !cb.outputs[from].amount.is_zero() {
            let one = Amount::from_units(1);
            let mut skewed = cb;
            skewed.outputs[from].amount = skewed.outputs[from].amount.checked_sub(one).unwrap();
            skewed.outputs[to].amount = skewed.outputs[to].amount.checked_add(one).unwrap();
            let b = block(vec![skewed, spend]);
            prop_assert!(connect_block(&b, 7, &mut utxos.clone(), params(), &StakingPayouts::none()).is_err());
        }
    }
}

#[test]
fn high_s_signatures_are_rejected() {
    use primitive_types::U256;

    let alice = Key::new(2);
    let mut utxos = MemoryUtxos::default();
    let mut tx = funded_spend(&alice, &mut utxos, 5_000, 100, false);
    assert!(check_tx_inputs(&tx, &utxos, 5, params()).is_ok());

    // (r, n - s) is the same signature mathematically. Accepting it would
    // let anyone alter a transaction's wtxid without the key.
    let order =
        hex::decode("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141").unwrap();
    let sig = &mut tx.inputs[0].witness.sigs[0].sig;
    let s = U256::from_big_endian(&sig[32..]);
    (U256::from_big_endian(&order) - s).to_big_endian(&mut sig[32..]);
    assert_eq!(
        check_tx_inputs(&tx, &utxos, 5, params()),
        Err(TxError::BadSignature(0))
    );
}

#[test]
fn header_commits_to_the_block_filter() {
    let (miner, alice) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let spend = funded_spend(&alice, &mut utxos, 50_000, 500, false);
    let spent_coin = spend.inputs[0].prevout;
    let good = block(vec![
        coinbase(5, Amount::from_units(500), miner.lock()),
        spend,
    ]);
    let parent_root = Hash256::ZERO;
    assert_eq!(check_block(&good, &parent_root), Ok(()));

    // The filter finds what the block pays and what it spends.
    let filter = BlockFilter::for_block(&good);
    let key = good.header.prev_hash;
    assert!(filter.matches_lock(&key, &miner.lock()));
    assert!(filter.matches_lock(&key, &params().dev_fund_lock));
    assert!(filter.matches_lock(&key, &params().lp_lock));
    assert!(filter.matches_lock(&key, &Key::new(9).lock()));
    assert!(filter.matches_outpoint(&key, &spent_coin));
    assert!(!filter.matches_lock(&key, &Key::new(77).lock()));

    // A header claiming any other filter is invalid.
    let mut wrong = good.clone();
    wrong.header.filter_root = Hash256::sha256(b"some other filter");
    assert_eq!(
        check_block(&wrong, &parent_root),
        Err(BlockError::BadFilterRoot)
    );
    // The commitment is chained: the same block under a different parent
    // filter history does not verify.
    assert_eq!(
        check_block(&good, &Hash256::sha256(b"other history")),
        Err(BlockError::BadFilterRoot)
    );
    // Hiding an output from the filter changes the commitment.
    let mut hidden = good.clone();
    hidden.txs[1].outputs[0].lock = Key::new(55).lock();
    hidden.header.merkle_root = hidden.compute_merkle_root();
    assert_eq!(
        check_block(&hidden, &parent_root),
        Err(BlockError::BadFilterRoot)
    );
}

/// ADR 0081: the reserved header field takes any value until a soft fork
/// defines it (a future UTXO-set commitment), so defining it later only
/// adds a rule.
#[test]
fn the_reserved_header_field_takes_any_value() {
    let mut b = block(vec![coinbase(5, Amount::ZERO, Key::new(1).lock())]);
    b.header.reserved = Hash256::sha256(b"not yet defined");
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
}

// ---------------------------------------------------------------- staking

const KSTD: u64 = 100_000_000;

/// Puts a coin of the given kind, owned by `key`, into `utxos`.
fn add_coin(
    utxos: &mut MemoryUtxos,
    key: &Key,
    units: u64,
    kind: OutputKind,
    height: u64,
) -> (OutPoint, TxOut) {
    let output = TxOut {
        amount: Amount::from_units(units),
        lock: key.lock(),
        kind,
    };
    let outpoint = OutPoint {
        txid: Hash256::sha256(&[units.to_le_bytes(), height.to_le_bytes()].concat()),
        vout: 0,
    };
    utxos.add(
        outpoint,
        UtxoEntry {
            output,
            height,
            coinbase: false,
        },
    );
    (outpoint, output)
}

/// A transaction spending `coins` (all owned by `key`) into `outputs`.
fn spend_to(key: &Key, coins: &[(OutPoint, TxOut)], outputs: Vec<TxOut>) -> Tx {
    let mut tx = Tx {
        version: 2,
        inputs: coins
            .iter()
            .map(|(prevout, _)| TxIn {
                prevout: *prevout,
                witness: Witness {
                    condition: key.condition(),
                    sigs: vec![],
                    path: keystead_consensus::SpendPath::Direct,
                },
            })
            .collect(),
        outputs,
        lock_time: 0,
        extensions: Vec::new(),
    };
    for (index, (_, spent)) in coins.iter().enumerate() {
        key.sign(&mut tx, index, spent);
    }
    tx
}

/// A Stake kind; [`out`] gives it its finality key and deposit signature,
/// which bind the output's owner and amount.
fn stake_kind(voter: &Key, rewards_to: &Key) -> OutputKind {
    OutputKind::Stake {
        vote_key: PublicKey::from_secret_key(SECP256K1, &voter.0).serialize(),
        reward_lock: rewards_to.lock(),
        ffg_key: [0; 48],
        deposit_sig: [0; 96],
    }
}

fn out(units: u64, key: &Key, kind: OutputKind) -> TxOut {
    let amount = Amount::from_units(units);
    let kind = match kind {
        // A valid finality key and deposit signature for this output.
        OutputKind::Stake {
            vote_key,
            reward_lock,
            ..
        } => keystead_consensus::bls::sign::stake_kind(
            params(),
            9,
            &key.lock(),
            vote_key,
            reward_lock,
            amount,
        ),
        other => other,
    };
    TxOut {
        amount,
        lock: key.lock(),
        kind,
    }
}

fn inputs_result(tx: &Tx, utxos: &MemoryUtxos, height: u64) -> Result<Amount, TxError> {
    check_tx(tx)?;
    check_tx_inputs(tx, utxos, height, params())
}

#[test]
fn coins_can_be_staked_with_a_separate_voting_key() {
    let (owner, voter) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let stake = stake_kind(&voter, &owner);
    let tx = spend_to(
        &owner,
        &[coin],
        vec![
            out(15 * KSTD, &owner, stake),
            out(5 * KSTD - 1_000, &owner, OutputKind::Pay),
        ],
    );
    assert_eq!(inputs_result(&tx, &utxos, 5), Ok(Amount::from_units(1_000)));

    // In a block, the stake lands in the UTXO set as a stake.
    let b = block(vec![
        coinbase(5, Amount::from_units(1_000), owner.lock()),
        tx.clone(),
    ]);
    connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    let entry = utxos
        .get(&OutPoint {
            txid: tx.txid(),
            vout: 0,
        })
        .unwrap();
    let found = keystead_consensus::stake::Stake::from_utxo(
        OutPoint {
            txid: tx.txid(),
            vout: 0,
        },
        &entry,
    )
    .expect("a stake");
    assert_eq!(found.amount.units(), 15 * KSTD);
    assert_eq!(found.height, 5);
    assert_eq!(found.reward_lock, owner.lock());
    assert!(!found.is_eligible(24, params()));
    assert!(found.is_eligible(25, params()));
    // The change output is an ordinary coin, not a stake.
    let change = utxos
        .get(&OutPoint {
            txid: tx.txid(),
            vout: 1,
        })
        .unwrap();
    assert!(keystead_consensus::stake::Stake::from_utxo(
        OutPoint {
            txid: tx.txid(),
            vout: 1
        },
        &change
    )
    .is_none());
}

#[test]
fn stakes_below_the_minimum_or_with_a_junk_voting_key_are_refused() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);

    let small = spend_to(
        &owner,
        &[coin],
        vec![out(10 * KSTD - 1, &owner, stake_kind(&owner, &owner))],
    );
    assert_eq!(
        inputs_result(&small, &utxos, 5),
        Err(TxError::StakeTooSmall)
    );
    let exact = spend_to(
        &owner,
        &[coin],
        vec![out(10 * KSTD, &owner, stake_kind(&owner, &owner))],
    );
    assert!(inputs_result(&exact, &utxos, 5).is_ok());

    let junk = OutputKind::Stake {
        vote_key: [4u8; 33],
        reward_lock: owner.lock(),
        ffg_key: [0; 48],
        deposit_sig: [0; 96],
    };
    let bad_key = spend_to(&owner, &[coin], vec![out(15 * KSTD, &owner, junk)]);
    assert_eq!(inputs_result(&bad_key, &utxos, 5), Err(TxError::BadVoteKey));
}

#[test]
fn staked_coins_can_only_leave_through_the_unlock_delay() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let stake = add_coin(&mut utxos, &owner, 15 * KSTD, stake_kind(&owner, &owner), 5);
    let plain = add_coin(&mut utxos, &owner, 3 * KSTD, OutputKind::Pay, 5);

    // Straight to an ordinary coin: no.
    let direct = spend_to(
        &owner,
        &[stake],
        vec![out(15 * KSTD - 500, &owner, OutputKind::Pay)],
    );
    assert_eq!(inputs_result(&direct, &utxos, 30), Err(TxError::BadUnstake));
    // Partly ordinary: no.
    let partly = spend_to(
        &owner,
        &[stake],
        vec![
            out(10 * KSTD, &owner, OutputKind::Unbonding),
            out(5 * KSTD - 500, &owner, OutputKind::Pay),
        ],
    );
    assert_eq!(inputs_result(&partly, &utxos, 30), Err(TxError::BadUnstake));
    // Mixed with an ordinary coin (which would dodge the delay for it): no.
    let mixed = spend_to(
        &owner,
        &[stake, plain],
        vec![out(18 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    assert_eq!(inputs_result(&mixed, &utxos, 30), Err(TxError::BadUnstake));
    // Restaking directly is also "not unlocking".
    let restake = spend_to(
        &owner,
        &[stake],
        vec![out(15 * KSTD - 500, &owner, stake_kind(&owner, &owner))],
    );
    assert_eq!(
        inputs_result(&restake, &utxos, 30),
        Err(TxError::BadUnstake)
    );
    // Nobody else can unstake it.
    let thief = spend_to(
        &Key::new(9),
        &[stake],
        vec![out(15 * KSTD - 500, &Key::new(9), OutputKind::Unbonding)],
    );
    assert_eq!(
        inputs_result(&thief, &utxos, 30),
        Err(TxError::WrongCondition(0))
    );

    // Into unlocking outputs: yes, at any time, even before the stake aged.
    let unstake = spend_to(
        &owner,
        &[stake],
        vec![out(15 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    assert_eq!(
        inputs_result(&unstake, &utxos, 6),
        Ok(Amount::from_units(500))
    );

    // An ordinary coin cannot be turned into an "unlocking" one.
    let fake = spend_to(
        &owner,
        &[plain],
        vec![out(3 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    assert_eq!(
        inputs_result(&fake, &utxos, 30),
        Err(TxError::UnexpectedUnbonding)
    );
}

#[test]
fn unlocking_coins_wait_out_the_delay() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let unlocking = add_coin(&mut utxos, &owner, 15 * KSTD, OutputKind::Unbonding, 100);
    let spend = spend_to(
        &owner,
        &[unlocking],
        vec![out(15 * KSTD - 500, &Key::new(2), OutputKind::Pay)],
    );
    let delay = params().unbonding_delay;
    assert_eq!(
        inputs_result(&spend, &utxos, 100 + delay - 1),
        Err(TxError::StillUnbonding(0))
    );
    assert_eq!(
        inputs_result(&spend, &utxos, 100 + delay),
        Ok(Amount::from_units(500))
    );
}

#[test]
fn new_coins_cannot_be_minted_straight_into_a_stake() {
    let miner = Key::new(1);
    let mut cb = coinbase(5, Amount::ZERO, miner.lock());
    cb.outputs[2].kind = stake_kind(&miner, &miner);
    let b = block(vec![cb]);
    assert_eq!(
        connect_block(
            &b,
            5,
            &mut MemoryUtxos::default(),
            params(),
            &StakingPayouts::none()
        )
        .unwrap_err(),
        BlockError::BadCoinbaseOutputKind
    );
    let mut cb = coinbase(5, Amount::ZERO, miner.lock());
    cb.outputs[0].kind = OutputKind::Unbonding;
    let b = block(vec![cb]);
    assert_eq!(
        connect_block(
            &b,
            5,
            &mut MemoryUtxos::default(),
            params(),
            &StakingPayouts::none()
        )
        .unwrap_err(),
        BlockError::BadCoinbaseOutputKind
    );
}

#[test]
fn output_kinds_survive_encoding_and_change_the_txid() {
    use keystead_common::{Decode, Encode};
    let owner = Key::new(1);
    for kind in [
        OutputKind::Pay,
        OutputKind::Unbonding,
        stake_kind(&Key::new(2), &owner),
    ] {
        let output = out(12 * KSTD, &owner, kind);
        assert_eq!(TxOut::from_bytes(&output.to_bytes()), Ok(output));
    }
    // Unknown kind byte.
    let mut bytes = out(1, &owner, OutputKind::Pay).to_bytes();
    *bytes.last_mut().unwrap() = 9;
    assert!(TxOut::from_bytes(&bytes).is_err());
    // The kind is part of what a signature commits to.
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let a = spend_to(
        &owner,
        &[coin],
        vec![out(15 * KSTD, &owner, OutputKind::Pay)],
    );
    let b = spend_to(
        &owner,
        &[coin],
        vec![out(15 * KSTD, &owner, stake_kind(&owner, &owner))],
    );
    assert_ne!(a.txid(), b.txid());
}

#[test]
fn stake_cannot_be_drained_out_through_the_fee() {
    // A miner who stakes could otherwise "unstake" nearly everything as a
    // fee and collect it as a mining reward, skipping the unlock delay.
    use keystead_common::Encode;
    use keystead_consensus::stake::MAX_UNSTAKE_FEE_PER_BYTE;

    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let stake = add_coin(
        &mut utxos,
        &owner,
        1_000 * KSTD,
        stake_kind(&owner, &owner),
        5,
    );
    let unstake_with_fee = |fee: u64| {
        spend_to(
            &owner,
            &[stake],
            vec![out(1_000 * KSTD - fee, &owner, OutputKind::Unbonding)],
        )
    };
    // Size does not depend on the amounts, so the cap is the same for all.
    let cap = unstake_with_fee(1).to_bytes().len() as u64 * MAX_UNSTAKE_FEE_PER_BYTE;

    assert_eq!(
        inputs_result(&unstake_with_fee(400), &utxos, 30),
        Ok(Amount::from_units(400))
    );
    assert_eq!(
        inputs_result(&unstake_with_fee(cap), &utxos, 30),
        Ok(Amount::from_units(cap))
    );
    assert_eq!(
        inputs_result(&unstake_with_fee(cap + 1), &utxos, 30),
        Err(TxError::UnstakeFeeTooHigh)
    );
    // The reviewer's exact shape: one base unit unlocking, the rest as fee.
    assert_eq!(
        inputs_result(&unstake_with_fee(1_000 * KSTD - 1), &utxos, 30),
        Err(TxError::UnstakeFeeTooHigh)
    );
    // At the cap, less than a fifty-thousandth of a coin can leak.
    assert!(cap < KSTD / 400);

    // Pentest F-31: padding (here 300 small unbonding outputs, ~12 KB)
    // raises the per-byte cap, but never past the per-input one.
    use keystead_consensus::stake::{max_unstake_fee, MAX_UNSTAKE_FEE_PER_INPUT};
    let padded_with_fee = |fee: u64| {
        let mut outputs = vec![out(KSTD, &owner, OutputKind::Unbonding); 299];
        outputs.push(out(
            1_000 * KSTD - 299 * KSTD - fee,
            &owner,
            OutputKind::Unbonding,
        ));
        spend_to(&owner, &[stake], outputs)
    };
    let len = padded_with_fee(1).to_bytes().len() as u64;
    assert!(len * MAX_UNSTAKE_FEE_PER_BYTE > 10 * MAX_UNSTAKE_FEE_PER_INPUT);
    assert_eq!(max_unstake_fee(len, 1), MAX_UNSTAKE_FEE_PER_INPUT);
    assert_eq!(
        inputs_result(&padded_with_fee(MAX_UNSTAKE_FEE_PER_INPUT), &utxos, 30),
        Ok(Amount::from_units(MAX_UNSTAKE_FEE_PER_INPUT))
    );
    assert_eq!(
        inputs_result(&padded_with_fee(MAX_UNSTAKE_FEE_PER_INPUT + 1), &utxos, 30),
        Err(TxError::UnstakeFeeTooHigh)
    );

    // An ordinary payment may still pay any fee it likes.
    let plain = add_coin(&mut utxos, &owner, 50 * KSTD, OutputKind::Pay, 5);
    let generous = spend_to(&owner, &[plain], vec![out(KSTD, &owner, OutputKind::Pay)]);
    assert_eq!(
        inputs_result(&generous, &utxos, 30),
        Ok(Amount::from_units(49 * KSTD))
    );
}

/// Spec §4.1: the stake-change leaf lists every outpoint a block spends as
/// a stake (the inputs of a transaction with an Unbonding output) and every
/// Stake output it creates, each sorted by outpoint; it changes the merkle
/// root, so a block can't misstate it.
#[test]
fn a_blocks_stake_changes_are_committed() {
    use keystead_consensus::block::{stake_change_leaf, StakeChanges};
    let (owner, voter) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let stake_a = add_coin(
        &mut utxos,
        &owner,
        20 * KSTD,
        stake_kind(&voter, &owner),
        10,
    );
    let stake_b = add_coin(
        &mut utxos,
        &owner,
        30 * KSTD,
        stake_kind(&voter, &owner),
        11,
    );
    let coin = add_coin(&mut utxos, &owner, 40 * KSTD, OutputKind::Pay, 12);

    // Unstakes both stakes; stakes a coin into two new stakes and a payment.
    let unstake = spend_to(
        &owner,
        &[stake_b, stake_a],
        vec![out(50 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    let stake = spend_to(
        &owner,
        &[coin],
        vec![
            out(15 * KSTD, &owner, stake_kind(&voter, &owner)),
            out(5 * KSTD, &owner, OutputKind::Pay),
            out(20 * KSTD - 500, &owner, stake_kind(&voter, &owner)),
        ],
    );
    let cb = coinbase(5, Amount::from_units(1_000), Key::new(3).lock());
    let b = block(vec![cb.clone(), unstake.clone(), stake.clone()]);
    let mut spent = vec![stake_a.0, stake_b.0];
    spent.sort();
    let mut created = vec![
        OutPoint {
            txid: stake.txid(),
            vout: 2,
        },
        OutPoint {
            txid: stake.txid(),
            vout: 0,
        },
    ];
    created.sort();
    assert_eq!(
        b.stake_changes(),
        StakeChanges {
            spent,
            created,
            records: Vec::new()
        }
    );

    // A stake created and unstaked in the same block is in both lists.
    let fresh = (
        OutPoint {
            txid: stake.txid(),
            vout: 0,
        },
        stake.outputs[0],
    );
    let undo = spend_to(
        &owner,
        &[fresh],
        vec![out(15 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    let both = block(vec![cb.clone(), stake.clone(), undo]);
    let changes = both.stake_changes();
    assert_eq!(changes.spent, vec![fresh.0]);
    assert!(changes.created.contains(&fresh.0));
    assert_eq!(changes.created.len(), 2);

    // A payment that isn't an unstake lists nothing, though it spends.
    let pay = spend_to(
        &owner,
        &[coin],
        vec![out(40 * KSTD - 500, &voter, OutputKind::Pay)],
    );
    let plain = block(vec![cb.clone(), pay]);
    assert_eq!(plain.stake_changes(), StakeChanges::default());

    // Leaving the stake changes out of the root is a wrong merkle root.
    let mut lying = b.clone();
    let leaves: Vec<Hash256> = lying.txs.iter().map(Tx::wtxid).collect();
    let finality = [
        keystead_consensus::ffg::attestations_leaf(&[]),
        keystead_consensus::ffg::evidence_leaf(&[]),
    ];
    let mut without = leaves.clone();
    without.extend(finality);
    without.push(keystead_consensus::block::votes_leaf(&[]));
    lying.header.merkle_root = keystead_consensus::merkle_root(&without);
    assert_eq!(
        check_block(&lying, &Hash256::ZERO),
        Err(BlockError::BadMerkleRoot)
    );
    // The leaf is the one after the transactions.
    let mut with = leaves;
    with.push(stake_change_leaf(&b.stake_changes()));
    with.extend(finality);
    with.push(keystead_consensus::block::votes_leaf(&[]));
    assert_eq!(
        b.compute_merkle_root(),
        keystead_consensus::merkle_root(&with)
    );
}

#[test]
fn staking_survives_a_block_round_trip() {
    let (miner, owner) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 40 * KSTD, OutputKind::Pay, 1);
    let old_stake = add_coin(&mut utxos, &owner, 15 * KSTD, stake_kind(&owner, &owner), 1);
    let before = utxos.clone();

    // One block: a new stake is made, that same new stake is unstaked
    // again, and an older stake is unstaked to two different owners.
    let stake_tx = spend_to(
        &owner,
        &[coin],
        vec![
            out(25 * KSTD, &owner, stake_kind(&owner, &owner)),
            out(15 * KSTD - 1_000, &owner, OutputKind::Pay),
        ],
    );
    let fresh = (
        OutPoint {
            txid: stake_tx.txid(),
            vout: 0,
        },
        stake_tx.outputs[0],
    );
    let unstake_fresh = spend_to(
        &owner,
        &[fresh],
        vec![out(25 * KSTD - 500, &owner, OutputKind::Unbonding)],
    );
    let unstake_old = spend_to(
        &owner,
        &[old_stake],
        vec![
            out(10 * KSTD, &owner, OutputKind::Unbonding),
            out(5 * KSTD - 500, &Key::new(7), OutputKind::Unbonding),
        ],
    );
    let b = block(vec![
        coinbase(5, Amount::from_units(2_000), miner.lock()),
        stake_tx.clone(),
        unstake_fresh.clone(),
        unstake_old.clone(),
    ]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
    let outcome = connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    assert_eq!(outcome.fees.units(), 2_000);

    // No stake is left; three unlocking coins exist, created at height 5.
    let kinds: Vec<OutputKind> = utxos.0.values().map(|e| e.output.kind).collect();
    assert!(!kinds.iter().any(|k| matches!(k, OutputKind::Stake { .. })));
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == OutputKind::Unbonding)
            .count(),
        3
    );
    let unlocking = utxos
        .get(&OutPoint {
            txid: unstake_old.txid(),
            vout: 1,
        })
        .unwrap();
    assert_eq!(
        (unlocking.height, unlocking.output.lock),
        (5, Key::new(7).lock())
    );
    // Created at 5; regtest's unbonding delay is 31.
    assert!(!unlocking.spendable_at(35, params()));
    assert!(unlocking.spendable_at(36, params()));

    // Undoing the block restores the earlier stake exactly, kind included.
    disconnect_block(&b, &outcome.spent, &mut utxos);
    assert_eq!(utxos, before);
    assert!(utxos.get(&old_stake.0).unwrap().output.is_stake());
    assert!(!utxos
        .get(&old_stake.0)
        .unwrap()
        .spendable_at(1_000_000, params()));
}

#[test]
fn matured_unlocking_coins_mix_freely_with_ordinary_ones() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let unlocked = add_coin(&mut utxos, &owner, 15 * KSTD, OutputKind::Unbonding, 10);
    let plain = add_coin(&mut utxos, &owner, 3 * KSTD, OutputKind::Pay, 10);
    let tx = spend_to(
        &owner,
        &[unlocked, plain],
        vec![
            out(12 * KSTD, &Key::new(2), OutputKind::Pay),
            out(6 * KSTD - 700, &owner, stake_kind(&owner, &owner)),
        ],
    );
    // Too early for the unlocking coin (created at 10; regtest's unbonding
    // delay is 31), whatever it is mixed with.
    assert_eq!(
        inputs_result(&tx, &utxos, 40),
        Err(TxError::StillUnbonding(0))
    );
    // The restake output is under the minimum.
    assert_eq!(inputs_result(&tx, &utxos, 41), Err(TxError::StakeTooSmall));
    let tx = spend_to(
        &owner,
        &[unlocked, plain],
        vec![out(18 * KSTD - 700, &owner, stake_kind(&owner, &owner))],
    );
    assert_eq!(inputs_result(&tx, &utxos, 41), Ok(Amount::from_units(700)));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the amounts, an unstake is accepted exactly when all of the
    /// stake's value except a capped fee goes into unlocking outputs.
    #[test]
    fn unstake_fee_cap_holds_for_any_split(
        stake_kstd in 10u64..5_000,
        fee in 0u64..2_000_000,
        split in 1u64..100,
        inputs in 1u64..4,
    ) {
        use keystead_common::Encode;
        use keystead_consensus::stake::max_unstake_fee;

        let owner = Key::new(1);
        let mut utxos = MemoryUtxos::default();
        // `inputs` stakes of `stake_kstd` each (the per-input cap scales).
        let stakes: Vec<_> = (0..inputs)
            .map(|i| {
                add_coin(&mut utxos, &owner, stake_kstd * KSTD + i, stake_kind(&owner, &owner), 5)
            })
            .collect();
        let held = inputs * stake_kstd * KSTD + (0..inputs).sum::<u64>();
        let rest = held - fee;
        let first = rest * split / 100;
        let tx = spend_to(
            &owner,
            &stakes,
            vec![
                out(first.max(1), &owner, OutputKind::Unbonding),
                out((rest - first.max(1)).max(1), &Key::new(3), OutputKind::Unbonding),
            ],
        );
        let outputs: u64 = tx.outputs.iter().map(|o| o.amount.units()).sum();
        let actual_fee = held - outputs;
        let cap = max_unstake_fee(tx.to_bytes().len() as u64, inputs);
        let result = inputs_result(&tx, &utxos, 30);
        if actual_fee <= cap {
            prop_assert_eq!(result.clone(), Ok(Amount::from_units(actual_fee)));
        } else {
            prop_assert_eq!(result.clone(), Err(TxError::UnstakeFeeTooHigh));
        }
        // Never more than the cap leaves the stake as fee.
        if let Ok(paid) = result {
            prop_assert!(paid.units() <= cap);
        }
    }
}

/// Payouts for three carried votes from a pool of `pool` units. The PoW
/// subsidy is left whole (`pow_share: None`) so these tests isolate the
/// reward layout; the scaling has its own test.
fn three_voters(pool: u64) -> StakingPayouts {
    StakingPayouts {
        per_vote: vote_pay(Amount::from_units(pool)),
        paid: vec![
            PaidVote::to(Key::new(2).lock()),
            PaidVote::to(Key::new(3).lock()),
            PaidVote::to(Key::new(4).lock()),
        ],
        pow_share: None,
    }
}

#[test]
fn the_miner_issues_only_its_votes_share_of_the_pow_subsidy() {
    use keystead_consensus::reward::VoteShare;
    use keystead_consensus::subsidy::{coinbase_split, subsidy_parts};
    use keystead_consensus::tx::TX_VERSION;

    let miner = Key::new(1);
    let parts = subsidy_parts(5, params());
    // Three of five possible votes, and nothing to pay the voters (so the
    // layout is just the funds and the finder).
    let staking = StakingPayouts {
        pow_share: Some(VoteShare {
            carried: 3,
            possible: 5,
        }),
        ..StakingPayouts::none()
    };
    let issued = Amount::from_units(parts.pow.units() * 3 / 5);
    assert_eq!(staking.pow_issued(parts.pow), issued);
    let split = coinbase_split(issued);
    let cb = Tx {
        version: TX_VERSION,
        inputs: vec![],
        outputs: vec![
            TxOut::pay(split.dev_fund, params().dev_fund_lock),
            TxOut::pay(split.liquidity_pool, params().lp_lock),
            TxOut::pay(split.finder, miner.lock()),
        ],
        lock_time: 5,
        extensions: Vec::new(),
    };
    let try_block = |cb: Tx, staking: &StakingPayouts| {
        connect_block(
            &block(vec![cb]),
            5,
            &mut MemoryUtxos::default(),
            params(),
            staking,
        )
    };
    let outcome = try_block(cb.clone(), &staking).unwrap();
    assert_eq!(outcome.minted, issued);
    // The unearned PoW share and the unpaid staking budget both go to the
    // reserve, so the block still accounts for exactly its subsidy.
    let unissued = parts.pow.units() - issued.units();
    assert_eq!(outcome.reserved.units(), parts.staking.units() + unissued);
    assert_eq!(
        outcome.minted.units() + outcome.reserved.units(),
        parts.pow.units() + parts.staking.units()
    );
    // Claiming the full subsidy on a voted parent is invalid.
    assert!(try_block(coinbase(5, Amount::ZERO, miner.lock()), &staking).is_err());
    // All five votes earn all of it.
    let full = StakingPayouts {
        pow_share: Some(VoteShare {
            carried: 5,
            possible: 5,
        }),
        ..StakingPayouts::none()
    };
    assert_eq!(full.pow_issued(parts.pow), parts.pow);
    assert!(try_block(coinbase(5, Amount::ZERO, miner.lock()), &full).is_ok());
}

/// `coinbase` plus the funds' cut and the staking outputs, in order.
fn coinbase_paying(height: u64, finder: LockHash, staking: &StakingPayouts) -> Tx {
    let mut cb = coinbase(height, Amount::ZERO, finder);
    let cut = staking.fund_fee_total().unwrap();
    cb.outputs[0].amount = cb.outputs[0].amount.checked_add(cut).unwrap();
    cb.outputs[1].amount = cb.outputs[1].amount.checked_add(cut).unwrap();
    let finder_out = cb.outputs.pop().unwrap();
    for (lock, amount) in staking.outputs() {
        cb.outputs.push(TxOut {
            amount,
            lock,
            kind: OutputKind::Pay,
        });
    }
    cb.outputs.push(finder_out);
    cb
}

/// A delegated vote (`docs/spec/delegation.md` §4): the stake's output less
/// the commission, then the node's; the funds' cut unchanged.
#[test]
fn coinbase_pays_a_delegated_votes_commission_after_the_funds_cut() {
    let miner = Key::new(1);
    let node = Key::new(9);
    let mut staking = three_voters(1_000_000);
    staking.paid[1] = PaidVote {
        reward_lock: Key::new(3).lock(),
        commission: 1_000,
        node_reward_lock: node.lock(),
    };
    let good = coinbase_paying(5, miner.lock(), &staking);
    // Funds, stake 2, stake 3 less 10%, node, stake 4, finder.
    assert_eq!(good.outputs.len(), 7);
    assert_eq!(good.outputs[3].amount.units(), 178_200);
    assert_eq!(
        (good.outputs[4].lock, good.outputs[4].amount.units()),
        (node.lock(), 19_800)
    );
    assert_eq!(good.outputs[0].amount.units(), 1_748_002 + 3_000);
    let try_block = |cb: Tx| {
        connect_block(
            &block(vec![cb]),
            5,
            &mut MemoryUtxos::default(),
            params(),
            &staking,
        )
    };
    // Issuance is the same as without delegation.
    assert_eq!(
        try_block(good.clone()).unwrap().minted.units(),
        349_600_456 + 600_000
    );
    // The commission left out (the staker paid in full), or sent elsewhere.
    let mut cb = good.clone();
    let commission = cb.outputs.remove(4);
    cb.outputs[3].amount = cb.outputs[3].amount.checked_add(commission.amount).unwrap();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadStakingOutputs);
    let mut cb = good.clone();
    cb.outputs[4].lock = miner.lock();
    assert_eq!(try_block(cb).unwrap_err(), BlockError::BadStakingOutputs);
}

#[test]
fn coinbase_pays_each_carried_vote_and_the_funds_cut() {
    let miner = Key::new(1);
    let staking = three_voters(1_000_000);
    // A fifth of the pool per vote; 0.5% of it to each fund.
    assert_eq!(staking.per_vote.gross.units(), 200_000);
    assert_eq!(staking.per_vote.fund_fee.units(), 1_000);
    assert_eq!(staking.per_vote.net.units(), 198_000);
    let good = coinbase_paying(5, miner.lock(), &staking);
    let try_block = |cb: Tx, staking: &StakingPayouts| {
        connect_block(
            &block(vec![cb]),
            5,
            &mut MemoryUtxos::default(),
            params(),
            staking,
        )
    };

    let outcome = try_block(good.clone(), &staking).unwrap();
    assert_eq!(outcome.minted.units(), 349_600_456 + 600_000);
    assert_eq!(outcome.reserved.units(), 149_828_767 - 600_000);
    assert_eq!(outcome.reserve_drawn, Amount::ZERO);
    assert_eq!(good.outputs[0].amount.units(), 1_748_002 + 3_000);

    let one = Amount::from_units(1);
    // A voter one unit short (the finder keeps it).
    let mut cb = good.clone();
    cb.outputs[3].amount = cb.outputs[3].amount.checked_sub(one).unwrap();
    cb.outputs[5].amount = cb.outputs[5].amount.checked_add(one).unwrap();
    assert_eq!(
        try_block(cb, &staking).unwrap_err(),
        BlockError::BadStakingOutputs
    );
    // A reward redirected to the finder.
    let mut cb = good.clone();
    cb.outputs[2].lock = miner.lock();
    assert_eq!(
        try_block(cb, &staking).unwrap_err(),
        BlockError::BadStakingOutputs
    );
    // Voters paid out of order.
    let mut cb = good.clone();
    cb.outputs.swap(2, 4);
    assert_eq!(
        try_block(cb, &staking).unwrap_err(),
        BlockError::BadStakingOutputs
    );
    // A voter left out, its reward kept by the finder.
    let mut cb = good.clone();
    let dropped = cb.outputs.remove(4);
    cb.outputs[4].amount = cb.outputs[4].amount.checked_add(dropped.amount).unwrap();
    assert_eq!(
        try_block(cb, &staking).unwrap_err(),
        BlockError::BadStakingOutputs
    );
    // The funds' cut skipped.
    let mut cb = good.clone();
    cb.outputs[0].amount = cb.outputs[0]
        .amount
        .checked_sub(Amount::from_units(3_000))
        .unwrap();
    assert_eq!(
        try_block(cb, &staking).unwrap_err(),
        BlockError::BadDevFundOutput
    );
    // Paying voters nobody is owed: a miner cannot mint staking rewards.
    assert_eq!(
        try_block(good, &StakingPayouts::none()).unwrap_err(),
        BlockError::BadDevFundOutput
    );
    // Nor skip the voters when they are owed.
    assert!(try_block(coinbase(5, Amount::ZERO, miner.lock()), &staking).is_err());
}

#[test]
fn rewards_beyond_the_block_budget_come_out_of_the_reserve() {
    let miner = Key::new(1);
    // 3 votes x 60,000,000 = 180,000,000, above the 149,828,767 budget.
    let staking = three_voters(300_000_000);
    let b = block(vec![coinbase_paying(5, miner.lock(), &staking)]);
    let outcome = connect_block(&b, 5, &mut MemoryUtxos::default(), params(), &staking).unwrap();
    assert_eq!(outcome.minted.units(), 349_600_456 + 180_000_000);
    assert_eq!(outcome.reserved, Amount::ZERO);
    assert_eq!(outcome.reserve_drawn.units(), 180_000_000 - 149_828_767);
}

// ---- Transaction format version 3 (ADR 0047) ----

use keystead_common::{Decode as _, Encode as _};
use keystead_consensus::{TxExtension, TX_VERSION_EXTENSIONS};

/// A version 3 transaction spending `coins` into `outputs`, carrying
/// `extensions`, signed (the signature covers them, through the txid).
fn spend_v3(
    key: &Key,
    coins: &[(OutPoint, TxOut)],
    outputs: Vec<TxOut>,
    extensions: Vec<TxExtension>,
) -> Tx {
    let mut tx = spend_to(key, coins, outputs);
    tx.version = TX_VERSION_EXTENSIONS;
    tx.extensions = extensions;
    for (index, (_, spent)) in coins.iter().enumerate() {
        key.sign(&mut tx, index, spent);
    }
    tx
}

fn ext(kind: u32, len: usize) -> TxExtension {
    TxExtension {
        kind,
        data: vec![7; len],
    }
}

#[test]
fn a_data_output_carries_a_note_and_never_becomes_a_coin() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let note = TxOut::data(b"rent, October").unwrap();
    assert_eq!(note.kind.data_bytes(), Some(&b"rent, October"[..]));
    let tx = spend_to(
        &owner,
        &[coin],
        vec![out(20 * KSTD - 1_000, &Key::new(2), OutputKind::Pay), note],
    );
    assert_eq!(inputs_result(&tx, &utxos, 5), Ok(Amount::from_units(1_000)));
    // In a block: the payment becomes a coin, the note doesn't, and the
    // filter has no lock for it.
    let miner = Key::new(3);
    let b = block(vec![
        coinbase(5, Amount::from_units(1_000), miner.lock()),
        tx.clone(),
    ]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
    let before = utxos.clone();
    let outcome = connect_block(&b, 5, &mut utxos, params(), &StakingPayouts::none()).unwrap();
    let txid = tx.txid();
    assert!(utxos.get(&OutPoint { txid, vout: 0 }).is_some());
    assert!(utxos.get(&OutPoint { txid, vout: 1 }).is_none());
    assert!(!keystead_consensus::filter::block_items(&b).contains(&vec![0u8; 32]));
    disconnect_block(&b, &outcome.spent, &mut utxos);
    assert_eq!(utxos, before);
}

#[test]
fn data_outputs_carry_no_coin_no_lock_and_come_one_at_a_time() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let pay = out(19 * KSTD, &owner, OutputKind::Pay);
    let note = TxOut::data(b"x").unwrap();
    for bad in [
        TxOut {
            amount: Amount::from_units(1),
            ..note
        },
        TxOut {
            lock: Key::new(2).lock(),
            ..note
        },
    ] {
        let tx = spend_to(&owner, &[coin], vec![pay, bad]);
        assert_eq!(check_tx(&tx), Err(TxError::BadDataOutput));
    }
    let two = spend_to(&owner, &[coin], vec![pay, note, note]);
    assert_eq!(check_tx(&two), Err(TxError::BadDataOutput));
    // At most 80 bytes; 80 is fine.
    assert!(TxOut::data(&[1; 81]).is_none());
    let full = spend_to(&owner, &[coin], vec![pay, TxOut::data(&[1; 80]).unwrap()]);
    assert!(inputs_result(&full, &utxos, 5).is_ok());
    // Never spendable, even if one were in the coin set.
    let forced = OutPoint {
        txid: Hash256::sha256(b"note"),
        vout: 0,
    };
    utxos.add(
        forced,
        UtxoEntry {
            output: note,
            height: 1,
            coinbase: false,
        },
    );
    let spend = spend_to(
        &owner,
        &[(forced, note)],
        vec![out(1, &owner, OutputKind::Pay)],
    );
    assert_eq!(
        check_tx_inputs(&spend, &utxos, 5, params()),
        Err(TxError::SpendsData(0))
    );
    // Nor in a coinbase.
    let miner = Key::new(3);
    let mut cb = coinbase(5, Amount::ZERO, miner.lock());
    cb.outputs.push(note);
    let b = block(vec![cb]);
    assert!(matches!(
        connect_block(
            &b,
            5,
            &mut MemoryUtxos::default(),
            params(),
            &StakingPayouts::none()
        ),
        Err(BlockError::BadCoinbaseOutputKind)
    ));
}

#[test]
fn extensions_are_checked_for_form_and_covered_by_the_signature() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let pay = || vec![out(20 * KSTD - 1_000, &owner, OutputKind::Pay)];
    // Up to 8, up to 1,024 bytes in all, types ascending. (Types 2 and 3
    // are delegation records, which must also read as records; see below.)
    let most: Vec<TxExtension> = [0, 1, 4, 5, 6, 7, 8, 9]
        .into_iter()
        .map(|k| ext(k, 128))
        .collect();
    let ok = spend_v3(&owner, &[coin], pay(), most.clone());
    assert_eq!(inputs_result(&ok, &utxos, 5), Ok(Amount::from_units(1_000)));
    let none = spend_v3(&owner, &[coin], pay(), Vec::new());
    assert!(inputs_result(&none, &utxos, 5).is_ok());
    for bad in [
        (0..9).map(|k| ext(k, 1)).collect::<Vec<_>>(),
        vec![ext(1, 1_000), ext(2, 25)],
        vec![ext(2, 1), ext(1, 1)],
        vec![ext(1, 1), ext(1, 2)],
    ] {
        let tx = spend_v3(&owner, &[coin], pay(), bad);
        assert_eq!(check_tx(&tx), Err(TxError::BadExtensions));
    }
    // A type 2 or 3 extension that isn't a well-formed record.
    for kind in [2, 3] {
        let tx = spend_v3(&owner, &[coin], pay(), vec![ext(kind, 128)]);
        assert_eq!(
            check_tx(&tx),
            Err(TxError::Record(
                keystead_consensus::delegation::RecordError::Malformed
            ))
        );
    }
    // Version 2 carries none; versions past 3 aren't known.
    let mut v2 = spend_to(&owner, &[coin], pay());
    v2.extensions = vec![ext(1, 1)];
    assert_eq!(check_tx(&v2), Err(TxError::BadExtensions));
    let mut v4 = spend_to(&owner, &[coin], pay());
    v4.version = 4;
    assert_eq!(check_tx(&v4), Err(TxError::BadVersion(4)));
    // Changing an extension changes the txid, so the signature fails.
    let mut changed = ok.clone();
    changed.extensions[0].data[0] ^= 1;
    assert_ne!(changed.txid(), ok.txid());
    assert_eq!(
        inputs_result(&changed, &utxos, 5),
        Err(TxError::BadSignature(0))
    );
}

#[test]
fn an_extension_output_is_anyones_until_an_upgrade_gives_it_rules() {
    let owner = Key::new(1);
    let mut utxos = MemoryUtxos::default();
    let coin = add_coin(&mut utxos, &owner, 20 * KSTD, OutputKind::Pay, 1);
    let kind = OutputKind::extension(9, b"pool 1").unwrap();
    let tx = spend_to(&owner, &[coin], vec![out(20 * KSTD - 1_000, &owner, kind)]);
    assert!(inputs_result(&tx, &utxos, 5).is_ok());
    // Codes below 4 are today's kinds; 4 to 255 are extensions; the
    // payload is capped.
    assert!(OutputKind::extension(3, b"").is_none());
    assert!(OutputKind::extension(255, &[0; 64]).is_some());
    assert!(OutputKind::extension(255, &[0; 65]).is_none());
    // Anyone spends it: any well-formed witness, no signature checked.
    let made = OutPoint {
        txid: tx.txid(),
        vout: 0,
    };
    let made_out = tx.outputs[0];
    utxos.add(
        made,
        UtxoEntry {
            output: made_out,
            height: 5,
            coinbase: false,
        },
    );
    let thief = Key::new(7);
    let mut take = spend_to(
        &thief,
        &[(made, made_out)],
        vec![out(KSTD, &thief, OutputKind::Pay)],
    );
    take.inputs[0].witness.sigs[0].sig = [1; 64];
    assert_eq!(
        inputs_result(&take, &utxos, 6),
        Ok(Amount::from_units(19 * KSTD - 1_000))
    );
    // Its form is still checked: exactly one signature for one key.
    take.inputs[0].witness.sigs.clear();
    assert_eq!(check_tx(&take), Err(TxError::BadSignatureList));
}

proptest! {
    /// Any version 3 transaction with extensions, data and extension
    /// outputs reads back as itself; and changed bytes that still read
    /// (any output-kind byte among them, on version 2 or 3) re-encode to
    /// exactly those bytes, so nothing has two encodings, and checking them
    /// never panics.
    #[test]
    fn version_3_round_trips(
        kinds in proptest::collection::btree_set(0u32..1_000, 0..=8),
        len in 0usize..=100,
        data in proptest::collection::vec(any::<u8>(), 0..=80),
        code in 4u8..=255,
        payload in proptest::collection::vec(any::<u8>(), 0..=64),
        v2 in any::<bool>(),
        edits in proptest::collection::vec((any::<proptest::sample::Index>(), any::<u8>()), 1..4),
    ) {
        let owner = Key::new(1);
        let coin = (OutPoint { txid: Hash256::ZERO, vout: 0 }, out(10, &owner, OutputKind::Pay));
        let tx = spend_v3(
            &owner,
            &[coin],
            vec![
                TxOut::data(&data).unwrap(),
                out(5, &owner, OutputKind::extension(code, &payload).unwrap()),
            ],
            // Not 2 or 3: those must read as delegation records.
            kinds
                .into_iter()
                .filter(|k| *k != 2 && *k != 3)
                .map(|k| ext(k, len))
                .collect(),
        );
        prop_assert_eq!(Tx::from_bytes(&tx.to_bytes()), Ok(tx.clone()));
        prop_assert_eq!(check_tx(&tx), Ok(()));
        // The same outputs on version 2 (kinds aren't tied to a version).
        let mut base = tx.clone();
        if v2 {
            base.version = 2;
            base.extensions.clear();
        }
        let mut bytes = base.to_bytes();
        for (at, value) in edits {
            let i = at.index(bytes.len());
            bytes[i] = value;
        }
        if let Ok(read) = Tx::from_bytes(&bytes) {
            prop_assert_eq!(read.to_bytes(), bytes);
            let _ = check_tx(&read);
        }
    }
}

// ---- Policies: the typed spend condition (ADR 0050) ----

use keystead_consensus::{Branch, Policy, SpendPath};

/// Owner (key 1) any time; heir (key 2) after `after` blocks.
fn will(after: u32) -> Policy {
    Policy::new(vec![
        Branch {
            condition: Key::new(1).condition(),
            after: 0,
        },
        Branch {
            condition: Key::new(2).condition(),
            after,
        },
    ])
    .unwrap()
}

/// A coin of `amount` locked to `policy`, made at height 10, in `utxos`.
fn policy_coin(utxos: &mut MemoryUtxos, policy: &Policy, amount: u64) -> (OutPoint, TxOut) {
    let output = TxOut::pay(Amount::from_units(amount), policy.lock_hash());
    let outpoint = OutPoint {
        txid: Hash256::sha256(&amount.to_le_bytes()),
        vout: 0,
    };
    utxos.add(
        outpoint,
        UtxoEntry {
            output,
            height: 10,
            coinbase: false,
        },
    );
    (outpoint, output)
}

/// A version 3 transaction spending `coin` through `branch` of `policy`,
/// signed by `key`, paying `to`.
fn spend_branch(
    policy: &Policy,
    branch: usize,
    key: &Key,
    coin: (OutPoint, TxOut),
    to: &Key,
) -> Tx {
    let (chosen, path) = policy.path(branch).unwrap();
    let mut tx = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin.0,
            witness: Witness {
                condition: chosen.condition.clone(),
                sigs: vec![],
                path,
            },
        }],
        outputs: vec![out(coin.1.amount.units() - 1_000, to, OutputKind::Pay)],
        lock_time: 0,
        extensions: Vec::new(),
    };
    let digest = tx.sighash_branch(params().magic, &tx.txid(), 0, &coin.1, branch as u8);
    let sig = SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &key.0)
        .serialize_compact();
    tx.inputs[0].witness.sigs = vec![IndexedSig { key_index: 0, sig }];
    tx
}

#[test]
fn the_owner_spends_any_time_and_the_heir_only_after_the_wait() {
    let policy = will(1_000);
    let mut utxos = MemoryUtxos::default();
    let coin = policy_coin(&mut utxos, &policy, 20 * KSTD);
    let (owner, heir) = (Key::new(1), Key::new(2));
    // The owner, at once (the coin was made at height 10).
    let mine = spend_branch(&policy, 0, &owner, coin, &owner);
    assert_eq!(
        inputs_result(&mine, &utxos, 11),
        Ok(Amount::from_units(1_000))
    );
    // The heir: one block early, refused; on time, fine.
    let theirs = spend_branch(&policy, 1, &heir, coin, &heir);
    assert_eq!(
        inputs_result(&theirs, &utxos, 10 + 999),
        Err(TxError::TooSoon(0))
    );
    assert_eq!(
        inputs_result(&theirs, &utxos, 10 + 1_000),
        Ok(Amount::from_units(1_000))
    );
    // A policy coin is an ordinary coin otherwise: it can be staked, and
    // the heir's wait counts from when the coin was made.
    let staked = Tx {
        outputs: vec![out(
            20 * KSTD - 1_000,
            &owner,
            stake_kind(&Key::new(3), &owner),
        )],
        ..mine.clone()
    };
    let mut staked = staked;
    let (chosen, _) = policy.path(0).unwrap();
    let digest = staked.sighash_branch(params().magic, &staked.txid(), 0, &coin.1, 0);
    let sig = SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &owner.0)
        .serialize_compact();
    staked.inputs[0].witness.sigs = vec![IndexedSig { key_index: 0, sig }];
    assert_eq!(chosen.condition, owner.condition());
    assert!(inputs_result(&staked, &utxos, 11).is_ok());
}

#[test]
fn a_branch_is_spent_only_as_itself() {
    let policy = will(1_000);
    let mut utxos = MemoryUtxos::default();
    let coin = policy_coin(&mut utxos, &policy, 20 * KSTD);
    let (owner, heir) = (Key::new(1), Key::new(2));
    let late = 10 + 5_000;
    // The heir claiming the owner's place (no wait): not this lock.
    let mut posing = spend_branch(&policy, 1, &heir, coin, &heir);
    if let SpendPath::Branch { after, .. } = &mut posing.inputs[0].witness.path {
        *after = 0;
    }
    assert_eq!(
        inputs_result(&posing, &utxos, 11),
        Err(TxError::WrongCondition(0))
    );
    // The owner's branch moved to another place: not this lock (the
    // signature's own binding is tested with twin branches below).
    let mut moved = spend_branch(&policy, 0, &owner, coin, &owner);
    moved.inputs[0].witness.path = SpendPath::Branch {
        index: 1,
        after: 0,
        others: vec![policy.branches[1].hash()],
    };
    assert_eq!(
        inputs_result(&moved, &utxos, late),
        Err(TxError::WrongCondition(0))
    );
    // A direct witness with the owner's key alone: not this lock either.
    let direct = spend_to(&owner, &[coin], vec![out(KSTD, &owner, OutputKind::Pay)]);
    assert_eq!(
        inputs_result(&direct, &utxos, late),
        Err(TxError::WrongCondition(0))
    );
    // Malformed paths: a place past the end, too many branches, or any
    // path on a version 2 transaction.
    for path in [
        SpendPath::Branch {
            index: 2,
            after: 0,
            others: vec![[0; 32]],
        },
        SpendPath::Branch {
            index: 0,
            after: 0,
            others: vec![[0; 32]; 4],
        },
    ] {
        let mut bad = spend_branch(&policy, 0, &owner, coin, &owner);
        bad.inputs[0].witness.path = path;
        assert_eq!(check_tx(&bad), Err(TxError::BadWitness));
    }
    let mut v2 = spend_branch(&policy, 0, &owner, coin, &owner);
    v2.version = 2;
    assert_eq!(check_tx(&v2), Err(TxError::BadWitness));
    // Policies hold 1 to 4 well-formed branches.
    assert!(Policy::new(Vec::new()).is_err());
    assert!(Policy::new(vec![policy.branches[0].clone(); 5]).is_err());
    assert!(Policy::new(vec![policy.branches[0].clone(); 4]).is_ok());
}

#[test]
fn a_reserved_witness_version_opens_its_lock_with_its_program() {
    let program = b"a later rule's".to_vec();
    let lock = keystead_consensus::LockHash(Hash256::tagged("KSTD/lock/v9", &program).0);
    let mut utxos = MemoryUtxos::default();
    let coin_out = TxOut::pay(Amount::from_units(20 * KSTD), lock);
    let coin = OutPoint {
        txid: Hash256::sha256(b"reserved"),
        vout: 0,
    };
    utxos.add(
        coin,
        UtxoEntry {
            output: coin_out,
            height: 1,
            coinbase: false,
        },
    );
    let reserved = |version: u8, program: Vec<u8>, data: Vec<Vec<u8>>| Witness {
        condition: SpendCondition {
            threshold: 0,
            pubkeys: Vec::new(),
        },
        sigs: Vec::new(),
        path: SpendPath::Reserved {
            version,
            program,
            data,
        },
    };
    let mut tx = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            witness: reserved(9, program.clone(), Vec::new()),
        }],
        outputs: vec![out(KSTD, &Key::new(4), OutputKind::Pay)],
        lock_time: 0,
        extensions: Vec::new(),
    };
    assert!(inputs_result(&tx, &utxos, 5).is_ok());
    // Data is not part of the lock: a later upgrade can put per-spend
    // proofs there. Today it is only bounded.
    let full = vec![vec![7; 256]; 16];
    tx.inputs[0].witness = reserved(9, program.clone(), full.clone());
    assert_eq!(check_tx(&tx), Ok(()));
    assert!(inputs_result(&tx, &utxos, 5).is_ok());
    assert_eq!(Tx::from_bytes(&tx.to_bytes()), Ok(tx.clone()));
    let mut too_many = full.clone();
    too_many.push(Vec::new());
    let mut too_big = full;
    too_big[0].push(0);
    for data in [too_many, too_big] {
        tx.inputs[0].witness = reserved(9, program.clone(), data);
        assert_eq!(check_tx(&tx), Err(TxError::BadWitness));
        assert!(Tx::from_bytes(&tx.to_bytes()).is_err());
    }
    // Another program, or version: not this lock.
    tx.inputs[0].witness = reserved(9, b"other".to_vec(), Vec::new());
    assert_eq!(
        inputs_result(&tx, &utxos, 5),
        Err(TxError::WrongCondition(0))
    );
    tx.inputs[0].witness = reserved(10, program.clone(), Vec::new());
    assert_eq!(
        inputs_result(&tx, &utxos, 5),
        Err(TxError::WrongCondition(0))
    );
    // No keys or signatures, versions 2 to 255 only, programs of 1 KB.
    let mut with_sig = reserved(9, program.clone(), Vec::new());
    with_sig.sigs = vec![IndexedSig {
        key_index: 0,
        sig: [1; 64],
    }];
    tx.inputs[0].witness = with_sig;
    assert_eq!(check_tx(&tx), Err(TxError::BadWitness));
    tx.inputs[0].witness = reserved(1, program.clone(), Vec::new());
    assert_eq!(check_tx(&tx), Err(TxError::BadWitness));
    tx.inputs[0].witness = reserved(9, vec![0; 1_025], Vec::new());
    assert_eq!(check_tx(&tx), Err(TxError::BadWitness));
}

/// Two branches with the same keys and wait: the lock check passes either
/// way, so only the signature's commitment to the branch keeps a
/// signature made for one from serving the other.
#[test]
fn a_signature_is_bound_to_its_branch_network_and_form() {
    let owner = Key::new(1);
    let twin = Branch {
        condition: owner.condition(),
        after: 0,
    };
    let policy = Policy::new(vec![twin.clone(), twin]).unwrap();
    let mut utxos = MemoryUtxos::default();
    let coin = policy_coin(&mut utxos, &policy, 20 * KSTD);
    let good = spend_branch(&policy, 0, &owner, coin, &owner);
    assert!(inputs_result(&good, &utxos, 11).is_ok());
    // The same signature presented at place 1: same lock, wrong digest.
    let mut moved = good.clone();
    moved.inputs[0].witness.path = policy.path(1).unwrap().1;
    assert_eq!(moved.inputs[0].witness.lock_hash(), coin.1.lock);
    assert_eq!(
        inputs_result(&moved, &utxos, 11),
        Err(TxError::BadSignature(0))
    );
    // A direct-form (sighash v1) signature in a branch witness.
    let mut v1 = good.clone();
    let digest = v1.sighash(params().magic, &v1.txid(), 0, &coin.1);
    v1.inputs[0].witness.sigs[0].sig = SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &owner.0)
        .serialize_compact();
    assert_eq!(
        inputs_result(&v1, &utxos, 11),
        Err(TxError::BadSignature(0))
    );
    // Another network's signature.
    let other = Network::Testnet.params();
    let mut elsewhere = good.clone();
    let digest = elsewhere.sighash_branch(other.magic, &elsewhere.txid(), 0, &coin.1, 0);
    elsewhere.inputs[0].witness.sigs[0].sig = SECP256K1
        .sign_ecdsa(&Message::from_digest(digest.0), &owner.0)
        .serialize_compact();
    assert_eq!(
        inputs_result(&elsewhere, &utxos, 11),
        Err(TxError::BadSignature(0))
    );
}

/// Voting doesn't move a stake, so the heir's wait runs while the owner
/// stakes. The heir may unstake only back to the policy's own lock: the
/// unbonding coins are new, the wait starts again, and the owner can take
/// them back meanwhile.
#[test]
fn a_waited_branch_unstakes_only_back_to_its_policy() {
    let policy = will(1_000);
    let (owner, heir) = (Key::new(1), Key::new(2));
    let mut utxos = MemoryUtxos::default();
    let staked = TxOut {
        amount: Amount::from_units(20 * KSTD),
        lock: policy.lock_hash(),
        kind: stake_kind(&Key::new(3), &owner),
    };
    let outpoint = OutPoint {
        txid: Hash256::sha256(b"staked will"),
        vout: 0,
    };
    utxos.add(
        outpoint,
        UtxoEntry {
            output: staked,
            height: 10,
            coinbase: false,
        },
    );
    let coin = (outpoint, staked);
    let unstake = |branch: usize, key: &Key, lock: keystead_consensus::LockHash| {
        let mut tx = spend_branch(&policy, branch, key, coin, key);
        tx.outputs = vec![TxOut {
            amount: Amount::from_units(20 * KSTD - 1_000),
            lock,
            kind: OutputKind::Unbonding,
        }];
        let digest = tx.sighash_branch(params().magic, &tx.txid(), 0, &coin.1, branch as u8);
        tx.inputs[0].witness.sigs[0].sig = SECP256K1
            .sign_ecdsa(&Message::from_digest(digest.0), &key.0)
            .serialize_compact();
        tx
    };
    let late = 10 + 1_000;
    // The heir, after the wait, unstaking to themselves: refused.
    assert_eq!(
        inputs_result(&unstake(1, &heir, heir.lock()), &utxos, late),
        Err(TxError::UnstakeLeavesPolicy(0))
    );
    // Back to the policy: fine (and still not before the wait).
    let back = unstake(1, &heir, policy.lock_hash());
    assert!(inputs_result(&back, &utxos, late).is_ok());
    assert_eq!(
        inputs_result(&back, &utxos, late - 1),
        Err(TxError::TooSoon(0))
    );
    // The owner's branch has no wait, and unstakes anywhere.
    assert!(inputs_result(&unstake(0, &owner, owner.lock()), &utxos, 11).is_ok());
    // Two inputs: with the owner's coin beside it, or another policy's
    // waited coin, every output must still keep the waited coin's lock.
    let second = |utxos: &mut MemoryUtxos, lock: keystead_consensus::LockHash, tag: &[u8]| {
        let outpoint = OutPoint {
            txid: Hash256::sha256(tag),
            vout: 0,
        };
        let output = TxOut { lock, ..staked };
        utxos.add(
            outpoint,
            UtxoEntry {
                output,
                height: 10,
                coinbase: false,
            },
        );
        (outpoint, output)
    };
    let mine = second(&mut utxos, owner.lock(), b"owner's stake");
    let other_policy = will(500);
    let theirs = second(&mut utxos, other_policy.lock_hash(), b"another will");
    let pair = |first: Witness, extra: (OutPoint, TxOut), extra_witness: Witness, to| {
        let mut tx = Tx {
            version: TX_VERSION_EXTENSIONS,
            inputs: vec![
                TxIn {
                    prevout: outpoint,
                    witness: first,
                },
                TxIn {
                    prevout: extra.0,
                    witness: extra_witness,
                },
            ],
            outputs: vec![TxOut {
                amount: Amount::from_units(40 * KSTD - 1_000),
                lock: to,
                kind: OutputKind::Unbonding,
            }],
            lock_time: 0,
            extensions: Vec::new(),
        };
        let txid = tx.txid();
        let spent = [coin.1, extra.1];
        for (i, spent) in spent.iter().enumerate() {
            let (signer, digest) = match &tx.inputs[i].witness.path {
                SpendPath::Branch { index, .. } => (
                    &heir,
                    tx.sighash_branch(params().magic, &txid, i as u32, spent, *index),
                ),
                _ => (&owner, tx.sighash(params().magic, &txid, i as u32, spent)),
            };
            tx.inputs[i].witness.sigs[0].sig = SECP256K1
                .sign_ecdsa(&Message::from_digest(digest.0), &signer.0)
                .serialize_compact();
        }
        tx
    };
    let heir_branch = |policy: &Policy| {
        let (chosen, path) = policy.path(1).unwrap();
        Witness {
            condition: chosen.condition.clone(),
            sigs: vec![IndexedSig {
                key_index: 0,
                sig: [0; 64],
            }],
            path,
        }
    };
    let owner_direct = Witness::direct(
        owner.condition(),
        vec![IndexedSig {
            key_index: 0,
            sig: [0; 64],
        }],
    );
    let with_owner = pair(heir_branch(&policy), mine, owner_direct, owner.lock());
    assert_eq!(
        inputs_result(&with_owner, &utxos, late),
        Err(TxError::UnstakeLeavesPolicy(0))
    );
    let with_owner = pair(
        heir_branch(&policy),
        mine,
        Witness::direct(
            owner.condition(),
            vec![IndexedSig {
                key_index: 0,
                sig: [0; 64],
            }],
        ),
        policy.lock_hash(),
    );
    assert!(inputs_result(&with_owner, &utxos, late).is_ok());
    for to in [policy.lock_hash(), other_policy.lock_hash()] {
        let mixed = pair(heir_branch(&policy), theirs, heir_branch(&other_policy), to);
        assert!(matches!(
            inputs_result(&mixed, &utxos, late),
            Err(TxError::UnstakeLeavesPolicy(_))
        ));
    }
}
proptest! {
    /// The heir's branch opens exactly when the coin is old enough, and a
    /// policy spend's bytes, however changed, re-encode exactly when they
    /// still read.
    #[test]
    fn the_wait_is_exact_and_policy_spends_have_one_encoding(
        after in 0u32..100_000,
        age in 0u64..200_000,
        edits in proptest::collection::vec((any::<proptest::sample::Index>(), any::<u8>()), 1..4),
    ) {
        let policy = will(after);
        let mut utxos = MemoryUtxos::default();
        let coin = policy_coin(&mut utxos, &policy, 20 * KSTD);
        let heir = Key::new(2);
        let tx = spend_branch(&policy, 1, &heir, coin, &heir);
        let result = inputs_result(&tx, &utxos, 10 + age);
        if age >= u64::from(after) {
            prop_assert_eq!(result, Ok(Amount::from_units(1_000)));
        } else {
            prop_assert_eq!(result, Err(TxError::TooSoon(0)));
        }
        prop_assert_eq!(Tx::from_bytes(&tx.to_bytes()), Ok(tx.clone()));
        let mut bytes = tx.to_bytes();
        for (at, value) in edits {
            let i = at.index(bytes.len());
            bytes[i] = value;
        }
        if let Ok(read) = Tx::from_bytes(&bytes) {
            prop_assert_eq!(read.to_bytes(), bytes);
            let _ = check_tx(&read);
        }
    }
}

/// drand quicknet's round 1000, as published (crates/consensus/src/beacon.rs).
const QUICKNET_ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";

/// ADR 0126: where a network has a launch beacon, block 1's coinbase ends
/// with one data output holding the beacon round's drand signature, with no
/// coin and no lock. Missing, wrong, misplaced or paid: refused. No other
/// block may carry one, and a network without a beacon refuses it in
/// block 1 too. Checked against regtest's rules with quicknet's round 1000
/// as the beacon (mainnet's round isn't published yet).
#[test]
fn block_one_carries_the_launch_beacon_where_the_network_has_one() {
    use keystead_consensus::beacon::{LaunchBeacon, MAINNET_LAUNCH_BEACON};
    let beaconed: &'static Params = Box::leak(Box::new(Params {
        launch_beacon: Some(LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }),
        ..params().clone()
    }));
    let sig = hex::decode(QUICKNET_ROUND_1000).unwrap();
    let miner = Key::new(1);
    let connect = |p: &'static Params, height: u64, cb: Tx| {
        connect_block(
            &block(vec![cb]),
            height,
            &mut MemoryUtxos::default(),
            p,
            &StakingPayouts::none(),
        )
    };
    let beacon = |bytes: &[u8]| TxOut {
        amount: Amount::ZERO,
        lock: LockHash([0; 32]),
        kind: OutputKind::data(bytes).unwrap(),
    };
    let with = |height: u64, extra: Vec<TxOut>| {
        let mut cb = coinbase(height, Amount::ZERO, miner.lock());
        cb.outputs.extend(extra);
        cb
    };

    // The signature, last: valid, and the block's own checks pass too.
    assert!(connect(beaconed, 1, with(1, vec![beacon(&sig)])).is_ok());
    let b = block(vec![with(1, vec![beacon(&sig)])]);
    assert_eq!(check_block(&b, &Hash256::ZERO), Ok(()));
    // None, or the wrong round's, a changed byte, a short one: refused.
    assert_eq!(
        connect(beaconed, 1, with(1, vec![])).unwrap_err(),
        BlockError::BadLaunchBeacon
    );
    let mut changed = sig.clone();
    changed[0] ^= 1;
    for bad in [changed, sig[..47].to_vec(), vec![0u8; 48]] {
        assert_eq!(
            connect(beaconed, 1, with(1, vec![beacon(&bad)])).unwrap_err(),
            BlockError::BadLaunchBeacon
        );
    }
    let mut other_round = beaconed.clone();
    other_round.launch_beacon = Some(LaunchBeacon {
        round: 1001,
        ..MAINNET_LAUNCH_BEACON
    });
    let other_round: &'static Params = Box::leak(Box::new(other_round));
    assert_eq!(
        connect(other_round, 1, with(1, vec![beacon(&sig)])).unwrap_err(),
        BlockError::BadLaunchBeacon
    );
    // With a coin or a lock on it: refused.
    let mut paid = beacon(&sig);
    paid.amount = Amount::from_units(1);
    assert!(connect(beaconed, 1, with(1, vec![paid])).is_err());
    let mut locked = beacon(&sig);
    locked.lock = miner.lock();
    assert!(connect(beaconed, 1, with(1, vec![locked])).is_err());
    // Not last: refused.
    let mut early = coinbase(1, Amount::ZERO, miner.lock());
    early.outputs.insert(2, beacon(&sig));
    assert!(connect(beaconed, 1, early).is_err());
    // In any other block: refused, as any data output in a coinbase.
    assert_eq!(
        connect(beaconed, 2, with(2, vec![beacon(&sig)])).unwrap_err(),
        BlockError::BadCoinbaseOutputKind
    );
    assert!(connect(beaconed, 2, with(2, vec![])).is_ok());
    // A network without a beacon: block 1 as before, and no data output.
    assert!(connect(params(), 1, with(1, vec![])).is_ok());
    assert_eq!(
        connect(params(), 1, with(1, vec![beacon(&sig)])).unwrap_err(),
        BlockError::BadCoinbaseOutputKind
    );
}

/// Mainnet's beacon is quicknet's round at the genesis time; the test
/// networks have none (ADR 0126).
#[test]
fn only_mainnet_has_a_launch_beacon_at_its_genesis() {
    let main = Network::Mainnet.params();
    let beacon = main.launch_beacon.expect("mainnet has a launch beacon");
    assert_eq!(beacon.round, 35_109_412);
    assert_eq!(beacon.round_time(), main.genesis_time);
    assert_eq!(Network::Testnet.params().launch_beacon, None);
    assert_eq!(Network::Regtest.params().launch_beacon, None);
}
