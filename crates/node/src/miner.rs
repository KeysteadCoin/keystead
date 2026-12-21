//! Block assembly. The in-process nonce grinder is for regtest and testnet
//! tooling only; real mining belongs to the `miner` crate (roadmap phase 3).

use std::collections::BTreeSet;

use keystead_common::{Encode, Hash256};
use keystead_consensus::block::MAX_BLOCK_SIZE;
use keystead_consensus::bls::FfgKey;
use keystead_consensus::filter::filter_root;
use keystead_consensus::multi::{breaks_cap, is_escape, next_bits, RANDOMX};
use keystead_consensus::pow::median_time_past;
use keystead_consensus::subsidy::{coinbase_split, subsidy_parts};
use keystead_consensus::tx::TX_VERSION;
use keystead_consensus::vote::{
    admissible_ranks, timed_out, Vote, COMMITTEE_SIZE, MAX_VOTES, REJECTS_TO_CANCEL, VOTES_REQUIRED,
};
use keystead_consensus::{Block, BlockHeader, LockHash, OutputKind, Tx, TxOut};

use crate::chain::Chain;
use crate::mempool::Mempool;

/// Space kept free for everything in a template besides the mempool's
/// transactions: the header, the list lengths, up to [`MAX_VOTES`] votes and
/// the coinbase with its two fund outputs, a payout per committee vote and
/// the finder's. About 1,250 bytes at most today (the test below measures
/// the worst case); the margin covers later growth, so a full mempool can
/// never push the node's own block over the size limit.
const TEMPLATE_RESERVE: usize = 4_000;

/// A tip older than this (by the clock the template is stamped with) means
/// the chain stalled: the next block is stamped at real time rather than
/// just under the escape. An hour, the vote timeout: a block that late
/// adds no work wherever voting is in force anyway.
pub const STALL_SECS: u64 = 3_600;

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error("block height no longer fits the coinbase height tag")]
    HeightOverflow,
    #[error("reward total overflows")]
    RewardOverflow,
    #[error("waiting for stake votes on the latest block ({have} of {need} so far)")]
    WaitingForVotes { have: usize, need: usize },
    #[error("could not read chain state: {0}")]
    Chain(String),
    #[error("algorithm {0} has 40 of the last 100 blocks while the cap is in force; wait, or mine another")]
    Capped(u8),
    #[error("unsupported proof-of-work algorithm {0}")]
    BadAlgo(u8),
    /// Block 1 needs the launch beacon's drand signature (ADR 0126), which
    /// this node doesn't have yet: it fetches it once the round is due, or
    /// it is given by hand (`setlaunchbeacon`).
    #[error("waiting for the launch beacon: drand round {round}, published at Unix time {at}")]
    WaitingForBeacon { round: u64, at: u64 },
    #[error("the mempool has no fee on record for selected transaction {0}")]
    MissingFee(Hash256),
}

/// Builds an unmined block on the current tip paying `finder`.
///
/// `votes` are the votes on hand for the tip. When voting is active the
/// block must carry at least three of them; until enough have arrived (or
/// the timeout passes) there is nothing valid to mine and this returns
/// [`TemplateError::WaitingForVotes`].
pub fn build_template(
    chain: &Chain,
    mempool: &Mempool,
    finder: LockHash,
    now: u64,
    votes: &[Vote],
) -> Result<Block, TemplateError> {
    build_template_for(chain, mempool, finder, now, votes, 0)
}

/// [`build_template`] for one of the four algorithms (multi-algo §1): its
/// own difficulty (§7), RandomX's seed in `extra` (§8.1; KawPow's mix goes
/// there when it is mined). Refused when a block of that algorithm would
/// break the cap ([`TemplateError::Capped`]): an honest miner waits, or
/// mines another algorithm, rather than take the escape.
pub fn build_template_for(
    chain: &Chain,
    mempool: &Mempool,
    finder: LockHash,
    now: u64,
    votes: &[Vote],
    algo: u8,
) -> Result<Block, TemplateError> {
    build_template_carrying(
        chain,
        mempool,
        finder,
        now,
        votes,
        algo,
        &FinalityItems::default(),
    )
}

/// The selected transactions a block carrying evidence must leave out:
/// those creating a stake whose finality key `proved` names (an inline
/// proof in the evidence, which the new stake would invalidate), and
/// those spending any output of one left out, as `Chain::failing_records`
/// drops spenders of what it drops. The mempool takes only confirmed
/// inputs today (`Mempool::accept`), so the second kind can't occur yet;
/// it keeps the template valid if that changes. In any order: repeated
/// until nothing more is left out.
fn held_back(txs: &[Tx], proved: &dyn Fn(&FfgKey) -> bool) -> BTreeSet<Hash256> {
    let mut held: BTreeSet<Hash256> = txs
        .iter()
        .filter(|tx| {
            tx.outputs
                .iter()
                .any(|o| matches!(&o.kind, OutputKind::Stake { ffg_key, .. } if proved(ffg_key)))
        })
        .map(Tx::txid)
        .collect();
    if held.is_empty() {
        return held;
    }
    loop {
        let more: Vec<Hash256> = txs
            .iter()
            .filter(|tx| {
                tx.inputs.iter().any(|i| held.contains(&i.prevout.txid))
                    && !held.contains(&tx.txid())
            })
            .map(Tx::txid)
            .collect();
        if more.is_empty() {
            return held;
        }
        held.extend(more);
    }
}

/// The finality data a template carries (`finality.md` §4, §8), each
/// already checked for the next block on the tip: attestations (at most
/// `max_attestations_per_block`, in block order) and evidence (at most
/// `max_evidence_per_block`).
#[derive(Clone, Debug, Default)]
pub struct FinalityItems {
    pub attestations: Vec<keystead_consensus::ffg::Attestation>,
    pub evidence: Vec<keystead_consensus::ffg::Evidence>,
}

/// As [`build_template_for`], carrying `attestations` (checked for the
/// next block on the tip, at most `max_attestations_per_block`, in block
/// order; `finality.md` §4): they take their share of the signature
/// budget before new stakes do.
pub fn build_template_carrying(
    chain: &Chain,
    mempool: &Mempool,
    finder: LockHash,
    now: u64,
    votes: &[Vote],
    algo: u8,
    finality: &FinalityItems,
) -> Result<Block, TemplateError> {
    let (attestations, evidence) = (&finality.attestations, &finality.evidence);
    let params = chain.params();
    let height = chain.height() + 1;
    let tip = chain.tip_hash();
    let ancestry = chain
        .ancestry(&tip)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    let bits = next_bits(algo, &ancestry, params).map_err(|_| TemplateError::BadAlgo(algo))?;
    let extra = if algo == RANDOMX {
        chain
            .native_seed(&tip, height)
            .map_err(|e| TemplateError::Chain(e.to_string()))?
    } else {
        Hash256::ZERO
    };
    let recent = chain.recent_headers();
    // Must be later than the median of recent blocks even if the local
    // clock is behind.
    let earliest = median_time_past(&recent) + 1;
    let mut time = now.max(earliest);

    let voters = chain
        .voters_for(&tip)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    let in_force = chain
        .voting_in_force(&tip)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    let tip_time = chain.entry(&tip).map_or(0, |e| e.header.time);
    // The voting order is drawn with the tip's seed, never its id (ADR 0114).
    let seed = chain
        .seed_of(&tip)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    // A burned stake's votes are invalid (`finality.md` §8): every stake of
    // a banned key was burned.
    let banned = chain
        .finality_state()
        .map_err(|e| TemplateError::Chain(e.to_string()))?
        .banned;
    // The votes on the tip a block stamped at `at` may carry, walking the
    // voting order (which keeps them in the order consensus requires and
    // prefers the committee over backups), and how many are committee
    // rejects.
    let gather = |at: u64| {
        let mut carried = Vec::new();
        let mut rejects = 0;
        let allowed = admissible_ranks(tip_time, at, voters.len(), params);
        for (rank, stake) in voters.ranking(seed.as_hash(), allowed).iter().enumerate() {
            if banned.contains(&stake.ffg_key) {
                continue;
            }
            if let Some(vote) = votes
                .iter()
                .find(|v| v.stake == stake.outpoint && v.block == tip)
            {
                if !vote.approve && rank < COMMITTEE_SIZE {
                    rejects += 1;
                }
                carried.push(*vote);
                if carried.len() == MAX_VOTES {
                    break;
                }
            }
        }
        (carried, rejects)
    };
    // Node policy, not consensus (ADR 0070): a block stamped
    // `cap_escape_secs` or more after the tip adds no work (spec §4.4, the
    // escape's literal wording), in every period, and a miner who stamps
    // its own block early (as low as the median time past + 1) could make
    // an honest block stamped at real time look that late. So a block that
    // doesn't need the escape is stamped at most `cap_escape_secs - 1` after
    // the tip, and keeps its work; LWMA counts at most 6 block times of any
    // gap, so nothing is lost. Where voting is in force, that is done only
    // when the block still carries enough votes there; otherwise it waits
    // out the timeout as before (and adds no work).
    //
    // Except after a stall (ADR 0070 addendum 2, owner 2026-10-28): with
    // the tip more than [`STALL_SECS`] old, stamping 599 s at a time would
    // leave the chain's clock days behind for thousands of blocks, and
    // every wallet calling the chain stuck. The block is stamped at real
    // time instead: it adds no work, but fork choice takes it on length,
    // and the blocks after it are on time again. The cost: until it has a
    // block on top, a sibling stamped under the escape (with work) beats
    // it, so a stall's first honest blocks can be out-raced once (review,
    // 2026-10-28). A backdating attacker holds the clock back at most 14
    // minutes with all four algorithms mined (ADR 0070's re-run, without a
    // catch-up), short of the hour; with one or two mined it can reach the
    // hour, the regime ADR 0070 already has the owner revisit.
    //
    // Where voting is in force and enough votes are on hand under the
    // escape, the block is stamped there even after a stall: stamped at
    // real time it would count as timed out, and every committee member
    // it doesn't carry would sit out the next period for it.
    let needs_escape = breaks_cap(algo, &ancestry);
    let latest = tip_time.saturating_add(params.cap_escape_secs - 1);
    let stalled = time.saturating_sub(tip_time) > STALL_SECS;
    let can_stay_on_time = !needs_escape && latest >= earliest;
    let (mut carried, mut committee_rejects) = (Vec::new(), 0);
    if !in_force {
        if can_stay_on_time && !stalled {
            time = time.min(latest);
        }
    } else {
        (carried, committee_rejects) = gather(time);
        if can_stay_on_time && time > latest {
            let (on_time, rejects) = gather(latest);
            if on_time.len() >= VOTES_REQUIRED {
                (time, carried, committee_rejects) = (latest, on_time, rejects);
            }
        }
        if carried.len() < VOTES_REQUIRED && !timed_out(tip_time, time, params) {
            return Err(TemplateError::WaitingForVotes {
                have: carried.len(),
                need: VOTES_REQUIRED,
            });
        }
    }
    // If the committee rejects the tip, its transactions are about to be
    // cancelled, and consensus requires the cancelling block to carry
    // nothing but its coinbase.
    let rejecting = committee_rejects >= REJECTS_TO_CANCEL;
    let (mut txs, mut fees) = if rejecting {
        (Vec::new(), keystead_common::Amount::ZERO)
    } else {
        // Attestations and evidence first: new stakes get what's left of
        // the signature budget (each piece of evidence costs two checks and
        // one per inline proof, §11), and their bytes are kept.
        let finality_bytes: usize = attestations
            .iter()
            .map(|a| a.to_bytes().len())
            .chain(evidence.iter().map(|e| e.to_bytes().len()))
            .sum();
        let evidence_checks: usize = evidence.iter().map(|e| 2 + e.pops.len()).sum();
        mempool.select(
            (MAX_BLOCK_SIZE - TEMPLATE_RESERVE).saturating_sub(finality_bytes),
            chain
                .params()
                .ffg
                .max_bls_per_block
                .saturating_sub(attestations.len())
                .saturating_sub(evidence_checks),
        )
    };
    // A block's transactions are applied before its evidence (§8), and a
    // new stake makes its finality key possession-proven, so evidence with
    // an inline proof for that key would be invalid in this block. The
    // evidence stays and the transaction is held back: a stake never
    // delays evidence. A held-back stake waits for the next block, unless
    // the piece also burns its key (the key is among both votes' keys):
    // then the mempool drops it once that key is burned, since a stake with
    // a burned key is invalid.
    let proved: BTreeSet<&FfgKey> = if rejecting {
        BTreeSet::new()
    } else {
        evidence
            .iter()
            .flat_map(|e| e.pops.iter().map(|p| &p.key))
            .collect()
    };
    // Each left-out transaction's fee comes off the total; one with no fee
    // on record stops the template rather than let the coinbase overpay.
    let drop_fees = |mut fees: keystead_common::Amount,
                     left_out: &mut dyn Iterator<Item = &Hash256>|
     -> Result<keystead_common::Amount, TemplateError> {
        for txid in left_out {
            let fee = mempool.fee(txid).ok_or(TemplateError::MissingFee(*txid))?;
            fees = fees.checked_sub(fee).ok_or(TemplateError::RewardOverflow)?;
        }
        Ok(fees)
    };
    if !proved.is_empty() {
        let held = held_back(&txs, &|key| proved.contains(key));
        txs.retain(|tx| !held.contains(&tx.txid()));
        fees = drop_fees(fees, &mut held.iter())?;
    }
    // A record that wouldn't hold in this block (another took its sequence
    // number, or this block's epoch boundary removes its node) would make
    // the block invalid: leave it out (`docs/spec/delegation.md` §2.2).
    let failing = chain
        .failing_records(Some((&carried, time)), &txs)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    if !failing.is_empty() {
        txs.retain(|tx| !failing.contains(&tx.txid()));
        fees = drop_fees(fees, &mut failing.iter())?;
    }

    // The committee voters this block carries are paid in its coinbase, and
    // the two funds' share of those rewards is added to their usual outputs.
    // On a voted tip the miner's own subsidy is its votes' share.
    let payouts = chain
        .next_payouts(&carried, rejecting)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    let total = payouts
        .pow_issued(subsidy_parts(height, params).pow)
        .checked_add(fees)
        .ok_or(TemplateError::RewardOverflow)?;
    let split = coinbase_split(total);
    let staking_fee = payouts
        .fund_fee_total()
        .ok_or(TemplateError::RewardOverflow)?;
    let with_fee = |amount: keystead_common::Amount| {
        amount
            .checked_add(staking_fee)
            .ok_or(TemplateError::RewardOverflow)
    };
    let mut outputs = vec![
        TxOut::pay(with_fee(split.dev_fund)?, params.dev_fund_lock),
        TxOut::pay(with_fee(split.liquidity_pool)?, params.lp_lock),
    ];
    outputs.extend(
        payouts
            .outputs()
            .into_iter()
            .map(|(lock, amount)| TxOut::pay(amount, lock)),
    );
    // Consensus forbids zero-value finder outputs (possible once the subsidy
    // has run out and a block carries no fees).
    if !split.finder.is_zero() {
        outputs.push(TxOut {
            amount: split.finder,
            lock: finder,
            kind: OutputKind::Pay,
        });
    }
    // Block 1 ends its coinbase with the launch beacon (ADR 0126).
    if let Some(beacon) = params.launch_beacon.filter(|_| height == 1) {
        let Some(sig) = chain.launch_beacon() else {
            // This node mines block 1: its beacon is fetched (review L2).
            chain.want_launch_beacon();
            return Err(TemplateError::WaitingForBeacon {
                round: beacon.round,
                at: beacon.round_time(),
            });
        };
        outputs.push(TxOut {
            amount: keystead_common::Amount::ZERO,
            lock: LockHash([0; 32]),
            kind: OutputKind::data(&sig).ok_or_else(|| {
                TemplateError::Chain("the beacon doesn't fit a data output".into())
            })?,
        });
    }
    let coinbase = Tx {
        version: TX_VERSION,
        inputs: Vec::new(),
        outputs,
        lock_time: u32::try_from(height).map_err(|_| TemplateError::HeightOverflow)?,
        extensions: Vec::new(),
    };

    if breaks_cap(algo, &ancestry) && !is_escape(tip_time, time, params) {
        return Err(TemplateError::Capped(algo));
    }

    let mut all = Vec::with_capacity(txs.len() + 1);
    all.push(coinbase);
    all.extend(txs);
    let mut block = Block {
        pow_proof: keystead_consensus::block::PowProof::Native,
        header: BlockHeader {
            version: chain.template_version(height),
            prev_hash: tip,
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo,
            extra,
            time,
            bits,
            nonce: 0,
        },
        txs: all,
        votes: carried,
        extensions: Vec::new(),
        attestations: attestations.clone(),
        // A cancelling block's evidence would be checked against its
        // parent's undone body (§8), which the template's checks don't
        // undo (f8 review M3): it carries none.
        evidence: if rejecting {
            Vec::new()
        } else {
            evidence.clone()
        },
    };
    block.header.merkle_root = block.compute_merkle_root();
    block.header.filter_root = filter_root(&block, &chain.tip_filter_root());
    // The stake root its period's first block fixes (spec §4.10); at a
    // period's first block, computed from the votes this template carries.
    block.header.stake_root = chain
        .template_stake_root(&block, height)
        .map_err(|e| TemplateError::Chain(e.to_string()))?;
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::{Amount, Encode};
    use keystead_consensus::tx::OutPoint;

    /// A transaction creating a stake with finality key `ffg`, spending
    /// `spends` (never validated: only its shape is read).
    fn staking(ffg: u8, spends: &[&Tx], tag: u32) -> Tx {
        Tx {
            version: 2,
            inputs: spends
                .iter()
                .map(|p| keystead_consensus::TxIn {
                    prevout: keystead_consensus::OutPoint {
                        txid: p.txid(),
                        vout: 0,
                    },
                    witness: keystead_consensus::Witness::direct(
                        keystead_consensus::tx::SpendCondition {
                            threshold: 1,
                            pubkeys: vec![[2; 33]],
                        },
                        vec![],
                    ),
                })
                .collect(),
            outputs: vec![TxOut {
                amount: keystead_common::Amount::from_units(1),
                lock: LockHash([1; 32]),
                kind: OutputKind::Stake {
                    vote_key: [2; 33],
                    reward_lock: LockHash([1; 32]),
                    ffg_key: [ffg; 48],
                    deposit_sig: [4; 96],
                },
            }],
            lock_time: tag,
            extensions: Vec::new(),
        }
    }

    /// A stake for a key the evidence proves waits, and so does anything
    /// spending its outputs, however the selection ordered them (the
    /// mempool takes only confirmed inputs today; this keeps a template
    /// valid if that ever changes).
    #[test]
    fn a_held_back_stake_takes_its_spenders_with_it() {
        let parent = staking(7, &[], 1);
        let child = staking(8, &[&parent], 2);
        let grandchild = staking(9, &[&child], 3);
        let other = staking(10, &[], 4);
        let proved: std::collections::BTreeSet<keystead_consensus::bls::FfgKey> =
            [[7u8; 48]].into_iter().collect();
        // Children before their parent, as a fee-rate order may put them.
        let txs = vec![
            grandchild.clone(),
            child.clone(),
            other.clone(),
            parent.clone(),
        ];
        let held = held_back(&txs, &|key| proved.contains(key));
        let want: std::collections::BTreeSet<Hash256> =
            [parent.txid(), child.txid(), grandchild.txid()]
                .into_iter()
                .collect();
        assert_eq!(held, want);
        assert!(held_back(&txs, &|_| false).is_empty());
    }

    /// The worst case of what the reserve must hold: every vote carried, a
    /// payout per committee vote, and the largest values everywhere.
    #[test]
    fn the_template_reserve_holds_the_largest_coinbase_and_votes() {
        let vote = Vote {
            stake: OutPoint {
                txid: Hash256::ZERO,
                vout: u32::MAX,
            },
            block: Hash256::ZERO,
            approve: true,
            signals: u32::MAX,
            sig: [0xff; 64],
        };
        let pay = TxOut::pay(Amount::from_units(u64::MAX), LockHash([0xff; 32]));
        let coinbase = Tx {
            version: TX_VERSION,
            inputs: Vec::new(),
            // Two funds, a payout per committee vote, the finder.
            outputs: vec![pay; 2 + COMMITTEE_SIZE + 1],
            lock_time: u32::MAX,
            extensions: Vec::new(),
        };
        let block = Block {
            pow_proof: keystead_consensus::block::PowProof::Native,
            header: BlockHeader {
                version: u32::MAX,
                prev_hash: Hash256::ZERO,
                merkle_root: Hash256::ZERO,
                filter_root: Hash256::ZERO,
                reserved: Hash256::ZERO,
                stake_root: Hash256::ZERO,
                algo: 0,
                extra: Hash256::ZERO,
                time: u64::MAX,
                bits: u32::MAX,
                nonce: u64::MAX,
            },
            txs: vec![coinbase],
            votes: vec![vote; MAX_VOTES],
            extensions: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        };
        let size = block.to_bytes().len();
        assert!(size <= TEMPLATE_RESERVE, "{size} bytes");
    }
}
