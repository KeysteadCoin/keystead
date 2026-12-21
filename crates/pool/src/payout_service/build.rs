//! Building and signing one `sendmany` (payout plan §2.5 and §2.7).
//!
//! - Inputs: only coins the caller has already found spendable (plain
//!   payments, matured, at the confirmation floor, not locked by a pending
//!   payout; [`super::follow`] decides that), largest first, ties by
//!   outpoint, so the choice doesn't depend on the node's order. At most
//!   [`MAX_INPUTS`] inputs and [`MAX_TX_SIZE`] bytes.
//! - Outputs: the caller's, in its order, then one change output back to
//!   the service's address when above zero.
//! - The fee: the transaction's final size times the fee rate, found by
//!   rebuilding until it settles (as `kstd-pool pay` does), at most
//!   `max_fee`. Without `subtractfeefrom` it comes out of the change; with
//!   it, **Bitcoin Core's rule exactly**: divided equally among the listed
//!   outputs, the remainder (one base unit each) taken from the first
//!   listed; any listed output that would fall to zero or below refuses
//!   the call.

use keystead_common::{Amount, Encode};
use keystead_consensus::tx::MAX_TX_SIZE;
use keystead_consensus::{LockHash, OutPoint, OutputKind, Params, Tx, TxIn, TxOut, Witness};

use crate::payout::PayoutKey;

/// Inputs one payout spends at most (Core's pools split big batches too;
/// the operator consolidates small coins with `kstd-payout consolidate`).
pub const MAX_INPUTS: usize = 500;
/// Outputs one call may pay (payout plan Q7).
pub const MAX_OUTPUTS: usize = 500;
/// The highest fee rate taken, in base units per byte (as `kstd-pool pay`).
pub const MAX_FEE_RATE: u64 = 1_000;
/// Fee rounds before giving up: the fee depends on the size, which depends
/// on the inputs the fee needs.
const FEE_ROUNDS: usize = 8;

/// Why a payout couldn't be built. Each maps to Core's error code
/// ([`BuildError::code`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
    #[error("no outputs to pay")]
    NoOutputs,
    #[error("at most {MAX_OUTPUTS} outputs per call")]
    TooManyOutputs,
    #[error("Invalid amount: an output must pay more than zero")]
    ZeroOutput,
    #[error("Insufficient funds")]
    InsufficientFunds,
    #[error("Transaction too large: split the payout into smaller calls")]
    TooLarge,
    #[error("The transaction amount is too small to pay the fee")]
    TooSmallForFee,
    #[error("the fee rate is over {MAX_FEE_RATE} base units per byte")]
    FeeRateTooHigh,
    #[error("the fee would be over the configured maximum per transaction")]
    FeeOverMax,
    #[error("Invalid parameter, subtractfeefrom names an output twice or one that isn't paid")]
    BadSubtract,
    #[error("signing failed: {0}")]
    Sign(String),
    #[error("the payout key was loaded for another network")]
    WrongNetwork,
}

impl BuildError {
    /// Bitcoin Core's error code for this refusal.
    pub fn code(&self) -> i32 {
        match self {
            BuildError::InsufficientFunds | BuildError::TooSmallForFee => -6,
            BuildError::NoOutputs | BuildError::TooManyOutputs | BuildError::BadSubtract => -8,
            BuildError::ZeroOutput => -3,
            BuildError::TooLarge
            | BuildError::FeeRateTooHigh
            | BuildError::FeeOverMax
            | BuildError::Sign(_)
            | BuildError::WrongNetwork => -4,
        }
    }
}

/// A coin the payout may spend: already judged spendable by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendableCoin {
    pub outpoint: OutPoint,
    pub amount: u64,
}

/// What to pay.
#[derive(Clone, Debug)]
pub struct PayoutRequest {
    /// Each output's lock and amount in base units, in the caller's order.
    pub outputs: Vec<(LockHash, u64)>,
    /// Indices into `outputs` that pay the fee (Core's `subtractfeefrom`),
    /// in the order the caller listed them.
    pub subtract_from: Vec<usize>,
    /// Base units per byte (at least the node's minimum relay fee).
    pub fee_rate: u64,
    /// The most one transaction's fee may be.
    pub max_fee: u64,
}

/// A signed payout.
#[derive(Clone, Debug)]
pub struct BuiltPayout {
    pub tx: Tx,
    /// What each requested output actually pays (less its part of the fee
    /// when it was listed in `subtract_from`), in the request's order.
    pub paid: Vec<u64>,
    pub fee: u64,
    pub change: u64,
    /// The coins spent.
    pub inputs: Vec<SpendableCoin>,
}

/// Builds and signs the payout of `request` from `coins` of `key`'s
/// address.
pub fn build_payout(
    request: &PayoutRequest,
    coins: &[SpendableCoin],
    key: &PayoutKey,
    params: &Params,
) -> Result<BuiltPayout, BuildError> {
    // The key's network decides whether a plain file was allowed (never on
    // mainnet): it must be the network the payout is for (review M2).
    if key.network() != params.network {
        return Err(BuildError::WrongNetwork);
    }
    if request.outputs.is_empty() {
        return Err(BuildError::NoOutputs);
    }
    if request.outputs.len() > MAX_OUTPUTS {
        return Err(BuildError::TooManyOutputs);
    }
    if request.outputs.iter().any(|(_, amount)| *amount == 0) {
        return Err(BuildError::ZeroOutput);
    }
    if request.fee_rate > MAX_FEE_RATE {
        return Err(BuildError::FeeRateTooHigh);
    }
    let mut seen = std::collections::BTreeSet::new();
    for &i in &request.subtract_from {
        if i >= request.outputs.len() || !seen.insert(i) {
            return Err(BuildError::BadSubtract);
        }
    }
    let total_out = request
        .outputs
        .iter()
        .try_fold(0u64, |s, (_, a)| s.checked_add(*a))
        .ok_or(BuildError::InsufficientFunds)?;
    // One entry per coin, whatever the node listed (review L8): a coin
    // listed twice with different amounts refuses the lot.
    let mut by_outpoint = std::collections::BTreeMap::new();
    for c in coins {
        if let Some(amount) = by_outpoint.insert(c.outpoint, c.amount) {
            if amount != c.amount {
                return Err(BuildError::InsufficientFunds);
            }
        }
    }
    let mut usable: Vec<SpendableCoin> = by_outpoint
        .into_iter()
        .map(|(outpoint, amount)| SpendableCoin { outpoint, amount })
        .collect();
    usable.sort_by(|a, b| b.amount.cmp(&a.amount).then(a.outpoint.cmp(&b.outpoint)));

    let subtracting = !request.subtract_from.is_empty();
    let mut fee = 0u64;
    for _ in 0..FEE_ROUNDS {
        if fee > request.max_fee {
            return Err(BuildError::FeeOverMax);
        }
        let paid = paid_after_fee(request, fee)?;
        // Without subtractfeefrom the inputs cover the outputs and the fee;
        // with it, the outputs already gave the fee up.
        let needed = if subtracting {
            total_out
        } else {
            total_out
                .checked_add(fee)
                .ok_or(BuildError::InsufficientFunds)?
        };
        let mut chosen = Vec::new();
        let mut held = 0u64;
        for coin in &usable {
            if held >= needed {
                break;
            }
            if chosen.len() >= MAX_INPUTS {
                return Err(BuildError::TooLarge);
            }
            held = held
                .checked_add(coin.amount)
                .ok_or(BuildError::InsufficientFunds)?;
            chosen.push(*coin);
        }
        if held < needed {
            return Err(BuildError::InsufficientFunds);
        }
        let change = held - needed;
        let tx = sign(request, &paid, &chosen, change, key, params)?;
        let size = tx.to_bytes().len();
        if size > MAX_TX_SIZE {
            return Err(BuildError::TooLarge);
        }
        let wanted = (size as u64).saturating_mul(request.fee_rate.max(1));
        if fee >= wanted {
            return Ok(BuiltPayout {
                tx,
                paid,
                fee,
                change,
                inputs: chosen,
            });
        }
        fee = wanted;
    }
    Err(BuildError::InsufficientFunds)
}

/// Each output's amount after its part of `fee` (Core's subtractfeefrom).
fn paid_after_fee(request: &PayoutRequest, fee: u64) -> Result<Vec<u64>, BuildError> {
    let mut paid: Vec<u64> = request.outputs.iter().map(|(_, a)| *a).collect();
    let n = request.subtract_from.len() as u64;
    if n == 0 {
        return Ok(paid);
    }
    // Bitcoin Core's rule (CreateTransactionInternal): each listed output
    // gives up an equal share, and the first of them in output order also
    // gives up the whole remainder (review L1).
    let share = fee / n;
    let remainder = fee % n;
    let mut first = true;
    for (i, amount) in paid.iter_mut().enumerate() {
        if !request.subtract_from.contains(&i) {
            continue;
        }
        let part = if first { share + remainder } else { share };
        first = false;
        // Falling to zero or below refuses the call.
        if *amount <= part {
            return Err(BuildError::TooSmallForFee);
        }
        *amount -= part;
    }
    Ok(paid)
}

/// The transaction paying `paid` from `coins`, change back to the key's
/// address, signed.
fn sign(
    request: &PayoutRequest,
    paid: &[u64],
    coins: &[SpendableCoin],
    change: u64,
    key: &PayoutKey,
    params: &Params,
) -> Result<Tx, BuildError> {
    let mut outputs: Vec<TxOut> = request
        .outputs
        .iter()
        .zip(paid)
        .map(|((lock, _), amount)| TxOut::pay(Amount::from_units(*amount), *lock))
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
        key.sign_input(&mut tx, i, &spent, params)
            .map_err(|e| BuildError::Sign(e.to_string()))?;
    }
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Hash256;
    use keystead_consensus::validate::{check_tx, check_tx_inputs, UtxoEntry};
    use keystead_consensus::{MemoryUtxos, Network};
    use proptest::prelude::*;

    fn key() -> PayoutKey {
        PayoutKey::from_secret(
            keystead_wallet_core::SecretKey::from_bytes(&[9; 32]).unwrap(),
            Network::Regtest,
        )
    }

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn coin(n: u8, amount: u64) -> SpendableCoin {
        SpendableCoin {
            outpoint: OutPoint {
                txid: Hash256([n; 32]),
                vout: 0,
            },
            amount,
        }
    }

    fn lock(n: u8) -> LockHash {
        LockHash([n; 32])
    }

    fn request(outputs: &[(u8, u64)], subtract: &[usize]) -> PayoutRequest {
        PayoutRequest {
            outputs: outputs.iter().map(|&(n, a)| (lock(n), a)).collect(),
            subtract_from: subtract.to_vec(),
            fee_rate: 1,
            max_fee: 10_000_000,
        }
    }

    /// Every built payout passes consensus' own checks against the coins
    /// it spends, and adds up: inputs = outputs + fee.
    fn check_valid(built: &BuiltPayout, coins: &[SpendableCoin]) {
        let key = key();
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
        check_tx(&built.tx).unwrap();
        let fee = check_tx_inputs(&built.tx, &view, 10, params()).unwrap();
        assert_eq!(fee.units(), built.fee);
        let ins: u64 = built.inputs.iter().map(|c| c.amount).sum();
        let outs: u64 = built.tx.outputs.iter().map(|o| o.amount.units()).sum();
        assert_eq!(ins, outs + built.fee);
        assert!(built.fee >= built.tx.to_bytes().len() as u64);
    }

    #[test]
    fn without_subtract_the_fee_comes_from_the_change() {
        let coins = [coin(1, 1_000_000_000), coin(2, 50_000_000)];
        let built = build_payout(
            &request(&[(7, 300_000_000), (8, 200_000_000)], &[]),
            &coins,
            &key(),
            params(),
        )
        .unwrap();
        assert_eq!(built.paid, vec![300_000_000, 200_000_000]);
        assert_eq!(built.inputs, vec![coins[0]]);
        assert_eq!(built.change, 1_000_000_000 - 500_000_000 - built.fee);
        assert_eq!(built.tx.outputs.last().unwrap().lock, key().lock());
        check_valid(&built, &coins);
    }

    /// Core's subtractfeefrom: the fee split equally among the listed
    /// outputs, the remainder one unit each from the first listed.
    #[test]
    fn subtract_splits_the_fee_as_core_does() {
        let r = request(&[(7, 1_000), (8, 1_000), (9, 1_000)], &[2, 0]);
        // A fee of 7 over two outputs: 3 each, and the first of them in
        // output order (output 0) also pays the remainder, as Core.
        assert_eq!(paid_after_fee(&r, 7).unwrap(), vec![996, 1_000, 997]);
        let three = request(&[(7, 1_000), (8, 1_000), (9, 1_000)], &[0, 1, 2]);
        assert_eq!(paid_after_fee(&three, 8).unwrap(), vec![996, 998, 998]);
        assert_eq!(paid_after_fee(&r, 0).unwrap(), vec![1_000, 1_000, 1_000]);
        // Falling to zero refuses the call.
        let small = request(&[(7, 3), (8, 1_000)], &[0]);
        assert_eq!(paid_after_fee(&small, 3), Err(BuildError::TooSmallForFee));
        let coins = [coin(1, 1_000_000_000)];
        let built = build_payout(
            &request(&[(7, 300_000_000), (8, 200_000_000)], &[0, 1]),
            &coins,
            &key(),
            params(),
        )
        .unwrap();
        assert_eq!(built.paid.iter().sum::<u64>() + built.fee, 500_000_000);
        assert_eq!(built.change, 500_000_000);
        check_valid(&built, &coins);
    }

    #[test]
    fn refusals() {
        let coins = [coin(1, 100_000)];
        let k = key();
        let p = params();
        assert_eq!(
            build_payout(&request(&[], &[]), &coins, &k, p).unwrap_err(),
            BuildError::NoOutputs
        );
        assert_eq!(
            build_payout(&request(&[(7, 0)], &[]), &coins, &k, p).unwrap_err(),
            BuildError::ZeroOutput
        );
        assert_eq!(
            build_payout(&request(&[(7, 200_000)], &[]), &coins, &k, p).unwrap_err(),
            BuildError::InsufficientFunds
        );
        assert_eq!(
            build_payout(&request(&[(7, 1)], &[1]), &coins, &k, p).unwrap_err(),
            BuildError::BadSubtract
        );
        assert_eq!(
            build_payout(&request(&[(7, 1), (8, 1)], &[0, 0]), &coins, &k, p).unwrap_err(),
            BuildError::BadSubtract
        );
        let mut r = request(&[(7, 1_000)], &[]);
        r.fee_rate = MAX_FEE_RATE + 1;
        assert_eq!(
            build_payout(&r, &coins, &k, p).unwrap_err(),
            BuildError::FeeRateTooHigh
        );
        let mut r = request(&[(7, 1_000)], &[]);
        r.max_fee = 10;
        assert_eq!(
            build_payout(&r, &coins, &k, p).unwrap_err(),
            BuildError::FeeOverMax
        );
        let many: Vec<(u8, u64)> = (0..=MAX_OUTPUTS).map(|i| ((i % 250) as u8, 1)).collect();
        assert_eq!(
            build_payout(&request(&many, &[]), &coins, &k, p).unwrap_err(),
            BuildError::TooManyOutputs
        );
        assert_eq!(
            build_payout(
                &request(&[(7, 1)], &[]),
                &coins,
                &k,
                Network::Testnet.params()
            )
            .unwrap_err(),
            BuildError::WrongNetwork
        );
        assert_eq!(BuildError::InsufficientFunds.code(), -6);
        assert_eq!(BuildError::TooLarge.code(), -4);
    }

    /// The largest coins go first, ties by outpoint, whatever the order
    /// they are listed in; a coin listed twice is spent once.
    #[test]
    fn coin_choice_is_deterministic() {
        let a = [
            coin(3, 500),
            coin(1, 900_000),
            coin(2, 900_000),
            coin(2, 900_000),
        ];
        let mut b = a;
        b.reverse();
        let r = request(&[(7, 1_000_000)], &[]);
        let x = build_payout(&r, &a, &key(), params()).unwrap();
        let y = build_payout(&r, &b, &key(), params()).unwrap();
        assert_eq!(x.inputs, vec![coin(1, 900_000), coin(2, 900_000)]);
        assert_eq!(x.tx.txid(), y.tx.txid());
    }

    #[test]
    fn too_many_small_coins_is_too_large() {
        let coins: Vec<SpendableCoin> = (0..600u32)
            .map(|i| SpendableCoin {
                outpoint: OutPoint {
                    txid: Hash256([7; 32]),
                    vout: i,
                },
                amount: 1_000,
            })
            .collect();
        assert_eq!(
            build_payout(&request(&[(7, 550_000)], &[]), &coins, &key(), params()).unwrap_err(),
            BuildError::TooLarge
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        /// For any outputs and any subtractfeefrom choice, a payout that
        /// builds pays each output exactly what Core would, never more than
        /// asked, and inputs = outputs + fee.
        #[test]
        fn payouts_add_up(
            amounts in proptest::collection::vec(1_000u64..2_000_000_000, 1..6),
            subtract_mask in 0u8..64,
            coin_amounts in proptest::collection::vec(1_000u64..5_000_000_000, 1..8),
        ) {
            let outputs: Vec<(u8, u64)> =
                amounts.iter().enumerate().map(|(i, &a)| (i as u8 + 10, a)).collect();
            let subtract: Vec<usize> =
                (0..outputs.len()).filter(|i| subtract_mask & (1 << i) != 0).collect();
            let coins: Vec<SpendableCoin> =
                coin_amounts.iter().enumerate().map(|(i, &a)| coin(i as u8 + 1, a)).collect();
            if let Ok(built) = build_payout(&request(&outputs, &subtract), &coins, &key(), params()) {
                for (i, (&asked, &paid)) in amounts.iter().zip(&built.paid).enumerate() {
                    if subtract.contains(&i) {
                        prop_assert!(paid < asked);
                    } else {
                        prop_assert_eq!(paid, asked);
                    }
                }
                let given_up: u64 = amounts.iter().zip(&built.paid).map(|(a, p)| a - p).sum();
                if !subtract.is_empty() {
                    prop_assert_eq!(given_up, built.fee);
                }
                check_valid(&built, &coins);
            }
        }
    }
}
