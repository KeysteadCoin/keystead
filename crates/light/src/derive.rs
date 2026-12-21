//! Deriving a voter period's stake root (header-v4 §4.4), exactly as a full
//! node fixes it at the period's first block `E`: the stakes unspent at the
//! previous period's first block, changed by the window's blocks that took
//! effect, then eligibility, `active`, absence, the drawn set and the root.
//!
//! Pure: everything comes in as arguments, already proven against headers
//! by the caller. Every spend is checked with the consensus crate's own
//! transaction rules, so honest stakes can't be removed without their keys.
//!
//! Delegation (`docs/spec/delegation.md` §5): the client replays each
//! block's seats and records and the epoch-boundary steps on its own copy
//! of the delegation state, and tracks the minted total from each block's
//! votes, so every field the root commits is its own.
//!
//! Finality (`docs/spec/finality.md` §14): likewise it runs a full node's
//! finality steps on its own copy of the finality state, checking every
//! attestation and piece of evidence, so the root's finality field is its
//! own too, and what it shows as final is what its own state finalised.

use std::collections::{BTreeMap, BTreeSet};

use keystead_common::{Amount, Hash256};
use keystead_consensus::block::StakeChanges;
use keystead_consensus::delegation::{
    apply_records, epoch_boundary, record_seats, registry_root, stake_spent, tx_records,
    with_voter, MemoryDeleg, RecordContext, Weights,
};
use keystead_consensus::ffg::{Attestation, Evidence};
use keystead_consensus::ffg_state::{Ancestors, BodyEvent, BodyUndo, Burn, FfgState};
use keystead_consensus::reward::StakingPayouts;
use keystead_consensus::stake::{snapshot_fixed_at, Stake};
use keystead_consensus::stake_root::{RootExtras, StakeRoot};
use keystead_consensus::subsidy::{scheduled_supply, subsidy_parts};
use keystead_consensus::tx::{OutPoint, OutputKind, TxOut};
use keystead_consensus::validate::{check_tx, check_tx_inputs, MemoryUtxos, UtxoEntry};
use keystead_consensus::vote::{Attendance, DrawSeed, Snapshot, Vote};
use keystead_consensus::{BlockError, Params, Tx};

use crate::stakes::PeriodState;

/// One block of the window `E − voter_period … E − 1`, as the caller has
/// proven it.
#[derive(Clone, Debug)]
pub struct WindowBlock {
    pub height: u64,
    pub hash: Hash256,
    /// Its draw seed (ADR 0114): what its committee is drawn with.
    pub seed: DrawSeed,
    /// The block's stake changes, from its proven tail.
    pub changes: StakeChanges,
    /// Whether its child's votes cancelled it (the client's own check).
    pub cancelled: bool,
    /// The votes its child carries about it (for absence).
    pub carried: Vec<Vote>,
    /// Its attestations and evidence (`finality.md` §3), checked against
    /// its proven tail's leaves by the caller.
    pub attestations: Vec<Attestation>,
    pub evidence: Vec<Evidence>,
}

/// What deriving a period's state came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Derived {
    /// The root matches the header's: the state to keep.
    Matches(Box<PeriodState>),
    /// A proof is missing: the branch waits, and another node is asked.
    Missing(String),
    /// A proven transaction breaks a rule a full node applies: the branch
    /// is invalid.
    Invalid(String),
    /// Everything present, and the root differs from the header's: the
    /// branch stays pending and is never followed (a rule this client
    /// doesn't know may apply, header-v4 §4.4).
    Mismatch(StakeRoot),
}

fn output_of(stake: &Stake) -> TxOut {
    stake.output()
}

fn spends_stakes(tx: &Tx) -> bool {
    tx.outputs.iter().any(|o| o.kind == OutputKind::Unbonding)
}

/// Whether `tx` carries a delegation or service-node record (named by its
/// block's stake-change leaf, `docs/spec/delegation.md` §5).
pub fn carries_records(tx: &Tx) -> bool {
    !tx.is_coinbase()
        && tx.extensions.iter().any(|e| {
            e.kind == keystead_consensus::delegation::NODE_RECORD
                || e.kind == keystead_consensus::delegation::DELEGATION_RECORD
        })
}

/// The new coins block `height` issues (its coinbase: the PoW share its
/// votes earn, and the staking rewards they pay), carrying `votes` on a
/// parent governed by `voters`, whose committee `parent_seed` draws (ADR
/// 0114); `minted` is the total before it, after any
/// cancellation of the parent. `missed` holds the stakes whose votes the
/// finality state at the block's snapshot point leaves unpaid
/// (`finality.md` §7). As the node computes it (spec §4.7, §7).
pub fn issuance(
    height: u64,
    voters: &Snapshot,
    parent_seed: &DrawSeed,
    votes: &[Vote],
    minted: Amount,
    missed: &BTreeSet<OutPoint>,
    params: &Params,
) -> Option<Amount> {
    let parts = subsidy_parts(height, params);
    let payouts = if voters.voting_active() {
        // The Staking Reserve: every subsidy so far less what was minted.
        let reserve = scheduled_supply(height.saturating_sub(1), params).checked_sub(minted)?;
        StakingPayouts::compute(
            voters,
            parent_seed,
            votes,
            parts.staking,
            reserve,
            params,
            &|stake| missed.contains(stake),
        )
    } else {
        StakingPayouts::none()
    };
    payouts
        .pow_issued(parts.pow)
        .checked_add(payouts.gross_total()?)
}

/// Derives the state fixed at `E` (height `e_height`), whose header carries
/// `e_root`.
///
/// - `previous`: the state at `E − voter_period` on this branch (its
///   `unspent` is the starting set, its delegation state and minted total
///   are as of its snapshot point, and `issued` is its own block's
///   issuance);
/// - `window`: the blocks `E − voter_period … E − 1`, ascending;
/// - `transactions`: per window height, the stake and record transactions
///   its stake-change leaf points to (from `StakeDiff`, each proven in its
///   block), in block order;
/// - `ended_voters`: the snapshot that governed the window's blocks (from
///   the state a period before `previous`), for absence, seats, rewards
///   and the records' concentration cap;
/// - `chain`: the branch's block hashes, for finality's targets, seeds and
///   justified checkpoints;
/// - `served_ffg`: the root's finality field as a node served it, used
///   only when `previous` has no finality state (only a store written
///   before `StakeSet` pages carried it; a start from an assumed
///   checkpoint has it, protocol 25): otherwise the client derives that
///   state itself
///   (`finality.md` §14), running a full node's finality steps over the
///   window: cancellations, transitions, attestations (signatures
///   checked against its own committees), the stake events and evidence,
///   whose burns leave the stake set.
// Each input is a distinct proven piece of the period; a struct of them
// would only rename the list.
#[allow(clippy::too_many_arguments)]
pub fn derive_period(
    previous: &PeriodState,
    window: &[WindowBlock],
    transactions: &BTreeMap<u64, Vec<Tx>>,
    ended_voters: &Snapshot,
    e_height: u64,
    e_root: &Hash256,
    served_ffg: &Hash256,
    chain: &impl Ancestors,
    params: &Params,
) -> Derived {
    let mut finality = previous.ffg.clone().map(FinalityRun::new);
    let mut unspent: BTreeMap<OutPoint, Stake> =
        previous.unspent.iter().map(|s| (s.outpoint, *s)).collect();
    let mut deleg: MemoryDeleg = previous.deleg.clone();
    // Kept in step through the window, as a node keeps it through a block.
    let mut weights = Weights::new(&deleg, &unspent);
    let mut minted = Amount::from_units(previous.root.minted);
    let in_force = ended_voters.voting_active();
    let ctx = RecordContext {
        params,
        height: 0,
        eligible_total: ended_voters.eligible_total(),
    };
    let overflow = || Derived::Invalid("the minted total overflows".into());

    for (i, block) in window.iter().enumerate() {
        let txs = transactions
            .get(&block.height)
            .map_or(&[][..], Vec::as_slice);
        // Finality (`finality.md` §4), as a full node runs it: the parent's
        // body cancelled if this block cancels it (the first block's
        // parent was handled when `previous` was derived), the transition,
        // then this block's attestations, body and evidence. Burned stakes
        // leave the stake set.
        // The reward rule (`finality.md` §7) reads the state at this
        // block's snapshot point, between those steps.
        let mut missed = BTreeSet::new();
        if let Some(run) = finality.as_mut() {
            let cancels = i > 0 && window[i - 1].cancelled;
            let broken = |e: BlockError| {
                Derived::Invalid(format!(
                    "block {} breaks finality's rules: {e}",
                    block.height
                ))
            };
            let mut burns = Vec::new();
            if i > 0 {
                match run.before_snapshot(block.height, cancels, true, chain, params) {
                    Ok(early) => burns = early,
                    Err(e) => return broken(e),
                }
                missed = missed_finality(&run.state, block.height, &window[i - 1].carried, params);
            }
            match run.step(block, txs, false, cancels, chain, params) {
                Ok(more) => burns.extend(more),
                Err(e) => return broken(e),
            }
            run.pending_burns = burns;
            // A burned stake stays in its snapshot, but its votes are
            // invalid from the block after the burn (`finality.md` §8): the
            // votes on this block, carried by its child, are judged by the
            // state after this block, as a full node judges them by its
            // parent's (pentest F-29).
            if !run.state.banned.is_empty()
                && block.carried.iter().any(|v| {
                    ended_voters
                        .stake(&v.stake)
                        .is_some_and(|s| run.state.banned.contains(&s.ffg_key))
                })
            {
                return Derived::Invalid(format!(
                    "block {} carries a vote by a burned stake",
                    block.height + 1
                ));
            }
        }
        // Every outpoint and record the leaf names, accounted for by exactly
        // the transactions fetched (header-v4 §4.4 step 1).
        let mut spent_by_txs = Vec::new();
        let mut created_by_txs = Vec::new();
        let mut records_by_txs = Vec::new();
        for tx in txs {
            let txid = tx.txid();
            if spends_stakes(tx) {
                spent_by_txs.extend(tx.inputs.iter().map(|i| i.prevout));
            }
            for (vout, output) in tx.outputs.iter().enumerate() {
                if output.is_stake() {
                    created_by_txs.push(OutPoint {
                        txid,
                        // At most 2,000 outputs (spec §3.2).
                        vout: vout as u32,
                    });
                }
            }
            if carries_records(tx) {
                records_by_txs.push(txid);
            }
        }
        spent_by_txs.sort_unstable();
        created_by_txs.sort_unstable();
        if spent_by_txs != block.changes.spent
            || created_by_txs != block.changes.created
            || records_by_txs != block.changes.records
        {
            return Derived::Missing(format!(
                "the stake transactions of block {} don't match its stake changes",
                block.height
            ));
        }
        // What the block's votes decide before its own transactions (the
        // first block's is in `previous` already): its parent's seats, and
        // its own issuance unless its child cancels it.
        if i == 0 {
            if !block.cancelled {
                let Some(m) = minted.checked_add(previous.issued) else {
                    return overflow();
                };
                minted = m;
            }
        } else {
            let parent = &window[i - 1];
            if in_force {
                record_seats(&mut deleg, ended_voters, &parent.seed, &parent.carried);
            }
            if !block.cancelled {
                let Some(m) = issuance(
                    block.height,
                    ended_voters,
                    &parent.seed,
                    &parent.carried,
                    minted,
                    &missed,
                    params,
                )
                .and_then(|issued| minted.checked_add(issued)) else {
                    return overflow();
                };
                minted = m;
            }
        }
        if block.cancelled {
            // Its transactions never took effect (its burns are still
            // applied below, with the next block's).
            if let Some(run) = finality.as_mut() {
                burn_stakes(&run.pending_burns, &mut unspent, &mut weights, &mut deleg);
            }
            continue;
        }
        // In block order, as a full node applies them: a stake created and
        // spent in one block is created before it is spent (header-v4
        // §4.4), and each record sees the stakes as they stand after its
        // own transaction.
        for tx in txs {
            let txid = tx.txid();
            if spends_stakes(tx) {
                // Every input must be a stake the client tracks, with its
                // whole output: then every rule a full node applies can be
                // checked (§3.2, §3.3, §3.4).
                let mut view = MemoryUtxos::default();
                for input in &tx.inputs {
                    let Some(stake) = unspent.get(&input.prevout) else {
                        return Derived::Invalid(format!(
                            "block {} spends a stake that doesn't exist",
                            block.height
                        ));
                    };
                    view.0.insert(
                        input.prevout,
                        UtxoEntry {
                            output: output_of(stake),
                            height: stake.height,
                            coinbase: false,
                        },
                    );
                }
                if let Err(e) = check_tx(tx)
                    .and_then(|()| check_tx_inputs(tx, &view, block.height, params).map(|_| ()))
                {
                    return Derived::Invalid(format!(
                        "block {} spends stakes against the rules: {e}",
                        block.height
                    ));
                }
                for input in &tx.inputs {
                    if let Some(stake) = unspent.remove(&input.prevout) {
                        weights.spent(&deleg, &stake);
                    }
                    stake_spent(&mut deleg, &input.prevout);
                }
            }
            for (vout, output) in tx.outputs.iter().enumerate() {
                if !output.is_stake() {
                    continue;
                }
                // The deposit signature, as a full node checks it with the
                // inputs (finality.md §2, §14).
                let deposit_ok = match &output.kind {
                    OutputKind::Stake {
                        reward_lock,
                        ffg_key,
                        deposit_sig,
                        ..
                    } => keystead_consensus::bls::verify(
                        ffg_key,
                        &params.ffg_root(
                            "deposit",
                            &keystead_consensus::tx::deposit_data(
                                ffg_key,
                                &output.lock,
                                reward_lock,
                                output.amount,
                            ),
                        ),
                        deposit_sig,
                    ),
                    _ => true,
                };
                if check_tx(tx).is_err() || output.amount < params.min_stake || !deposit_ok {
                    return Derived::Invalid(format!(
                        "block {} creates a stake that breaks the rules",
                        block.height
                    ));
                }
                let outpoint = OutPoint {
                    txid,
                    vout: vout as u32,
                };
                let entry = UtxoEntry {
                    output: *output,
                    height: block.height,
                    coinbase: false,
                };
                let Some(stake) = Stake::from_utxo(outpoint, &entry) else {
                    continue;
                };
                weights.created(&stake);
                // A tracked outpoint created again: only a replayed
                // transaction could do that.
                if unspent.insert(outpoint, stake).is_some() {
                    return Derived::Invalid(format!(
                        "block {} creates a stake that already exists",
                        block.height
                    ));
                }
            }
            if carries_records(tx) {
                let records = match tx_records(tx) {
                    Ok(records) => records,
                    Err(e) => {
                        return Derived::Invalid(format!(
                            "block {} carries a malformed record: {e}",
                            block.height
                        ))
                    }
                };
                let Some(anchor) = tx.inputs.first() else {
                    return Derived::Invalid(format!(
                        "block {} carries a record without an input",
                        block.height
                    ));
                };
                let ctx = RecordContext {
                    height: block.height,
                    ..ctx
                };
                if let Err(e) = apply_records(
                    &mut deleg,
                    &records,
                    &anchor.prevout,
                    &unspent,
                    &mut weights,
                    &ctx,
                ) {
                    return Derived::Invalid(format!(
                        "block {} carries a record against the rules: {e}",
                        block.height
                    ));
                }
            }
        }
        // The block's burns, after its transactions: they may cover stakes
        // it created itself.
        if let Some(run) = finality.as_mut() {
            burn_stakes(&run.pending_burns, &mut unspent, &mut weights, &mut deleg);
        }
    }

    // `E`'s own finality steps up to the snapshot point: the window's last
    // block cancelled if `E` cancels it (restored stakes of burned keys
    // burn here, before the snapshot), and the transition.
    let mut e_missed = BTreeSet::new();
    let ffg = match finality.as_mut() {
        Some(run) => {
            let cancels = window.last().is_some_and(|b| b.cancelled);
            match run.before_snapshot(e_height, cancels, !window.is_empty(), chain, params) {
                Ok(burns) => {
                    burn_stakes(&burns, &mut unspent, &mut weights, &mut deleg);
                    if let Some(last) = window.last() {
                        e_missed = missed_finality(&run.state, e_height, &last.carried, params);
                    }
                    run.state.commitment()
                }
                Err(e) => {
                    return Derived::Invalid(format!(
                        "block {e_height} breaks finality's rules: {e}"
                    ))
                }
            }
        }
        None => *served_ffg,
    };

    // `E`'s own votes: the window's last block's seats; then, at an epoch's
    // first block, the boundary steps; the snapshot reads what they leave.
    if let Some(last) = window.last() {
        if in_force {
            record_seats(&mut deleg, ended_voters, &last.seed, &last.carried);
        }
    }
    if e_height.is_multiple_of(params.epoch_length) {
        if let Err(e) = epoch_boundary(&mut deleg, &unspent, e_height, minted, params) {
            return Derived::Invalid(format!("the epoch boundary at {e_height} fails: {e}"));
        }
    }

    // The node's own steps (voting_effects): eligibility at the target
    // period, `active` before absence, absence only when both the ended
    // and the target period vote, then the drawn set and the rest.
    let target = e_height + params.voter_period;
    let all: Vec<Stake> = unspent
        .into_values()
        .map(|s| with_voter(&deleg, s))
        .collect();
    let eligible = Snapshot::at_period_start(all.iter().copied(), target, params);
    let active = eligible.voting_active();
    let fixes_snapshot = snapshot_fixed_at(target, params) == Some(e_height);
    let mut absent = BTreeSet::new();
    if fixes_snapshot && active && ended_voters.voting_active() {
        let mut attendance = Attendance::default();
        for block in window {
            attendance.record(ended_voters, &block.seed, &block.carried);
        }
        absent = attendance.left_out(&eligible, params);
    }
    let drawn: Vec<Stake> = if fixes_snapshot {
        eligible.clone().without(&absent).stakes().to_vec()
    } else {
        eligible.stakes().to_vec()
    };
    let in_drawn: BTreeSet<OutPoint> = drawn.iter().map(|s| s.outpoint).collect();
    let rest: Vec<Stake> = all
        .iter()
        .copied()
        .filter(|s| !in_drawn.contains(&s.outpoint))
        .collect();
    let (registry, registry_count) = registry_root(&deleg);
    // The finality state this client derived (or, with no state of its
    // own, only in a store from before protocol 25, the value served); the
    // root commits to it.
    let extras = RootExtras {
        minted: minted.units(),
        registry,
        registry_count,
        ffg,
    };
    let Some(root) = StakeRoot::compute(&drawn, &rest, active, extras) else {
        return Derived::Invalid("stake amounts overflow".into());
    };
    if root.hash() != *e_root {
        return Derived::Mismatch(root);
    }
    // `E`'s own issuance, for the next period's derivation.
    let issued = match window.last() {
        Some(last) => match issuance(
            e_height,
            ended_voters,
            &last.seed,
            &last.carried,
            minted,
            &e_missed,
            params,
        ) {
            Some(issued) => issued,
            None => return overflow(),
        },
        None => Amount::ZERO,
    };
    Derived::Matches(Box::new(PeriodState {
        root,
        unspent: all,
        drawn,
        absent: absent.into_iter().collect(),
        deleg,
        issued,
        ffg: finality.map(|run| run.state),
    }))
}

/// The stakes among `carried`'s voters whose votes `state`, at the snapshot
/// point of the block at `height` carrying them, leaves unpaid
/// (`finality.md` §7), as a full node reads it.
fn missed_finality(
    state: &FfgState,
    height: u64,
    carried: &[Vote],
    params: &Params,
) -> BTreeSet<OutPoint> {
    carried
        .iter()
        .map(|v| v.stake)
        .filter(|stake| state.vote_unpaid(params, height, stake))
        .collect()
}

/// The finality state carried through a window (`finality.md` §4, §14): the
/// state after the last block processed, that block's body record and
/// burns (for its child's cancellation), and committees by epoch and seed.
struct FinalityRun {
    state: FfgState,
    body: BodyUndo,
    burns: Vec<Burn>,
    pending_burns: Vec<Burn>,
    committees: BTreeMap<(u64, Hash256), Vec<Vec<u32>>>,
}

impl FinalityRun {
    fn new(state: FfgState) -> Self {
        FinalityRun {
            state,
            body: BodyUndo::default(),
            burns: Vec::new(),
            pending_burns: Vec::new(),
            committees: BTreeMap::new(),
        }
    }

    /// A block's steps up to the snapshot point: its parent's body
    /// cancelled if it cancels it, then the transition at an epoch's first
    /// block. Returns the cancellation's burns. `has_parent` is false for
    /// the first block of a derivation from genesis's state.
    fn before_snapshot(
        &mut self,
        height: u64,
        cancels: bool,
        has_parent: bool,
        chain: &impl Ancestors,
        params: &Params,
    ) -> Result<Vec<Burn>, BlockError> {
        let mut burns = Vec::new();
        if cancels && has_parent {
            let body = std::mem::take(&mut self.body);
            burns = self.state.cancel_body(params, height, body, &self.burns)?;
        }
        let l = params.ffg.checkpoint_interval;
        if height.is_multiple_of(l) {
            self.state.transition(params, height / l, chain);
        }
        Ok(burns)
    }

    /// One block's finality steps (`finality.md` §4): before the snapshot
    /// unless `whole` is false, then its attestations, body and evidence,
    /// checked in full. Returns everything it burned. With `whole` false the
    /// caller runs [`Self::before_snapshot`] itself and keeps its burns, so
    /// `self.burns` holds only this step's: all a later cancellation's
    /// `cancel_body` reads, since it undoes only burns of the block's own
    /// outputs.
    fn step(
        &mut self,
        block: &WindowBlock,
        txs: &[Tx],
        whole: bool,
        cancels: bool,
        chain: &impl Ancestors,
        params: &Params,
    ) -> Result<Vec<Burn>, BlockError> {
        let mut burns = if whole {
            self.before_snapshot(block.height, cancels, true, chain, params)?
        } else {
            Vec::new()
        };
        let height = block.height;
        // The checks a full node makes without state (counts, the
        // signature budget, order, evidence's shape: a real equivocation
        // with a shared key), before any of it is applied (f7 review H2).
        keystead_consensus::ffg::check_data(
            &block.attestations,
            &block.evidence,
            block.changes.created.len(),
            params,
        )?;
        if !block.attestations.is_empty() {
            let epoch = height / params.ffg.checkpoint_interval;
            let mut found: BTreeMap<u64, Vec<Vec<u32>>> = BTreeMap::new();
            for e in [epoch.checked_sub(1), Some(epoch)].into_iter().flatten() {
                let Some(seed) = FfgState::seed(params, e, chain) else {
                    continue;
                };
                let all = self
                    .committees
                    .entry((e, seed))
                    .or_insert_with(|| self.state.committees(params, e, &seed))
                    .clone();
                found.insert(e, all);
            }
            let lookup =
                |e: u64, j: u32| found.get(&e).and_then(|all| all.get(j as usize).cloned());
            for attestation in &block.attestations {
                self.state
                    .apply_attestation(params, height, attestation, chain, &lookup, true)?;
            }
        }
        let body = self.state.apply_body(params, height, &stake_events(txs))?;
        for evidence in &block.evidence {
            burns.extend(
                self.state
                    .apply_evidence(params, height, evidence, &body, true)?,
            );
        }
        self.body = body;
        self.burns = burns.clone();
        Ok(burns)
    }
}

/// The finality body events of a block's stake transactions (`finality.md`
/// §4 step 5): unstakes with the Unbonding outputs they make, and new
/// stakes. A spend of an Unbonding output never changes the finality state
/// in a valid block (its entry is gone by the time it is withdrawable), so
/// the transactions a light client fetches are all it needs.
fn stake_events(txs: &[Tx]) -> Vec<BodyEvent> {
    let mut events = Vec::new();
    for tx in txs {
        let txid = tx.txid();
        let outpoint = |vout: usize| OutPoint {
            txid,
            // At most 2,000 outputs (spec §3.2).
            vout: vout as u32,
        };
        let unbonding: Vec<(OutPoint, u64)> = tx
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, o)| o.kind == OutputKind::Unbonding)
            .map(|(i, o)| (outpoint(i), o.amount.units()))
            .collect();
        if !unbonding.is_empty() {
            events.push(BodyEvent::Unstaked {
                txid,
                stakes: tx.inputs.iter().map(|i| i.prevout).collect(),
                unbonding,
            });
        }
        for (i, output) in tx.outputs.iter().enumerate() {
            if let OutputKind::Stake { ffg_key, .. } = &output.kind {
                events.push(BodyEvent::StakeCreated {
                    outpoint: outpoint(i),
                    key: *ffg_key,
                    amount: output.amount,
                });
            }
        }
    }
    events
}

/// Takes burned stakes out of the stake set and ends their delegations, as
/// a full node does (`finality.md` §8).
fn burn_stakes(
    burns: &[Burn],
    unspent: &mut BTreeMap<OutPoint, Stake>,
    weights: &mut Weights,
    deleg: &mut MemoryDeleg,
) {
    for burn in burns {
        if let Some(stake) = unspent.remove(&burn.outpoint) {
            weights.spent(deleg, &stake);
            stake_spent(deleg, &burn.outpoint);
        }
    }
}

/// The snapshot a period state governs votes with: its drawn set and its
/// root's `active` flag, exactly what the stake root commits to (and what a
/// full node's snapshot holds).
pub fn snapshot_of(state: &PeriodState) -> Snapshot {
    use keystead_common::codec::write_vec;
    use keystead_common::{Decode, Encode};
    let mut bytes = Vec::new();
    write_vec(&mut bytes, &state.drawn);
    // The eligible total before absence: the drawn set and the stakes
    // sitting out (the concentration cap's base).
    let sitting_out = state
        .unspent
        .iter()
        .filter(|s| state.absent.binary_search(&s.outpoint).is_ok())
        .map(|s| s.amount);
    let eligible = Amount::checked_sum(state.drawn.iter().map(|s| s.amount).chain(sitting_out))
        .unwrap_or(Amount::ZERO);
    eligible.encode(&mut bytes);
    bytes.push(u8::from(state.root.active));
    // The state's own encoding of a sorted, bounded set: it decodes.
    Snapshot::from_bytes(&bytes).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::block::StakeChanges;
    use keystead_consensus::tx::{SpendCondition, TxIn, Witness, TX_VERSION};
    use keystead_consensus::{LockHash, Network};
    use keystead_wallet_core::{sign_input, SecretKey};

    /// No block hashes: the tests derive from states without a finality state.
    struct NoChain;
    impl keystead_consensus::ffg_state::Ancestors for NoChain {
        fn hash_at(&self, _height: u64) -> Option<keystead_common::Hash256> {
            None
        }
        fn seed_at(&self, _height: u64) -> Option<DrawSeed> {
            None
        }
    }

    /// A window block's draw seed: distinct from its stand-in hash, as a
    /// format-5 block's seed is distinct from its id (ADR 0114).
    fn seed_of(height: u64) -> DrawSeed {
        DrawSeed::from_stored(Hash256::tagged("test/seed", &height.to_le_bytes()))
    }

    const KSTD: u64 = 100_000_000;

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32]).unwrap()
    }

    fn condition(n: u8) -> SpendCondition {
        SpendCondition::single(key(n).public_key())
    }

    /// A stake owned (and voted) by key `n`, created at `height`.
    fn stake(n: u8, height: u64) -> Stake {
        Stake {
            outpoint: OutPoint {
                txid: Hash256::sha256(&[n]),
                vout: 0,
            },
            amount: Amount::from_units(20 * KSTD),
            lock: condition(n).lock_hash(),
            vote_key: key(n).public_key(),
            reward_lock: LockHash([n; 32]),
            height,
            voter_key: key(n).public_key(),
            commission: 0,
            node_reward_lock: keystead_consensus::tx::LockHash([0; 32]),
            ffg_key: [1; 48],
            deposit_sig: [2; 96],
        }
    }

    /// Unstakes `stake` into an Unbonding output, signed by key `n` (or
    /// left unsigned).
    fn unstake(stake: &Stake, n: u8, signed: bool) -> Tx {
        let mut tx = Tx {
            version: TX_VERSION,
            inputs: vec![TxIn {
                prevout: stake.outpoint,
                witness: Witness::direct(condition(n), Vec::new()),
            }],
            outputs: vec![TxOut {
                amount: Amount::from_units(stake.amount.units() - 500),
                lock: stake.lock,
                kind: OutputKind::Unbonding,
            }],
            lock_time: 0,
            extensions: Vec::new(),
        };
        if signed {
            sign_input(
                &mut tx,
                0,
                &output_of(stake),
                &condition(n),
                &[&key(n)],
                params(),
            )
            .unwrap();
        }
        tx
    }

    /// Stakes `kstd` for key `n` from an ordinary coin the client can't see
    /// (signed against a stand-in for it: only its form can be checked).
    fn staking(n: u8, kstd: u64) -> Tx {
        let coin = TxOut {
            amount: Amount::from_units((kstd + 1) * KSTD),
            lock: condition(n).lock_hash(),
            kind: OutputKind::Pay,
        };
        let mut tx = Tx {
            version: TX_VERSION,
            inputs: vec![TxIn {
                prevout: OutPoint {
                    txid: Hash256::sha256(b"some coin"),
                    vout: u32::from(n),
                },
                witness: Witness::direct(condition(n), Vec::new()),
            }],
            outputs: vec![TxOut {
                amount: Amount::from_units(kstd * KSTD),
                lock: condition(n).lock_hash(),
                kind: keystead_consensus::bls::sign::stake_kind(
                    params(),
                    n,
                    &condition(n).lock_hash(),
                    key(n).public_key(),
                    LockHash([n; 32]),
                    Amount::from_units(kstd * KSTD),
                ),
            }],
            lock_time: 0,
            extensions: Vec::new(),
        };
        sign_input(&mut tx, 0, &coin, &condition(n), &[&key(n)], params()).unwrap();
        tx
    }

    fn changes_of(txs: &[Tx]) -> StakeChanges {
        let mut changes = StakeChanges::default();
        for tx in txs {
            if spends_stakes(tx) {
                changes.spent.extend(tx.inputs.iter().map(|i| i.prevout));
            }
            for (vout, o) in tx.outputs.iter().enumerate() {
                if o.is_stake() {
                    changes.created.push(OutPoint {
                        txid: tx.txid(),
                        vout: vout as u32,
                    });
                }
            }
        }
        changes.spent.sort_unstable();
        changes.created.sort_unstable();
        changes
    }

    /// The window before E = 20: one block (15) whose leaf names
    /// `named`, the others empty.
    fn window(named: &[Tx], cancelled: bool) -> Vec<WindowBlock> {
        let vp = params().voter_period;
        (vp..2 * vp)
            .map(|height| WindowBlock {
                height,
                hash: Hash256::sha256(&height.to_le_bytes()),
                seed: seed_of(height),
                changes: if height == 15 {
                    changes_of(named)
                } else {
                    StakeChanges::default()
                },
                cancelled: height == 15 && cancelled,
                carried: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            })
            .collect()
    }

    fn previous(unspent: &[Stake]) -> PeriodState {
        PeriodState {
            root: StakeRoot::empty(),
            unspent: unspent.to_vec(),
            drawn: Vec::new(),
            absent: Vec::new(),
            deleg: MemoryDeleg::default(),
            issued: Amount::ZERO,
            ffg: None,
        }
    }

    /// Derives E = 20 from `unspent` and block 15 holding `txs`, against
    /// `e_root`, or against the derived root itself when `None`.
    fn derive(
        unspent: &[Stake],
        txs: Vec<Tx>,
        cancelled: bool,
        e_root: Option<Hash256>,
    ) -> Derived {
        let e = 2 * params().voter_period;
        let window = window(&txs, cancelled);
        let mut transactions = BTreeMap::new();
        transactions.insert(15, txs);
        let previous = previous(unspent);
        let run = |root: &Hash256| {
            derive_period(
                &previous,
                &window,
                &transactions,
                &Snapshot::default(),
                e,
                root,
                &Hash256::ZERO,
                &NoChain,
                params(),
            )
        };
        match (run(&e_root.unwrap_or(Hash256::ZERO)), e_root) {
            (Derived::Mismatch(root), None) => run(&root.hash()),
            (other, _) => other,
        }
    }

    fn unspent_of(derived: Derived) -> Vec<OutPoint> {
        match derived {
            Derived::Matches(state) => state.unspent.iter().map(|s| s.outpoint).collect(),
            other => panic!("expected a match, got {other:?}"),
        }
    }

    /// f7 review H2: the checks a full node makes on a block's finality
    /// data without state, made before any of it is applied: evidence
    /// whose two votes don't conflict is refused, though no signature was
    /// looked at.
    #[test]
    fn finality_data_breaking_the_stateless_rules_is_refused() {
        use keystead_consensus::ffg::{Evidence, IndexedVote, VoteData};
        let vote = IndexedVote {
            keys: vec![[7; 48]],
            data: VoteData {
                slot_height: 2,
                source_epoch: 0,
                source_hash: Hash256::ZERO,
                target_epoch: 1,
                target_hash: Hash256([1; 32]),
            },
            sig: [0; 96],
        };
        let mut previous = previous(&[stake(1, 3)]);
        previous.ffg = Some(keystead_consensus::ffg_state::FfgState::genesis());
        let e = 2 * params().voter_period;
        let mut window = window(&[], false);
        window[0].evidence = vec![Evidence {
            first: vote.clone(),
            second: vote,
            pops: Vec::new(),
        }];
        let derived = derive_period(
            &previous,
            &window,
            &BTreeMap::new(),
            &Snapshot::default(),
            e,
            &Hash256::ZERO,
            &Hash256::ZERO,
            &NoChain,
            params(),
        );
        let Derived::Invalid(why) = derived else {
            panic!("expected a refusal");
        };
        assert!(why.contains("don't conflict"), "{why}");
    }

    /// f7 review L3: new stakes count against the block's signature
    /// budget with its attestations, as on a full node.
    #[test]
    fn new_stakes_and_attestations_share_the_signature_budget() {
        use keystead_consensus::ffg::{Attestation, VoteData};
        let mut previous = previous(&[]);
        previous.ffg = Some(keystead_consensus::ffg_state::FfgState::genesis());
        let e = 2 * params().voter_period;
        let mut window = window(&[], false);
        window[0].changes.created = (0..params().ffg.max_bls_per_block as u32)
            .map(|vout| OutPoint {
                txid: Hash256::ZERO,
                vout,
            })
            .collect();
        window[0].attestations = vec![Attestation {
            committee: 0,
            data: VoteData {
                slot_height: 0,
                source_epoch: 0,
                source_hash: Hash256::ZERO,
                target_epoch: 0,
                target_hash: Hash256::ZERO,
            },
            bits: vec![1],
            sig: [0; 96],
        }];
        let derived = derive_period(
            &previous,
            &window,
            &BTreeMap::new(),
            &Snapshot::default(),
            e,
            &Hash256::ZERO,
            &Hash256::ZERO,
            &NoChain,
            params(),
        );
        let Derived::Invalid(why) = derived else {
            panic!("expected a refusal");
        };
        assert!(why.contains("signature budget"), "{why}");
    }

    /// Pentest F-29: a burned stake stays in its snapshot, but a vote by it
    /// after the burn makes the block invalid, as on a full node; the same
    /// vote before any burn doesn't.
    #[test]
    fn a_vote_by_a_burned_stake_is_invalid() {
        use keystead_consensus::vote::Vote;
        let voter = stake(1, 3);
        // Built far enough on that the stake is eligible (only its lookup matters).
        let ended_voters = Snapshot::at_period_start([voter], 1_000_000, params());
        assert!(ended_voters.stake(&voter.outpoint).is_some());
        let e = 2 * params().voter_period;
        let derive_with = |banned: bool| {
            let mut previous = previous(&[voter]);
            let mut ffg = keystead_consensus::ffg_state::FfgState::genesis();
            if banned {
                ffg.banned.insert(voter.ffg_key);
            }
            previous.ffg = Some(ffg);
            let mut window = window(&[], false);
            window[0].carried = vec![Vote {
                stake: voter.outpoint,
                block: window[0].hash,
                approve: true,
                signals: 0,
                sig: [0; 64],
            }];
            derive_period(
                &previous,
                &window,
                &BTreeMap::new(),
                &ended_voters,
                e,
                &Hash256::ZERO,
                &Hash256::ZERO,
                &NoChain,
                params(),
            )
        };
        let Derived::Invalid(why) = derive_with(true) else {
            panic!("expected a refusal, got {:?}", derive_with(true));
        };
        assert!(why.contains("burned stake"), "{why}");
        if let Derived::Invalid(why) = derive_with(false) {
            assert!(!why.contains("burned stake"), "{why}");
        }
    }

    #[test]
    fn a_signed_unstake_removes_the_stake() {
        let (a, b) = (stake(1, 3), stake(2, 3));
        let left = unspent_of(derive(&[a, b], vec![unstake(&a, 1, true)], false, None));
        assert_eq!(left, vec![b.outpoint]);
    }

    #[test]
    fn honest_stakes_cant_be_removed_without_their_keys() {
        let a = stake(1, 3);
        let unsigned = unstake(&a, 1, false);
        assert!(matches!(
            derive(&[a], vec![unsigned], false, None),
            Derived::Invalid(_)
        ));
        // Signed with a key whose condition isn't the stake's lock.
        let mut wrong = unstake(&a, 1, false);
        let mut fake = output_of(&a);
        fake.lock = condition(9).lock_hash();
        sign_input(&mut wrong, 0, &fake, &condition(9), &[&key(9)], params()).unwrap();
        assert!(matches!(
            derive(&[a], vec![wrong], false, None),
            Derived::Invalid(_)
        ));
    }

    /// header-v4 §4.4 step 1, §8: a stake spend breaking any §3.2 rule is
    /// refused; a reserved witness version (an upgrade's) is accepted.
    #[test]
    fn stake_spends_follow_every_witness_rule() {
        use keystead_consensus::tx::{IndexedSig, SpendPath, TX_VERSION_EXTENSIONS};
        // A 2-of-2 stake, spent with one key's signature twice.
        let both =
            SpendCondition::multisig(2, vec![key(1).public_key(), key(2).public_key()]).unwrap();
        let mut shared = stake(1, 3);
        shared.lock = both.lock_hash();
        let mut tx = unstake(&shared, 1, false);
        tx.inputs[0].witness = Witness::direct(both.clone(), Vec::new());
        sign_input(
            &mut tx,
            0,
            &output_of(&shared),
            &both,
            &[&key(1), &key(2)],
            params(),
        )
        .unwrap();
        assert!(unspent_of(derive(&[shared], vec![tx.clone()], false, None)).is_empty());
        let mut repeated = tx;
        repeated.inputs[0].witness.sigs[1].key_index = repeated.inputs[0].witness.sigs[0].key_index;
        assert!(matches!(
            derive(&[shared], vec![repeated], false, None),
            Derived::Invalid(_)
        ));

        // A condition whose key isn't a curve point.
        let bad = SpendCondition {
            threshold: 1,
            pubkeys: vec![[5; 33]],
        };
        let mut odd = stake(2, 3);
        odd.lock = bad.lock_hash();
        let mut tx = unstake(&odd, 2, false);
        tx.inputs[0].witness = Witness::direct(
            bad,
            vec![IndexedSig {
                key_index: 0,
                sig: [1; 64],
            }],
        );
        assert!(matches!(
            derive(&[odd], vec![tx], false, None),
            Derived::Invalid(_)
        ));

        // A reserved witness version: nothing to check today, so accepted.
        let reserved = Witness {
            condition: SpendCondition {
                threshold: 0,
                pubkeys: Vec::new(),
            },
            sigs: Vec::new(),
            path: SpendPath::Reserved {
                version: 7,
                program: b"a later upgrade".to_vec(),
                data: Vec::new(),
            },
        };
        let mut future = stake(3, 3);
        future.lock = reserved.lock_hash();
        let mut tx = unstake(&future, 3, false);
        tx.version = TX_VERSION_EXTENSIONS;
        tx.inputs[0].witness = reserved;
        assert!(unspent_of(derive(&[future], vec![tx], false, None)).is_empty());
    }

    /// header-v4 §4.4 step 6, §8 ("`q − 2` active but `q` not: nothing is
    /// left out"): five stakes governed a window in which none voted. With
    /// all five still eligible, absence leaves some out; with three of them
    /// unstaked in the window, voting isn't active for the new period, and
    /// nothing is left out.
    #[test]
    fn absence_applies_only_when_the_new_period_is_active() {
        let vp = params().voter_period;
        let e = 6 * vp;
        let stakes: Vec<Stake> = (1..=5).map(|n| stake(n, 3)).collect();
        let ended = Snapshot::at_period_start(stakes.iter().copied(), e - vp, params());
        assert!(ended.voting_active());
        let run = |txs: Vec<Tx>| {
            let at = e - 5;
            let window: Vec<WindowBlock> = (e - vp..e)
                .map(|height| WindowBlock {
                    height,
                    hash: Hash256::sha256(&height.to_le_bytes()),
                    seed: seed_of(height),
                    changes: if height == at {
                        changes_of(&txs)
                    } else {
                        StakeChanges::default()
                    },
                    cancelled: false,
                    // Nobody voted on anything.
                    carried: Vec::new(),
                    attestations: Vec::new(),
                    evidence: Vec::new(),
                })
                .collect();
            let mut transactions = BTreeMap::new();
            transactions.insert(at, txs);
            let derive = |root: &Hash256| {
                derive_period(
                    &previous(&stakes),
                    &window,
                    &transactions,
                    &ended,
                    e,
                    root,
                    &Hash256::ZERO,
                    &NoChain,
                    params(),
                )
            };
            match derive(&Hash256::ZERO) {
                Derived::Mismatch(root) => derive(&root.hash()),
                other => other,
            }
        };
        let Derived::Matches(all) = run(Vec::new()) else {
            panic!("expected a match");
        };
        assert!(all.root.active);
        assert!(!all.absent.is_empty(), "silent stakes sit out");
        let unstakes = stakes[..3]
            .iter()
            .zip(1..)
            .map(|(s, n)| unstake(s, n, true))
            .collect();
        let Derived::Matches(few) = run(unstakes) else {
            panic!("expected a match");
        };
        assert!(!few.root.active);
        assert!(few.absent.is_empty(), "nothing is left out");
        assert_eq!(few.root.count + few.root.rest_count, 2);
    }

    #[test]
    fn spending_a_stake_nobody_tracks_is_invalid() {
        let a = stake(1, 3);
        assert!(matches!(
            derive(&[], vec![unstake(&a, 1, true)], false, None),
            Derived::Invalid(_)
        ));
    }

    #[test]
    fn creations_are_added_and_checked() {
        let tx = staking(4, 20);
        let created = OutPoint {
            txid: tx.txid(),
            vout: 0,
        };
        assert_eq!(
            unspent_of(derive(&[], vec![tx.clone()], false, None)),
            vec![created]
        );
        // Below the minimum stake.
        assert!(matches!(
            derive(&[], vec![staking(4, 1)], false, None),
            Derived::Invalid(_)
        ));
        // A replay of a stake already tracked.
        let mut tracked = stake(4, 3);
        tracked.outpoint = created;
        assert!(matches!(
            derive(&[tracked], vec![tx], false, None),
            Derived::Invalid(_)
        ));
    }

    #[test]
    fn a_stake_created_and_unstaked_in_one_block_is_gone() {
        let tx = staking(5, 20);
        let created = Stake::from_utxo(
            OutPoint {
                txid: tx.txid(),
                vout: 0,
            },
            &UtxoEntry {
                output: tx.outputs[0],
                height: 15,
                coinbase: false,
            },
        )
        .unwrap();
        let undo = unstake(&created, 5, true);
        assert!(unspent_of(derive(&[], vec![tx, undo], false, None)).is_empty());
    }

    #[test]
    fn a_cancelled_blocks_changes_dont_count() {
        let a = stake(1, 3);
        let left = unspent_of(derive(&[a], vec![unstake(&a, 1, true)], true, None));
        assert_eq!(left, vec![a.outpoint]);
    }

    #[test]
    fn transactions_must_cover_the_leaf() {
        let a = stake(1, 3);
        // The leaf names the unstake, but no transaction came for it.
        let window = window(&[unstake(&a, 1, true)], false);
        assert!(matches!(
            derive_period(
                &previous(&[a]),
                &window,
                &BTreeMap::new(),
                &Snapshot::default(),
                2 * params().voter_period,
                &Hash256::ZERO,
                &Hash256::ZERO,
                &NoChain,
                params()
            ),
            Derived::Missing(_)
        ));
    }

    #[test]
    fn a_root_that_differs_is_a_mismatch() {
        let a = stake(1, 3);
        assert!(matches!(
            derive(
                &[a],
                Vec::new(),
                false,
                Some(Hash256::sha256(b"another root"))
            ),
            Derived::Mismatch(_)
        ));
    }
}
