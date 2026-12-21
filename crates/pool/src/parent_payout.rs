//! Paying the parent coins (docs/design/merged-mining-pool.md §3;
//! docs/plans/asic-lanes.md, B3): a
//! reserved plan from the parent ledger, paid in one batch from the
//! pool's address on that chain, signed with the operator's hot key for
//! that chain. Test networks only: KSTD's payouts run on mainnet with an
//! encrypted key (payout plan §4.2), but a parent key is still a plain
//! file, so parent payouts stay refused on mainnet until it can be
//! encrypted too (a follow-up for the owner; merged mining with real
//! parents is not on mainnet yet either).
//!
//! The key is a file the operator makes on the pool machine (`kstd-pool
//! parent key --coin btc --network testnet --out btc-payout.secret`: the
//! same 64-hex-digit format as `kstd-keytool new-key`). Its address is the
//! pool's `--btc-address`/`--ltc-address`, which parent coinbases pay. It
//! holds the pool's hot balance in that coin only; the funds' outputs go to
//! the fund addresses given for that chain, and the pool never holds a fund
//! key.
//!
//! Signing is rust-bitcoin's (BIP143 for P2WPKH; Litecoin's segwit
//! transactions are the same format), never our own: the pool only chooses
//! the coins and the outputs. Before anything is signed, what the pool's
//! address holds is checked against everything the parent ledger owes in
//! that coin: a shortfall stops payouts until the two are reconciled, as
//! custody's reconciliation does. Every output is checked against the plan
//! and its address against the coin's network.

use std::path::Path;

use keystead_btc::bitcoin::{
    self, absolute::LockTime, consensus::encode::serialize_hex, ecdsa, hashes::Hash as _,
    secp256k1, sighash::SighashCache, transaction::Version, Amount, CompressedPublicKey,
    EcdsaSighashType, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Witness,
};
use keystead_consensus::Network;
use keystead_wallet_core::SecretKey;
use zeroize::Zeroizing;

use crate::parent_chain::ParentCoin;
pub use crate::parent_ledger::DUST;
use crate::parent_ledger::{ParentMerge, ParentPlan, Payee, PARENT_COINBASE_MATURITY};

/// A key file larger than this isn't one.
const MAX_KEY_FILE_BYTES: u64 = 256;
/// Inputs one batch spends at most.
pub const MAX_INPUTS: usize = 500;
/// The highest fee rate taken, in base units per virtual byte: a typo
/// would otherwise take it out of the miners' outputs.
pub const MAX_FEE_RATE: u64 = 1_000;
/// The most of the miners' outputs the network fee may take, in basis
/// points: a cap on the total, as `MAX_FEE_RATE` caps the rate (a batch of
/// many inputs at a high rate could otherwise take far more).
pub const MAX_FEE_SHARE_BP: u64 = 500;
/// Virtual sizes for the fee: a P2WPKH input (41 bytes plus its witness at
/// a quarter, rounded up), and the transaction's own overhead (version,
/// counts, lock time, segwit marker).
const INPUT_VBYTES: u64 = 68;
const OVERHEAD_VBYTES: u64 = 11;

#[derive(Debug, thiserror::Error)]
pub enum ParentPayoutError {
    #[error(
        "parent-coin payouts are refused on mainnet for now: the BTC and LTC payout keys are \
         plain files, and mainnet payouts need an encrypted key (a follow-up, payout plan §4)"
    )]
    Mainnet,
    #[error("can't read the key file: {0}")]
    Read(#[from] std::io::Error),
    #[error("the key file doesn't hold a key (64 hex digits)")]
    NotAKey,
    #[error("the {coin} address holds {held} spendable but the ledger owes {owed}: payouts stop until the two are reconciled")]
    Shortfall {
        coin: &'static str,
        held: u64,
        owed: u64,
    },
    #[error("not enough spendable coins for the plan and its fee")]
    NotEnough,
    #[error("the batch would need more than {MAX_INPUTS} coins (at most {MAX_INPUTS} coins per batch): merge them first with `parent merge`")]
    TooManyCoins,
    #[error("there are fewer than two spendable coins to merge")]
    NothingToMerge,
    #[error("the merge's fee is more than the miners' balances can be charged")]
    MergeFee,
    #[error("the fee rate is over {MAX_FEE_RATE} per virtual byte")]
    FeeRateTooHigh,
    #[error("a miner's output can't cover its part of the fee")]
    FeeTooLarge,
    #[error("the network fee would take more than 5% of the miners' payout: lower the fee rate or wait for a larger batch")]
    FeeShare,
    #[error("the coins would leave change too small to keep, and there is no other coin to add: wait for more coins")]
    DustChange,
    #[error("a coin the plan's earlier send spent is no longer unspent: that transaction may have gone through, so check the parent chain (and `parent paid`) before sending again")]
    ConflictGone,
    #[error("the plan's output {0} has an address that isn't this coin's: {1}")]
    BadAddress(String, String),
    #[error("the plan is for another coin")]
    WrongCoin,
    #[error("the plan's fee output pays the pool's own address: the fee must leave it")]
    FeeToPool,
    #[error("a coin is listed twice")]
    Duplicate,
    #[error("signing failed: {0}")]
    Sign(String),
}

/// The pool's hot key on a parent chain. Never printed.
pub struct ParentKey {
    secret: SecretKey,
    public: secp256k1::PublicKey,
}

impl std::fmt::Debug for ParentKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParentKey")
            .field("public", &self.public)
            .finish()
    }
}

impl ParentKey {
    /// A new random key (for `kstd-pool parent key`).
    pub fn generate() -> Result<ParentKey, ParentPayoutError> {
        let secret = SecretKey::generate().map_err(|_| ParentPayoutError::NotAKey)?;
        ParentKey::from_secret(secret)
    }

    /// Reads the key in `path` (64 hex digits).
    pub fn load(path: &Path, network: Network) -> Result<ParentKey, ParentPayoutError> {
        if network == Network::Mainnet {
            return Err(ParentPayoutError::Mainnet);
        }
        use std::io::Read;
        let mut bytes = Zeroizing::new(Vec::new());
        std::fs::File::open(path)?
            .take(MAX_KEY_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_KEY_FILE_BYTES {
            return Err(ParentPayoutError::NotAKey);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| ParentPayoutError::NotAKey)?;
        let secret = SecretKey::from_hex(text.trim()).map_err(|_| ParentPayoutError::NotAKey)?;
        ParentKey::from_secret(secret)
    }

    fn from_secret(secret: SecretKey) -> Result<ParentKey, ParentPayoutError> {
        let secp = secp256k1::Secp256k1::signing_only();
        let public = secret.with_secret_bytes(|b| {
            secp256k1::SecretKey::from_slice(b)
                .map(|sk| secp256k1::PublicKey::from_secret_key(&secp, &sk))
                .map_err(|_| ParentPayoutError::NotAKey)
        })?;
        Ok(ParentKey { secret, public })
    }

    /// The key as its file holds it.
    pub fn to_hex(&self) -> Zeroizing<String> {
        self.secret.to_hex()
    }

    /// The P2WPKH script this key spends.
    pub fn script(&self) -> ScriptBuf {
        ScriptBuf::new_p2wpkh(&CompressedPublicKey(self.public).wpubkey_hash())
    }

    /// The key's address on `coin`'s parent network for `network`.
    pub fn address(&self, coin: ParentCoin, network: Network) -> Result<String, ParentPayoutError> {
        if network == Network::Mainnet {
            return Err(ParentPayoutError::Mainnet);
        }
        match coin {
            ParentCoin::Btc => {
                let net = if network == Network::Regtest {
                    bitcoin::Network::Regtest
                } else {
                    // testnet4 shares testnet's address prefixes.
                    bitcoin::Network::Testnet
                };
                Ok(bitcoin::Address::p2wpkh(&CompressedPublicKey(self.public), net).to_string())
            }
            ParentCoin::Ltc => keystead_btc::ltc_address(
                &self.script(),
                keystead_btc::LitecoinNetwork::for_keystead(network),
            )
            .ok_or(ParentPayoutError::NotAKey),
        }
    }
}

/// One unspent coin of the pool's address, as the parent's node lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentUtxo {
    pub txid: Txid,
    pub vout: u32,
    pub amount: u64,
    pub height: u64,
    pub coinbase: bool,
    pub script: ScriptBuf,
}

impl ParentUtxo {
    /// Spendable in the next block: its script is the key's, and a coinbase
    /// has matured.
    fn spendable(&self, key_script: &ScriptBuf, tip: u64) -> bool {
        &self.script == key_script
            && (!self.coinbase || (tip + 1).saturating_sub(self.height) >= PARENT_COINBASE_MATURITY)
    }
}

/// A signed batch, ready for `sendrawtransaction`.
#[derive(Clone, Debug)]
pub struct SignedParentPayout {
    pub tx: Transaction,
    pub hex: String,
    pub fee: u64,
    pub change: u64,
    /// Each output as paid (a miner's less its part of the fee).
    pub paid: Vec<(String, u64)>,
    /// Change too small to keep, given to the network fee (in `fee`) and
    /// owed by the LP fund's part: see [`ParentPlan::burned`].
    pub burned: u64,
}

/// What the ledger owes that should still be on chain: everything owed,
/// less each sent plan whose coins are no longer in `utxos` (the confirmed
/// coin set the node scanned), since its transaction is in a block and has
/// taken those coins, though `parent paid` hasn't recorded it yet (review
/// of part B, finding 7).
pub fn owed_on_chain<'a>(
    owed: u64,
    sent: impl IntoIterator<Item = &'a ParentPlan>,
    utxos: &[ParentUtxo],
) -> u64 {
    let unspent: std::collections::BTreeSet<(String, u32)> =
        utxos.iter().map(|u| (u.txid.to_string(), u.vout)).collect();
    // Mined, a plan's coins took its total and the dust it gave to the fee.
    sent.into_iter()
        .filter(|p| {
            let coins = plan_coins(p);
            !coins.is_empty() && coins.iter().all(|i| !unspent.contains(i))
        })
        .fold(owed, |left, p| {
            left.saturating_sub(p.total.saturating_add(p.burned))
        })
}

/// The coins every send of `plan` spends: those `unsend` kept, once it has
/// been set aside, or else its one send's. Spent, they show one of its
/// sends was mined: only the pool's key spends them, and only for this
/// plan. A plan sent again by an older build may have spent more coins
/// besides; these are the ones every send shares (second re-review, 5).
pub fn plan_coins(plan: &ParentPlan) -> &[(String, u32)] {
    match &plan.sent {
        Some(s) if plan.conflicts.is_empty() => &s.inputs,
        _ => &plan.conflicts,
    }
}

/// How deep a plan's mined send must be before `parent paid` records it:
/// a parent-chain reorg shallower than this can't undo a payout the ledger
/// has already let go of (second re-review, finding 6).
pub const PAID_DEPTH: u64 = 6;
/// How many blocks back from the tip `parent paid` looks for the send.
pub const PAID_SEARCH_BLOCKS: u64 = 2_016;

/// What `parent paid` asks of the parent's node.
pub trait PaidChain {
    /// Whether `txid` waits in the node's mempool.
    fn waiting(&self, txid: &str) -> Result<bool, String>;
    /// Whether the coin `txid:vout` is unspent.
    fn coin_unspent(&self, txid: &str, vout: u32) -> Result<bool, String>;
    /// The first of `txids` found in the last `back` blocks, and its
    /// confirmations (1 in the tip block).
    fn mined(&self, txids: &[&str], back: u64) -> Result<Option<(String, u64)>, String>;
}

/// Why a plan can't be recorded as paid yet.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NotPaid {
    #[error("the plan hasn't been sent")]
    NotSent,
    #[error("{0} is still waiting to be mined")]
    Waiting(String),
    #[error("no send of the plan is in a block yet: {unspent} of its {of} coins are unspent")]
    Unspent { unspent: usize, of: usize },
    #[error("{txid} has {depth} of the {PAID_DEPTH} confirmations needed: try again later")]
    Shallow { txid: String, depth: u64 },
    #[error("the plan's coins are spent, but none of its sends is in the last {PAID_SEARCH_BLOCKS} blocks: check by hand")]
    NotFound,
    #[error("{0}")]
    Node(String),
}

/// Whether `plan` is paid: none of its sends (the current one and any
/// `unsend` set aside) waits, all of [`plan_coins`] are spent, and the
/// send that spent them is `PAID_DEPTH` deep. Whichever send was mined
/// (re-review of part B, M1).
pub fn paid_ready(plan: &ParentPlan, chain: &impl PaidChain) -> Result<(), NotPaid> {
    let coins = plan_coins(plan);
    if coins.is_empty() {
        return Err(NotPaid::NotSent);
    }
    let txids: Vec<&str> = plan
        .sent
        .iter()
        .map(|s| s.txid.as_str())
        .chain(plan.earlier.iter().map(String::as_str))
        .collect();
    for txid in &txids {
        if chain.waiting(txid).map_err(NotPaid::Node)? {
            return Err(NotPaid::Waiting(txid.to_string()));
        }
    }
    let mut unspent = 0;
    for (txid, vout) in coins {
        if chain.coin_unspent(txid, *vout).map_err(NotPaid::Node)? {
            unspent += 1;
        }
    }
    if unspent > 0 {
        return Err(NotPaid::Unspent {
            unspent,
            of: coins.len(),
        });
    }
    match chain
        .mined(&txids, PAID_SEARCH_BLOCKS)
        .map_err(NotPaid::Node)?
    {
        None => Err(NotPaid::NotFound),
        Some((txid, depth)) if depth < PAID_DEPTH => Err(NotPaid::Shallow { txid, depth }),
        Some(_) => Ok(()),
    }
}

/// The reconciliation check before every batch: the spendable coins at
/// the pool's address must cover `owed` (as [`owed_on_chain`] gives it).
/// Returns what is held; the caller reports any surplus.
pub fn check_reserves(
    coin: ParentCoin,
    utxos: &[ParentUtxo],
    key: &ParentKey,
    tip: u64,
    owed: u64,
) -> Result<u64, ParentPayoutError> {
    let unique: std::collections::BTreeSet<(Txid, u32)> =
        utxos.iter().map(|u| (u.txid, u.vout)).collect();
    if unique.len() != utxos.len() {
        return Err(ParentPayoutError::Duplicate);
    }
    let script = key.script();
    let held = utxos
        .iter()
        .filter(|u| u.spendable(&script, tip))
        .fold(0u64, |s, u| s.saturating_add(u.amount));
    if held < owed {
        return Err(ParentPayoutError::Shortfall {
            coin: coin.ticker(),
            held,
            owed,
        });
    }
    Ok(held)
}

fn output_vbytes(script: &ScriptBuf) -> u64 {
    // Value, the script's length byte, the script.
    8 + 1 + script.len() as u64
}

/// Builds and signs the batch paying `plan` from `utxos` of `key`'s
/// address at `fee_rate` (base units per virtual byte): the largest coins
/// first, the network fee taken from the miners' outputs in proportion
/// (the funds' outputs paid in full, as on KSTD, ADR 0099 #3), the change
/// back to the key's address. `lp_owed` is what the part bearing dust
/// change holds ([`crate::parent_ledger::ParentLedger::dust_payer_owed`]:
/// the LP fund's, or an independent pool's operator's).
// Each argument is a separate input the batch is checked against; a
// struct to carry them would only move the list.
#[allow(clippy::too_many_arguments)]
pub fn build(
    plan: &ParentPlan,
    coin: ParentCoin,
    network: Network,
    utxos: &[ParentUtxo],
    key: &ParentKey,
    tip: u64,
    fee_rate: u64,
    lp_owed: u64,
) -> Result<SignedParentPayout, ParentPayoutError> {
    if network == Network::Mainnet {
        return Err(ParentPayoutError::Mainnet);
    }
    if plan.coin != coin {
        return Err(ParentPayoutError::WrongCoin);
    }
    if fee_rate > MAX_FEE_RATE {
        return Err(ParentPayoutError::FeeRateTooHigh);
    }
    let fee_rate = fee_rate.max(1);
    // An earlier send's coins come first and are all spent again, so the
    // two transactions conflict and only one can ever be mined (review of
    // part B, finding 3).
    for (txid, vout) in &plan.conflicts {
        if !utxos
            .iter()
            .any(|u| u.txid.to_string() == *txid && u.vout == *vout)
        {
            return Err(ParentPayoutError::ConflictGone);
        }
    }
    // Every output's address checked for this coin's network again.
    let mut outputs = Vec::with_capacity(plan.outputs.len());
    for o in &plan.outputs {
        let script = coin
            .payout_script(network, &o.address)
            .map_err(|e| ParentPayoutError::BadAddress(o.address.clone(), e))?;
        outputs.push((o, ScriptBuf::from(script)));
    }
    let key_script = key.script();
    // Paid to the pool's own address, an independent pool's fee would read
    // as change and never leave what the ledger owes (payout plan §4.1).
    if outputs
        .iter()
        .any(|(o, s)| o.payee == Payee::Operator && *s == key_script)
    {
        return Err(ParentPayoutError::FeeToPool);
    }
    let mut coins: Vec<&ParentUtxo> = utxos
        .iter()
        .filter(|u| u.spendable(&key_script, tip))
        .collect();
    let earlier = |u: &ParentUtxo| {
        plan.conflicts
            .iter()
            .any(|(t, v)| u.txid.to_string() == *t && u.vout == *v)
    };
    coins.sort_by(|a, b| {
        earlier(b)
            .cmp(&earlier(a))
            .then(b.amount.cmp(&a.amount))
            .then(a.txid.cmp(&b.txid))
            .then(a.vout.cmp(&b.vout))
    });
    // Everything spendable would cover the plan, but not the largest
    // MAX_INPUTS coins: a merge is needed, not more coins.
    let all_cover = coins.iter().fold(0u64, |s, u| s.saturating_add(u.amount)) >= plan.total;
    let capped = coins.len() > MAX_INPUTS;
    coins.truncate(MAX_INPUTS);
    let must = coins.iter().filter(|u| earlier(u)).count();
    if must < plan.conflicts.len() {
        // An earlier coin was not spendable or fell past the input cap.
        return Err(ParentPayoutError::ConflictGone);
    }

    let outputs_vbytes: u64 =
        outputs.iter().map(|(_, s)| output_vbytes(s)).sum::<u64>() + output_vbytes(&key_script);
    // Choose coins until they cover the plan (the fee comes out of the
    // miners' outputs, so the inputs need cover only the plan) with change
    // of none or at least DUST. A resend spends exactly the earlier send's
    // coins (they covered the plan then), so every send of a plan has the
    // same change. Change too small to keep goes to the network fee only if
    // the LP fund's unpaid part can take it, since the ledger then takes it
    // from there (the LP fund bears it, ADR 0111); otherwise the address would be left
    // short of what the ledger owes (reviews of part B, finding 4 and L1).
    let mut chosen = 0usize;
    let mut sum = 0u64;
    let mut burned = 0u64;
    let fee = loop {
        let fee = (OVERHEAD_VBYTES + INPUT_VBYTES * chosen as u64 + outputs_vbytes)
            .saturating_mul(fee_rate);
        let change = sum.checked_sub(plan.total);
        let exhausted = if must > 0 {
            chosen == must
        } else {
            chosen == coins.len()
        };
        match change {
            Some(c) if chosen > 0 && chosen >= must && (c == 0 || c >= DUST) => break fee,
            Some(c) if chosen > 0 && exhausted && c <= lp_owed => {
                burned = c;
                break fee;
            }
            _ => {}
        }
        if exhausted && chosen > 0 {
            return Err(if sum >= plan.total {
                ParentPayoutError::DustChange
            } else if must > 0 {
                ParentPayoutError::ConflictGone
            } else if capped && all_cover {
                ParentPayoutError::TooManyCoins
            } else {
                ParentPayoutError::NotEnough
            });
        }
        let Some(c) = coins.get(chosen) else {
            return Err(if capped && all_cover {
                ParentPayoutError::TooManyCoins
            } else {
                ParentPayoutError::NotEnough
            });
        };
        sum = sum.saturating_add(c.amount);
        chosen += 1;
    };
    // The miners' parts of the fee, by amount: rounded down, the remainder
    // from the largest miner output.
    let miners_total: u64 = outputs
        .iter()
        .filter(|(o, _)| matches!(o.payee, Payee::Miner(_)))
        .map(|(o, _)| o.amount)
        .sum();
    if miners_total == 0 {
        return Err(ParentPayoutError::FeeTooLarge);
    }
    if u128::from(fee) * 10_000 > u128::from(miners_total) * u128::from(MAX_FEE_SHARE_BP) {
        return Err(ParentPayoutError::FeeShare);
    }
    let mut parts: Vec<u64> = outputs
        .iter()
        .map(|(o, _)| match o.payee {
            Payee::Miner(_) => {
                (u128::from(fee) * u128::from(o.amount) / u128::from(miners_total)) as u64
            }
            _ => 0,
        })
        .collect();
    let assigned: u64 = parts.iter().sum();
    if let Some((i, _)) = outputs
        .iter()
        .enumerate()
        .filter(|(_, (o, _))| matches!(o.payee, Payee::Miner(_)))
        .max_by_key(|(_, (o, _))| o.amount)
    {
        parts[i] += fee - assigned;
    }
    let mut tx_outputs = Vec::with_capacity(outputs.len() + 1);
    let mut paid = Vec::with_capacity(outputs.len());
    for ((o, script), part) in outputs.iter().zip(&parts) {
        let value = o
            .amount
            .checked_sub(*part)
            .filter(|v| *v >= DUST)
            .ok_or(ParentPayoutError::FeeTooLarge)?;
        tx_outputs.push(TxOut {
            value: Amount::from_sat(value),
            script_pubkey: script.clone(),
        });
        paid.push((o.address.clone(), value));
    }
    // None, at least DUST, or given to the fee as `burned`: the coin
    // choice above made sure.
    let change = sum - plan.total - burned;
    if change > 0 {
        tx_outputs.push(TxOut {
            value: Amount::from_sat(change),
            script_pubkey: key_script.clone(),
        });
    }
    let inputs: Vec<&ParentUtxo> = coins[..chosen].to_vec();
    let mut tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: inputs
            .iter()
            .map(|u| TxIn {
                previous_output: OutPoint {
                    txid: u.txid,
                    vout: u.vout,
                },
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            })
            .collect(),
        output: tx_outputs,
    };
    // Every unit accounted for: inputs = outputs + fee.
    let out_total: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
    if out_total + fee + burned != sum {
        return Err(ParentPayoutError::Sign("the batch doesn't add up".into()));
    }
    sign(&mut tx, &inputs, key)?;
    Ok(SignedParentPayout {
        hex: serialize_hex(&tx),
        tx,
        fee: fee + burned,
        change,
        paid,
        burned,
    })
}

/// A signed merge of the pool address's coins into one.
#[derive(Clone, Debug)]
pub struct SignedParentMerge {
    pub tx: Transaction,
    pub hex: String,
    pub fee: u64,
    /// The coins it spends: (txid as RPC shows it, output index).
    pub inputs: Vec<(String, u32)>,
    /// What the one output keeps.
    pub kept: u64,
}

/// Merges up to `max_coins` (at most [`MAX_INPUTS`]) of the smallest
/// spendable coins at `key`'s address into one coin back to it, so a
/// payout fits in one batch. Its network fee, at `fee_rate`, is the
/// miners' (charged by [`crate::parent_ledger::ParentLedger::begin_merge`]),
/// so it must be at most `chargeable`, and at most 5% of what it merges.
// Each argument is a separate input the merge is checked against.
#[allow(clippy::too_many_arguments)]
pub fn build_merge(
    network: Network,
    utxos: &[ParentUtxo],
    key: &ParentKey,
    tip: u64,
    fee_rate: u64,
    max_coins: usize,
    chargeable: u64,
) -> Result<SignedParentMerge, ParentPayoutError> {
    if network == Network::Mainnet {
        return Err(ParentPayoutError::Mainnet);
    }
    if fee_rate > MAX_FEE_RATE {
        return Err(ParentPayoutError::FeeRateTooHigh);
    }
    let fee_rate = fee_rate.max(1);
    let key_script = key.script();
    // A coin worth less than 20 times what spending it costs isn't worth
    // merging, and anyone can send the public address such dust: left out,
    // it can't make every merge too costly to send.
    let floor = INPUT_VBYTES.saturating_mul(fee_rate).saturating_mul(20);
    let mut coins: Vec<&ParentUtxo> = utxos
        .iter()
        .filter(|u| u.spendable(&key_script, tip) && u.amount >= floor)
        .collect();
    coins.sort_by(|a, b| {
        a.amount
            .cmp(&b.amount)
            .then(a.txid.cmp(&b.txid))
            .then(a.vout.cmp(&b.vout))
    });
    coins.truncate(max_coins.min(MAX_INPUTS));
    if coins.len() < 2 {
        return Err(ParentPayoutError::NothingToMerge);
    }
    let sum = coins.iter().fold(0u64, |s, u| s.saturating_add(u.amount));
    let fee = (OVERHEAD_VBYTES + INPUT_VBYTES * coins.len() as u64 + output_vbytes(&key_script))
        .saturating_mul(fee_rate);
    if fee > chargeable {
        return Err(ParentPayoutError::MergeFee);
    }
    if u128::from(fee) * 10_000 > u128::from(sum) * u128::from(MAX_FEE_SHARE_BP) {
        return Err(ParentPayoutError::FeeShare);
    }
    let kept = sum
        .checked_sub(fee)
        .filter(|k| *k >= DUST)
        .ok_or(ParentPayoutError::FeeShare)?;
    let mut tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: coins
            .iter()
            .map(|u| TxIn {
                previous_output: OutPoint {
                    txid: u.txid,
                    vout: u.vout,
                },
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Witness::new(),
            })
            .collect(),
        output: vec![TxOut {
            value: Amount::from_sat(kept),
            script_pubkey: key_script,
        }],
    };
    sign(&mut tx, &coins, key)?;
    Ok(SignedParentMerge {
        hex: serialize_hex(&tx),
        inputs: coins.iter().map(|u| (u.txid.to_string(), u.vout)).collect(),
        tx,
        fee,
        kept,
    })
}

/// What a waiting merge still leaves on chain beyond what the ledger owes:
/// its fee (already charged off the balances) while every coin it spends
/// is still in `utxos`, the confirmed set; nothing once it is in a block.
pub fn merge_on_chain(merge: Option<&ParentMerge>, utxos: &[ParentUtxo]) -> u64 {
    let Some(m) = merge else { return 0 };
    let unspent: std::collections::BTreeSet<(String, u32)> =
        utxos.iter().map(|u| (u.txid.to_string(), u.vout)).collect();
    if !m.inputs.is_empty() && m.inputs.iter().all(|i| unspent.contains(i)) {
        m.fee
    } else {
        0
    }
}

/// Signs every input (all P2WPKH of `key`) with rust-bitcoin's BIP143.
fn sign(
    tx: &mut Transaction,
    inputs: &[&ParentUtxo],
    key: &ParentKey,
) -> Result<(), ParentPayoutError> {
    let secp = secp256k1::Secp256k1::signing_only();
    let script = key.script();
    let mut witnesses = Vec::with_capacity(inputs.len());
    {
        let mut cache = SighashCache::new(&*tx);
        for (i, u) in inputs.iter().enumerate() {
            let hash = cache
                .p2wpkh_signature_hash(
                    i,
                    &script,
                    Amount::from_sat(u.amount),
                    EcdsaSighashType::All,
                )
                .map_err(|e| ParentPayoutError::Sign(e.to_string()))?;
            let message = secp256k1::Message::from_digest(hash.to_byte_array());
            let signature = key.secret.with_secret_bytes(|b| {
                secp256k1::SecretKey::from_slice(b)
                    .map(|sk| secp.sign_ecdsa(&message, &sk))
                    .map_err(|e| ParentPayoutError::Sign(e.to_string()))
            })?;
            let sig = ecdsa::Signature {
                signature,
                sighash_type: EcdsaSighashType::All,
            };
            witnesses.push(Witness::p2wpkh(&sig, &key.public));
        }
    }
    for (input, w) in tx.input.iter_mut().zip(witnesses) {
        input.witness = w;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parent_ledger::{ParentPlan, PlanOutput, SentPlan};
    use bitcoin::secp256k1::{ecdsa::Signature, Message, Secp256k1};

    fn key() -> ParentKey {
        let secret = SecretKey::from_hex(&"11".repeat(32)).unwrap();
        ParentKey::from_secret(secret).unwrap()
    }

    fn utxo(n: u8, amount: u64, height: u64, coinbase: bool, k: &ParentKey) -> ParentUtxo {
        ParentUtxo {
            txid: Txid::from_byte_array([n; 32]),
            vout: 0,
            amount,
            height,
            coinbase,
            script: k.script(),
        }
    }

    fn other_address(n: u8) -> String {
        let script = ScriptBuf::new_p2wpkh(&bitcoin::WPubkeyHash::from_byte_array([n; 20]));
        bitcoin::Address::from_script(&script, bitcoin::Network::Regtest)
            .unwrap()
            .to_string()
    }

    fn plan(outputs: Vec<(Payee, String, u64)>) -> ParentPlan {
        let outputs: Vec<PlanOutput> = outputs
            .into_iter()
            .map(|(payee, address, amount)| PlanOutput {
                payee,
                address,
                amount,
            })
            .collect();
        ParentPlan {
            id: 0,
            coin: ParentCoin::Btc,
            total: outputs.iter().map(|o| o.amount).sum(),
            outputs,
            sent: None,
            conflicts: Vec::new(),
            earlier: Vec::new(),
            burned: 0,
        }
    }

    /// `n` small mature coinbases, one transaction's outputs apart.
    fn many(n: u32, amount: u64, k: &ParentKey) -> Vec<ParentUtxo> {
        (0..n)
            .map(|i| ParentUtxo {
                vout: i,
                ..utxo(7, amount, 10, true, k)
            })
            .collect()
    }

    #[test]
    fn a_payout_past_the_coin_cap_says_to_merge_and_a_merge_takes_the_smallest() {
        let k = key();
        let tip = 1_000;
        let mut coins = many(600, 100_000, &k);
        // A large mature coin and a young block reward, never merged.
        coins.push(utxo(8, 50_000_000, 10, true, &k));
        coins.push(utxo(9, 1, tip - 5, true, &k));
        // Everything is enough, but not the largest 500.
        let p = plan(vec![(
            Payee::Miner("m".into()),
            other_address(1),
            50_000_000 + 550 * 100_000,
        )]);
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &coins, &k, tip, 1, 0),
            Err(ParentPayoutError::TooManyCoins)
        ));
        // More than everything: just not enough.
        let p = plan(vec![(
            Payee::Miner("m".into()),
            other_address(1),
            200_000_000,
        )]);
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &coins, &k, tip, 1, 0),
            Err(ParentPayoutError::NotEnough)
        ));

        let m = build_merge(Network::Regtest, &coins, &k, tip, 1, 500, u64::MAX).unwrap();
        assert_eq!(m.inputs.len(), 500);
        assert!(m
            .tx
            .input
            .iter()
            .all(|i| i.previous_output.txid == Txid::from_byte_array([7; 32])));
        assert_eq!(
            m.fee,
            OVERHEAD_VBYTES + 500 * INPUT_VBYTES + output_vbytes(&k.script())
        );
        assert_eq!(m.kept, 500 * 100_000 - m.fee);
        assert_eq!(m.tx.output.len(), 1);
        assert_eq!(m.tx.output[0].script_pubkey, k.script());
        assert_eq!(m.tx.output[0].value.to_sat(), m.kept);
        // Signed: every input carries a P2WPKH witness.
        assert!(m.tx.input.iter().all(|i| i.witness.len() == 2));

        // The miners must be able to pay its fee.
        assert!(matches!(
            build_merge(Network::Regtest, &coins, &k, tip, 1, 500, m.fee - 1),
            Err(ParentPayoutError::MergeFee)
        ));
        // Dust (under 20 inputs' cost) is left out, so it can't make a
        // merge too costly to send.
        let mut dusty = many(400, 1_000, &k);
        dusty.extend((0..3).map(|i| ParentUtxo {
            vout: 1_000 + i,
            ..utxo(7, 100_000, 10, true, &k)
        }));
        let d = build_merge(Network::Regtest, &dusty, &k, tip, 1, 500, u64::MAX).unwrap();
        assert_eq!(d.inputs.len(), 3);
        // A fee over 5% of what it merges is refused.
        assert!(matches!(
            build_merge(
                Network::Regtest,
                &many(3, 1_400, &k),
                &k,
                tip,
                1,
                500,
                u64::MAX
            ),
            Err(ParentPayoutError::FeeShare)
        ));
        // Nothing to merge: one coin, or only young ones.
        assert!(matches!(
            build_merge(
                Network::Regtest,
                &many(1, 100_000, &k),
                &k,
                tip,
                1,
                500,
                u64::MAX
            ),
            Err(ParentPayoutError::NothingToMerge)
        ));
        assert!(matches!(
            build_merge(
                Network::Regtest,
                &many(5, 100_000, &k),
                &k,
                50,
                1,
                500,
                u64::MAX
            ),
            Err(ParentPayoutError::NothingToMerge)
        ));
        assert!(matches!(
            build_merge(Network::Mainnet, &coins, &k, tip, 1, 500, u64::MAX),
            Err(ParentPayoutError::Mainnet)
        ));
    }

    #[test]
    fn a_waiting_merge_keeps_its_fee_counted_until_it_is_mined() {
        let k = key();
        let coins = many(3, 100_000, &k);
        let merge = ParentMerge {
            txid: "aa".into(),
            inputs: coins.iter().map(|u| (u.txid.to_string(), u.vout)).collect(),
            fee: 300,
            charged: [("m".to_string(), 300)].into(),
            hex: String::new(),
        };
        assert_eq!(merge_on_chain(None, &coins), 0);
        assert_eq!(
            merge_on_chain(Some(&merge), &coins),
            300,
            "its coins still on chain"
        );
        assert_eq!(merge_on_chain(Some(&merge), &coins[1..]), 0, "mined");
    }

    /// A parent node as `paid_ready` sees it.
    #[derive(Default)]
    struct FakeChain {
        waiting: Vec<String>,
        unspent: Vec<(String, u32)>,
        /// Mined txids and their confirmations.
        mined: Vec<(String, u64)>,
    }

    impl PaidChain for FakeChain {
        fn waiting(&self, txid: &str) -> Result<bool, String> {
            Ok(self.waiting.iter().any(|t| t == txid))
        }
        fn coin_unspent(&self, txid: &str, vout: u32) -> Result<bool, String> {
            Ok(self.unspent.contains(&(txid.to_string(), vout)))
        }
        fn mined(&self, txids: &[&str], _back: u64) -> Result<Option<(String, u64)>, String> {
            Ok(self
                .mined
                .iter()
                .find(|(t, _)| txids.contains(&t.as_str()))
                .cloned())
        }
    }

    #[test]
    fn a_plan_is_paid_whichever_of_its_sends_was_mined_and_only_when_deep() {
        let coin = |n: u32| ("c".repeat(64), n);
        let sent = |txid: &str, inputs: Vec<(String, u32)>| SentPlan {
            txid: txid.into(),
            inputs,
            fee: 100,
            burned: 0,
        };
        let deep = |txid: &str| FakeChain {
            mined: vec![(txid.into(), PAID_DEPTH)],
            ..FakeChain::default()
        };
        let mut p = plan(vec![(Payee::DevFund, other_address(1), 10_000)]);
        assert_eq!(paid_ready(&p, &FakeChain::default()), Err(NotPaid::NotSent));
        // Sent once, and mined.
        p.sent = Some(sent("t1", vec![coin(0), coin(1)]));
        assert_eq!(paid_ready(&p, &deep("t1")), Ok(()));
        // Set aside by `unsend`, then the first send was mined after all.
        p.sent = None;
        p.conflicts = vec![coin(0), coin(1)];
        p.earlier = vec!["t1".into()];
        assert_eq!(paid_ready(&p, &deep("t1")), Ok(()));
        // Sent again: either send mined is paid.
        p.sent = Some(sent("t2", vec![coin(0), coin(1)]));
        assert_eq!(paid_ready(&p, &deep("t1")), Ok(()));
        assert_eq!(paid_ready(&p, &deep("t2")), Ok(()));
        // Any send still waiting: not yet, even with the coins spent.
        let waiting = FakeChain {
            waiting: vec!["t1".into()],
            ..deep("t2")
        };
        assert_eq!(paid_ready(&p, &waiting), Err(NotPaid::Waiting("t1".into())));
        // A coin unspent: neither send is in a block.
        let unspent = FakeChain {
            unspent: vec![coin(1)],
            ..deep("t2")
        };
        assert_eq!(
            paid_ready(&p, &unspent),
            Err(NotPaid::Unspent { unspent: 1, of: 2 })
        );
        // Mined, but not deep enough to outlast a reorg.
        let shallow = FakeChain {
            mined: vec![("t2".into(), PAID_DEPTH - 1)],
            ..FakeChain::default()
        };
        assert_eq!(
            paid_ready(&p, &shallow),
            Err(NotPaid::Shallow {
                txid: "t2".into(),
                depth: PAID_DEPTH - 1
            })
        );
        // Spent, but by nothing the node can find: by hand.
        assert_eq!(
            paid_ready(&p, &FakeChain::default()),
            Err(NotPaid::NotFound)
        );
        // An older build's resend that spent one coin more: the first
        // send mined leaves that coin unspent, and the plan is still paid.
        p.sent = Some(sent("t2", vec![coin(0), coin(1), coin(2)]));
        let first_mined = FakeChain {
            unspent: vec![coin(2)],
            ..deep("t1")
        };
        assert_eq!(paid_ready(&p, &first_mined), Ok(()));
    }

    #[test]
    fn a_key_reads_back_and_has_its_networks_addresses() {
        let k = key();
        let back = ParentKey::from_secret(SecretKey::from_hex(&k.to_hex()).unwrap()).unwrap();
        assert_eq!(back.public, k.public);
        assert!(k
            .address(ParentCoin::Btc, Network::Regtest)
            .unwrap()
            .starts_with("bcrt1q"));
        assert!(k
            .address(ParentCoin::Btc, Network::Testnet)
            .unwrap()
            .starts_with("tb1q"));
        assert!(k
            .address(ParentCoin::Ltc, Network::Testnet)
            .unwrap()
            .starts_with("tltc1q"));
        assert!(k
            .address(ParentCoin::Ltc, Network::Regtest)
            .unwrap()
            .starts_with("rltc1q"));
        assert!(k.address(ParentCoin::Btc, Network::Mainnet).is_err());
        // Its address and its script agree.
        let addr = k.address(ParentCoin::Btc, Network::Regtest).unwrap();
        assert_eq!(
            ParentCoin::Btc
                .payout_script(Network::Regtest, &addr)
                .unwrap(),
            k.script().to_bytes()
        );
        assert!(!format!("{k:?}").contains(&*k.to_hex()));
    }

    /// The batch is exactly the plan: each output once, a miner's less its
    /// part of the fee, the funds' in full, change back to the pool, inputs
    /// equal to outputs plus the fee; and every signature verifies.
    #[test]
    fn a_batch_pays_the_plan_and_every_signature_verifies() {
        let k = key();
        let p = plan(vec![
            (Payee::Miner("aa".into()), other_address(1), 290_000_000),
            (Payee::Miner("bb".into()), other_address(2), 100_000_000),
            (Payee::DevFund, other_address(3), 2_000_000),
        ]);
        let utxos = [
            utxo(1, 250_000_000, 10, true, &k),
            utxo(2, 400_000_000, 20, true, &k),
            // Immature (coinbase at 150, tip 200): not spent.
            utxo(3, 900_000_000, 150, true, &k),
        ];
        assert!(check_reserves(ParentCoin::Btc, &utxos, &k, 200, p.total).is_ok());
        let signed = build(&p, ParentCoin::Btc, Network::Regtest, &utxos, &k, 200, 2, 0).unwrap();
        let tx = &signed.tx;
        // The largest mature coin alone covers it.
        assert_eq!(tx.input.len(), 1);
        assert_eq!(
            tx.input[0].previous_output.txid,
            Txid::from_byte_array([2; 32])
        );
        assert_eq!(tx.output.len(), 4, "three payees and change");
        let fee = signed.fee;
        assert!(fee > 0 && fee < 2_000);
        // Miners pay the fee 29:10; the dev fund nothing.
        assert_eq!(tx.output[2].value.to_sat(), 2_000_000);
        let miners_paid = tx.output[0].value.to_sat() + tx.output[1].value.to_sat();
        assert_eq!(miners_paid + fee, 390_000_000);
        assert_eq!(signed.change, 400_000_000 - p.total);
        assert_eq!(tx.output[3].script_pubkey, k.script());
        let out: u64 = tx.output.iter().map(|o| o.value.to_sat()).sum();
        assert_eq!(out + fee, 400_000_000);
        // The signature verifies under BIP143 against the spent coin.
        let secp = Secp256k1::verification_only();
        let mut cache = SighashCache::new(tx);
        let hash = cache
            .p2wpkh_signature_hash(
                0,
                &k.script(),
                Amount::from_sat(400_000_000),
                EcdsaSighashType::All,
            )
            .unwrap();
        let w = &tx.input[0].witness;
        let der = &w.nth(0).unwrap()[..w.nth(0).unwrap().len() - 1];
        let sig = Signature::from_der(der).unwrap();
        secp.verify_ecdsa(&Message::from_digest(hash.to_byte_array()), &sig, &k.public)
            .unwrap();
        assert_eq!(w.nth(1).unwrap(), &k.public.serialize()[..]);
    }

    #[test]
    fn change_is_never_too_small_to_keep() {
        let k = key();
        let p = plan(vec![(Payee::Miner("aa".into()), other_address(1), 50_000)]);
        // One coin leaving 999 of change, and nothing else: refused, since
        // the 999 would leave the address short of what is owed.
        let one = [utxo(1, 50_999, 10, false, &k)];
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &one, &k, 200, 1, 0),
            Err(ParentPayoutError::DustChange)
        ));
        // Unless the LP fund's unpaid part can take the 999: then it goes
        // to the fee, and the ledger takes it from there when paid.
        let signed = build(&p, ParentCoin::Btc, Network::Regtest, &one, &k, 200, 1, 999).unwrap();
        assert_eq!((signed.burned, signed.change), (999, 0));
        assert_eq!(signed.tx.output.len(), 1);
        let out: u64 = signed.tx.output.iter().map(|o| o.value.to_sat()).sum();
        assert_eq!(out + signed.fee, 50_999, "fee includes the dust");
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &one, &k, 200, 1, 998),
            Err(ParentPayoutError::DustChange)
        ));
        // With another coin, it is added and the change kept in full.
        let two = [one[0].clone(), utxo(2, 20_000, 10, false, &k)];
        let signed = build(&p, ParentCoin::Btc, Network::Regtest, &two, &k, 200, 1, 0).unwrap();
        assert_eq!(signed.tx.input.len(), 2);
        assert_eq!(signed.change, 50_999 + 20_000 - 50_000);
        // Exact: no change output at all.
        let exact = [utxo(3, 50_000, 10, false, &k)];
        let signed = build(&p, ParentCoin::Btc, Network::Regtest, &exact, &k, 200, 1, 0).unwrap();
        assert_eq!(signed.change, 0);
        assert_eq!(signed.tx.output.len(), 1);
        // Whatever is chosen, the coins leave the address by exactly the
        // plan: what the ledger debits on `paid`.
        for signed in [
            build(&p, ParentCoin::Btc, Network::Regtest, &two, &k, 200, 1, 0).unwrap(),
            build(&p, ParentCoin::Btc, Network::Regtest, &exact, &k, 200, 1, 0).unwrap(),
        ] {
            let spent: u64 = signed
                .tx
                .input
                .iter()
                .map(|i| {
                    two.iter()
                        .chain(&exact)
                        .find(|u| u.txid == i.previous_output.txid)
                        .unwrap()
                        .amount
                })
                .sum();
            assert_eq!(spent - signed.change, p.total);
        }
    }

    #[test]
    fn a_resend_spends_the_earlier_sends_coins() {
        let k = key();
        let mut p = plan(vec![(Payee::Miner("aa".into()), other_address(1), 50_000)]);
        let small = utxo(1, 60_000, 10, false, &k);
        let big = utxo(2, 9_000_000, 10, false, &k);
        p.conflicts = vec![(small.txid.to_string(), small.vout)];
        // The larger coin alone would do, but the earlier coin is spent
        // again so the two sends conflict.
        let signed = build(
            &p,
            ParentCoin::Btc,
            Network::Regtest,
            &[big.clone(), small.clone()],
            &k,
            200,
            1,
            0,
        )
        .unwrap();
        assert_eq!(signed.tx.input[0].previous_output.txid, small.txid);
        // The earlier coin gone (its send may have been mined): refused.
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &[big], &k, 200, 1, 0),
            Err(ParentPayoutError::ConflictGone)
        ));
    }

    #[test]
    fn a_mined_but_unrecorded_send_isnt_counted_as_still_held() {
        let k = key();
        let mut p = plan(vec![(Payee::Miner("aa".into()), other_address(1), 50_000)]);
        let spent = utxo(1, 60_000, 10, false, &k);
        p.sent = Some(crate::parent_ledger::SentPlan {
            txid: "ff".into(),
            inputs: vec![(spent.txid.to_string(), spent.vout)],
            fee: 100,
            burned: 0,
        });
        // Its coin still unspent (waiting): still owed on chain.
        assert_eq!(
            owed_on_chain(80_000, [&p], std::slice::from_ref(&spent)),
            80_000
        );
        // Its coin gone from the confirmed set: mined, so not on chain.
        assert_eq!(owed_on_chain(80_000, [&p], &[]), 30_000);
        // Set aside by `unsend` and then mined after all, with dust: the
        // plan and its dust are gone from the chain.
        let mut q = p.clone();
        q.conflicts = q.sent.take().unwrap().inputs;
        q.burned = 300;
        assert_eq!(
            owed_on_chain(80_000, [&q], std::slice::from_ref(&spent)),
            80_000
        );
        assert_eq!(owed_on_chain(80_000, [&q], &[]), 29_700);
    }

    #[test]
    fn refusals() {
        let k = key();
        let p = plan(vec![(Payee::Miner("aa".into()), other_address(1), 50_000)]);
        // Only immature coins: a shortfall, and nothing to spend.
        let young = [utxo(1, 10_000_000, 190, true, &k)];
        assert!(matches!(
            check_reserves(ParentCoin::Btc, &young, &k, 200, 50_000),
            Err(ParentPayoutError::Shortfall { .. })
        ));
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &young, &k, 200, 1, 0),
            Err(ParentPayoutError::NotEnough)
        ));
        let ok = [utxo(2, 10_000_000, 10, false, &k)];
        // A fee rate over the cap.
        assert!(matches!(
            build(
                &p,
                ParentCoin::Btc,
                Network::Regtest,
                &ok,
                &k,
                200,
                MAX_FEE_RATE + 1,
                0
            ),
            Err(ParentPayoutError::FeeRateTooHigh)
        ));
        // A fee over 5% of the miners' payout, whatever the rate allows.
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &ok, &k, 200, 400, 0),
            Err(ParentPayoutError::FeeShare)
        ));
        // A fee a small miner's output can't cover (under dust after it).
        let small = plan(vec![
            (Payee::Miner("aa".into()), other_address(1), 100_000),
            (Payee::Miner("bb".into()), other_address(2), DUST),
        ]);
        assert!(matches!(
            build(
                &small,
                ParentCoin::Btc,
                Network::Regtest,
                &ok,
                &k,
                200,
                1,
                0
            ),
            Err(ParentPayoutError::FeeTooLarge)
        ));
        // A coin listed twice.
        let twice = [ok[0].clone(), ok[0].clone()];
        assert!(matches!(
            check_reserves(ParentCoin::Btc, &twice, &k, 200, 1),
            Err(ParentPayoutError::Duplicate)
        ));
        // An address of another chain or network in the plan.
        let bad = plan(vec![(
            Payee::Miner("aa".into()),
            "tltc1qwrong".into(),
            50_000,
        )]);
        assert!(matches!(
            build(&bad, ParentCoin::Btc, Network::Regtest, &ok, &k, 200, 1, 0),
            Err(ParentPayoutError::BadAddress(..))
        ));
        // Another coin's plan; mainnet.
        let mut ltc = p.clone();
        ltc.coin = ParentCoin::Ltc;
        assert!(matches!(
            build(&ltc, ParentCoin::Btc, Network::Regtest, &ok, &k, 200, 1, 0),
            Err(ParentPayoutError::WrongCoin)
        ));
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Mainnet, &ok, &k, 200, 1, 0),
            Err(ParentPayoutError::Mainnet)
        ));
    }

    /// An independent pool's parent batch: the operator's output paid in
    /// full (the miners pay the network fee), no fund output, and never to
    /// the pool's own address; still refused on mainnet (its key is plain).
    #[test]
    fn an_independent_batch_pays_the_operator_whole_and_never_the_pool() {
        let k = key();
        let mut p = plan(vec![
            (Payee::Miner("aa".into()), other_address(1), 290_000_000),
            (Payee::Operator, other_address(4), 3_000_000),
        ]);
        let utxos = [utxo(2, 400_000_000, 20, true, &k)];
        let signed = build(&p, ParentCoin::Btc, Network::Regtest, &utxos, &k, 200, 2, 0).unwrap();
        assert_eq!(signed.tx.output[1].value.to_sat(), 3_000_000);
        assert_eq!(signed.tx.output[0].value.to_sat() + signed.fee, 290_000_000);
        p.outputs[1].address = k.address(ParentCoin::Btc, Network::Regtest).unwrap();
        assert!(matches!(
            build(&p, ParentCoin::Btc, Network::Regtest, &utxos, &k, 200, 2, 0),
            Err(ParentPayoutError::FeeToPool)
        ));
        let refused = build(&p, ParentCoin::Btc, Network::Mainnet, &utxos, &k, 200, 2, 0)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("encrypted key"), "{refused}");
    }
}
