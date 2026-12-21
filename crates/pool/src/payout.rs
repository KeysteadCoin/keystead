//! Paying a reserved plan (ADR 0105, `docs/plans/pool-payouts.md`; on
//! mainnet too, in either mode, payout plan §4.2 and Q10): a batch
//! transaction from the pool's address, signed with the operator's hot
//! payout key.
//!
//! The key is a file the operator makes on the pool machine: plain
//! (`kstd-keytool new-key --network testnet --out payout.secret`, test
//! networks only) or encrypted (`kstd-payout init` or `import`); the pool's
//! `--address` is then that key's address. It is wallet-core's
//! [`PayoutKey`], which never hands out its secret and refuses a plain file
//! on mainnet ([`PayoutKeyError::PlainOnMainnet`]): mainnet payouts are
//! signed only with an encrypted key. It holds the pool's hot balance only.
//! The funds' outputs go straight to their consensus locks (multisig
//! scripts): the pool never holds a fund key. An independent pool's fee
//! output goes to its operator's fee address, which must not be the pool's
//! own.
//!
//! Before anything is signed, what the pool address holds is checked
//! against everything the ledger owes ([`check_reserves`]): a shortfall
//! means the ledger and the chain disagree, and payouts stop (as custody's
//! reconciliation does). Every output is checked against the plan: none
//! pays more than the plan says, the funds' outputs pay their whole fee,
//! and only the miners' outputs pay the network fee (ADR 0099 #3).

use keystead_common::Amount;
use keystead_consensus::{LockHash, OutPoint, OutputKind, Params, Tx, TxIn, TxOut, Witness};
pub use keystead_wallet_core::payout_key::{PayoutKey, PayoutKeyError};

use crate::ledger::{LedgerError, PayoutPlan};

/// Inputs one batch spends at most (a batch from many small coins is
/// refused rather than made huge; the operator consolidates first).
pub const MAX_INPUTS: usize = 500;
/// The highest fee rate taken, in base units per byte (review M3: a typo
/// would otherwise take it from the miners' outputs unasked) ...
pub const MAX_FEE_PER_BYTE: u64 = 1_000;
/// ... and the most a batch's fee may be, in basis points of what the
/// miners are owed in it.
pub const MAX_FEE_BP: u64 = 100;
/// Fee rounds before giving up: the fee depends on the size, which depends
/// on the inputs the fee needs.
const FEE_ROUNDS: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum PayoutError {
    #[error("{0}")]
    Key(#[from] PayoutKeyError),
    #[error(
        "the pool address holds {held} spendable but the ledger owes {owed}: payouts stop until \
         the two are reconciled"
    )]
    Shortfall { held: u64, owed: u64 },
    #[error("the pool address can't cover this plan and its fee from at most {MAX_INPUTS} coins")]
    NotEnough,
    #[error("the plan's own checks failed: {0}")]
    Plan(#[from] LedgerError),
    #[error("an output would pay more than the plan says")]
    OverPlan,
    #[error("signing failed: {0}")]
    Sign(String),
    #[error("the fee rate is over {MAX_FEE_PER_BYTE} base units per byte")]
    FeeRate,
    #[error("the fee would be over 1% of what the miners are owed in this plan")]
    FeeOverCap,
    #[error("the node listed a coin twice")]
    Duplicate,
    #[error("fewer than two spendable coins: nothing to merge")]
    NothingToMerge,
    #[error("merging the coins would cost more than the miners are owed")]
    MergeFee,
    #[error("the plan's fee output pays the pool's own address: the fee must leave it")]
    FeeToPool,
    #[error("the payout key is for {key}, but this payout is on {payout}")]
    WrongNetwork {
        key: &'static str,
        payout: &'static str,
    },
}

/// The key's network must be the payout's: a test network's key never
/// signs a mainnet batch, nor the reverse (review of 445b87e, M2).
fn check_network(key: &PayoutKey, params: &Params) -> Result<(), PayoutError> {
    if key.network() != params.network {
        return Err(PayoutError::WrongNetwork {
            key: key.network().name(),
            payout: params.network.name(),
        });
    }
    Ok(())
}

/// One coin of the pool address, as the node's `listunspent` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coin {
    pub outpoint: OutPoint,
    pub amount: u64,
    /// Matured (a coinbase) and of a kind a plain signature spends.
    pub spendable: bool,
}

/// What a signed batch is.
#[derive(Clone, Debug)]
pub struct SignedPayout {
    pub tx: Tx,
    /// The plan as paid: miners' outputs less their parts of the fee.
    pub paid: PayoutPlan,
    pub fee: u64,
    pub change: u64,
}

/// The reconciliation check before every batch: the pool address's
/// spendable coins must cover everything the ledger owes (matured
/// balances, the funds' fees, plans waiting). Coins beyond that are the
/// pool's float and immature rewards not yet credited.
pub fn check_reserves(coins: &[Coin], owed: u64) -> Result<(), PayoutError> {
    refuse_duplicates(coins)?;
    let held = coins
        .iter()
        .filter(|c| c.spendable)
        .fold(0u64, |s, c| s.saturating_add(c.amount));
    if held < owed {
        return Err(PayoutError::Shortfall { held, owed });
    }
    Ok(())
}

/// A coin listed twice would be counted twice (review M2).
fn refuse_duplicates(coins: &[Coin]) -> Result<(), PayoutError> {
    let unique: std::collections::BTreeSet<&OutPoint> = coins.iter().map(|c| &c.outpoint).collect();
    if unique.len() != coins.len() {
        return Err(PayoutError::Duplicate);
    }
    Ok(())
}

/// Builds and signs the batch paying `plan`, at `fee_per_byte` (at least the
/// node's minimum relay fee), from `coins` of `key`'s address: the largest
/// coins first, the change back to the pool address.
pub fn build_payout(
    plan: &PayoutPlan,
    coins: &[Coin],
    key: &PayoutKey,
    params: &Params,
    fee_per_byte: u64,
) -> Result<SignedPayout, PayoutError> {
    check_network(key, params)?;
    // Paid to the pool's own address, the fee would read as change and
    // never leave what the ledger owes the miners (payout plan §4.1).
    if plan.operator.as_ref().is_some_and(|o| o.to == key.lock()) {
        return Err(PayoutError::FeeToPool);
    }
    if fee_per_byte > MAX_FEE_PER_BYTE {
        return Err(PayoutError::FeeRate);
    }
    refuse_duplicates(coins)?;
    let owed_miners = plan
        .miners
        .iter()
        .fold(0u64, |s, o| s.saturating_add(o.amount));
    let fee_cap = (u128::from(owed_miners) * u128::from(MAX_FEE_BP) / 10_000) as u64;
    let mut usable: Vec<&Coin> = coins.iter().filter(|c| c.spendable).collect();
    // Largest first; ties by outpoint so the choice doesn't depend on the
    // node's order.
    usable.sort_by(|a, b| b.amount.cmp(&a.amount).then(a.outpoint.cmp(&b.outpoint)));
    let mut fee = 0u64;
    for _ in 0..FEE_ROUNDS {
        let (paid, taken) = plan.with_fee(fee)?;
        // The outputs pay `paid.total`; the fee is what the miners' outputs
        // gave up, so the inputs must cover both: the plan's whole total.
        let outgoing = paid
            .total
            .checked_add(taken)
            .ok_or(PayoutError::NotEnough)?;
        let mut chosen = Vec::new();
        let mut held = 0u64;
        for coin in &usable {
            if held >= outgoing || chosen.len() >= MAX_INPUTS {
                break;
            }
            held = held
                .checked_add(coin.amount)
                .ok_or(PayoutError::NotEnough)?;
            chosen.push(*coin);
        }
        if held < outgoing {
            return Err(PayoutError::NotEnough);
        }
        let change = held - outgoing;
        let tx = sign_batch(&paid, &chosen, change, key, params)?;
        let size = tx.to_bytes_len();
        let wanted = (size as u64).saturating_mul(fee_per_byte.max(1));
        if taken >= wanted {
            if taken > fee_cap {
                return Err(PayoutError::FeeOverCap);
            }
            check_against_plan(plan, &paid, &tx, key, held, taken)?;
            return Ok(SignedPayout {
                tx,
                paid,
                fee: taken,
                change,
            });
        }
        fee = wanted;
    }
    Err(PayoutError::NotEnough)
}

/// The transaction for `paid` from `coins`, change to the pool, signed.
fn sign_batch(
    paid: &PayoutPlan,
    coins: &[&Coin],
    change: u64,
    key: &PayoutKey,
    params: &Params,
) -> Result<Tx, PayoutError> {
    let mut outputs: Vec<TxOut> = paid
        .miners
        .iter()
        .chain([&paid.dev_fund, &paid.lp_fund])
        .chain(paid.operator.as_ref())
        .filter(|o| o.amount > 0)
        .map(|o| TxOut::pay(Amount::from_units(o.amount), o.to))
        .collect();
    if change > 0 {
        outputs.push(TxOut::pay(Amount::from_units(change), key.lock()));
    }
    let mut tx = Tx {
        version: 2,
        inputs: coins
            .iter()
            .map(|c| TxIn {
                prevout: c.outpoint,
                witness: Witness::direct(key.condition().clone(), vec![]),
            })
            .collect(),
        outputs,
        lock_time: 0,
        extensions: Vec::new(),
    };
    for (i, coin) in coins.iter().enumerate() {
        let spent = TxOut {
            amount: Amount::from_units(coin.amount),
            lock: key.lock(),
            kind: OutputKind::Pay,
        };
        key.sign_input(&mut tx, i, &spent, params)?;
    }
    Ok(tx)
}

/// A signed consolidation: many of the pool address's coins into one.
#[derive(Clone, Debug)]
pub struct SignedConsolidation {
    pub tx: Tx,
    /// Coins spent.
    pub inputs: usize,
    pub fee: u64,
}

/// Builds and signs a transaction spending up to `max_coins` (at most
/// [`MAX_INPUTS`]) of the smallest spendable coins back to the pool's own
/// address as one coin, at `fee_per_byte`. A pool finds many small blocks,
/// and a batch spends at most [`MAX_INPUTS`] coins, so without this a
/// large plan can't be paid. The fee is the miners': the caller takes it
/// from their balances in the ledger (`Ledger::charge_miners`), so the
/// address still holds what the ledger owes. Refused when the address is
/// short already, or the fee is more than the miners are owed
/// (`chargeable`, `Ledger::miners_owed`).
pub fn build_consolidation(
    coins: &[Coin],
    owed: u64,
    chargeable: u64,
    key: &PayoutKey,
    params: &Params,
    fee_per_byte: u64,
    max_coins: usize,
) -> Result<SignedConsolidation, PayoutError> {
    check_network(key, params)?;
    if fee_per_byte > MAX_FEE_PER_BYTE {
        return Err(PayoutError::FeeRate);
    }
    check_reserves(coins, owed)?;
    let mut usable: Vec<&Coin> = coins.iter().filter(|c| c.spendable).collect();
    // Smallest first, ties by outpoint: the dust is what needs merging.
    usable.sort_by(|a, b| a.amount.cmp(&b.amount).then(a.outpoint.cmp(&b.outpoint)));
    usable.truncate(max_coins.min(MAX_INPUTS));
    if usable.len() < 2 {
        return Err(PayoutError::NothingToMerge);
    }
    let held = usable
        .iter()
        .try_fold(0u64, |s, c| s.checked_add(c.amount))
        .ok_or(PayoutError::NotEnough)?;
    let empty = PayoutPlan {
        id: 0,
        miners: Vec::new(),
        dev_fund: crate::ledger::PayoutOutput {
            to: params.dev_fund_lock,
            amount: 0,
        },
        lp_fund: crate::ledger::PayoutOutput {
            to: params.lp_lock,
            amount: 0,
        },
        operator: None,
        total: 0,
    };
    let mut fee = 0u64;
    for _ in 0..FEE_ROUNDS {
        let kept = held.checked_sub(fee).ok_or(PayoutError::NotEnough)?;
        let tx = sign_batch(&empty, &usable, kept, key, params)?;
        let wanted = (tx.to_bytes_len() as u64).saturating_mul(fee_per_byte.max(1));
        if fee >= wanted {
            if fee > chargeable {
                return Err(PayoutError::MergeFee);
            }
            // One output, to the pool, for everything but the fee.
            if tx.outputs.len() != 1
                || tx.outputs[0].lock != key.lock()
                || tx.outputs[0].amount.units() != kept
            {
                return Err(PayoutError::OverPlan);
            }
            return Ok(SignedConsolidation {
                tx,
                inputs: usable.len(),
                fee,
            });
        }
        fee = wanted;
    }
    Err(PayoutError::NotEnough)
}

/// The batch is exactly `paid` (review M1): every planned output once, for
/// exactly its amount (the miners' less their parts of the fee, the funds'
/// whole), at most one change output to the pool, and inputs `held` =
/// outputs + `fee`.
fn check_against_plan(
    plan: &PayoutPlan,
    paid: &PayoutPlan,
    tx: &Tx,
    key: &PayoutKey,
    held: u64,
    fee: u64,
) -> Result<(), PayoutError> {
    if paid.dev_fund != plan.dev_fund
        || paid.lp_fund != plan.lp_fund
        || paid.operator != plan.operator
    {
        return Err(PayoutError::OverPlan);
    }
    if paid.miners.len() != plan.miners.len()
        || paid
            .miners
            .iter()
            .zip(&plan.miners)
            .any(|(p, o)| p.to != o.to || p.amount > o.amount)
    {
        return Err(PayoutError::OverPlan);
    }
    let mut wanted: Vec<(LockHash, u64)> = paid
        .miners
        .iter()
        .chain([&paid.dev_fund, &paid.lp_fund])
        .chain(paid.operator.as_ref())
        .filter(|o| o.amount > 0)
        .map(|o| (o.to, o.amount))
        .collect();
    let mut change_outputs = 0;
    let mut out_total = 0u64;
    for output in &tx.outputs {
        out_total = out_total
            .checked_add(output.amount.units())
            .ok_or(PayoutError::OverPlan)?;
        if let Some(i) = wanted
            .iter()
            .position(|(to, amount)| *to == output.lock && output.amount.units() == *amount)
        {
            wanted.swap_remove(i);
        } else if output.lock == key.lock() {
            change_outputs += 1;
        } else {
            return Err(PayoutError::OverPlan);
        }
    }
    if !wanted.is_empty() || change_outputs > 1 || out_total.checked_add(fee) != Some(held) {
        return Err(PayoutError::OverPlan);
    }
    Ok(())
}

/// The serialized size, for the fee.
trait Size {
    fn to_bytes_len(&self) -> usize;
}

impl Size for Tx {
    fn to_bytes_len(&self) -> usize {
        keystead_common::Encode::to_bytes(self).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::PayoutOutput;
    use keystead_common::Hash256;
    use keystead_consensus::validate::{check_tx, check_tx_inputs, UtxoEntry};
    use keystead_consensus::{MemoryUtxos, Network};

    fn key() -> PayoutKey {
        PayoutKey::from_secret(
            keystead_wallet_core::SecretKey::from_bytes(&[5; 32]).unwrap(),
            Network::Regtest,
        )
    }

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn plan() -> PayoutPlan {
        let p = params();
        let miners = vec![
            PayoutOutput {
                to: LockHash([1; 32]),
                amount: 20 * 100_000_000,
            },
            PayoutOutput {
                to: LockHash([2; 32]),
                amount: 11 * 100_000_000,
            },
        ];
        let dev_fund = PayoutOutput {
            to: p.dev_fund_lock,
            amount: 15_000_000,
        };
        let lp_fund = PayoutOutput {
            to: p.lp_lock,
            amount: 15_000_000,
        };
        let total = miners.iter().map(|o| o.amount).sum::<u64>() + 30_000_000;
        PayoutPlan {
            id: 3,
            miners,
            dev_fund,
            lp_fund,
            operator: None,
            total,
        }
    }

    fn coins(amounts: &[u64]) -> Vec<Coin> {
        amounts
            .iter()
            .enumerate()
            .map(|(i, a)| Coin {
                outpoint: OutPoint {
                    txid: Hash256([i as u8 + 1; 32]),
                    vout: 0,
                },
                amount: *a,
                spendable: true,
            })
            .collect()
    }

    /// The coins as a chain would hold them, for checking the batch with
    /// consensus' own rules.
    fn view(key: &PayoutKey, coins: &[Coin]) -> MemoryUtxos {
        let mut view = MemoryUtxos::default();
        for c in coins {
            view.0.insert(
                c.outpoint,
                UtxoEntry {
                    output: TxOut::pay(Amount::from_units(c.amount), key.lock()),
                    height: 1,
                    coinbase: false,
                },
            );
        }
        view
    }

    #[test]
    fn a_batch_pays_the_plan_and_consensus_accepts_it() {
        let key = key();
        let coins = coins(&[25 * 100_000_000, 10 * 100_000_000, 100_000]);
        let signed = build_payout(&plan(), &coins, &key, params(), 1).unwrap();
        check_tx(&signed.tx).unwrap();
        let fee = check_tx_inputs(&signed.tx, &view(&key, &coins), 10, params()).unwrap();
        // The fee is what the miners' outputs gave up, and covers the size.
        assert_eq!(fee.units(), signed.fee);
        assert!(signed.fee >= keystead_common::Encode::to_bytes(&signed.tx).len() as u64);
        // The funds are paid whole; each miner its amount less its part.
        let to = |lock: LockHash| {
            signed
                .tx
                .outputs
                .iter()
                .filter(|o| o.lock == lock)
                .map(|o| o.amount.units())
                .sum::<u64>()
        };
        assert_eq!(to(params().dev_fund_lock), 15_000_000);
        assert_eq!(to(params().lp_lock), 15_000_000);
        let owed_1 = 20 * 100_000_000;
        assert!(to(LockHash([1; 32])) < owed_1 && to(LockHash([1; 32])) > owed_1 - signed.fee);
        // The largest coins went first; the dust coin wasn't needed.
        assert_eq!(signed.tx.inputs.len(), 2);
        assert_eq!(to(key.lock()), signed.change);
    }

    #[test]
    fn a_shortfall_stops_payouts_and_too_few_coins_are_refused() {
        let key = key();
        let small = coins(&[100_000_000]);
        assert!(matches!(
            check_reserves(&small, 2 * 100_000_000),
            Err(PayoutError::Shortfall { .. })
        ));
        check_reserves(&coins(&[3 * 100_000_000]), 2 * 100_000_000).unwrap();
        // Immature coins don't count.
        let mut immature = coins(&[50 * 100_000_000]);
        immature[0].spendable = false;
        assert!(check_reserves(&immature, 1).is_err());
        assert!(matches!(
            build_payout(&plan(), &immature, &key, params(), 1),
            Err(PayoutError::NotEnough)
        ));
        assert!(matches!(
            build_payout(&plan(), &small, &key, params(), 1),
            Err(PayoutError::NotEnough)
        ));
    }

    #[test]
    fn fees_are_capped_and_duplicate_coins_refused() {
        let key = key();
        let coins_ok = coins(&[50 * 100_000_000]);
        assert!(matches!(
            build_payout(&plan(), &coins_ok, &key, params(), MAX_FEE_PER_BYTE + 1),
            Err(PayoutError::FeeRate)
        ));
        // A plan owing the miners little: at the highest rate the fee
        // would be more than 1% of it.
        let mut small = plan();
        small.miners[0].amount = 2_000_000;
        small.miners[1].amount = 2_000_000;
        small.total = 4_000_000 + 30_000_000;
        assert!(matches!(
            build_payout(&small, &coins_ok, &key, params(), MAX_FEE_PER_BYTE),
            Err(PayoutError::FeeOverCap)
        ));
        let mut twice = coins(&[30 * 100_000_000, 30 * 100_000_000]);
        twice[1].outpoint = twice[0].outpoint;
        assert!(matches!(
            check_reserves(&twice, 1),
            Err(PayoutError::Duplicate)
        ));
        assert!(matches!(
            build_payout(&plan(), &twice, &key, params(), 1),
            Err(PayoutError::Duplicate)
        ));
    }

    /// The key file itself is wallet-core's (`payout_key`, with its own
    /// tests); here, that the pool loads the plain testnet file as before.
    #[test]
    fn the_pool_loads_a_plain_testnet_key_file_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payout.secret");
        std::fs::write(&path, format!("{}\n", "05".repeat(32))).unwrap();
        let loaded = PayoutKey::load(&path, Network::Testnet).unwrap();
        assert_eq!(loaded.lock(), key().lock());
        assert!(!format!("{loaded:?}").contains(&"05".repeat(32)));
    }

    #[test]
    fn consolidation_merges_the_smallest_coins_and_keeps_the_reserve() {
        let key = key();
        let mut many: Vec<u64> = (0..600).map(|i| 300_000_000 + i).collect();
        many.push(50 * 100_000_000);
        let coins = coins_many(&many);
        let total: u64 = many.iter().sum();
        // Everything is owed: the fee is the miners' to pay, not a surplus's.
        let owed = total;
        let merged = build_consolidation(&coins, owed, owed, &key, params(), 1, 10_000).unwrap();
        check_tx(&merged.tx).unwrap();
        let fee = check_tx_inputs(&merged.tx, &view(&key, &coins), 10, params()).unwrap();
        assert_eq!(fee.units(), merged.fee);
        assert_eq!(merged.inputs, MAX_INPUTS);
        assert_eq!(merged.tx.outputs.len(), 1);
        assert_eq!(merged.tx.outputs[0].lock, key.lock());
        // The big coin isn't one merged.
        let big = coins.last().unwrap().outpoint;
        assert!(merged.tx.inputs.iter().all(|i| i.prevout != big));
        // A fee the miners' balances can't cover is refused, so is an
        // address short already.
        assert!(matches!(
            build_consolidation(&coins, owed, merged.fee - 1, &key, params(), 1, 10_000),
            Err(PayoutError::MergeFee)
        ));
        assert!(matches!(
            build_consolidation(&coins, total + 1, owed, &key, params(), 1, 10_000),
            Err(PayoutError::Shortfall { .. })
        ));
        assert!(matches!(
            build_consolidation(&coins_many(&[5]), 0, 5, &key, params(), 1, 10),
            Err(PayoutError::NothingToMerge)
        ));
    }

    fn coins_many(amounts: &[u64]) -> Vec<Coin> {
        amounts
            .iter()
            .enumerate()
            .map(|(i, a)| Coin {
                outpoint: OutPoint {
                    txid: Hash256([(i % 251) as u8; 32]),
                    vout: (i / 251) as u32,
                },
                amount: *a,
                spendable: true,
            })
            .collect()
    }

    #[test]
    fn nothing_beyond_the_plan_is_paid() {
        let key = key();
        let mut paid = plan();
        let tx = sign_batch(
            &paid,
            &coins(&[50 * 100_000_000]).iter().collect::<Vec<_>>(),
            0,
            &key,
            params(),
        )
        .unwrap();
        let held = 50 * 100_000_000;
        let fee = held - plan().total;
        // This batch keeps everything over the plan as fee: exact.
        check_against_plan(&plan(), &paid, &tx, &key, held, fee).unwrap();
        // A fee that doesn't add up is refused.
        assert!(check_against_plan(&plan(), &paid, &tx, &key, held, fee + 1).is_err());
        // An output above its amount, or to someone the plan doesn't name.
        paid.miners[0].amount += 1;
        let over = sign_batch(
            &paid,
            &coins(&[50 * 100_000_000]).iter().collect::<Vec<_>>(),
            0,
            &key,
            params(),
        )
        .unwrap();
        assert!(matches!(
            check_against_plan(&plan(), &plan(), &over, &key, held, fee - 1),
            Err(PayoutError::OverPlan)
        ));
        paid.miners[0].to = LockHash([9; 32]);
        let stranger = sign_batch(
            &paid,
            &coins(&[50 * 100_000_000]).iter().collect::<Vec<_>>(),
            0,
            &key,
            params(),
        )
        .unwrap();
        assert!(matches!(
            check_against_plan(&plan(), &plan(), &stranger, &key, held, fee - 1),
            Err(PayoutError::OverPlan)
        ));
    }

    /// An independent pool's plan: one fee output to the operator, the
    /// funds paid nothing, and consensus accepts the batch. A fee output to
    /// the pool's own address is refused.
    #[test]
    fn an_independent_plan_pays_the_operator_and_never_the_pool_itself() {
        let key = key();
        let mut p = plan();
        p.dev_fund.amount = 0;
        p.lp_fund.amount = 0;
        p.operator = Some(PayoutOutput {
            to: LockHash([7; 32]),
            amount: 40_000_000,
        });
        p.total = 31 * 100_000_000 + 40_000_000;
        let coins = coins(&[50 * 100_000_000]);
        let signed = build_payout(&p, &coins, &key, params(), 1).unwrap();
        check_tx(&signed.tx).unwrap();
        check_tx_inputs(&signed.tx, &view(&key, &coins), 10, params()).unwrap();
        let to = |lock: LockHash| {
            signed
                .tx
                .outputs
                .iter()
                .filter(|o| o.lock == lock)
                .map(|o| o.amount.units())
                .sum::<u64>()
        };
        assert_eq!(to(LockHash([7; 32])), 40_000_000, "paid whole");
        assert_eq!(to(params().dev_fund_lock), 0);
        assert_eq!(to(params().lp_lock), 0);
        // An extra output to the operator is caught as over the plan.
        let mut more = signed.paid.clone();
        more.operator = Some(PayoutOutput {
            to: LockHash([7; 32]),
            amount: 40_000_001,
        });
        assert!(
            check_against_plan(&p, &more, &signed.tx, &key, 50 * 100_000_000, signed.fee).is_err()
        );
        p.operator = Some(PayoutOutput {
            to: key.lock(),
            amount: 40_000_000,
        });
        assert!(matches!(
            build_payout(&p, &coins, &key, params(), 1),
            Err(PayoutError::FeeToPool)
        ));
    }

    /// Payout plan §4.2: payouts are no longer refused on mainnet (Q10), in
    /// either mode; mainnet relies on wallet-core's key refusing a plain
    /// file, so only an encrypted key ever signs there.
    #[test]
    fn mainnet_payouts_need_the_encrypted_key() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("payout.secret");
        std::fs::write(&plain, format!("{}\n", "05".repeat(32))).unwrap();
        let asked = std::cell::Cell::new(false);
        let refused = PayoutKey::load_with_password(&plain, Network::Mainnet, || {
            asked.set(true);
            Ok(zeroize::Zeroizing::new("never used".to_string()))
        });
        assert!(matches!(refused, Err(PayoutKeyError::PlainOnMainnet)));
        assert!(!asked.get(), "a plain file isn't even asked a password for");
        // The same file encrypted loads and signs a mainnet batch.
        let enc = dir.path().join("payout.key");
        let password = "a long enough password";
        PayoutKey::encrypt_plain_file(&plain, &enc, Network::Mainnet, password).unwrap();
        let key = PayoutKey::load_with_password(&enc, Network::Mainnet, || {
            Ok(zeroize::Zeroizing::new(password.to_string()))
        })
        .unwrap();
        let main = Network::Mainnet.params();
        let mut p = plan();
        p.dev_fund.to = main.dev_fund_lock;
        p.lp_fund.to = main.lp_lock;
        let coins = coins(&[50 * 100_000_000]);
        let signed = build_payout(&p, &coins, &key, main, 1).unwrap();
        check_tx(&signed.tx).unwrap();
        check_tx_inputs(&signed.tx, &view(&key, &coins), 10, main).unwrap();
        // An independent plan signs on mainnet with it too.
        p.dev_fund.amount = 0;
        p.lp_fund.amount = 0;
        p.operator = Some(PayoutOutput {
            to: LockHash([7; 32]),
            amount: 30_000_000,
        });
        build_payout(&p, &coins, &key, main, 1).unwrap();
        // And a merge.
        let many = coins_many(&[300_000_000, 300_000_001, 300_000_002]);
        build_consolidation(&many, 0, u64::MAX, &key, main, 1, 10).unwrap();
    }

    /// Review of 445b87e, M2: a key loaded for one network never signs a
    /// batch or a merge on another, mainnet included either way.
    #[test]
    fn a_key_signs_only_on_its_own_network() {
        let regtest_key = key();
        let main = Network::Mainnet.params();
        let mut p = plan();
        p.dev_fund.to = main.dev_fund_lock;
        p.lp_fund.to = main.lp_lock;
        let coins = coins(&[50 * 100_000_000]);
        assert!(matches!(
            build_payout(&p, &coins, &regtest_key, main, 1),
            Err(PayoutError::WrongNetwork {
                key: "regtest",
                payout: "mainnet"
            })
        ));
        let many = coins_many(&[300_000_000, 300_000_001, 300_000_002]);
        assert!(matches!(
            build_consolidation(&many, 0, u64::MAX, &regtest_key, main, 1, 10),
            Err(PayoutError::WrongNetwork { .. })
        ));
        // A mainnet key on a test network: refused too.
        let main_key = PayoutKey::from_secret(
            keystead_wallet_core::SecretKey::from_bytes(&[5; 32]).unwrap(),
            Network::Mainnet,
        );
        assert!(matches!(
            build_payout(&plan(), &coins, &main_key, params(), 1),
            Err(PayoutError::WrongNetwork {
                key: "mainnet",
                payout: "regtest"
            })
        ));
        assert!(matches!(
            build_consolidation(&many, 0, u64::MAX, &main_key, params(), 1, 10),
            Err(PayoutError::WrongNetwork { .. })
        ));
    }
}
