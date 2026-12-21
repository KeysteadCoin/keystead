//! Sending XMR (ADR 0059, ADR 0098; XMR stage 3), on monero-oxide's send
//! path after its review ("use it, with conditions"), each condition here:
//! - **Fees (H1):** the fee rate is built here, never taken from a node: the
//!   higher of two operators' per-weight suggestions, capped, with monerod's
//!   own rounding (a node's rounding value alone could make a fee of a whole
//!   XMR); the fee of the transaction built is checked against a hard
//!   ceiling before anything is signed.
//! - **Decoys (H2):** every answer a decoy choice rests on (the output
//!   distribution, each candidate's key, commitment and whether it is
//!   unlocked) must be the same from two operators; a first batch with more
//!   than two candidates called locked is refused as a node probing for the
//!   real one; and an output's ring is chosen once, kept, and reused for
//!   every attempt to spend it, so retries can't narrow it down.
//! - **Transaction secrets (H3):** a fresh random outgoing view key for
//!   every transaction, from the operating system.
//! - **(M1, M2)** a change output always; no extra data; only outputs
//!   spendable by the wallet's own records (deep enough, unlocked, not
//!   pending, not time-locked: the library can't take those, its #59); the
//!   real output's key and index checked against the wallet's record.
//!   Whether a payment went out is decided by the scan seeing its key
//!   images in a block, never by a node's "accepted".
//! - **The user's own node** ([`Trust::Own`]): when it is the
//!   only source, its one answer stands where two operators are asked
//!   elsewhere (fee, decoys, "gone"); every other check stays.

use std::sync::atomic::{AtomicBool, Ordering};

use monero_ed25519::{Point, Scalar as MoneroScalar};
use monero_interface::{
    EvaluateUnlocked, FeeRate, InterfaceError, ProvidesBlockchainMeta, ProvidesUnvalidatedDecoys,
    TransactionsError,
};
use monero_wallet::ringct::RctType;
use monero_wallet::send::{Change, SignableTransaction};
use monero_wallet::transaction::{Input, Transaction};
use monero_wallet::{OutputWithDecoys, WalletOutput};
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

use crate::address::{XmrAccount, XmrAddress};
use crate::keys::XmrKeys;
use crate::node::{trust_of, ChainSource, NodeError, Priority, Trust};
use crate::scan::{Lock, ScanState, CONFIRMATIONS, MINER_CONFIRMATIONS};

/// Ring members per input, as Monero requires.
pub const RING_LEN: u8 = 16;
/// monerod's own fee rounding (its `fee_quantization_mask`).
pub const FEE_MASK: u64 = 10_000;
/// The most per unit of weight ever offered: above every priority a payment
/// can choose (mainnet's highest, [`Priority::Elevated`], was 320,000
/// piconero on 2026-12-06), far below one that drains a wallet.
pub const MAX_PER_WEIGHT: u64 = 1_000_000;
/// No payment's fee may be more than this (0.01 XMR); a real one is about a
/// hundredth of it.
pub const MAX_FEE: u64 = 10_000_000_000;
/// The most inputs one payment spends.
pub const MAX_INPUTS: usize = 16;
/// More candidates than this called locked in the first batch, and the node
/// is refused (H2).
const MAX_LOCKED_IN_FIRST: usize = 2;
/// Blocks the wallet may be behind the nodes and still choose decoys.
const BEHIND: u64 = 10;
/// A generous weight for a payment's fixed part: its prefix, two outputs,
/// their range proof (Bulletproofs+, with its weight clawback) and extra.
/// A real one is about 900.
const BASE_WEIGHT: u64 = 3_000;
/// The floor: a payment that can't pay its fee even at this rate can never
/// be paid, at any priority, and is refused early ([`least_fee`]). It
/// equals mainnet's lowest rate, [`Priority::Low`]'s (20,000 per weight on
/// 2026-12-06); nodes ask no less.
const LOW_RATE: u64 = 20_000;
/// A generous weight for each input: a 16-member CLSAG ring signature, its
/// offsets, key image and pseudo-output, about 750 in a real one.
const INPUT_WEIGHT: u64 = 1_500;

/// The most the fee of a payment spending `inputs` outputs is reckoned to
/// be when choosing them: twice the fee at `rate` of a generous weight
/// estimate, at most [`MAX_FEE`]. Choosing by this rather than by
/// [`MAX_FEE`] lets a wallet spend all but a real fee's worth (owner,
/// 2026-10-30). The fee of the payment built is still checked against
/// [`MAX_FEE`] before signing, and the dollar limit still counts
/// [`MAX_FEE`].
pub fn fee_bound(rate: &FeeRate, inputs: usize) -> u64 {
    let inputs = u64::try_from(inputs).unwrap_or(u64::MAX);
    let weight = BASE_WEIGHT.saturating_add(INPUT_WEIGHT.saturating_mul(inputs));
    let fee = rate.calculate_fee_from_weight(weight).saturating_mul(2);
    u64::try_from(fee).unwrap_or(u64::MAX).min(MAX_FEE)
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum SendError {
    #[error(
        "not enough XMR can be spent now: {needed} needed with the fee, {spendable} spendable"
    )]
    NotEnough { needed: u64, spendable: u64 },
    #[error("the amount must be more than zero")]
    Zero,
    #[error("not enough Monero nodes answered ({0}); try again in a moment")]
    Nodes(String),
    #[error("Monero nodes disagree about what a payment needs, so nothing was signed")]
    Disagree,
    #[error("the network fee would be {0} piconero, more than any payment should cost; nothing was signed")]
    FeeTooHigh(u64),
    #[error("the payment couldn't be built ({0}); nothing was signed")]
    Build(String),
    #[error("the wallet's record of an output doesn't match; scan again before sending")]
    Record,
    #[error(
        "choosing this payment's privacy decoys failed before; trying again tells the nodes \
         more about which coins are yours, so it needs your go-ahead"
    )]
    RingRetry,
    #[error("the wallet is behind the Monero chain; let it catch up, then send")]
    Behind,
    #[error("the coins chosen don't cover this amount and the network fee; nothing was signed")]
    FeeShort,
    #[error(
        "this amount needs more than {MAX_INPUTS} of this wallet's coins in one payment; send \
         less, or send it in parts"
    )]
    TooManyInputs,
    #[error(
        "a payment given up earlier can still reach the network, so the next payment must spend \
         one of its coins, and none of them can be spent right now; try again later"
    )]
    GivenUpWaiting,
}

/// What a payment spends: the outputs (by their place in the scan state)
/// and their rings.
pub struct Inputs {
    pub chosen: Vec<usize>,
    pub total: u64,
    rings: Vec<OutputWithDecoys>,
}

impl std::fmt::Debug for Inputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inputs")
            .field("chosen", &self.chosen)
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

/// A signed payment, ready to hand out.
pub struct SignedXmr {
    pub tx: Transaction,
    pub hash: [u8; 32],
    pub fee: u64,
    pub key_images: Vec<[u8; 32]>,
}

impl SignedXmr {
    /// The bytes to hand to nodes: the same bytes every time it is handed
    /// out again (H2), never a new signing.
    pub fn bytes(&self) -> Vec<u8> {
        self.tx.serialize()
    }
}

impl std::fmt::Debug for SignedXmr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedXmr")
            .field("fee", &self.fee)
            .finish_non_exhaustive()
    }
}

/// The fee rate: the higher per-weight suggestion of two operators, capped,
/// with monerod's rounding (H1). Two answers more than twice apart are
/// refused: one operator alone can't make the fee too low for the network
/// to take, or high (review of stage 3, M-B). Every operator is asked at
/// the same `priority`; the checks are the same at each.
pub fn fee_rate(sources: &[&dyn ChainSource], priority: Priority) -> Result<FeeRate, SendError> {
    fee_rate_capped(sources, priority).map(|(rate, _)| rate)
}

/// [`fee_rate`], and whether the operators' agreed rate was above
/// [`MAX_PER_WEIGHT`] and capped to it: a payment at the capped rate may
/// wait long, so the app says so before it is approved, never silently
/// (XMR review #7).
pub fn fee_rate_capped(
    sources: &[&dyn ChainSource],
    priority: Priority,
) -> Result<(FeeRate, bool), SendError> {
    let agreeing = trust_of(sources)
        .map_err(|e| SendError::Nodes(e.to_string()))?
        .agreeing();
    let mut answers: Vec<u64> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for s in sources {
        if seen.contains(&s.operator()) {
            continue;
        }
        if let Ok(per_weight) = s.fee_per_weight(priority) {
            seen.push(s.operator());
            answers.push(per_weight);
        }
        if answers.len() >= agreeing {
            break;
        }
    }
    if answers.len() < agreeing {
        return Err(SendError::Nodes("fee".into()));
    }
    let low = answers.iter().copied().min().unwrap_or(0).max(1);
    let high = answers.iter().copied().max().unwrap_or(0);
    if high > low.saturating_mul(2) {
        return Err(SendError::Disagree);
    }
    let per_weight = high.clamp(1, MAX_PER_WEIGHT);
    let rate = FeeRate::new(per_weight, FEE_MASK).ok_or(SendError::Build("fee rate".into()))?;
    Ok((rate, high > MAX_PER_WEIGHT))
}

/// The least fee a one-input payment can do without, at a low rate: a
/// payment that leaves less than this for the fee is refused before it is
/// counted or shown (review of the fee change, M1).
pub fn least_fee() -> u64 {
    FeeRate::new(LOW_RATE, FEE_MASK).map_or(0, |rate| fee_bound(&rate, 1))
}

/// What one payment can spend at most: the [`MAX_INPUTS`] largest outputs
/// [`choose_inputs`] may choose.
pub fn spendable_in_one(state: &ScanState) -> u64 {
    // The outputs a given-up payment forces into the next one come first
    // (re-review R2), as `choose_inputs` takes them; none spendable, none.
    let Ok(required) = required_inputs(state) else {
        return 0;
    };
    let mut amounts: Vec<u64> = (0..state.outputs.len())
        .filter(|&i| spendable(state, i) && !required.contains(&i))
        .map(|i| state.outputs[i].amount)
        .collect();
    amounts.sort_unstable_by(|a, b| b.cmp(a));
    let forced = required
        .iter()
        .fold(0u64, |s, &i| s.saturating_add(state.outputs[i].amount));
    amounts
        .into_iter()
        .take(MAX_INPUTS.saturating_sub(required.len()))
        .fold(forced, u64::saturating_add)
}

/// Whether output `o` can be spent now, by the wallet's own records.
fn spendable(state: &ScanState, i: usize) -> bool {
    let Some(tip) = state.verified_tip() else {
        return false;
    };
    let o = &state.outputs[i];
    let depth = if o.miner {
        MINER_CONFIRMATIONS
    } else {
        CONFIRMATIONS
    };
    o.spent.is_none()
        && o.pending.is_none()
        && !o.wallet_output.is_empty()
        && tip.saturating_add(1) >= o.height.saturating_add(depth)
        && match o.lock {
            Lock::None => true,
            Lock::Block(n) => tip.saturating_add(1) >= n,
            // monero-oxide can't choose decoys for these (its #59).
            Lock::Time(_) => false,
        }
}

/// The given-up payments the next payment must conflict with (XMR review
/// #1), oldest mark first: those with an output marked, none of their
/// outputs spent in a block (it, or a payment sharing a key image with it,
/// was mined: it can never be), and none held by a payment on its way
/// (that one conflicts with it already).
pub fn live_given_up(state: &ScanState) -> Vec<[u8; 32]> {
    let mut hashes: Vec<[u8; 32]> = Vec::new();
    for o in &state.outputs {
        for h in &o.given_up {
            if !hashes.contains(h) {
                hashes.push(*h);
            }
        }
    }
    hashes.retain(|h| {
        !state
            .outputs
            .iter()
            .filter(|o| o.given_up.contains(h))
            .any(|o| o.spent.is_some() || o.pending.is_some())
    });
    hashes
}

/// The outputs a payment must spend so that it conflicts with every
/// [`live_given_up`] payment: for each one not already covered, the
/// largest of its outputs spendable now. Any amount can take them: what
/// isn't paid comes back as change, at the cost of one more input's fee.
fn required_inputs(state: &ScanState) -> Result<Vec<usize>, SendError> {
    let mut chosen: Vec<usize> = Vec::new();
    for h in live_given_up(state) {
        if chosen
            .iter()
            .any(|&i| state.outputs[i].given_up.contains(&h))
        {
            continue;
        }
        let best = (0..state.outputs.len())
            .filter(|&i| state.outputs[i].given_up.contains(&h) && spendable(state, i))
            .max_by_key(|&i| (state.outputs[i].amount, std::cmp::Reverse(i)))
            .ok_or(SendError::GivenUpWaiting)?;
        chosen.push(best);
    }
    if chosen.len() > MAX_INPUTS {
        return Err(SendError::TooManyInputs);
    }
    Ok(chosen)
}

/// Marks the payment `hash` given up: the outputs it held as pending count
/// again, and each keeps its mark, so the next payment spends one of them
/// and can't be mined beside it (XMR review #1). Their rings stay (H2).
/// Returns how many were given back.
pub fn give_up(state: &mut ScanState, hash: &[u8; 32]) -> usize {
    let mut n = 0;
    for o in state
        .outputs
        .iter_mut()
        .filter(|o| o.spent.is_none() && o.pending.is_some_and(|(h, _)| &h == hash))
    {
        o.pending = None;
        if !o.given_up.contains(hash) {
            o.given_up.push(*hash);
        }
        n += 1;
    }
    n
}

/// Chooses outputs worth at least `amount` and [`fee_bound`] at `rate`,
/// largest first, and their rings: each ring chosen once and kept in
/// `state` (H2), the choice resting only on what two operators agree on.
/// First of all, one output of each payment given up and still able to
/// reach the network ([`live_given_up`]), so this one conflicts with it.
pub fn choose_inputs(
    state: &mut ScanState,
    sources: &[&dyn ChainSource],
    amount: u64,
    rate: &FeeRate,
) -> Result<Inputs, SendError> {
    if amount == 0 {
        return Err(SendError::Zero);
    }
    let tip = state
        .verified_tip()
        .ok_or(SendError::Nodes("not scanned yet".into()))?;
    let needed_with = |inputs: usize| amount.saturating_add(fee_bound(rate, inputs));
    let mut candidates: Vec<usize> = (0..state.outputs.len())
        .filter(|&i| spendable(state, i))
        .collect();
    candidates.sort_by(|a, b| state.outputs[*b].amount.cmp(&state.outputs[*a].amount));
    let spendable_total = candidates
        .iter()
        .fold(0u64, |s, &i| s.saturating_add(state.outputs[i].amount));
    let mut chosen = required_inputs(state)?;
    let mut total = chosen
        .iter()
        .fold(0u64, |s, &i| s.saturating_add(state.outputs[i].amount));
    for i in candidates {
        if chosen.len() >= MAX_INPUTS || (!chosen.is_empty() && total >= needed_with(chosen.len()))
        {
            break;
        }
        if chosen.contains(&i) {
            continue;
        }
        total = total.saturating_add(state.outputs[i].amount);
        chosen.push(i);
    }
    let needed = needed_with(chosen.len().max(1));
    if total < needed && spendable_total >= needed {
        return Err(SendError::TooManyInputs);
    }
    if total < needed {
        return Err(SendError::NotEnough {
            needed,
            spendable: spendable_total,
        });
    }
    let (a, b) = two_operators(sources)?;
    // Decoys drawn from a chain far behind mark the payment as an old
    // wallet's (review of stage 3, L-B).
    let theirs = match b {
        Some(b) => a.tip().ok().min(b.tip().ok()),
        None => a.tip().ok(),
    }
    .unwrap_or(0);
    if theirs > tip.saturating_add(BEHIND) {
        return Err(SendError::Behind);
    }
    let mut rings = Vec::new();
    for &i in &chosen {
        if let Some(kept) = &state.outputs[i].ring {
            let ring =
                OutputWithDecoys::read(&mut kept.as_slice()).map_err(|_| SendError::Record)?;
            // A kept ring is checked against the record too (M-C).
            if ring.key().compress().to_bytes() != state.outputs[i].key
                || ring.commitment().amount != state.outputs[i].amount
            {
                return Err(SendError::Record);
            }
            rings.push(ring);
            continue;
        }
        if state.outputs[i].ring_tries > 0 {
            return Err(SendError::RingRetry);
        }
        let output = WalletOutput::read(&mut state.outputs[i].wallet_output.as_slice())
            .map_err(|_| SendError::Record)?;
        if output.key().compress().to_bytes() != state.outputs[i].key
            || output.index_on_blockchain() != state.outputs[i].global_index
        {
            return Err(SendError::Record);
        }
        let guard = Guarded::new(a, b, tip);
        // Counted before asking: the first request for outputs carries the
        // real one (H-A); given back if none was made.
        state.outputs[i].ring_tries = state.outputs[i].ring_tries.saturating_add(1);
        let ring = futures_executor::block_on(OutputWithDecoys::new(
            &mut OsRng,
            &guard,
            RING_LEN,
            usize::try_from(tip).map_err(|_| SendError::Record)?,
            output,
        ))
        .map_err(|e| match e {
            TransactionsError::InterfaceError(InterfaceError::InvalidInterface(_)) => {
                SendError::Disagree
            }
            other => SendError::Nodes(other.to_string()),
        });
        let ring = match ring {
            Ok(ring) => ring,
            Err(e) => {
                if guard.first.load(Ordering::SeqCst) {
                    state.outputs[i].ring_tries = state.outputs[i].ring_tries.saturating_sub(1);
                }
                return Err(e);
            }
        };
        // Kept before anything else can fail: the same ring every time.
        state.outputs[i].ring = Some(ring.serialize());
        state.outputs[i].ring_tip = tip;
        state.outputs[i].ring_tries = 0;
        rings.push(ring);
    }
    Ok(Inputs {
        chosen,
        total,
        rings,
    })
}

/// Two sources run by different operators; or the user's own node alone
/// (no second: its word is taken alone).
fn two_operators<'a>(
    sources: &[&'a dyn ChainSource],
) -> Result<(&'a dyn ChainSource, Option<&'a dyn ChainSource>), SendError> {
    let trust = trust_of(sources).map_err(|e| SendError::Nodes(e.to_string()))?;
    let first = *sources.first().ok_or(SendError::Nodes("none".into()))?;
    if trust == Trust::Own {
        return Ok((first, None));
    }
    let second = sources
        .iter()
        .find(|s| s.operator() != first.operator())
        .ok_or(SendError::Nodes("only one operator".into()))?;
    Ok((first, Some(*second)))
}

/// What a payment of a given amount spends and at what fee rate: all the
/// network work of sending, done before any key is used.
#[derive(Debug)]
pub struct Plan {
    amount: u64,
    inputs: Inputs,
    fee_rate: FeeRate,
    capped: bool,
}

impl Plan {
    pub fn amount(&self) -> u64 {
        self.amount
    }

    /// The network's rate at the priority chosen was above
    /// [`MAX_PER_WEIGHT`], and this plan pays the capped rate.
    pub fn capped(&self) -> bool {
        self.capped
    }
}

/// Asks two operators for the fee rate and chooses the inputs and their
/// rings for a payment of `amount` ([`fee_rate`] at `priority`,
/// [`choose_inputs`]). Save `state` whatever the result: rings chosen are
/// kept.
pub fn plan_payment(
    state: &mut ScanState,
    sources: &[&dyn ChainSource],
    amount: u64,
    priority: Priority,
) -> Result<Plan, SendError> {
    let (fee_rate, capped) = fee_rate_capped(sources, priority)?;
    let inputs = choose_inputs(state, sources, amount, &fee_rate)?;
    Ok(Plan {
        amount,
        inputs,
        fee_rate,
        capped,
    })
}

/// Signs `plan` as a payment to `to`, change to the wallet's primary
/// address; refused if the fee is over [`MAX_FEE`] or `plan` was made for
/// another amount. A fresh outgoing view key every time (H3).
pub fn sign_planned(
    keys: &XmrKeys,
    plan: Plan,
    to: &XmrAddress,
    amount: u64,
) -> Result<SignedXmr, SendError> {
    if plan.amount != amount {
        return Err(SendError::Build("planned for another amount".into()));
    }
    sign_payment(keys, plan.inputs, to, amount, plan.fee_rate)
}

/// Signs a payment of `amount` to `to` from `inputs`, change to the
/// wallet's primary address, at `fee_rate`; refused if the fee is over
/// [`MAX_FEE`]. A fresh outgoing view key every time (H3).
pub fn sign_payment(
    keys: &XmrKeys,
    inputs: Inputs,
    to: &XmrAddress,
    amount: u64,
    fee_rate: FeeRate,
) -> Result<SignedXmr, SendError> {
    if amount == 0 {
        return Err(SendError::Zero);
    }
    let account = XmrAccount::from_keys(keys).map_err(|_| SendError::Record)?;
    let mut ovk = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(ovk.as_mut());
    let signable = SignableTransaction::new(
        RctType::ClsagBulletproofPlus,
        ovk,
        inputs.rings,
        vec![(*to.inner(), amount)],
        Change::new(account.pair().clone(), None),
        Vec::new(),
        fee_rate,
    )
    .map_err(|e| match e {
        monero_wallet::send::SendError::NotEnoughFunds { .. } => SendError::FeeShort,
        other => SendError::Build(other.to_string()),
    })?;
    let fee = signable.necessary_fee();
    if fee > MAX_FEE {
        return Err(SendError::FeeTooHigh(fee));
    }
    let spend_bytes = Zeroizing::new(keys.spend().to_bytes());
    let spend =
        Zeroizing::new(MoneroScalar::read(&mut &spend_bytes[..]).map_err(|_| SendError::Record)?);
    let tx = signable
        .sign(&mut OsRng, &spend)
        .map_err(|e| SendError::Build(e.to_string()))?;
    let key_images = tx
        .prefix()
        .inputs
        .iter()
        .filter_map(|i| match i {
            Input::ToKey { key_image, .. } => Some(key_image.to_bytes()),
            Input::Gen(_) => None,
        })
        .collect();
    Ok(SignedXmr {
        hash: tx.hash(),
        tx,
        fee,
        key_images,
    })
}

/// Marks the outputs a signed payment spends as pending, by their key
/// images: not spendable until the scan sees them spent (M1). All or
/// none (review of stage 3, L-A).
pub fn mark_pending(state: &mut ScanState, signed: &SignedXmr, now: u64) -> Result<(), SendError> {
    let mut found = Vec::with_capacity(signed.key_images.len());
    for image in &signed.key_images {
        let i = state
            .outputs
            .iter()
            .position(|o| &o.key_image == image)
            .ok_or(SendError::Record)?;
        found.push(i);
    }
    for i in found {
        state.outputs[i].pending = Some((signed.hash, now));
    }
    Ok(())
}

/// Lets ring choice be tried again for outputs whose last try failed: the
/// user's go-ahead after [`SendError::RingRetry`], best with other nodes.
/// Returns how many outputs it applies to.
pub fn allow_ring_retry(state: &mut ScanState) -> usize {
    let mut n = 0;
    for o in state
        .outputs
        .iter_mut()
        .filter(|o| o.ring.is_none() && o.ring_tries > 0)
    {
        o.ring_tries = 0;
        n += 1;
    }
    n
}

/// Hands a signed payment's bytes to one source of each operator. Returns
/// the operators that took it; a refusal or no answer is only noted (a
/// node's word either way, M1). Bytes that aren't one transaction are
/// refused before any node is asked.
pub fn publish(sources: &[&dyn ChainSource], bytes: &[u8]) -> Result<Vec<String>, SendError> {
    let mut slice = bytes;
    let tx = Transaction::read(&mut slice).map_err(|_| SendError::Record)?;
    if !slice.is_empty() {
        return Err(SendError::Record);
    }
    let mut asked: Vec<&str> = Vec::new();
    let mut took = Vec::new();
    for s in sources {
        if asked.contains(&s.operator()) {
            continue;
        }
        asked.push(s.operator());
        if s.publish(&tx).is_ok() {
            took.push(s.operator().to_string());
        }
    }
    Ok(took)
}

/// Whether the payment `hash` is gone: at least two operators (or the
/// user's own node, alone) say they don't have it, waiting or in a block,
/// and none says it does. A "missing" counts only from a node at or past
/// `verified_tip` (the wallet's own), and the user's own node must also
/// say it has caught up with the network: one still syncing doesn't know
/// a payment mined above its height (XMR review #6).
pub fn gone(sources: &[&dyn ChainSource], hash: &[u8; 32], verified_tip: Option<u64>) -> bool {
    let Ok(trust) = trust_of(sources) else {
        return false;
    };
    let mut asked: Vec<&str> = Vec::new();
    let mut missing = 0;
    for s in sources {
        if asked.contains(&s.operator()) {
            continue;
        }
        asked.push(s.operator());
        match s.knows_tx(hash) {
            Ok(true) => return false,
            Ok(false) => {
                let caught_up = verified_tip.is_none_or(|v| s.tip().is_ok_and(|t| t >= v));
                let synced = s.trust() != Trust::Own || s.synchronized() == Ok(true);
                if caught_up && synced {
                    missing += 1;
                }
            }
            Err(_) => {}
        }
    }
    missing >= trust.agreeing()
}

/// Gives back the outputs a payment `hash` held as pending, for a payment
/// known never to have gone out (never handed to any node: its bytes are
/// nowhere else). One that may have been handed out is given up with
/// [`give_up`] instead. Their rings stay: spending them again uses the
/// same ones (H2). Returns how many were given back.
pub fn release_pending(state: &mut ScanState, hash: &[u8; 32]) -> usize {
    let mut n = 0;
    for o in state
        .outputs
        .iter_mut()
        .filter(|o| o.spent.is_none() && o.pending.is_some_and(|(h, _)| &h == hash))
    {
        o.pending = None;
        n += 1;
    }
    n
}

/// Decoy data only as two operators agree on it (H2), or as the user's own
/// node alone gives it (`b` none).
struct Guarded<'a> {
    a: &'a dyn ChainSource,
    b: Option<&'a dyn ChainSource>,
    tip: u64,
    first: AtomicBool,
}

impl<'a> Guarded<'a> {
    fn new(a: &'a dyn ChainSource, b: Option<&'a dyn ChainSource>, tip: u64) -> Guarded<'a> {
        Guarded {
            a,
            b,
            tip,
            first: AtomicBool::new(true),
        }
    }
}

fn invalid(why: &str) -> InterfaceError {
    InterfaceError::InvalidInterface(why.to_string())
}

fn node_err(e: NodeError) -> InterfaceError {
    InterfaceError::InterfaceError(e.to_string())
}

/// Runs `f`, which asks nodes, on a thread of its own and waits for it.
/// monero-oxide's decoy choice runs on an executor, and a real node's
/// client runs its own for each request: one inside the other panics
/// (found by the live stagenet payment, 2026-10-30). A panic in `f` is an
/// error, never the caller's.
fn off_executor<T: Send>(
    f: impl FnOnce() -> Result<T, InterfaceError> + Send,
) -> Result<T, InterfaceError> {
    std::thread::scope(|s| {
        s.spawn(f)
            .join()
            .unwrap_or_else(|_| Err(invalid("a node request failed")))
    })
}

impl ProvidesBlockchainMeta for Guarded<'_> {
    fn latest_block_number(
        &self,
    ) -> impl Send + core::future::Future<Output = Result<usize, InterfaceError>> {
        // The verified tip, never a node's word.
        let n = usize::try_from(self.tip).map_err(|_| invalid("height"));
        async move { n }
    }
}

impl ProvidesUnvalidatedDecoys for Guarded<'_> {
    fn ringct_output_distribution(
        &self,
        range: impl Send + core::ops::RangeBounds<usize>,
    ) -> impl Send + core::future::Future<Output = Result<Vec<u64>, InterfaceError>> {
        use core::ops::Bound;
        let to = match range.end_bound() {
            Bound::Included(n) => Some(*n as u64),
            Bound::Excluded(n) => (*n as u64).checked_sub(1),
            Bound::Unbounded => Some(self.tip),
        };
        let result = off_executor(|| {
            let to = to.ok_or_else(|| invalid("range"))?;
            let a = self.a.output_distribution(to).map_err(node_err)?;
            if let Some(other) = self.b {
                let b = other.output_distribution(to).map_err(node_err)?;
                if a != b {
                    return Err(invalid("the operators' output distributions differ"));
                }
            }
            Ok(a)
        });
        async move { result }
    }

    fn unlocked_ringct_outputs(
        &self,
        indexes: &[u64],
        evaluate: EvaluateUnlocked,
    ) -> impl Send + core::future::Future<Output = Result<Vec<Option<[Point; 2]>>, TransactionsError>>
    {
        let first = self.first.swap(false, Ordering::SeqCst);
        // The library's type is neither Copy nor Clone: made again for the
        // second operator.
        let again = match &evaluate {
            EvaluateUnlocked::Normal => EvaluateUnlocked::Normal,
            EvaluateUnlocked::FingerprintableDeterministic { block_number } => {
                EvaluateUnlocked::FingerprintableDeterministic {
                    block_number: *block_number,
                }
            }
        };
        let result = off_executor(|| {
            let a = self.a.unlocked_outputs(indexes, again).map_err(node_err)?;
            if let Some(other) = self.b {
                let b = other
                    .unlocked_outputs(indexes, evaluate)
                    .map_err(node_err)?;
                if a != b {
                    return Err(invalid("the operators' outputs differ"));
                }
            }
            if first && a.iter().filter(|o| o.is_none()).count() > MAX_LOCKED_IN_FIRST {
                return Err(invalid("too many outputs called locked"));
            }
            Ok(a)
        })
        .map_err(TransactionsError::InterfaceError);
        async move { result }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use curve25519_dalek::edwards::EdwardsPoint;
    use curve25519_dalek::scalar::Scalar;
    use monero_ed25519::CompressedPoint;
    use monero_interface::ScannableBlock;

    use super::*;
    use crate::scan::Owned;

    /// A node that only answers what sending asks.
    struct Fake {
        op: &'static str,
        fee: Option<u64>,
        distribution: Vec<u64>,
        /// Index -> unlocked or not.
        locked: Vec<u64>,
        /// Gives another key for this index.
        lie_at: Option<u64>,
        /// Gives another key for every index.
        lie_all: bool,
        /// The real output's key and commitment, at its index.
        real: Option<(u64, [Point; 2])>,
        tip: u64,
        /// Stands for the user's own node.
        own: bool,
        /// Its answer about a transaction.
        knows: Option<bool>,
        /// Answers by priority (Low, Normal, Elevated) instead of `fee`.
        by_priority: Option<[u64; 3]>,
        /// The priorities it was asked at.
        asked: std::sync::Mutex<Vec<Priority>>,
        /// Says it has caught up with the network.
        synced: bool,
    }

    fn point(n: u64) -> Point {
        CompressedPoint::from(
            EdwardsPoint::mul_base(&Scalar::from(n + 1))
                .compress()
                .to_bytes(),
        )
        .decompress()
        .unwrap()
    }

    impl ChainSource for Fake {
        fn operator(&self) -> &str {
            self.op
        }
        fn trust(&self) -> Trust {
            if self.own {
                Trust::Own
            } else {
                Trust::Operators
            }
        }
        fn knows_tx(&self, _: &[u8; 32]) -> Result<bool, NodeError> {
            self.knows.ok_or(NodeError::Node("no".into()))
        }
        fn synchronized(&self) -> Result<bool, NodeError> {
            Ok(self.synced)
        }
        fn tip(&self) -> Result<u64, NodeError> {
            Ok(self.tip)
        }
        fn block_hash(&self, _: u64) -> Result<[u8; 32], NodeError> {
            Ok([0; 32])
        }
        fn blocks(&self, _: RangeInclusive<u64>) -> Result<Vec<ScannableBlock>, NodeError> {
            Ok(Vec::new())
        }
        fn fee_per_weight(&self, priority: Priority) -> Result<u64, NodeError> {
            self.asked.lock().unwrap().push(priority);
            let fee = self.fee.ok_or(NodeError::Node("no".into()))?;
            Ok(match (self.by_priority, priority) {
                (Some(by), Priority::Low) => by[0],
                (Some(by), Priority::Normal) => by[1],
                (Some(by), Priority::Elevated) => by[2],
                (None, _) => fee,
            })
        }
        fn output_distribution(&self, _: u64) -> Result<Vec<u64>, NodeError> {
            // As a real node's client does: an executor of its own.
            futures_executor::block_on(async { Ok(self.distribution.clone()) })
        }
        fn unlocked_outputs(
            &self,
            indexes: &[u64],
            _: EvaluateUnlocked,
        ) -> Result<Vec<Option<[Point; 2]>>, NodeError> {
            futures_executor::block_on(async {});
            Ok(indexes
                .iter()
                .map(|i| {
                    if self.locked.contains(i) {
                        None
                    } else if let Some(real) = self.real.filter(|r| r.0 == *i) {
                        Some(real.1)
                    } else if self.lie_all || self.lie_at == Some(*i) {
                        Some([point(9_999), point(*i)])
                    } else {
                        Some([point(*i), point(*i + 7)])
                    }
                })
                .collect())
        }
    }

    fn node(op: &'static str) -> Fake {
        Fake {
            op,
            fee: Some(20_000),
            distribution: (1..=100).collect(),
            locked: Vec::new(),
            lie_at: None,
            lie_all: false,
            real: None,
            tip: 1_000,
            own: false,
            knows: None,
            by_priority: None,
            asked: std::sync::Mutex::new(Vec::new()),
            synced: true,
        }
    }

    fn own(mut n: Fake) -> Fake {
        n.own = true;
        n
    }

    /// The user's own node: its one answer stands for the
    /// fee, the decoys and "gone"; never beside public nodes, and a public
    /// node alone is still one operator.
    #[test]
    fn the_own_node_alone_is_enough_for_fee_decoys_and_gone() {
        let mine = own(node("your own node"));
        let got = fee_rate(&[&mine], Priority::Normal).unwrap();
        assert_eq!(got.per_weight(), 20_000);
        assert!(
            fee_rate(&[&node("A")], Priority::Normal).is_err(),
            "one public operator"
        );
        assert!(
            fee_rate(&[&mine, &node("B")], Priority::Normal).is_err(),
            "mixed"
        );
        assert!(
            fee_rate(&[&node("B"), &mine], Priority::Normal).is_err(),
            "mixed"
        );

        let (_, shown) = record();
        let mine = own(chain_node("your own node", shown));
        let mut state = holding_real();
        let inputs = choose_inputs(&mut state, &[&mine], REAL_AMOUNT / 2, &rate()).unwrap();
        assert_eq!(inputs.chosen, vec![0]);
        assert!(state.outputs[0].ring.is_some());
        let mut state = holding_real();
        let public = chain_node("A", shown);
        assert!(choose_inputs(&mut state, &[&public], REAL_AMOUNT / 2, &rate()).is_err());
        assert!(choose_inputs(&mut state, &[&mine, &public], REAL_AMOUNT / 2, &rate()).is_err());
        assert_eq!(state.outputs[0].ring_tries, 0, "refused before asking");
        // The probing check still holds for the own node.
        let mut probing = own(node("your own node"));
        probing.locked = vec![1, 2, 3];
        let guard = Guarded::new(&probing, None, 900);
        assert!(
            futures_executor::block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
                &guard,
                &[1, 2, 3, 4],
                EvaluateUnlocked::Normal
            ))
            .is_err()
        );

        let mut mine = own(node("your own node"));
        mine.knows = Some(false);
        assert!(gone(&[&mine], &[1; 32], None));
        mine.knows = Some(true);
        assert!(!gone(&[&mine], &[1; 32], None));
        let mut public = node("A");
        public.knows = Some(false);
        assert!(!gone(&[&public], &[1; 32], None), "one public operator");
        mine.knows = Some(false);
        assert!(!gone(&[&mine, &public], &[1; 32], None), "mixed");
    }

    /// A node behind the wallet, or the own node still syncing, isn't
    /// believed when it says a payment is missing (XMR review #6).
    #[test]
    fn a_node_behind_or_still_syncing_is_not_believed_missing() {
        let mut mine = own(node("your own node"));
        mine.knows = Some(false);
        // The fakes' tip is 1,000.
        assert!(gone(&[&mine], &[1; 32], Some(1_000)));
        assert!(!gone(&[&mine], &[1; 32], Some(1_001)), "behind the wallet");
        mine.synced = false;
        assert!(!gone(&[&mine], &[1; 32], Some(900)), "still syncing");
        // Public operators: the tip check, two of them.
        let (mut a, mut b) = (node("A"), node("B"));
        a.knows = Some(false);
        b.knows = Some(false);
        assert!(gone(&[&a, &b], &[1; 32], Some(1_000)));
        b.tip = 999;
        assert!(!gone(&[&a, &b], &[1; 32], Some(1_000)));
    }

    /// A real stagenet fee rate (2026-10-30).
    fn rate() -> FeeRate {
        FeeRate::new(80_000, FEE_MASK).unwrap()
    }

    /// Chosen by a real fee's worth, not the ceiling: 1.2 XMR in two
    /// outputs pays 1.195 XMR; the ceiling still caps what it reckons.
    #[test]
    fn inputs_are_chosen_by_a_real_fee_s_worth() {
        // 3,000 + 1,500 a input, at 80,000 a unit, doubled.
        assert_eq!(fee_bound(&rate(), 1), 720_000_000);
        assert_eq!(fee_bound(&rate(), 2), 960_000_000);
        let greedy = FeeRate::new(MAX_PER_WEIGHT, FEE_MASK).unwrap();
        assert_eq!(fee_bound(&greedy, 16), MAX_FEE);
        assert_eq!(fee_bound(&greedy, usize::MAX), MAX_FEE);
        let (a, b) = (node("A"), node("B"));
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![owned(150, 600_000_000_000), owned(160, 600_000_000_000)];
        // Both are needed; with the ceiling's 0.01 XMR this would fail.
        let pay = 1_195_000_000_000;
        assert!(1_200_000_000_000 < pay + MAX_FEE);
        // Past choosing, the fakes have no decoys to give; never "not enough".
        assert!(!matches!(
            choose_inputs(&mut state, &[&a, &b], pay, &rate()),
            Err(SendError::NotEnough { .. })
        ));
        // A fee's worth more than what is left: not enough.
        assert!(matches!(
            choose_inputs(&mut state, &[&a, &b], 1_199_500_000_000, &rate()),
            Err(SendError::NotEnough { .. })
        ));
    }

    const REAL_INDEX: u64 = 5_000;
    const REAL_AMOUNT: u64 = 2_000_000_000_000;

    fn scalar(n: u8) -> MoneroScalar {
        let mut b = [0u8; 32];
        b[0] = n;
        MoneroScalar::read(&mut &b[..]).unwrap()
    }

    /// A wallet output record as monero-oxide writes one, for the output
    /// at [`REAL_INDEX`], and its key and commitment as a node shows them.
    fn record() -> (Vec<u8>, [Point; 2]) {
        let key = point(REAL_INDEX);
        let commitment = monero_ed25519::Commitment::new(scalar(9), REAL_AMOUNT);
        let mut w = Vec::new();
        w.extend_from_slice(&[4; 32]);
        w.extend_from_slice(&0u64.to_le_bytes());
        w.extend_from_slice(&REAL_INDEX.to_le_bytes());
        w.extend_from_slice(&key.compress().to_bytes());
        scalar(3).write(&mut w).unwrap();
        commitment.write(&mut w).unwrap();
        // No timelock, subaddress, payment id or data.
        w.extend_from_slice(&[0, 0, 0, 0]);
        let shown = [key, commitment.commit()];
        let parsed = WalletOutput::read(&mut w.as_slice()).unwrap();
        assert_eq!(parsed.index_on_blockchain(), REAL_INDEX);
        (w, shown)
    }

    /// Nodes at the wallet's tip (199) with 50 outputs a block, showing
    /// the real output.
    fn chain_node(op: &'static str, shown: [Point; 2]) -> Fake {
        let mut n = node(op);
        n.tip = 199;
        n.distribution = (1..=200).map(|b| b * 50).collect();
        n.real = Some((REAL_INDEX, shown));
        n
    }

    fn holding_real() -> ScanState {
        let (w, _) = record();
        let mut state = ScanState::new(100);
        state.next = 200;
        let mut o = owned(150, REAL_AMOUNT);
        o.key = point(REAL_INDEX).compress().to_bytes();
        o.global_index = REAL_INDEX;
        o.wallet_output = w;
        state.outputs = vec![o];
        state
    }

    #[test]
    fn a_ring_is_chosen_once_and_kept() {
        let (_, shown) = record();
        let (a, b) = (chain_node("A", shown), chain_node("B", shown));
        let mut state = holding_real();
        let inputs = choose_inputs(&mut state, &[&a, &b], REAL_AMOUNT / 2, &rate()).unwrap();
        assert_eq!(
            (inputs.chosen.clone(), inputs.total),
            (vec![0], REAL_AMOUNT)
        );
        let kept = state.outputs[0].ring.clone().unwrap();
        assert_eq!(state.outputs[0].ring_tip, 199);
        // Later, nodes that would lie are never asked: the same ring.
        let (mut c, mut d) = (chain_node("A", shown), chain_node("B", shown));
        c.lie_all = true;
        d.distribution = Vec::new();
        let again = choose_inputs(&mut state, &[&c, &d], REAL_AMOUNT / 2, &rate()).unwrap();
        assert_eq!(again.rings[0].serialize(), kept);
        // A kept ring that no longer matches the record is refused.
        state.outputs[0].amount = REAL_AMOUNT + 1;
        assert_eq!(
            choose_inputs(&mut state, &[&a, &b], REAL_AMOUNT / 2, &rate()).unwrap_err(),
            SendError::Record
        );
    }

    /// The estimate is generous against monero-oxide's own fee for a real
    /// transaction: built (not signed) from a ring chosen through the
    /// fakes, at a real rate, with change.
    #[test]
    fn the_fee_bound_is_at_least_twice_a_real_transaction_s_fee() {
        let (_, shown) = record();
        let (a, b) = (chain_node("A", shown), chain_node("B", shown));
        let mut state = holding_real();
        let inputs = choose_inputs(&mut state, &[&a, &b], REAL_AMOUNT / 2, &rate()).unwrap();
        let account = XmrAccount::from_seed(&[3; 64]).unwrap();
        let to = crate::parse_address(
            &XmrAccount::from_seed(&[4; 64])
                .unwrap()
                .primary_address(crate::MoneroNetwork::Stagenet),
            crate::MoneroNetwork::Stagenet,
        )
        .unwrap();
        let signable = SignableTransaction::new(
            RctType::ClsagBulletproofPlus,
            Zeroizing::new([7; 32]),
            inputs.rings,
            vec![(*to.inner(), REAL_AMOUNT / 2)],
            Change::new(account.pair().clone(), None),
            Vec::new(),
            rate(),
        )
        .unwrap();
        let real = signable.necessary_fee();
        println!("real fee {real}, bound {}", fee_bound(&rate(), 1));
        assert!(real.saturating_mul(2) <= fee_bound(&rate(), 1), "{real}");
        // And the least fee refused early is below what a real one costs at
        // the real rate.
        assert!(least_fee() < fee_bound(&rate(), 1));
    }

    #[test]
    fn a_failed_ring_choice_is_not_retried_without_the_user() {
        let (_, shown) = record();
        let a = chain_node("A", shown);
        let mut b = chain_node("B", shown);
        b.lie_all = true;
        let mut state = holding_real();
        assert!(choose_inputs(&mut state, &[&a, &b], REAL_AMOUNT / 2, &rate()).is_err());
        assert_eq!(state.outputs[0].ring_tries, 1);
        // Even with honest nodes now: the user decides.
        let honest = chain_node("B", shown);
        assert_eq!(
            choose_inputs(&mut state, &[&a, &honest], REAL_AMOUNT / 2, &rate()).unwrap_err(),
            SendError::RingRetry
        );
        assert_eq!(allow_ring_retry(&mut state), 1);
        assert!(choose_inputs(&mut state, &[&a, &honest], REAL_AMOUNT / 2, &rate()).is_ok());
        // A failure before any output was asked for isn't counted.
        let mut state = holding_real();
        let mut short = chain_node("B", shown);
        short.distribution = vec![1, 2];
        let mut short_a = chain_node("A", shown);
        short_a.distribution = vec![1, 2];
        assert!(choose_inputs(&mut state, &[&short_a, &short], REAL_AMOUNT / 2, &rate()).is_err());
        assert_eq!(state.outputs[0].ring_tries, 0);
    }

    #[test]
    fn decoys_are_not_chosen_while_the_wallet_is_behind() {
        let (_, shown) = record();
        let (mut a, mut b) = (chain_node("A", shown), chain_node("B", shown));
        a.tip = 300;
        b.tip = 300;
        let mut state = holding_real();
        assert_eq!(
            choose_inputs(&mut state, &[&a, &b], REAL_AMOUNT / 2, &rate()).unwrap_err(),
            SendError::Behind
        );
        assert_eq!(state.outputs[0].ring_tries, 0);
    }

    #[test]
    fn pending_is_all_or_none_and_can_be_given_back() {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![owned(150, 9), owned(160, 8)];
        let known = state.outputs[0].key_image;
        let signed = SignedXmr {
            tx: Transaction::V2 {
                prefix: monero_wallet::transaction::TransactionPrefix {
                    additional_timelock: monero_wallet::transaction::Timelock::None,
                    inputs: vec![],
                    outputs: vec![],
                    extra: vec![],
                },
                proofs: None,
            },
            hash: [7; 32],
            fee: 1,
            key_images: vec![known, [0xaa; 32]],
        };
        assert_eq!(mark_pending(&mut state, &signed, 1), Err(SendError::Record));
        assert!(state.outputs.iter().all(|o| o.pending.is_none()));
        let signed = SignedXmr {
            key_images: vec![known],
            ..signed
        };
        mark_pending(&mut state, &signed, 1).unwrap();
        assert_eq!(release_pending(&mut state, &[8; 32]), 0);
        assert_eq!(release_pending(&mut state, &[7; 32]), 1);
        assert!(state.outputs.iter().all(|o| o.pending.is_none()));
    }

    #[test]
    fn the_fee_rate_is_the_higher_of_two_close_answers_capped() {
        let mut a = node("A");
        a.fee = Some(30_000);
        let b = node("B");
        let rate = fee_rate(&[&a, &b], Priority::Normal).unwrap();
        assert_eq!(rate.per_weight(), 30_000);
        let b2 = node("B");
        let mut a3 = node("A");
        a3.fee = Some(20_000);
        let rate = fee_rate(&[&a3, &b2], Priority::Normal).unwrap();
        // A node offering next to nothing: refused, not followed.
        let mut low = node("B");
        low.fee = Some(1);
        assert_eq!(
            fee_rate(&[&a3, &low], Priority::Normal).unwrap_err(),
            SendError::Disagree
        );
        // Nodes suggesting a fortune are capped; one operator twice is one
        // answer.
        let mut greedy = node("A");
        greedy.fee = Some(5_000_000);
        let mut also = node("B");
        also.fee = Some(4_000_000);
        assert_eq!(
            fee_rate(&[&greedy, &also], Priority::Normal)
                .unwrap()
                .per_weight(),
            MAX_PER_WEIGHT
        );
        let a2 = node("A");
        assert!(
            fee_rate(&[&a, &a2], Priority::Normal).is_err(),
            "one operator twice"
        );
        // The rounding is monerod's, whatever a node says: a fee for any
        // weight is the weight times the rate, rounded up to 10,000.
        assert_eq!(rate.calculate_fee_from_weight(1_000), 20_000_000);
        assert_eq!(rate.calculate_fee_from_weight(1), 20_000);
        let tiny = FeeRate::new(3, FEE_MASK).unwrap();
        assert_eq!(tiny.calculate_fee_from_weight(1), 10_000);
    }

    /// Mainnet's fees by priority on 2026-12-06 (Low, Normal, Elevated).
    const MAINNET: [u64; 3] = [20_000, 80_000, 320_000];

    fn by_priority(op: &'static str, by: [u64; 3]) -> Fake {
        let mut n = node(op);
        n.by_priority = Some(by);
        n
    }

    /// Both operators are asked at the priority chosen, and only at it.
    #[test]
    fn both_operators_are_asked_at_the_priority_chosen() {
        for (p, want) in [
            (Priority::Low, 20_000),
            (Priority::Normal, 80_000),
            (Priority::Elevated, 320_000),
        ] {
            let (a, b) = (by_priority("A", MAINNET), by_priority("B", MAINNET));
            assert_eq!(fee_rate(&[&a, &b], p).unwrap().per_weight(), want);
            assert_eq!(*a.asked.lock().unwrap(), vec![p]);
            assert_eq!(*b.asked.lock().unwrap(), vec![p]);
        }
        // LOW_RATE is the floor: mainnet's lowest priority asks no less.
        assert_eq!(MAINNET[0], LOW_RATE);
    }

    /// Low and Elevated keep every check Normal has: two operators, no
    /// more than twice apart, the higher answer, capped.
    #[test]
    fn low_and_elevated_keep_the_fee_checks() {
        for p in [Priority::Low, Priority::Elevated] {
            // One public operator, or one operator twice, is not enough.
            let a = by_priority("A", MAINNET);
            assert!(fee_rate(&[&a], p).is_err(), "{p:?}");
            let a2 = by_priority("A", MAINNET);
            assert!(fee_rate(&[&a, &a2], p).is_err(), "{p:?}");
            // The user's own node alone is.
            let mine = own(by_priority("your own node", MAINNET));
            assert!(fee_rate(&[&mine], p).is_ok(), "{p:?}");
            assert!(fee_rate(&[&mine, &a], p).is_err(), "{p:?}");
        }
        // The higher of two close answers.
        let a = by_priority("A", [30_000, 80_000, 320_000]);
        let b = by_priority("B", MAINNET);
        assert_eq!(
            fee_rate(&[&a, &b], Priority::Low).unwrap().per_weight(),
            30_000
        );
        let a = by_priority("A", MAINNET);
        let b = by_priority("B", [20_000, 80_000, 600_000]);
        assert_eq!(
            fee_rate(&[&a, &b], Priority::Elevated)
                .unwrap()
                .per_weight(),
            600_000
        );
        // More than twice apart at the priority asked: refused, even when
        // the other priorities agree.
        let a = by_priority("A", MAINNET);
        let low = by_priority("B", [9_000, 80_000, 320_000]);
        assert_eq!(
            fee_rate(&[&a, &low], Priority::Low).unwrap_err(),
            SendError::Disagree
        );
        assert!(fee_rate(&[&a, &low], Priority::Normal).is_ok());
        let high = by_priority("B", [20_000, 80_000, 700_000]);
        assert_eq!(
            fee_rate(&[&a, &high], Priority::Elevated).unwrap_err(),
            SendError::Disagree
        );
        // Nodes asking a fortune at Elevated are capped, and it is said
        // (XMR review #7).
        let greedy = by_priority("A", [20_000, 80_000, 4_000_000]);
        let also = by_priority("B", [20_000, 80_000, 3_000_000]);
        assert_eq!(
            fee_rate(&[&greedy, &also], Priority::Elevated)
                .unwrap()
                .per_weight(),
            MAX_PER_WEIGHT
        );
        let (rate, capped) = fee_rate_capped(&[&greedy, &also], Priority::Elevated).unwrap();
        assert_eq!((rate.per_weight(), capped), (MAX_PER_WEIGHT, true));
        let (_, capped) = fee_rate_capped(&[&greedy, &also], Priority::Normal).unwrap();
        assert!(!capped);
        let at_cap = by_priority("A", [20_000, 80_000, MAX_PER_WEIGHT]);
        let also_at = by_priority("B", [20_000, 80_000, MAX_PER_WEIGHT]);
        assert!(
            !fee_rate_capped(&[&at_cap, &also_at], Priority::Elevated)
                .unwrap()
                .1
        );
    }

    /// The priority of a payment reaches both operators and its plan.
    #[test]
    fn a_plan_is_made_at_the_priority_chosen() {
        let (_, shown) = record();
        let mut a = chain_node("A", shown);
        let mut b = chain_node("B", shown);
        a.by_priority = Some(MAINNET);
        b.by_priority = Some(MAINNET);
        let mut state = holding_real();
        let plan =
            plan_payment(&mut state, &[&a, &b], REAL_AMOUNT / 2, Priority::Elevated).unwrap();
        assert_eq!(plan.fee_rate.per_weight(), 320_000);
        assert_eq!(*a.asked.lock().unwrap(), vec![Priority::Elevated]);
        assert_eq!(*b.asked.lock().unwrap(), vec![Priority::Elevated]);
        let mut state = holding_real();
        let plan = plan_payment(&mut state, &[&a, &b], REAL_AMOUNT / 2, Priority::Low).unwrap();
        assert_eq!(plan.fee_rate.per_weight(), 20_000);
    }

    #[test]
    fn decoy_data_needs_two_operators_agreeing() {
        let a = node("A");
        let b = node("B");
        let guard = Guarded::new(&a, Some(&b), 900);
        use futures_executor::block_on;
        assert_eq!(
            block_on(ProvidesUnvalidatedDecoys::ringct_output_distribution(
                &guard,
                ..=50
            ))
            .unwrap(),
            (1..=100).collect::<Vec<_>>()
        );
        let got = block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
            &guard,
            &[1, 2, 3],
            EvaluateUnlocked::Normal,
        ))
        .unwrap();
        assert_eq!(got.len(), 3);
        // The tip is the verified one, never a node's.
        assert_eq!(block_on(guard.latest_block_number()).unwrap(), 900);

        // One operator gives another key for a candidate: refused.
        let mut liar = node("B");
        liar.lie_at = Some(2);
        let guard = Guarded::new(&a, Some(&liar), 900);
        assert!(block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
            &guard,
            &[1, 2, 3],
            EvaluateUnlocked::Normal
        ))
        .is_err());
        // Another distribution: refused.
        let mut other = node("B");
        other.distribution = (2..=101).collect();
        let guard = Guarded::new(&a, Some(&other), 900);
        assert!(
            block_on(ProvidesUnvalidatedDecoys::ringct_output_distribution(
                &guard,
                ..=50
            ))
            .is_err()
        );
    }

    #[test]
    fn a_first_batch_with_many_locked_candidates_is_refused() {
        let mut a = node("A");
        a.locked = vec![1, 2, 3];
        let mut b = node("B");
        b.locked = vec![1, 2, 3];
        use futures_executor::block_on;
        let guard = Guarded::new(&a, Some(&b), 900);
        assert!(block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
            &guard,
            &[1, 2, 3, 4],
            EvaluateUnlocked::Normal
        ))
        .is_err());
        // Two locked in the first batch are allowed; later batches aren't
        // counted.
        a.locked = vec![1, 2];
        b.locked = vec![1, 2];
        let guard = Guarded::new(&a, Some(&b), 900);
        assert!(block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
            &guard,
            &[1, 2, 3, 4],
            EvaluateUnlocked::Normal
        ))
        .is_ok());
        let mut c = node("A");
        c.locked = vec![5, 6, 7];
        let mut d = node("B");
        d.locked = vec![5, 6, 7];
        let guard = Guarded::new(&c, Some(&d), 900);
        guard
            .first
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
            &guard,
            &[5, 6, 7],
            EvaluateUnlocked::Normal
        ))
        .is_ok());
    }

    /// Re-review R2: the most one payment can send counts the output a
    /// given-up payment forces in, then the largest others, 16 in all.
    #[test]
    fn the_most_in_one_payment_counts_a_forced_input() {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = (0..MAX_INPUTS as u64)
            .map(|i| owned(150, 10_000 + i))
            .collect();
        state.outputs.push(owned(150, 1));
        let old = [7u8; 32];
        let marked = state.outputs.len() - 1;
        state.outputs[marked].pending = Some((old, 1));
        give_up(&mut state, &old);
        let others: u64 = (0..MAX_INPUTS as u64).map(|i| 10_000 + i).sum();
        // The smallest other (10,000) makes way for the forced 1.
        assert_eq!(spendable_in_one(&state), others - 10_000 + 1);
    }

    /// A payment given up (XMR review #1): its outputs count again, and
    /// the next payment spends one of them whatever its amount, so the two
    /// can't both be mined.
    #[test]
    fn the_next_payment_after_a_give_up_spends_one_of_its_outputs() {
        let a = node("A");
        let b = node("B");
        let mut state = ScanState::new(100);
        state.next = 200;
        let big = 5_000_000_000_000;
        // The given-up payment spent the two smaller outputs.
        state.outputs = vec![
            owned(150, big),
            owned(160, 3_000_000_000),
            owned(170, 2_000_000_000),
        ];
        let old = [7u8; 32];
        state.outputs[1].pending = Some((old, 1));
        state.outputs[2].pending = Some((old, 1));
        assert_eq!(give_up(&mut state, &[8; 32]), 0);
        assert_eq!(give_up(&mut state, &old), 2);
        assert_eq!(state.balance().spendable, big + 5_000_000_000);
        assert_eq!(live_given_up(&state), vec![old]);
        // A small amount still takes the larger of the marked outputs; the
        // rest comes back as change. Without the mark, the largest alone.
        assert_eq!(required_inputs(&state).unwrap(), vec![1]);
        let mut unmarked = state.clone();
        for o in &mut unmarked.outputs {
            o.given_up.clear();
        }
        assert_eq!(required_inputs(&unmarked).unwrap(), Vec::<usize>::new());

        // Through choose_inputs, with real decoys: a larger unmarked output
        // is passed over for the marked one, which covers the amount.
        let (_, shown) = record();
        let (ca, cb) = (chain_node("A", shown), chain_node("B", shown));
        let mut real = holding_real();
        real.outputs.push(owned(160, REAL_AMOUNT * 10));
        real.outputs[0].pending = Some((old, 1));
        give_up(&mut real, &old);
        let inputs = choose_inputs(&mut real, &[&ca, &cb], REAL_AMOUNT / 2, &rate()).unwrap();
        assert_eq!(inputs.chosen, vec![0]);
        // Without the mark the largest comes first (and its stand-in record
        // is refused, showing it was the one chosen).
        real.outputs[0].given_up.clear();
        assert_eq!(
            choose_inputs(&mut real, &[&ca, &cb], REAL_AMOUNT / 2, &rate()).unwrap_err(),
            SendError::Record
        );
        // An amount above the marked output: it and the largest.
        let mut both = holding_real();
        both.outputs.push(owned(160, REAL_AMOUNT * 10));
        both.outputs[0].pending = Some((old, 1));
        give_up(&mut both, &old);
        assert_eq!(required_inputs(&both).unwrap(), vec![0]);

        // On its way in a new payment, the old one is conflicted already.
        state.outputs[1].pending = Some(([9; 32], 2));
        assert!(live_given_up(&state).is_empty());
        assert_eq!(required_inputs(&state).unwrap(), Vec::<usize>::new());
        // Given up too: both marks on that output; one input covers both.
        give_up(&mut state, &[9; 32]);
        assert_eq!(live_given_up(&state), vec![old, [9; 32]]);
        assert_eq!(required_inputs(&state).unwrap(), vec![1]);

        // None of its outputs spendable now (say, too young after a step
        // back): refused rather than paid from other coins.
        let mut waiting = state.clone();
        waiting.outputs[1].height = 199;
        waiting.outputs[2].height = 199;
        assert_eq!(
            choose_inputs(&mut waiting, &[&a, &b], 1_000_000, &rate()).unwrap_err(),
            SendError::GivenUpWaiting
        );
    }

    /// The marks clear once a payment spending one of the outputs is mined,
    /// or once the given-up payment itself turns up in a block.
    #[test]
    fn the_marks_clear_once_a_conflicting_payment_is_in_a_block() {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![owned(150, 9), owned(160, 8), owned(170, 7)];
        let old = [7u8; 32];
        state.outputs[0].pending = Some((old, 1));
        state.outputs[1].pending = Some((old, 1));
        give_up(&mut state, &old);
        // The next payment spent output 1 and is mined.
        let image = state.outputs[1].key_image;
        crate::scan::mark_spent(&mut state.outputs, image, [5; 32], 190);
        assert!(state.outputs[0].given_up.is_empty());
        assert!(live_given_up(&state).is_empty());
        assert_eq!(required_inputs(&state).unwrap(), Vec::<usize>::new());
        // The spent one keeps its mark, so a step back that undoes the spend
        // (it is then pending) still conflicts with the old payment.
        assert_eq!(state.outputs[1].given_up, vec![old]);

        // The old payment itself turns up in a block: every output it spent
        // is spent by it, and nothing is required any more.
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![owned(150, 9), owned(160, 8), owned(170, 7)];
        state.outputs[0].pending = Some((old, 1));
        state.outputs[1].pending = Some((old, 1));
        give_up(&mut state, &old);
        let first = state.outputs[0].key_image;
        crate::scan::mark_spent(&mut state.outputs, first, old, 195);
        assert!(
            state.outputs[1].given_up.is_empty(),
            "cleared on the others"
        );
        assert!(live_given_up(&state).is_empty());
        let second = state.outputs[1].key_image;
        crate::scan::mark_spent(&mut state.outputs, second, old, 195);
        assert_eq!(state.outputs[1].spent, Some((old, 195)));
        assert_eq!(state.balance().spendable, 7);
    }

    fn owned(height: u64, amount: u64) -> Owned {
        Owned {
            tx: [height as u8; 32],
            index: 0,
            global_index: height,
            amount,
            major: 0,
            minor: 0,
            height,
            miner: false,
            lock: Lock::None,
            key: [height as u8; 32],
            key_image: [height as u8 + 1; 32],
            spent: None,
            wallet_output: vec![1],
            ring: None,
            pending: None,
            ring_tip: 0,
            ring_tries: 0,
            given_up: Vec::new(),
        }
    }

    #[test]
    fn only_outputs_spendable_by_the_wallet_s_own_records_are_chosen() {
        let a = node("A");
        let b = node("B");
        let mut state = ScanState::new(100);
        state.next = 200; // verified up to 199
        let mut too_new = owned(195, 1_000_000_000_000);
        too_new.height = 195;
        let mut timed = owned(110, 1_000_000_000_000);
        timed.lock = Lock::Time(1);
        let mut pending = owned(120, 1_000_000_000_000);
        pending.pending = Some(([1; 32], 5));
        let mut spent = owned(130, 1_000_000_000_000);
        spent.spent = Some(([2; 32], 140));
        let mut unrecorded = owned(140, 1_000_000_000_000);
        unrecorded.wallet_output = Vec::new();
        let good = owned(150, 5);
        state.outputs = vec![too_new, timed, pending, spent, unrecorded, good];
        assert_eq!(
            choose_inputs(&mut state, &[&a, &b], 1, &rate()).unwrap_err(),
            SendError::NotEnough {
                needed: 1 + fee_bound(&rate(), 1),
                spendable: 5
            }
        );
        assert_eq!(
            choose_inputs(&mut state, &[&a, &b], 0, &rate()).unwrap_err(),
            SendError::Zero
        );
        // Nothing was given a ring.
        assert!(state.outputs.iter().all(|o| o.ring.is_none()));
    }

    #[test]
    fn a_signed_payment_s_outputs_wait_as_pending() {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![owned(150, 9), owned(160, 8)];
        let image = state.outputs[1].key_image;
        let tx = Transaction::V2 {
            prefix: monero_wallet::transaction::TransactionPrefix {
                additional_timelock: monero_wallet::transaction::Timelock::None,
                inputs: vec![],
                outputs: vec![],
                extra: vec![],
            },
            proofs: None,
        };
        let signed = SignedXmr {
            tx,
            hash: [7; 32],
            fee: 1,
            key_images: vec![image],
        };
        mark_pending(&mut state, &signed, 42).unwrap();
        assert_eq!(state.outputs[1].pending, Some(([7; 32], 42)));
        assert_eq!(state.outputs[0].pending, None);
        // Pending counts nowhere in the balance.
        assert_eq!(state.balance().spendable + state.balance().locked, 9);
        let stranger = SignedXmr {
            key_images: vec![[0xaa; 32]],
            ..signed
        };
        assert_eq!(
            mark_pending(&mut state, &stranger, 1),
            Err(SendError::Record)
        );
    }
}
