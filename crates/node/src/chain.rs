//! Chain state: the block index, the active chain, the UTXO set, and reorgs.
//!
//! Fork choice is most cumulative work. Every change of tip, including a
//! multi-block reorg, is staged in memory and committed as one atomic write,
//! so a crash or an invalid block mid-reorg leaves the old chain intact.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use keystead_common::codec::write_vec;
use keystead_common::{Amount, Decode, DecodeError, Encode, Hash256, Reader, MAX_SUPPLY};
use keystead_consensus::activation::{
    self, signals, with_signal, Deployment, DeploymentState, SIGNAL_BITS,
};
use keystead_consensus::block::{PowProof, ProvenHeader, BLOCK_VERSION, MAX_BLOCK_SIZE};
use keystead_consensus::delegation::{
    apply_records, epoch_boundary, precheck_records, record_seats, stake_spent, tx_records,
    with_voter, DelegView, MemoryDeleg, RecordContext, Weights,
};
use keystead_consensus::multi::{
    seed_height, AlgoHistory, Ancestry, PowCache, PowEngines, ALGOS, CAP_WINDOW, RANDOMX,
    REFERENCE_WINDOW,
};
use keystead_consensus::pow::{block_work, HeaderInfo, MEDIAN_TIME_SPAN};
use keystead_consensus::reward::{
    apr_basis_points, staking_pool, StakingPayouts, VotePay, VoteShare,
};
use keystead_consensus::seeds::MergedSeeds;
use keystead_consensus::stake::{snapshot_fixed_at, voter_period_start, Stake};
use keystead_consensus::stake_root::{RootExtras, StakeRoot};
use keystead_consensus::subsidy::subsidy_parts;
use keystead_consensus::validate::{
    check_block, check_header_contextual, connect_block, counted_work, disconnect_block,
    ConnectOutcome, HeaderContext,
};
use keystead_consensus::vote::{
    check_votes, draw_seed, Attendance, DrawSeed, Snapshot, Verdict, Vote, MAX_VOTES,
};
use keystead_consensus::{
    Block, BlockError, BlockHeader, LockHash, MemoryUtxos, OutPoint, OutputKind, Params, TxError,
    UtxoEntry, UtxoView,
};
use primitive_types::U512;

use crate::deleg::{ChainDeleg, DelegChanges, DelegOverlay};
use crate::finality::{body_events, state_key, FfgAfter, FfgCache, MAX_BURNS};
use crate::serve::{
    counts_key, diff_key, diff_pages, is_stake_tx, set_key, set_pages, votes_key, DiffPage,
    PageCounts, SetLists, SetPage, VotesReply,
};
use crate::store::{Column, Store, StoreError, WriteOp};
use keystead_consensus::bls::FfgKey;
use keystead_consensus::ffg::{Attestation, VoteData};
use keystead_consensus::ffg_state::{
    honest_vote, Ancestors, Checkpoint, FfgChunks, FfgState, KeySigning,
};
use keystead_wire::{SetIndex, StakeDiffEntry};

const KEY_TIP: &[u8] = b"tip";
const KEY_FORMAT: &[u8] = b"format";
/// Bumped whenever stored chain state changes in a way older data cannot
/// be read under (2: payouts in undo data; 3: the PoW vote share in undo
/// data, timeout records dropped, and chain work that discounts timed-out
/// blocks; 4: a voter snapshot every voter period; 5: no voting before
/// `voting_start_height`, ADR 0036; 6: late blocks lose work only once voting
/// can start, ADR 0036; 7: blocks carry an extension area, ADR 0053; 8:
/// snapshots record whether voting is active, absence is capped, and late
/// blocks add no work whatever they carry, ADR 0054; 9: votes carry a
/// signal field, ADR 0053; 10: each snapshot is fixed a period early, for
/// the period after the block that fixes it, header-v4 §2; 11: stakes keep
/// their lock, and each period's first block stores the stake root, spec
/// §4.10; 12: header v4 with the stake root, new genesis blocks; 13: what
/// light clients are served, built at connect time, header-v4 §5; 14: four
/// algorithms, blocks carry a proof container, the index keeps 512-bit work
/// and each algorithm's back-pointers, multi-algo revision 3; 17: delegation
/// state, stake leaf and root v2, stake-change leaf v2, new genesis blocks,
/// `docs/spec/delegation.md`; 18: stakes carry a finality key and deposit
/// signature, stake leaf v3, blocks carry attestations and evidence,
/// `docs/spec/finality.md`; 19: the finality state, stake root v3, new
/// genesis blocks; 20: burns, undo records keep the coins burned and the
/// delegations they ended; 21: dormancy and returns have credits of their
/// own and validators a wait count, ADR 0078, new genesis blocks; 22:
/// `StakeSet` pages carry the finality state, `finality.md` §14; 23:
/// finality's reward rule, `finality.md` §7; 24: every list behind the
/// stake root committed in chunks, the first `StakeSet` page stores the
/// set's index, new genesis blocks, ADR 0082; 25: the finality state
/// records the epoch finality first switched on, and evidence burns only
/// votes it could count, ADR 0109; 26: each index entry stores its proof's
/// digest and its draw seed, blocks named by ids that cover their proof,
/// ADR 0114). Old data is refused with
/// [`ChainError::OutdatedData`], never misread.
const CHAIN_FORMAT: u32 = 26;

/// The format a store was written in, if it says (a store with no chain
/// yet doesn't): so a wallet can tell which release's data it holds before
/// setting it aside (ADR 0109's testnet reset).
pub fn stored_format(store: &dyn Store) -> Result<Option<u32>, ChainError> {
    Ok(store
        .get(Column::Meta, KEY_FORMAT)?
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes))
}

/// Writes `format` as the store's format, as an older release would have.
#[doc(hidden)]
pub fn write_stored_format(store: &mut dyn Store, format: u32) -> Result<(), ChainError> {
    store.write(vec![WriteOp::Put(
        Column::Meta,
        KEY_FORMAT.to_vec(),
        format.to_le_bytes().to_vec(),
    )])?;
    Ok(())
}

/// The store format [`open_rebuilding`] rebuilds from, rather than refusing
/// (ADR 0114): its blocks are the same bytes, only its index means
/// something else (no proof digests or draw seeds, no ids that cover
/// proofs). Every one of its blocks is format 4, whose id is its
/// commitment, so the rebuilt chain names each block as before.
pub const REBUILD_FROM: u32 = 25;

/// Opens the chain in `chain_dir`. A store of format [`REBUILD_FROM`] is
/// set aside (renamed next to it, never deleted) and its active chain
/// replayed into a new store by [`rebuild_from`]; the old store's new
/// location is returned. `progress(done, total)` is called as it goes.
/// Anything else outdated is still [`ChainError::OutdatedData`].
pub fn open_rebuilding(
    chain_dir: &std::path::Path,
    params: &'static Params,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(Chain, Option<std::path::PathBuf>), ChainError> {
    use crate::store::RocksStore;
    let open = || -> Result<Chain, ChainError> {
        Chain::open(Box::new(RocksStore::open(chain_dir)?), params)
    };
    match open() {
        Err(ChainError::OutdatedData) => {}
        other => return other.map(|chain| (chain, None)),
    }
    if stored_format(&RocksStore::open(chain_dir)?)? != Some(REBUILD_FROM) {
        return Err(ChainError::OutdatedData);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let aside = chain_dir.with_file_name(format!(
        "{}.format-{REBUILD_FROM}-{stamp}",
        chain_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("chain")
    ));
    std::fs::rename(chain_dir, &aside)
        .map_err(|e| ChainError::Corrupt(format!("could not set the old chain aside: {e}")))?;
    let old = RocksStore::open(&aside)?;
    let mut chain = open()?;
    rebuild_from(&old, &mut chain, progress)?;
    Ok((chain, Some(aside)))
}

/// Replays the active chain of `old`, a store of format [`REBUILD_FROM`],
/// into `chain` (a new one, at genesis), from genesis up: each block
/// checked again in full, as a peer's would be, so its id and draw seed
/// are worked out (an initial sync's work, from local blocks). Side
/// branches aren't kept; peers offer them again if they matter. A block
/// the new chain refuses ends the replay there, and the node syncs the
/// rest from its peers. The blocks replayed.
pub fn rebuild_from(
    old: &dyn Store,
    chain: &mut Chain,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, ChainError> {
    if stored_format(old)? != Some(REBUILD_FROM) {
        return Err(ChainError::OutdatedData);
    }
    let corrupt = |what: &str| ChainError::Corrupt(format!("the old chain: {what}"));
    let Some(tip) = old.get(Column::Meta, KEY_TIP)? else {
        return Ok(0);
    };
    let tip = Hash256::from_bytes(&tip).map_err(|_| corrupt("its tip"))?;
    // Back from the tip by each block's parent (only headers decoded): the
    // active chain, newest first.
    let genesis = chain.params.genesis_block().id();
    let mut hashes = Vec::new();
    let mut cursor = tip;
    while cursor != genesis {
        let bytes = old
            .get(Column::Blocks, &cursor.0)?
            .ok_or_else(|| corrupt("a block of its active chain is missing"))?;
        let header = BlockHeader::decode(&mut Reader::new(&bytes))?;
        hashes.push(cursor);
        cursor = header.prev_hash;
        if cursor == Hash256::ZERO {
            return Err(corrupt("its chain doesn't reach this network's genesis"));
        }
    }
    let total = hashes.len() as u64;
    let mut done = 0;
    for hash in hashes.iter().rev() {
        let bytes = old
            .get(Column::Blocks, &hash.0)?
            .ok_or_else(|| corrupt("a block of its active chain is missing"))?;
        let block = Block::from_bytes(&bytes)?;
        if block.id() != *hash {
            return Err(corrupt("a block isn't stored under its id"));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        match chain.accept_block(&block, now) {
            Ok(_) => {}
            // Refused under this release's rules: stop here, with what
            // passed; peers serve the chain from here.
            Err(ChainError::Invalid(_)) => break,
            Err(e) => return Err(e),
        }
        done += 1;
        if done % 1_000 == 0 || done == total {
            progress(done, total);
        }
    }
    Ok(done)
}

/// Epoch finality states are kept for the last this many epochs, and one
/// per this many beyond (`crate::finality`).
const FFG_STATE_STRIDE: u64 = 64;
const KEY_TOTALS: &[u8] = b"totals";
/// [`FundTotals`]: kept in step with the coin set in the same write. A
/// store from before it gets it from one scan when first opened.
const KEY_FUND_TOTALS: &[u8] = b"fund-totals";
/// The epoch of the highest finalized checkpoint the node has ever had
/// active (`finality.md` §9 rule 1): it only rises.
const KEY_OWN_FINAL: &[u8] = b"ffg-final";
/// A branch finalising a checkpoint that conflicts with the node's own
/// (`finality.md` §9 rule 6), once seen: kept until the operator chooses.
const KEY_CONFLICT: &[u8] = b"ffg-conflict";
/// Votes taken from a conflicting branch for the evidence gatherer, at
/// most: the ones nearest the fork, where both sides were signing.
const CONFLICT_VOTES: usize = 4_096;

/// Finality at the tip as `getfinalityinfo` shows it ([`Chain::finality_signing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinalitySigning {
    pub on: bool,
    pub justified_epoch: u64,
    pub finalized_epoch: u64,
    /// `(epoch, attesting, total)` for the previous and the current epoch.
    pub weights: [(u64, u128, u128); 2],
}

/// A valid branch finalising a checkpoint that conflicts with the node's
/// own (`finality.md` §9 rule 6). The node keeps its own chain and says
/// so loudly until the operator chooses ([`Chain::choose_final`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalConflict {
    /// The node's own final checkpoint: epoch and block.
    pub ours: (u64, Hash256),
    /// The branch's final checkpoint, above the fork.
    pub theirs: (u64, Hash256),
    /// The branch's tip when last seen, and where it forks.
    pub branch_tip: Hash256,
    pub fork_height: u64,
    /// Whether the branch was checked in full (signatures included); a
    /// branch longer than `fork_eval_depth` is only estimated, so its
    /// claim is unverified until the operator's choice checks it.
    pub verified: bool,
}

impl Encode for FinalConflict {
    fn encode(&self, out: &mut Vec<u8>) {
        self.ours.0.encode(out);
        self.ours.1.encode(out);
        self.theirs.0.encode(out);
        self.theirs.1.encode(out);
        self.branch_tip.encode(out);
        self.fork_height.encode(out);
        u8::from(self.verified).encode(out);
    }
}

impl Decode for FinalConflict {
    fn decode(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(FinalConflict {
            ours: (u64::decode(r)?, Hash256::decode(r)?),
            theirs: (u64::decode(r)?, Hash256::decode(r)?),
            branch_tip: Hash256::decode(r)?,
            fork_height: u64::decode(r)?,
            verified: u8::decode(r)? != 0,
        })
    }
}

/// Upper bound on inputs in one block, used only to bound undo decoding.
const MAX_BLOCK_INPUTS: usize = MAX_BLOCK_SIZE / 36;

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("block's parent is unknown")]
    Orphan,
    #[error("block builds on an invalid block")]
    InvalidParent,

    #[error("block was already found invalid")]
    KnownInvalid,
    #[error("invalid block: {0}")]
    Invalid(#[from] BlockError),
    #[error(
        "this data directory holds a different chain (another network, or an older test chain)"
    )]
    WrongChain,
    #[error(
        "this data directory holds chain data from an older version of Keystead; move it aside and sync again"
    )]
    OutdatedData,
    #[error("chain data is corrupt: {0}")]
    Corrupt(String),
    /// A request the chain refuses as asked (an operator's command).
    #[error("{0}")]
    Refused(&'static str),
}

impl From<DecodeError> for ChainError {
    fn from(e: DecodeError) -> Self {
        ChainError::Corrupt(e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub header: BlockHeader,
    pub height: u64,
    /// Total work of the chain ending at this block, in 512 bits (one
    /// block's work is at most G, below 2^256; multi-algo §6.1).
    pub chain_work: U512,
    pub invalid: bool,
    /// The latest block of each algorithm at or below this one (this block
    /// itself for its own algorithm; genesis counts as none), so an
    /// algorithm's history is a walk of back-pointers at any depth
    /// (multi-algo §7).
    pub last_of_algo: [Option<Hash256>; ALGOS],
    /// The block's proof isn't native: it is stored in `Column::Proofs`
    /// and served with the header (multi-algo §2).
    pub merged: bool,
    /// The latest block at or below this one that names a merged RandomX
    /// seed; its state after it is in `Column::Seeds` (multi-algo §8.2).
    pub last_merged: Option<Hash256>,
    /// Its proof's digest (`PowProof::digest`): with the header, its id
    /// (ADR 0114).
    pub proof_digest: Hash256,
    /// Its draw seed (`keystead_consensus::vote::draw_seed`), from the work
    /// output its proof check gave, kept so no later look re-runs the work
    /// (ADR 0114, review L1).
    pub seed: Hash256,
}

impl IndexEntry {
    /// The block's id (ADR 0114): what the index is keyed by.
    pub fn id(&self) -> Hash256 {
        keystead_consensus::block::block_id(&self.header, &self.proof_digest)
    }

    /// The seed its committee, and its epoch's finality shuffle, are drawn
    /// with.
    pub fn draw_seed(&self) -> DrawSeed {
        DrawSeed::from_stored(self.seed)
    }
}

impl Encode for IndexEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.header.encode(out);
        self.height.encode(out);
        let mut work = [0u8; 64];
        self.chain_work.to_big_endian(&mut work);
        out.extend_from_slice(&work);
        u8::from(self.invalid).encode(out);
        for last in &self.last_of_algo {
            match last {
                Some(hash) => {
                    out.push(1);
                    hash.encode(out);
                }
                None => out.push(0),
            }
        }
        u8::from(self.merged).encode(out);
        match &self.last_merged {
            Some(hash) => {
                out.push(1);
                hash.encode(out);
            }
            None => out.push(0),
        }
        self.proof_digest.encode(out);
        self.seed.encode(out);
    }
}

impl Decode for IndexEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let header = BlockHeader::decode(r)?;
        let height = r.u64()?;
        let chain_work = U512::from_big_endian(&r.array::<64>()?);
        let invalid = r.u8()? != 0;
        let mut last_of_algo = [None; ALGOS];
        for last in &mut last_of_algo {
            *last = match r.u8()? {
                0 => None,
                1 => Some(Hash256::decode(r)?),
                _ => return Err(DecodeError::Invalid("a back-pointer flag")),
            };
        }
        let merged = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(DecodeError::Invalid("a proof flag")),
        };
        let last_merged = match r.u8()? {
            0 => None,
            1 => Some(Hash256::decode(r)?),
            _ => return Err(DecodeError::Invalid("a merged-seed back-pointer flag")),
        };
        let proof_digest = Hash256::decode(r)?;
        let seed = Hash256::decode(r)?;
        Ok(IndexEntry {
            header,
            height,
            chain_work,
            invalid,
            last_of_algo,
            merged,
            last_merged,
            proof_digest,
            seed,
        })
    }
}

/// Running supply totals for the active chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Coins paid out through coinbases. Equals the sum of the UTXO set.
    pub minted: Amount,
    /// Staking budget accrued but not issued (the Staking Reserve).
    pub reserved: Amount,
}

impl Totals {
    /// Applies (or, with `add` false, reverses) one block's effect: coins
    /// it issued, budget it left in the reserve, and anything it drew out
    /// of the reserve to top up staking rewards.
    fn apply(self, minted: Amount, reserved: Amount, drawn: Amount, add: bool) -> Option<Totals> {
        Some(if add {
            Totals {
                minted: self.minted.checked_add(minted)?,
                reserved: self.reserved.checked_add(reserved)?.checked_sub(drawn)?,
            }
        } else {
            Totals {
                minted: self.minted.checked_sub(minted)?,
                reserved: self.reserved.checked_add(drawn)?.checked_sub(reserved)?,
            }
        })
    }
}

impl Encode for Totals {
    fn encode(&self, out: &mut Vec<u8>) {
        self.minted.encode(out);
        self.reserved.encode(out);
    }
}

impl Decode for Totals {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Totals {
            minted: Amount::decode(r)?,
            reserved: Amount::decode(r)?,
        })
    }
}

/// Running totals of coins the chain-wide figures need (ADR 0034, ADR
/// 0107): the dev fund's and liquidity pool's held coins, and every locked
/// stake. Node bookkeeping only, never part of a commitment: kept so
/// `ChainStats` doesn't scan the whole coin set once per block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FundTotals {
    pub dev_fund: Amount,
    pub lp: Amount,
    pub staked: Amount,
}

impl FundTotals {
    /// What one unspent coin adds. Only coins the fund holds count: an
    /// extension output naming a fund's lock is anyone's to spend (ADR
    /// 0047), so it is no part of the fund.
    fn of(params: &Params, outpoint: OutPoint, entry: &UtxoEntry) -> FundTotals {
        let held = |lock: &LockHash| entry.output.lock == *lock && entry.output.is_held();
        FundTotals {
            dev_fund: if held(&params.dev_fund_lock) {
                entry.output.amount
            } else {
                Amount::ZERO
            },
            lp: if held(&params.lp_lock) {
                entry.output.amount
            } else {
                Amount::ZERO
            },
            staked: Stake::from_utxo(outpoint, entry).map_or(Amount::ZERO, |s| s.amount),
        }
    }

    fn add(self, other: FundTotals) -> Option<FundTotals> {
        Some(FundTotals {
            dev_fund: self.dev_fund.checked_add(other.dev_fund)?,
            lp: self.lp.checked_add(other.lp)?,
            staked: self.staked.checked_add(other.staked)?,
        })
    }

    fn sub(self, other: FundTotals) -> Option<FundTotals> {
        Some(FundTotals {
            dev_fund: self.dev_fund.checked_sub(other.dev_fund)?,
            lp: self.lp.checked_sub(other.lp)?,
            staked: self.staked.checked_sub(other.staked)?,
        })
    }

    /// The totals from a full scan of the coin set: what the running
    /// totals must always equal.
    fn scan(store: &dyn Store, params: &Params) -> Result<FundTotals, ChainError> {
        let mut totals = FundTotals::default();
        for (key, value) in store.scan(Column::Utxo)? {
            let entry = UtxoEntry::from_bytes(&value)?;
            totals = totals
                .add(FundTotals::of(params, OutPoint::from_bytes(&key)?, &entry))
                .ok_or_else(|| ChainError::Corrupt("fund total overflow".into()))?;
        }
        Ok(totals)
    }
}

impl Encode for FundTotals {
    fn encode(&self, out: &mut Vec<u8>) {
        self.dev_fund.encode(out);
        self.lp.encode(out);
        self.staked.encode(out);
    }
}

impl Decode for FundTotals {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(FundTotals {
            dev_fund: Amount::decode(r)?,
            lp: Amount::decode(r)?,
            staked: Amount::decode(r)?,
        })
    }
}

/// The stored form of [`FundTotals`]: the tip they were worked out at,
/// then the totals. A store moved on without them (an older build) has
/// another tip, so its totals are worked out again (review M2).
fn fund_totals_value(tip: &Hash256, totals: &FundTotals) -> Vec<u8> {
    let mut out = tip.0.to_vec();
    totals.encode(&mut out);
    out
}

/// What is needed to disconnect a block.
#[derive(Clone)]
struct Undo {
    spent: Vec<(OutPoint, UtxoEntry)>,
    minted: Amount,
    reserved: Amount,
    reserve_drawn: Amount,
    /// The staking rewards this block's coinbase had to pay. Kept so the
    /// block's transactions can be re-applied exactly if they are cancelled
    /// and later restored (the reserve may have changed in between).
    payouts: StakingPayouts,
    /// True if this block's votes rejected its parent, cancelling the
    /// parent's transactions. Disconnecting this block restores them.
    voided_parent: bool,
    /// What the block's votes changed in the delegation state: seats
    /// recorded for its parent, the epoch boundary. A cancellation of this
    /// block never touches these.
    deleg_votes: DelegChanges,
    /// What its transactions changed there: records, spent stakes. A
    /// cancellation reverts these; a restore writes them back.
    deleg_body: DelegChanges,
    /// The coins it burned (`finality.md` §8), each with whether its own
    /// body created it: a cancellation undoes only those, with the body.
    burned: Vec<(OutPoint, UtxoEntry, bool)>,
    /// The delegations its burns ended. A cancellation keeps them.
    deleg_burns: DelegChanges,
}

struct BurnedCoin(OutPoint, UtxoEntry, bool);

impl Encode for BurnedCoin {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
        u8::from(self.2).encode(out);
    }
}

impl Decode for BurnedCoin {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(BurnedCoin(
            OutPoint::decode(r)?,
            UtxoEntry::decode(r)?,
            r.u8()? != 0,
        ))
    }
}

struct SpentCoin(OutPoint, UtxoEntry);

impl Encode for SpentCoin {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
        self.1.encode(out);
    }
}

impl Decode for SpentCoin {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SpentCoin(OutPoint::decode(r)?, UtxoEntry::decode(r)?))
    }
}

impl Encode for Undo {
    fn encode(&self, out: &mut Vec<u8>) {
        let coins: Vec<SpentCoin> = self.spent.iter().map(|(o, e)| SpentCoin(*o, *e)).collect();
        write_vec(out, &coins);
        self.minted.encode(out);
        self.reserved.encode(out);
        self.reserve_drawn.encode(out);
        self.payouts.per_vote.gross.encode(out);
        self.payouts.per_vote.fund_fee.encode(out);
        self.payouts.per_vote.net.encode(out);
        write_vec(out, &self.payouts.paid);
        match self.payouts.pow_share {
            None => 0u8.encode(out),
            Some(share) => {
                1u8.encode(out);
                // Both are at most MAX_VOTES (checked votes, committee of 5).
                (share.carried as u8).encode(out);
                (share.possible as u8).encode(out);
            }
        }
        u8::from(self.voided_parent).encode(out);
        self.deleg_votes.encode(out);
        self.deleg_body.encode(out);
        let burned: Vec<BurnedCoin> = self
            .burned
            .iter()
            .map(|(o, e, own)| BurnedCoin(*o, *e, *own))
            .collect();
        write_vec(out, &burned);
        self.deleg_burns.encode(out);
    }
}

fn decode_pow_share(r: &mut Reader<'_>) -> Result<Option<VoteShare>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => {
            let carried = usize::from(r.u8()?);
            let possible = usize::from(r.u8()?);
            if carried > MAX_VOTES || possible == 0 || possible > MAX_VOTES {
                return Err(DecodeError::Invalid("vote share out of range"));
            }
            Ok(Some(VoteShare { carried, possible }))
        }
        _ => Err(DecodeError::Invalid("vote share flag")),
    }
}

impl Decode for Undo {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let coins: Vec<SpentCoin> = r.vec(MAX_BLOCK_INPUTS)?;
        Ok(Undo {
            spent: coins.into_iter().map(|c| (c.0, c.1)).collect(),
            minted: Amount::decode(r)?,
            reserved: Amount::decode(r)?,
            reserve_drawn: Amount::decode(r)?,
            payouts: StakingPayouts {
                per_vote: VotePay {
                    gross: Amount::decode(r)?,
                    fund_fee: Amount::decode(r)?,
                    net: Amount::decode(r)?,
                },
                paid: r.vec(MAX_VOTES)?,
                pow_share: decode_pow_share(r)?,
            },
            voided_parent: r.u8()? != 0,
            deleg_votes: DelegChanges::decode(r)?,
            deleg_body: DelegChanges::decode(r)?,
            burned: r
                .vec::<BurnedCoin>(MAX_BURNS)?
                .into_iter()
                .map(|c| (c.0, c.1, c.2))
                .collect(),
            deleg_burns: DelegChanges::decode(r)?,
        })
    }
}

/// Results of blocks connected earlier in the same reorganisation, not yet
/// written to the store.
#[derive(Default)]
struct Staged {
    undos: BTreeMap<Hash256, Undo>,
    /// The finality state after each block connected so far.
    ffg: BTreeMap<Hash256, Arc<FfgAfter>>,
    snapshots: BTreeMap<Hash256, Arc<Snapshot>>,
    stake_roots: BTreeMap<Hash256, StakeRoot>,
    page_counts: BTreeMap<Hash256, PageCounts>,
}

/// The hashes of one branch, below `tip` (`finality.md`'s targets and
/// seeds): the active chain's own list when `tip` is on it, else a walk of
/// the index.
struct BranchView<'a> {
    chain: &'a Chain,
    tip: Hash256,
    tip_height: u64,
}

impl Ancestors for BranchView<'_> {
    fn hash_at(&self, height: u64) -> Option<Hash256> {
        if height > self.tip_height {
            return None;
        }
        let tip = usize::try_from(self.tip_height).ok()?;
        if self.chain.active.get(tip) == Some(&self.tip) {
            return self
                .chain
                .active
                .get(usize::try_from(height).ok()?)
                .copied();
        }
        let (mut cursor, mut at) = (self.tip, self.tip_height);
        while at > height {
            cursor = self.chain.index.get(&cursor)?.header.prev_hash;
            at -= 1;
        }
        Some(cursor)
    }

    /// The seed stored with the block at `height` on this branch (ADR
    /// 0114): worked out from its proof when it was accepted.
    fn seed_at(&self, height: u64) -> Option<DrawSeed> {
        let id = self.hash_at(height)?;
        self.chain.index.get(&id).map(IndexEntry::draw_seed)
    }
}

/// A finality vote a key should sign now ([`Chain::finality_duty`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinalityDuty {
    pub committee: u32,
    /// The key's position in the committee: its bit.
    pub position: usize,
    /// The committee's size: the bits' length.
    pub size: usize,
    pub data: VoteData,
}

/// Everything making a tip active would do ([`Chain::plan`]), written by
/// [`Chain::commit`].
struct Plan {
    tip: Hash256,
    branch: Vec<Hash256>,
    fork_height: u64,
    /// Each block's writes; the coin set, delegation state, tip and totals
    /// are added at commit.
    ops: Vec<WriteOp>,
    overlay: Overlay,
    deleg: DelegOverlay,
    /// Undo records, snapshots, roots and finality states of the branch.
    staged: Staged,
    totals: Totals,
    connected: Vec<Block>,
    disconnected: Vec<Block>,
}

/// A planned activation, or the blocks that make it invalid.
enum Planned {
    Ready(Box<Plan>),
    Invalid {
        blocks: Vec<Hash256>,
        error: ChainError,
    },
}

/// What a block's votes decide before its own transactions run.
struct VotingEffects {
    voters: Arc<Snapshot>,
    in_force: bool,
    /// The Staking Reserve after any cancellation of the parent.
    reserve: Amount,
    voided_parent: Option<(Block, Amount)>,
    snapshot: Option<Arc<Snapshot>>,
    stake_root: Option<StakeRoot>,
    stake_set: Option<StakeSet>,
    /// What the votes changed in the delegation state.
    deleg_votes: DelegChanges,
    /// The finality state after the block (`finality.md` §4's order).
    ffg: Arc<FfgAfter>,
    /// Stakes whose carried votes the state at the block's snapshot point
    /// leaves unpaid (`finality.md` §7).
    missed_finality: BTreeSet<OutPoint>,
    /// Restored stakes of burned keys its cancellation of the parent burned
    /// (§8 step 2), already out of the coin set: before the snapshot point.
    cancel_burned: Vec<(OutPoint, UtxoEntry, bool)>,
}

/// What a period's root commits, for serving (header-v4 §5): the root, the
/// drawn set and the rest, each in outpoint order, and the registry.
struct StakeSet {
    root: StakeRoot,
    drawn: Vec<Stake>,
    rest: Vec<Stake>,
    registry: MemoryDeleg,
    /// The finality state at the snapshot point: the root's `ffg` field
    /// commits it.
    ffg: FfgState,
    /// The registry's and finality state's lists as the root commits them.
    lists: SetLists,
}

/// What connecting one block produced.
struct Connected {
    outcome: ConnectOutcome,
    /// The parent block and its minted amount, if this block's votes
    /// cancelled the parent's transactions.
    voided_parent: Option<(Block, Amount)>,
    /// The voting snapshot, if this block fixes one.
    snapshot: Option<Arc<Snapshot>>,
    /// The stake root, if this block opens a voter period.
    stake_root: Option<StakeRoot>,
    /// What that root commits.
    stake_set: Option<StakeSet>,
    /// The staking rewards the block paid.
    payouts: StakingPayouts,
    deleg_votes: DelegChanges,
    deleg_body: DelegChanges,
    ffg: Arc<FfgAfter>,
    burned: Vec<(OutPoint, UtxoEntry, bool)>,
    deleg_burns: DelegChanges,
}

fn stake_root_key(block: &Hash256) -> Vec<u8> {
    let mut key = b"stakeroot:".to_vec();
    key.extend_from_slice(&block.0);
    key
}

fn snapshot_key(block: &Hash256) -> Vec<u8> {
    let mut key = b"snapshot:".to_vec();
    key.extend_from_slice(&block.0);
    key
}

/// Whether `tx` carries a delegation or service-node record.
pub fn is_record_tx(tx: &keystead_consensus::Tx) -> bool {
    tx.extensions.iter().any(|e| {
        e.kind == keystead_consensus::delegation::NODE_RECORD
            || e.kind == keystead_consensus::delegation::DELEGATION_RECORD
    })
}

/// Pending UTXO changes on top of the store. `None` marks a deletion.
type Overlay = BTreeMap<OutPoint, Option<UtxoEntry>>;

/// Lets consensus code write into an [`Overlay`].
struct OverlayView<'a>(&'a mut Overlay);

impl UtxoView for OverlayView<'_> {
    fn get(&self, outpoint: &OutPoint) -> Option<UtxoEntry> {
        self.0.get(outpoint).copied().flatten()
    }

    fn add(&mut self, outpoint: OutPoint, entry: UtxoEntry) {
        self.0.insert(outpoint, Some(entry));
    }

    fn spend(&mut self, outpoint: &OutPoint) -> Option<UtxoEntry> {
        self.0.insert(*outpoint, None).flatten()
    }
}

#[derive(Debug)]
pub enum Accepted {
    AlreadyKnown,
    /// Stored, but its chain has less work than the active one.
    SideChain,
    /// The active chain changed. Blocks are in the order they were applied.
    NewTip {
        connected: Vec<Block>,
        disconnected: Vec<Block>,
    },
}

/// [`Chain::next_evidence`]'s answer for a tip, a budget already used and
/// the pieces offered.
struct EvidencePick {
    tip: Hash256,
    used: usize,
    offered: Vec<keystead_consensus::ffg::Evidence>,
    taken: Vec<keystead_consensus::ffg::Evidence>,
    refused: Vec<keystead_consensus::ffg::Evidence>,
}

pub struct Chain {
    params: &'static Params,
    store: Box<dyn Store>,
    // Used for lookups. The one place that iterates it (`activate_best`)
    // picks a maximum under a total order, so map order cannot affect results.
    index: HashMap<Hash256, IndexEntry>,
    /// Block hash at each height of the active chain.
    active: Vec<Hash256>,
    totals: Totals,
    /// The active chain's [`FundTotals`], as stored.
    fund_totals: FundTotals,
    /// Recently used voter snapshots, by the hash of their voter period's
    /// first block. Purely a cache of what is in the store.
    snapshot_cache: RefCell<BTreeMap<Hash256, Arc<Snapshot>>>,
    /// Recent blocks' finality states and committees (`crate::finality`):
    /// a cache of what the store and the blocks give.
    ffg_cache: RefCell<FfgCache>,
    /// The state the next block on the tip checks attestations against,
    /// with that tip (`Chain::next_ffg`).
    next_ffg: RefCell<Option<(Hash256, Arc<FfgState>)>>,
    /// [`Chain::burnable`]'s keys for a tip (ADR 0080).
    burnable: RefCell<Option<(Hash256, Arc<BTreeSet<FfgKey>>)>>,
    /// [`Chain::staked_keys`] for a tip (ADR 0109).
    staked: RefCell<Option<(Hash256, Arc<BTreeSet<FfgKey>>)>>,
    /// [`Chain::next_evidence`]'s last answer: templates ask again and
    /// again on one tip, and each answer costs signature checks and stake
    /// scans.
    evidence_pick: RefCell<Option<EvidencePick>>,
    /// Pieces [`Chain::next_evidence`] has checked with their signatures.
    evidence_checks: Cell<u64>,
    /// Side branches' finality states as fork choice estimates them
    /// (`Chain::estimate_ffg`), by block: a branch's own, whatever the tip.
    estimates: RefCell<FfgCache>,
    /// The highest finalized epoch the node has had active (rule 1 of
    /// `finality.md` §9: it never forks below that checkpoint, even if a
    /// later tip's state finalised less; f5 review M1).
    own_final: u64,
    /// A conflicting final checkpoint seen (§9 rule 6), if any.
    conflict: Option<FinalConflict>,
    /// Set when `conflict` is new, until the node takes it
    /// ([`Chain::take_new_conflict`]), with the branch's votes for its
    /// evidence gatherer.
    new_conflict: Option<(FinalConflict, Vec<keystead_consensus::ffg::IndexedVote>)>,
    /// Fork points of branches rule 6 has looked at: such a branch is
    /// looked at again only at an epoch's first block (f8 re-review N1).
    checked_forks: BTreeSet<Hash256>,
    /// Blocks connected while planning, ever: what evaluating branches
    /// costs (`Chain::blocks_planned`).
    planned: std::cell::Cell<u64>,
    /// The launch beacon's drand signature, once found (ADR 0126): what
    /// block 1's template carries. Checked before it is kept; not stored,
    /// since once block 1 exists nothing needs it.
    launch_beacon: Option<[u8; keystead_consensus::beacon::SIGNATURE_LEN]>,
    /// Whether a template for block 1 has been asked for: only a node that
    /// mines block 1 fetches the beacon (review L2), so a wallet that
    /// doesn't mine never contacts drand.
    launch_beacon_wanted: std::cell::Cell<bool>,
    /// RandomX VMs and KawPow contexts for proof checks (a miss rebuilds,
    /// never refuses, multi-algo §8.2), behind their own lock: a presync
    /// checks header proofs with them without holding the chain.
    checks: Arc<Mutex<ProofChecks>>,
    /// Presync's own proof engines (ADR 0074): what a presync needs and
    /// [`ProofChecks`] doesn't hold is built here, so a branch that may
    /// never win can't evict the engines the active chain uses, nor hold
    /// up block checks while it builds. One RandomX VM (held for a seed's
    /// checks at a time) and two KawPow contexts (small; two presyncs in
    /// different epochs don't evict each other), behind their own lock.
    presync_pow: Arc<Mutex<PowCache>>,
    /// Test-only (feature `forging`): a stake root this chain's own blocks
    /// commit to whatever the stakes are, and that it accepts in place of
    /// the true one, so a test node can build and serve a branch an honest
    /// node would refuse (header-v4 §8). Everything else stays real.
    #[cfg(feature = "forging")]
    forged_root: Option<Hash256>,
}

/// The node's proof-of-work engines, and the header proofs presyncs have
/// already found good (ADR 0074), so a branch's proofs are checked once
/// however many peers send it. Lock order: the chain, then this; never the
/// other way round.
pub struct ProofChecks {
    pub pow: PowCache,
    /// Digests of proven headers (header and proof), oldest first. Only
    /// presync skips a check on a hit; a block's own acceptance always runs
    /// its proof check and so always has the work output its seed needs
    /// (ADR 0114, review M1), from `randomx_passed` at most.
    proven: BTreeSet<Hash256>,
    order: std::collections::VecDeque<Hash256>,
    /// RandomX hashes worked out, with other engines than `pow`, before a
    /// block from a peer reached the chain (pentest F-13): the seed, the
    /// hashed input's digest, the target it met and the output. The
    /// block's own check takes the result from here rather than build a
    /// cache for the seed under the chain's lock. Newest last, a few only.
    randomx_passed: std::collections::VecDeque<RandomxPass>,
}

/// Proven headers remembered: about 8 MB with the set's overhead.
const MAX_PROVEN: usize = 100_000;
/// RandomX results kept for blocks on their way to the chain.
const MAX_RANDOMX_PASSED: usize = 16;

impl ProofChecks {
    fn new() -> Self {
        ProofChecks {
            pow: PowCache::default(),
            proven: BTreeSet::new(),
            order: std::collections::VecDeque::new(),
            randomx_passed: std::collections::VecDeque::new(),
        }
    }

    /// Remembers that RandomX keyed by `seed` over the input whose SHA-256
    /// is `input` met `target` with `output`, worked out elsewhere (pentest
    /// F-13).
    pub fn remember_randomx_pass(
        &mut self,
        seed: Hash256,
        input: Hash256,
        target: primitive_types::U256,
        output: Hash256,
    ) {
        self.randomx_passed.push_back((seed, input, target, output));
        while self.randomx_passed.len() > MAX_RANDOMX_PASSED {
            self.randomx_passed.pop_front();
        }
    }

    /// Whether a header with this proof (by [`proven_digest`]) passed.
    pub fn is_proven(&self, digest: &Hash256) -> bool {
        self.proven.contains(digest)
    }

    pub fn mark_proven(&mut self, digest: Hash256) {
        if self.proven.insert(digest) {
            self.order.push_back(digest);
            if self.order.len() > MAX_PROVEN {
                if let Some(oldest) = self.order.pop_front() {
                    self.proven.remove(&oldest);
                }
            }
        }
    }
}

/// The chain's proof engines with [`ProofChecks`]' remembered RandomX
/// results in front: the same RandomX function over the same key, input
/// and target, already worked out, so a result taken from there is the
/// one `pow` would compute (a cache, not a rule).
struct Remembered<'a> {
    pow: &'a mut PowCache,
    passed: &'a mut std::collections::VecDeque<RandomxPass>,
}

/// A RandomX result worked out away from the chain: the seed, the hashed
/// input's digest, the target it met, and its output (ADR 0114: the
/// output seeds the block's draws, so a cache hit must give it too).
pub type RandomxPass = (Hash256, Hash256, primitive_types::U256, Hash256);

impl PowEngines for Remembered<'_> {
    fn randomx(&mut self, seed: &Hash256) -> Result<&mut keystead_pow_algos::RandomX, BlockError> {
        self.pow.randomx(seed)
    }

    fn kawpow(&mut self, epoch: u64) -> Result<&keystead_pow_algos::KawPowContext, BlockError> {
        self.pow.kawpow(epoch)
    }

    fn randomx_work(
        &mut self,
        seed: &Hash256,
        input: &[u8],
        target: primitive_types::U256,
    ) -> Result<Option<Hash256>, BlockError> {
        let key = (*seed, Hash256::sha256(input), target);
        let found = self
            .passed
            .iter()
            .position(|p| (p.0, p.1, p.2) == key)
            .and_then(|i| self.passed.remove(i));
        // Taken from the remembered result, or worked out now: never a
        // made-up output.
        match found {
            Some((.., output)) => Ok(Some(output)),
            None => self.pow.randomx_work(seed, input, target),
        }
    }
}

/// What a merged RandomX block naming a seed its branch has never used
/// needs for its proof to be checked away from the chain (pentest F-13).
pub struct UnseenSeed {
    pub height: u64,
    pub native_seed: Hash256,
    pub seeds: keystead_consensus::seeds::MergedSeeds,
}

/// What [`ProofChecks`] remembers a proven header by: the header and its
/// proof together (a merged proof isn't committed to by the header hash).
pub fn proven_digest(proven: &keystead_consensus::block::ProvenHeader) -> Hash256 {
    Hash256::sha256d(&keystead_common::Encode::to_bytes(proven))
}

impl Chain {
    pub fn open(mut store: Box<dyn Store>, params: &'static Params) -> Result<Self, ChainError> {
        let genesis = params.genesis_block();
        let genesis_hash = genesis.id();
        if store.get(Column::Meta, KEY_TIP)?.is_none() {
            let entry = IndexEntry {
                header: genesis.header,
                height: 0,
                chain_work: U512::from(block_work(genesis.header.bits)),
                invalid: false,
                // Genesis counts as no algorithm's block (multi-algo §6.1).
                last_of_algo: [None; ALGOS],
                merged: false,
                last_merged: None,
                proof_digest: genesis.pow_proof.digest(),
                // Genesis is format 4 (ADR 0114): its seed is its
                // commitment, whatever the work, and its proof is never
                // checked.
                seed: *keystead_consensus::vote::draw_seed(&genesis.header, &Hash256::ZERO)
                    .as_hash(),
            };
            store.write(vec![
                WriteOp::Put(Column::Blocks, genesis_hash.0.to_vec(), genesis.to_bytes()),
                WriteOp::Put(Column::Index, genesis_hash.0.to_vec(), entry.to_bytes()),
                WriteOp::Put(Column::Meta, KEY_TIP.to_vec(), genesis_hash.0.to_vec()),
                WriteOp::Put(
                    Column::Meta,
                    KEY_TOTALS.to_vec(),
                    Totals::default().to_bytes(),
                ),
                WriteOp::Put(
                    Column::Meta,
                    KEY_FORMAT.to_vec(),
                    CHAIN_FORMAT.to_le_bytes().to_vec(),
                ),
                WriteOp::Put(
                    Column::Serve,
                    votes_key(&genesis_hash),
                    VotesReply {
                        votes: Vec::new(),
                        tail: genesis.tail_proof(),
                        parent_cancelled: false,
                    }
                    .to_bytes(),
                ),
            ])?;
        }
        if store.get(Column::Meta, KEY_FORMAT)?.as_deref() != Some(&CHAIN_FORMAT.to_le_bytes()[..])
        {
            return Err(ChainError::OutdatedData);
        }

        let mut index = HashMap::new();
        for (key, value) in store.scan(Column::Index)? {
            index.insert(Hash256::from_bytes(&key)?, IndexEntry::from_bytes(&value)?);
        }
        let corrupt = |what: &str| ChainError::Corrupt(what.to_string());
        let tip_bytes = store
            .get(Column::Meta, KEY_TIP)?
            .ok_or_else(|| corrupt("missing tip"))?;
        let tip = Hash256::from_bytes(&tip_bytes)?;
        let totals_bytes = store
            .get(Column::Meta, KEY_TOTALS)?
            .ok_or_else(|| corrupt("missing totals"))?;
        let totals = Totals::from_bytes(&totals_bytes)?;
        let own_final = match store.get(Column::Meta, KEY_OWN_FINAL)? {
            Some(bytes) => u64::from_bytes(&bytes)?,
            None => 0,
        };
        let conflict = match store.get(Column::Meta, KEY_CONFLICT)? {
            Some(bytes) => Some(FinalConflict::from_bytes(&bytes)?),
            None => None,
        };

        let mut active = Vec::new();
        let mut cursor = tip;
        loop {
            let entry = index
                .get(&cursor)
                .ok_or_else(|| corrupt("active chain has a gap"))?;
            active.push(cursor);
            if entry.height == 0 {
                break;
            }
            cursor = entry.header.prev_hash;
        }
        active.reverse();
        if active.first() != Some(&genesis_hash) {
            return Err(ChainError::WrongChain);
        }
        // Only now, with the store known to be this network's: the running
        // totals, if they were saved at this tip; otherwise (a store from
        // before them, or one an older build moved on) one scan, kept.
        let fund_totals = match store.get(Column::Meta, KEY_FUND_TOTALS)? {
            Some(bytes) if bytes.len() > 32 && bytes[..32] == tip.0 => {
                FundTotals::from_bytes(&bytes[32..])?
            }
            _ => {
                let scanned = FundTotals::scan(store.as_ref(), params)?;
                store.write(vec![WriteOp::Put(
                    Column::Meta,
                    KEY_FUND_TOTALS.to_vec(),
                    fund_totals_value(&tip, &scanned),
                )])?;
                scanned
            }
        };

        let mut chain = Chain {
            snapshot_cache: RefCell::new(BTreeMap::new()),
            ffg_cache: RefCell::new(FfgCache::default()),
            estimates: RefCell::new(FfgCache::default()),
            next_ffg: RefCell::new(None),
            burnable: RefCell::new(None),
            staked: RefCell::new(None),
            evidence_pick: RefCell::new(None),
            evidence_checks: Cell::new(0),
            checks: Arc::new(Mutex::new(ProofChecks::new())),
            presync_pow: Arc::new(Mutex::new(PowCache::with_capacity(1, 2))),
            #[cfg(feature = "forging")]
            forged_root: None,
            params,
            store,
            index,
            active,
            totals,
            fund_totals,
            own_final,
            conflict,
            new_conflict: None,
            checked_forks: BTreeSet::new(),
            planned: std::cell::Cell::new(0),
            launch_beacon: None,
            launch_beacon_wanted: std::cell::Cell::new(false),
        };
        // A block stored just before a crash may outweigh the saved tip.
        chain.activate_best()?;
        Ok(chain)
    }

    /// The `filter_root` a block built on the current tip must chain onto.
    pub fn tip_filter_root(&self) -> Hash256 {
        self.index[&self.tip_hash()].header.filter_root
    }

    /// A chain's weight for fork choice (spec §4.4): its work, then its
    /// length. Length matters only between chains of equal work, which is
    /// what lets the chain advance through, and nodes agree across,
    /// timed-out blocks that add no work.
    fn weight(entry: &IndexEntry) -> (U512, u64) {
        (entry.chain_work, entry.height)
    }

    /// Fork choice for a stored block: strictly heavier wins; on an exact
    /// tie the block seen first stays.
    fn beats_tip(&self, entry: &IndexEntry) -> bool {
        Self::weight(entry) > Self::weight(&self.index[&self.tip_hash()])
    }

    /// Switches to the best valid chain on disk that beats the tip under
    /// fork choice (`finality.md` §9), trying heavier ones first.
    fn activate_best(&mut self) -> Result<(), ChainError> {
        // Again after a branch turns out invalid: its valid ancestors may
        // be branch tips now. Each round marks something invalid, so it ends.
        'rounds: loop {
            let tip_weight = Self::weight(&self.index[&self.tip_hash()]);
            // Heaviest first, ties to the smaller hash: a total order, so the
            // map's iteration order cannot change the choice.
            // Branch tips only: an ancestor of a tip that lost would lose too,
            // or win on work alone, which its tip does better (review H1).
            let parents: BTreeSet<Hash256> = self
                .index
                .values()
                .filter(|e| !e.invalid)
                .map(|e| e.header.prev_hash)
                .collect();
            let mut candidates: Vec<(Hash256, (U512, u64))> = self
                .index
                .iter()
                .filter(|(hash, e)| {
                    !e.invalid && Self::weight(e) > tip_weight && !parents.contains(*hash)
                })
                .map(|(hash, e)| (*hash, Self::weight(e)))
                .collect();
            candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            for (candidate, _) in candidates {
                if self.index.get(&candidate).is_none_or(|e| e.invalid) {
                    continue;
                }
                match self.choose(candidate) {
                    Ok(Some(plan)) => {
                        self.commit(plan)?;
                        return Ok(());
                    }
                    Ok(None) => {}
                    // The candidate was marked invalid: look again.
                    Err(e) if e.is_invalid_block() => continue 'rounds,
                    Err(e) => return Err(e),
                }
            }
            return Ok(());
        }
    }

    /// Fork choice (`finality.md` §9) for the stored block `candidate`: the
    /// plan making it the tip, if it beats the active tip, else `None`.
    /// - Rule 1: a branch forking below the node's own finalized checkpoint
    ///   (the highest it has had active) is never taken.
    /// - Rule 5: a branch with no more work than the tip is evaluated only
    ///   when at most `fork_eval_depth` long, with at least
    ///   `fork_eval_min_work_bp` of the tip's work over the same heights.
    /// - Rule 3: the higher unrealised justified epoch wins, between
    ///   branches whose fork point is at or above both justified
    ///   checkpoints' frontiers; otherwise, or on equal justification,
    ///   strictly more work (then length) wins, and the tip stays on a tie.
    ///
    /// A branch that turns out invalid is marked so, and its error returned.
    fn choose(&mut self, candidate: Hash256) -> Result<Option<Box<Plan>>, ChainError> {
        let params = self.params;
        let l = params.ffg.checkpoint_interval;
        let gap = || ChainError::Corrupt("block index has a gap".into());
        let entry = *self.index.get(&candidate).ok_or_else(gap)?;
        let tip_hash = self.tip_hash();
        let tip = self.index[&tip_hash];
        let heavier = Self::weight(&entry) > Self::weight(&tip);
        let mut cursor = candidate;
        let fork = loop {
            let at = self.index.get(&cursor).ok_or_else(gap)?;
            if self.hash_at(at.height) == Some(cursor) {
                break *at;
            }
            cursor = at.header.prev_hash;
        };
        let tip_ffg = self.ffg_after(&tip_hash, &Staged::default())?;
        // Rule 1: never below the node's own finalized checkpoint.
        let own_final = self.own_final.max(tip_ffg.state.finalized.epoch);
        if fork.height < own_final.saturating_mul(l) {
            // Rule 6: say so if the branch finalised something of its own.
            // Only a corrupt store stops the block being taken: anything
            // else just leaves the branch unlooked at.
            if let Err(ChainError::Corrupt(e)) =
                self.note_conflict(candidate, &entry, &fork, own_final)
            {
                return Err(ChainError::Corrupt(e));
            }
            return Ok(None);
        }
        // Rule 5.
        if !heavier {
            let depth = params.ffg.fork_eval_depth;
            if entry.height - fork.height > depth || tip.height - fork.height > depth {
                return Ok(None);
            }
            let own_end = self
                .hash_at(entry.height.min(tip.height))
                .and_then(|h| self.index.get(&h))
                .ok_or_else(gap)?;
            let own = own_end.chain_work.saturating_sub(fork.chain_work);
            let theirs = entry.chain_work.saturating_sub(fork.chain_work);
            let bp = U512::from(params.ffg.fork_eval_min_work_bp);
            if theirs.saturating_mul(U512::from(10_000u64)) < own.saturating_mul(bp) {
                return Ok(None);
            }
        }
        // Rule 3.
        let ours = tip_ffg.state.unrealised_justification(
            params,
            tip.height,
            &BranchView {
                chain: self,
                tip: tip_hash,
                tip_height: tip.height,
            },
        );
        let theirs_of = |after: &FfgAfter| {
            after.state.unrealised_justification(
                params,
                entry.height,
                &BranchView {
                    chain: self,
                    tip: candidate,
                    tip_height: entry.height,
                },
            )
        };
        let wins = |theirs: Checkpoint| {
            let shared = fork.height >= u64::from(theirs.frontier)
                && fork.height >= u64::from(ours.frontier);
            if shared && theirs.epoch != ours.epoch {
                theirs.epoch > ours.epoch
            } else {
                heavier
            }
        };
        // Estimated first, from the branch's finality data alone (§9 rule
        // 5's check before full validation; f5 review N1): only a branch
        // that would win is validated in full, so a growing branch that
        // loses costs one block's finality steps per block.
        if let Some(estimate) = self.estimate_ffg(candidate)? {
            if !wins(theirs_of(&estimate)) {
                return Ok(None);
            }
        }
        let plan = match self.plan(candidate)? {
            Planned::Ready(plan) => plan,
            Planned::Invalid { blocks, error } => {
                self.mark_invalid(&blocks)?;
                return Err(error);
            }
        };
        let after = plan
            .staged
            .ffg
            .get(&candidate)
            .ok_or_else(|| ChainError::Corrupt("a planned tip has no finality state".into()))?;
        Ok(wins(theirs_of(after)).then_some(plan))
    }

    /// Rule 6 (§9) for a branch rule 1 refused: if it finalised a
    /// checkpoint above its fork point (so not one the node shares), record
    /// the conflict. Finality moves only at an epoch's first block, so a
    /// branch is looked at when first seen and then only at those blocks
    /// (f8 re-review N1). Found from the estimate first; checked in full
    /// (signatures included) when its final checkpoint is new and the
    /// branch is within `fork_eval_depth`. An unverified record never
    /// replaces a verified one (N5). The node never moves for it: only the
    /// operator's choice does.
    fn note_conflict(
        &mut self,
        candidate: Hash256,
        entry: &IndexEntry,
        fork: &IndexEntry,
        own_final: u64,
    ) -> Result<(), ChainError> {
        let l = self.params.ffg.checkpoint_interval;
        let fork_hash = fork.id();
        if self.checked_forks.contains(&fork_hash) && !entry.height.is_multiple_of(l) {
            return Ok(());
        }
        if self.checked_forks.len() >= 64 {
            self.checked_forks.clear();
        }
        self.checked_forks.insert(fork_hash);
        let within = entry.height - fork.height <= self.params.ffg.fork_eval_depth;
        let known_verified = self.conflict.as_ref().is_some_and(|c| c.verified);
        let estimated = match self.estimate_ffg(candidate)? {
            Some(after) => Some(after.state.finalized),
            // No estimate (a block may cancel its parent, or the data
            // doesn't apply): only the full check can tell.
            None if within => None,
            None => return Ok(()),
        };
        if let Some(theirs) = estimated {
            if theirs.epoch.saturating_mul(l) <= fork.height {
                return Ok(());
            }
            if self.note_known(candidate, (theirs.epoch, theirs.hash))? {
                return Ok(());
            }
            if !within && known_verified {
                return Ok(());
            }
        }
        let (theirs, verified, votes) = if within {
            let plan = match self.plan(candidate)? {
                Planned::Ready(plan) => plan,
                Planned::Invalid { blocks, .. } => {
                    self.mark_invalid(&blocks)?;
                    return Ok(());
                }
            };
            let after =
                plan.staged.ffg.get(&candidate).ok_or_else(|| {
                    ChainError::Corrupt("a planned tip has no finality state".into())
                })?;
            let theirs = after.state.finalized;
            if theirs.epoch.saturating_mul(l) <= fork.height {
                return Ok(());
            }
            if self.note_known(candidate, (theirs.epoch, theirs.hash))? {
                return Ok(());
            }
            // The branch's votes, read on the branch itself, nearest the
            // fork first: where a key signing both sides shows. Only votes
            // whose keys are all possession-proven on this chain: anything
            // else couldn't be evidence here, and a branch's own keys could
            // otherwise crowd out real votes (f8 re-review N3, N4).
            let proven = self
                .ffg_after(&self.tip_hash(), &Staged::default())?
                .state
                .proven
                .clone();
            let mut votes = Vec::new();
            for hash in &plan.branch {
                if votes.len() >= CONFLICT_VOTES {
                    break;
                }
                votes.extend(
                    self.indexed_votes_with(hash, &plan.staged)?
                        .into_iter()
                        .filter(|v| v.keys.iter().all(|k| proven.contains_key(k))),
                );
            }
            votes.truncate(CONFLICT_VOTES);
            (theirs, true, votes)
        } else {
            let Some(theirs) = estimated else {
                return Ok(());
            };
            (theirs, false, Vec::new())
        };
        let ours_hash = self
            .hash_at(own_final.saturating_mul(l))
            .unwrap_or(Hash256::ZERO);
        let conflict = FinalConflict {
            ours: (own_final, ours_hash),
            theirs: (theirs.epoch, theirs.hash),
            branch_tip: candidate,
            fork_height: fork.height,
            verified,
        };
        self.store.write(vec![WriteOp::Put(
            Column::Meta,
            KEY_CONFLICT.to_vec(),
            conflict.to_bytes(),
        )])?;
        self.conflict = Some(conflict.clone());
        self.new_conflict = Some((conflict, votes));
        Ok(())
    }

    /// If the recorded conflict already names `theirs`, moves its branch
    /// tip on to `candidate` and says so: nothing new to record or say.
    fn note_known(
        &mut self,
        candidate: Hash256,
        theirs: (u64, Hash256),
    ) -> Result<bool, ChainError> {
        let Some(known) = &self.conflict else {
            return Ok(false);
        };
        if known.theirs != theirs {
            return Ok(false);
        }
        if known.branch_tip != candidate {
            let mut moved = known.clone();
            moved.branch_tip = candidate;
            self.store.write(vec![WriteOp::Put(
                Column::Meta,
                KEY_CONFLICT.to_vec(),
                moved.to_bytes(),
            )])?;
            self.conflict = Some(moved);
        }
        Ok(true)
    }

    /// The conflicting final checkpoint seen (§9 rule 6), if any: kept,
    /// across restarts, until the operator chooses.
    pub fn final_conflict(&self) -> Option<&FinalConflict> {
        self.conflict.as_ref()
    }

    /// A conflict newly recorded since the last call, with the votes the
    /// branch's blocks carry (for the evidence gatherer, §8).
    pub fn take_new_conflict(
        &mut self,
    ) -> Option<(FinalConflict, Vec<keystead_consensus::ffg::IndexedVote>)> {
        self.new_conflict.take()
    }

    /// The operator's choice (§9 rule 6): makes the branch ending at
    /// `tip` active, though it forks below the node's own final checkpoint,
    /// and takes the branch's final checkpoint as the node's own. Only
    /// while a conflict is recorded, and only for a branch off the active
    /// chain that holds the conflicting checkpoint (f8 re-review N2: never
    /// a rewind). The branch is checked in full first (an estimate never
    /// moves a node); an invalid one is marked so and refused. The new
    /// final checkpoint and the cleared conflict are written with the
    /// switch, in one batch.
    pub fn choose_final(&mut self, tip: Hash256) -> Result<(Vec<Block>, Vec<Block>), ChainError> {
        let Some(conflict) = self.conflict.clone() else {
            return Err(ChainError::Refused(
                "there is no conflicting final checkpoint to choose",
            ));
        };
        let entry = *self.index.get(&tip).ok_or(ChainError::Orphan)?;
        if entry.invalid {
            return Err(ChainError::KnownInvalid);
        }
        if self.is_active(&tip) {
            return Err(ChainError::Refused("that block is on this node's chain"));
        }
        let l = self.params.ffg.checkpoint_interval;
        let at = conflict.theirs.0.saturating_mul(l);
        let mut cursor = tip;
        let holds = loop {
            let Some(e) = self.index.get(&cursor) else {
                break false;
            };
            if e.height == at {
                break cursor == conflict.theirs.1;
            }
            if e.height < at {
                break false;
            }
            cursor = e.header.prev_hash;
        };
        if !holds {
            return Err(ChainError::Refused(
                "that block isn't on the branch with the conflicting final checkpoint",
            ));
        }
        let mut plan = match self.plan(tip)? {
            Planned::Ready(plan) => plan,
            Planned::Invalid { blocks, error } => {
                self.mark_invalid(&blocks)?;
                return Err(error);
            }
        };
        let finalized = plan
            .staged
            .ffg
            .get(&tip)
            .map_or(0, |after| after.state.finalized.epoch);
        plan.ops
            .push(WriteOp::Delete(Column::Meta, KEY_CONFLICT.to_vec()));
        plan.ops.push(WriteOp::Put(
            Column::Meta,
            KEY_OWN_FINAL.to_vec(),
            finalized.to_bytes(),
        ));
        // Commit records the branch's final checkpoint as the node's own:
        // from zero, so a lower one replaces the old.
        let previous = self.own_final;
        self.own_final = 0;
        match self.commit(plan) {
            Ok(changed) => {
                self.own_final = finalized;
                self.conflict = None;
                self.new_conflict = None;
                self.checked_forks.clear();
                Ok(changed)
            }
            Err(e) => {
                self.own_final = previous;
                Err(e)
            }
        }
    }

    /// A side branch's finality state after `tip`, replaying only its
    /// blocks' finality steps: no transactions, no signatures, and no
    /// cancellations (a cancellation undoes a body's stake events, which
    /// never move the weights of `E − 1` and `E` that justification reads).
    /// Fork choice's estimate; `None` when the branch's finality data
    /// doesn't apply at all (the full check will say why), or a block of it
    /// may cancel its parent.
    fn estimate_ffg(&self, tip: Hash256) -> Result<Option<Arc<FfgAfter>>, ChainError> {
        let gap = || ChainError::Corrupt("block index has a gap".into());
        let mut pending = Vec::new();
        let mut cursor = tip;
        let base = loop {
            if let Some(known) = self.estimates.borrow().state(&cursor) {
                break known;
            }
            let entry = self.index.get(&cursor).ok_or_else(gap)?;
            if self.hash_at(entry.height) == Some(cursor) {
                break self.ffg_after(&cursor, &Staged::default())?;
            }
            pending.push((cursor, entry.height));
            cursor = entry.header.prev_hash;
        };
        let mut state = base;
        for (hash, height) in pending.into_iter().rev() {
            let block = self
                .block(&hash)?
                .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
            // A block that may cancel its parent (enough reject votes to):
            // the estimate assumes no cancellation, and a cancelled stake
            // event never mined again would move later epochs' committees.
            // No estimate then: the branch is checked in full (f5 review).
            if block.votes.iter().filter(|v| !v.approve).count()
                >= keystead_consensus::vote::REJECTS_TO_CANCEL
            {
                return Ok(None);
            }
            match self.ffg_step(&state, &block, height, false, false, false) {
                Ok((next, _, _)) => {
                    state = Arc::new(next);
                    self.estimates.borrow_mut().put_state(hash, state.clone());
                }
                Err(ChainError::Invalid(_)) => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        Ok(Some(state))
    }

    /// The epoch the active tip's unrealised justification reaches
    /// (`finality.md` §9): what this node announces to its peers.
    pub fn tip_justified_epoch(&self) -> Result<u64, ChainError> {
        let tip = self.tip_hash();
        let height = self.height();
        let after = self.ffg_after(&tip, &Staged::default())?;
        let view = BranchView {
            chain: self,
            tip,
            tip_height: height,
        };
        Ok(after
            .state
            .unrealised_justification(self.params, height, &view)
            .epoch)
    }

    /// The height of the node's own finalized checkpoint (§9 rule 1): no
    /// branch forking below it is ever taken.
    pub fn own_final_height(&self) -> Result<u64, ChainError> {
        let tip = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        let epoch = self.own_final.max(tip.state.finalized.epoch);
        Ok(epoch.saturating_mul(self.params.ffg.checkpoint_interval))
    }

    /// Blocks connected while planning since the chain was opened: each
    /// new tip's own, and those of branches evaluated by fork choice.
    pub fn blocks_planned(&self) -> u64 {
        self.planned.get()
    }

    pub fn params(&self) -> &'static Params {
        self.params
    }

    /// The launch beacon's signature for block 1's template, once found.
    pub fn launch_beacon(&self) -> Option<[u8; keystead_consensus::beacon::SIGNATURE_LEN]> {
        self.launch_beacon
    }

    /// Whether a template for block 1 was asked for while the beacon was
    /// missing.
    pub fn launch_beacon_wanted(&self) -> bool {
        self.launch_beacon_wanted.get()
    }

    /// Notes that block 1's template waits for the beacon.
    pub fn want_launch_beacon(&self) {
        self.launch_beacon_wanted.set(true);
    }

    /// Keeps `signature` for block 1's template if it is this network's
    /// launch beacon (ADR 0126): refused on a network without one, or if
    /// it doesn't verify.
    pub fn set_launch_beacon(&mut self, signature: &[u8]) -> Result<(), String> {
        let beacon = self
            .params
            .launch_beacon
            .ok_or("this network has no launch beacon")?;
        let sig = crate::launch_beacon::from_hex(&beacon, &hex::encode(signature))?;
        self.launch_beacon = Some(sig);
        Ok(())
    }

    pub fn height(&self) -> u64 {
        // `active` always holds at least genesis.
        (self.active.len() - 1) as u64
    }

    pub fn tip_hash(&self) -> Hash256 {
        self.active[self.active.len() - 1]
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    /// The fund and stake totals of the active chain's coin set, kept
    /// running (ADR 0107): no scan.
    pub fn fund_totals(&self) -> FundTotals {
        self.fund_totals
    }

    /// The same totals from a full scan of the coin set: the slow path the
    /// running totals replaced, kept for checks and tests.
    pub fn fund_totals_by_scan(&self) -> Result<FundTotals, ChainError> {
        FundTotals::scan(self.store.as_ref(), self.params)
    }

    pub fn entry(&self, hash: &Hash256) -> Option<&IndexEntry> {
        self.index.get(hash)
    }

    /// The draw seed of indexed block `hash` (ADR 0114): what its
    /// committee is drawn with. Every indexed block has one; a missing
    /// entry is corruption, never a reason to guess a seed.
    pub fn seed_of(&self, hash: &Hash256) -> Result<DrawSeed, ChainError> {
        self.index
            .get(hash)
            .map(IndexEntry::draw_seed)
            .ok_or_else(|| ChainError::Corrupt("a voted block isn't indexed".into()))
    }

    pub fn contains(&self, hash: &Hash256) -> bool {
        self.index.contains_key(hash)
    }

    /// The indexed block at or above `min_height` whose header commitment
    /// (`BlockHeader::commitment`, what merged mining commits to) is
    /// `commitment`: the active one if there is one, else the lowest id,
    /// since two proofs of one header are two blocks (ADR 0114). For the
    /// RPC's lookup by a pool's hash. A miss walks the whole index (side
    /// branches have no height index), so callers keep the range short.
    pub fn find_by_commitment(&self, commitment: &Hash256, min_height: u64) -> Option<Hash256> {
        // The active chain first, from the tip down: where a pool's block
        // usually is, and at most one block per height.
        for height in (min_height..=self.height()).rev() {
            let hash = self.hash_at(height)?;
            if self.index.get(&hash)?.header.commitment() == *commitment {
                return Some(hash);
            }
        }
        // Then side branches (an orphaned pool block): a walk of the whole
        // index, hashing only the headers in range.
        let mut found: Option<Hash256> = None;
        for (hash, entry) in &self.index {
            if entry.height < min_height
                || self.hash_at(entry.height) == Some(*hash)
                || entry.header.commitment() != *commitment
            {
                continue;
            }
            if found.is_none_or(|f| hash.0 < f.0) {
                found = Some(*hash);
            }
        }
        found
    }

    pub fn hash_at(&self, height: u64) -> Option<Hash256> {
        self.active.get(usize::try_from(height).ok()?).copied()
    }

    /// The stake root fixed at the first block of `height`'s voter period,
    /// on the active chain: the root of the next period's stakes, which
    /// headers of `height`'s period commit to from header v4 (spec §4.10).
    /// The first period, whose first block is genesis, has the empty root.
    /// `None` above the tip.
    pub fn stake_root_at(&self, height: u64) -> Result<Option<StakeRoot>, ChainError> {
        let first = voter_period_start(height, self.params);
        if height > self.height() {
            return Ok(None);
        }
        if first == 0 {
            return Ok(Some(StakeRoot::empty()));
        }
        let hash = self
            .hash_at(first)
            .ok_or_else(|| ChainError::Corrupt("active chain has a gap".into()))?;
        let bytes = self
            .store
            .get(Column::Meta, &stake_root_key(&hash))?
            .ok_or_else(|| ChainError::Corrupt("voter period has no stake root".into()))?;
        Ok(Some(StakeRoot::from_bytes(&bytes)?))
    }

    /// The header version of the active chain's block at `height`.
    fn version_at(&self, height: u64) -> Option<u32> {
        self.entry(&self.hash_at(height)?).map(|e| e.header.version)
    }

    /// The state of `deployment` for a block at `height` on the active
    /// chain (spec §4.9).
    pub fn deployment_state(&self, deployment: &Deployment, height: u64) -> DeploymentState {
        activation::state_at(deployment, height, self.params, |h| self.version_at(h))
    }

    /// The header version for a new block at `height`: the format, with
    /// the bit of every deployment this node implements that is started
    /// (spec §4.9). Once locked in, signalling changes nothing, so it stops
    /// and the bit is free sooner.
    pub fn template_version(&self, height: u64) -> u32 {
        self.params
            .deployments
            .iter()
            .filter(|d| self.deployment_state(d, height) == DeploymentState::Started)
            // The format due at this height (ADR 0114), then the signals.
            .fold(self.params.header_format_at(height), |version, d| {
                with_signal(version, d.bit)
            })
    }

    /// Signal bits that at least `activation_threshold` blocks of the last
    /// complete window set, and that no deployment this node implements
    /// was using then (spec §4.9): rules this node doesn't know may be
    /// about to apply.
    pub fn unknown_signals(&self) -> Vec<u8> {
        let window = self.params.activation_window;
        let complete = (self.height() + 1).checked_div(window).unwrap_or(0);
        if complete == 0 {
            return Vec::new();
        }
        let first = (complete - 1) * window;
        let mut counts = [0u64; SIGNAL_BITS as usize];
        for height in first..first + window {
            let version = self.version_at(height).unwrap_or(BLOCK_VERSION);
            for (bit, count) in (0..SIGNAL_BITS).zip(counts.iter_mut()) {
                if signals(version, bit) {
                    *count += 1;
                }
            }
        }
        (0..SIGNAL_BITS)
            .zip(counts)
            .filter(|(_, count)| *count >= self.params.activation_threshold)
            .map(|(bit, _)| bit)
            .filter(|bit| {
                !self.params.deployments.iter().any(|d| {
                    d.bit == *bit
                        && matches!(
                            self.deployment_state(d, first),
                            DeploymentState::Started | DeploymentState::LockedIn
                        )
                })
            })
            .collect()
    }

    pub fn is_active(&self, hash: &Hash256) -> bool {
        self.entry(hash)
            .is_some_and(|e| self.hash_at(e.height) == Some(*hash))
    }

    pub fn block(&self, hash: &Hash256) -> Result<Option<Block>, ChainError> {
        match self.store.get(Column::Blocks, &hash.0)? {
            Some(bytes) => Ok(Some(Block::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// A stored block's bytes, not decoded: what serving it costs is known
    /// (and charged) before the decoding, which can then run without the
    /// chain's lock (pentest F-15).
    pub fn block_bytes(&self, hash: &Hash256) -> Result<Option<Vec<u8>>, ChainError> {
        Ok(self.store.get(Column::Blocks, &hash.0)?)
    }

    /// Reads stored blocks without this chain (or its lock), if its store
    /// can (ADR 0086 item 15): blocks are never rewritten, so a block read
    /// that way is the one [`Chain::block_bytes`] would give.
    pub fn block_reader(&self) -> Option<Arc<dyn crate::store::BlockReader>> {
        self.store.block_reader()
    }

    pub fn utxo(&self, outpoint: &OutPoint) -> Result<Option<UtxoEntry>, ChainError> {
        match self.store.get(Column::Utxo, &outpoint.to_bytes())? {
            Some(bytes) => Ok(Some(UtxoEntry::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// Every unspent output, in outpoint order. A full scan: fine for
    /// regtest tooling, to be replaced by an address index in the wallet phase.
    pub fn utxos(&self) -> Result<Vec<(OutPoint, UtxoEntry)>, ChainError> {
        self.store
            .scan(Column::Utxo)?
            .into_iter()
            .map(|(k, v)| Ok((OutPoint::from_bytes(&k)?, UtxoEntry::from_bytes(&v)?)))
            .collect()
    }

    /// Every stake currently locked, eligible or not, in outpoint order.
    /// Read from the stake index, not from the full coin set.
    pub fn stakes(&self) -> Result<Vec<Stake>, ChainError> {
        self.store
            .scan(Column::Stakes)?
            .into_iter()
            .map(|(_, value)| Ok(Stake::from_bytes(&value)?))
            .collect()
    }

    pub fn utxos_for(&self, lock: &LockHash) -> Result<Vec<(OutPoint, UtxoEntry)>, ChainError> {
        let mut all = self.utxos()?;
        all.retain(|(_, e)| e.output.lock == *lock);
        Ok(all)
    }

    /// Up to `count` headers ending at `hash`, in ascending height order.
    pub fn ancestors(&self, hash: &Hash256, count: usize) -> Vec<HeaderInfo> {
        let mut out = Vec::with_capacity(count);
        let mut cursor = *hash;
        while out.len() < count {
            let Some(entry) = self.index.get(&cursor) else {
                break;
            };
            out.push(HeaderInfo::from(&entry.header));
            if entry.height == 0 {
                break;
            }
            cursor = entry.header.prev_hash;
        }
        out.reverse();
        out
    }

    /// What the multi-algorithm rules need about the ancestors of a block
    /// whose parent is `parent_hash` (multi-algo §6, §7): each algorithm's
    /// last 101 blocks at any depth, through the back-pointers, and the
    /// algorithms of the last 100 ancestors. Genesis counts as none.
    pub fn ancestry(&self, parent_hash: &Hash256) -> Result<Ancestry, ChainError> {
        let missing = || ChainError::Corrupt("an ancestor is missing from the index".into());
        let parent = self.index.get(parent_hash).ok_or_else(missing)?;
        let mut window = Vec::with_capacity(CAP_WINDOW);
        let mut cursor = parent;
        while window.len() < CAP_WINDOW && cursor.height > 0 {
            window.push(cursor.header.algo);
            cursor = self
                .index
                .get(&cursor.header.prev_hash)
                .ok_or_else(missing)?;
        }
        window.reverse();
        let mut algos: [AlgoHistory; ALGOS] = Default::default();
        for (b, history) in algos.iter_mut().enumerate() {
            let mut next = parent.last_of_algo[b];
            while let Some(hash) = next {
                if history.samples.len() >= REFERENCE_WINDOW {
                    break;
                }
                let entry = self.index.get(&hash).ok_or_else(missing)?;
                if history.last_height.is_none() {
                    history.last_height = Some(entry.height);
                }
                history.samples.push(HeaderInfo::from(&entry.header));
                let before = self
                    .index
                    .get(&entry.header.prev_hash)
                    .ok_or_else(missing)?;
                next = before.last_of_algo[b];
            }
            history.samples.reverse();
        }
        Ok(Ancestry {
            height: parent.height + 1,
            window,
            algos,
            seeds: self.merged_seeds(parent)?,
        })
    }

    /// The merged-seed state after `entry` (multi-algo §8.2): the state
    /// stored at its latest ancestor that named a merged seed, or none.
    fn merged_seeds(&self, entry: &IndexEntry) -> Result<MergedSeeds, ChainError> {
        let Some(hash) = entry.last_merged else {
            return Ok(MergedSeeds::default());
        };
        let bytes = self
            .store
            .get(Column::Seeds, &hash.0)?
            .ok_or_else(|| ChainError::Corrupt("a merged-seed state is missing".into()))?;
        MergedSeeds::from_bytes(&bytes).map_err(|e| ChainError::Corrupt(e.to_string()))
    }

    /// The seed a native RandomX block at `height` on `parent_hash`'s
    /// branch must name (multi-algo §8.1): the hash of that branch's block
    /// at [`seed_height`].
    pub fn native_seed(&self, parent_hash: &Hash256, height: u64) -> Result<Hash256, ChainError> {
        self.hash_on_branch(parent_hash, seed_height(height))
            .ok_or_else(|| ChainError::Corrupt("an ancestor is missing from the index".into()))
    }

    /// The hash at `height` on the branch ending at `tip`, a block this
    /// node has; `None` above `tip`, or if `tip` is unknown.
    pub fn hash_on_branch(&self, tip: &Hash256, height: u64) -> Option<Hash256> {
        let mut cursor = *tip;
        loop {
            let entry = self.index.get(&cursor)?;
            if entry.height < height {
                return None;
            }
            // On the active chain the rest is a lookup.
            if self.hash_at(entry.height) == Some(cursor) {
                return self.hash_at(height);
            }
            if entry.height == height {
                return Some(cursor);
            }
            cursor = entry.header.prev_hash;
        }
    }

    /// The headers difficulty and timestamp rules need for a block built on
    /// the current tip.
    pub fn recent_headers(&self) -> Vec<HeaderInfo> {
        self.ancestors(&self.tip_hash(), self.params.lwma_window as usize + 1)
    }

    /// Hashes that let a peer find the fork point with us: dense near the
    /// tip, then exponentially sparser, always ending at genesis.
    pub fn locator(&self) -> Vec<Hash256> {
        let mut out = Vec::new();
        let mut height = self.height();
        let mut step = 1;
        loop {
            out.push(self.active[height as usize]);
            if height == 0 {
                break;
            }
            if out.len() >= 10 {
                step *= 2;
            }
            height = height.saturating_sub(step);
        }
        out
    }

    /// RandomX caches this chain has built: what a peer could make it
    /// spend (ADR 0061's bounded rebuilds).
    pub fn randomx_builds(&self) -> u64 {
        crate::node::lock(&self.checks).pow.randomx_builds()
    }

    /// Test-only: from now on this chain's blocks commit to `root` as their
    /// stake root, and it accepts that root in place of the true one (`None`
    /// stops it). See the field.
    #[cfg(feature = "forging")]
    pub fn forge_stake_root(&mut self, root: Option<Hash256>) {
        self.forged_root = root;
    }

    /// Whether `root` is the forged root a test set (never, without the
    /// `forging` feature).
    fn forged(&self, root: &Hash256) -> bool {
        #[cfg(feature = "forging")]
        {
            self.forged_root.as_ref() == Some(root)
        }
        #[cfg(not(feature = "forging"))]
        {
            let _ = root;
            false
        }
    }

    /// The proof checks blocks use: a presync checking a branch's header
    /// proofs shares them (without the chain's lock), so its blocks find
    /// the caches already built (ADR 0074).
    pub fn proof_checks(&self) -> Arc<Mutex<ProofChecks>> {
        Arc::clone(&self.checks)
    }

    /// Presync's own proof engines (see the field).
    pub fn presync_pow(&self) -> Arc<Mutex<PowCache>> {
        Arc::clone(&self.presync_pow)
    }

    /// A stored block's proof of work, without reading the block.
    pub fn proof(&self, hash: &Hash256) -> Result<PowProof, ChainError> {
        let entry = self.index.get(hash).ok_or(ChainError::Orphan)?;
        if !entry.merged {
            return Ok(PowProof::Native);
        }
        let bytes = self
            .store
            .get(Column::Proofs, &hash.0)?
            .ok_or_else(|| ChainError::Corrupt("a merged block has no stored proof".into()))?;
        PowProof::from_bytes(&bytes).map_err(|e| ChainError::Corrupt(e.to_string()))
    }

    /// The active-chain headers after `locator`, each with its proof, as a
    /// `Headers` reply carries them (multi-algo §2): at most `limit`
    /// headers and, past the first, at most `max_bytes` encoded.
    pub fn proven_headers_after(
        &self,
        locator: &[Hash256],
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<ProvenHeader>, ChainError> {
        let mut out = Vec::new();
        let mut bytes = 0;
        for hash in self.blocks_after(locator, limit) {
            let Some(entry) = self.index.get(&hash) else {
                break;
            };
            let proven = ProvenHeader {
                header: entry.header,
                proof: self.proof(&hash)?,
            };
            let size = proven.to_bytes().len();
            if !out.is_empty() && bytes + size > max_bytes {
                break;
            }
            bytes += size;
            out.push(proven);
        }
        Ok(out)
    }

    /// Active-chain hashes following the first locator entry we recognise.
    pub fn blocks_after(&self, locator: &[Hash256], limit: usize) -> Vec<Hash256> {
        let fork_height = locator
            .iter()
            .find(|h| self.is_active(h))
            .and_then(|h| self.entry(h))
            .map_or(0, |e| e.height);
        self.active
            .iter()
            .skip(fork_height as usize + 1)
            .take(limit)
            .copied()
            .collect()
    }

    /// For a merged RandomX block from a peer whose seed its branch has
    /// never used and this node holds no cache for (pentest F-13): what
    /// checking its proof elsewhere needs, once every other header rule
    /// holds. `None` for any other block, or one these rules already
    /// refuse: [`Self::accept_block`] decides those as usual, cheaply.
    pub fn unseen_seed(&self, block: &Block, now: u64) -> Option<UnseenSeed> {
        if block.header.algo != RANDOMX || !matches!(block.pow_proof, PowProof::Monero(_)) {
            return None;
        }
        if self.index.contains_key(&block.id()) {
            return None;
        }
        let parent_hash = block.header.prev_hash;
        let parent = self.index.get(&parent_hash)?;
        let height = parent.height + 1;
        let native_seed = self.native_seed(&parent_hash, height).ok()?;
        let seed = block.header.extra;
        if seed == native_seed {
            return None;
        }
        let ancestry = self.ancestry(&parent_hash).ok()?;
        // A live seed was brought in by a block with real work: only a
        // seed this branch would be introducing is anyone's to name.
        if !matches!(
            ancestry.seeds.classify(&seed, height),
            Ok(keystead_consensus::seeds::SeedUse::Introduce { .. })
        ) {
            return None;
        }
        if crate::node::lock(&self.checks).pow.has_randomx(&seed) {
            return None;
        }
        let recent = self.ancestors(&parent_hash, MEDIAN_TIME_SPAN);
        let context = HeaderContext {
            recent: &recent,
            ancestry: &ancestry,
            native_seed,
        };
        keystead_consensus::validate::check_header_rules(
            &block.header,
            &parent_hash,
            &context,
            now,
            self.params,
        )
        .ok()?;
        Some(UnseenSeed {
            height,
            native_seed,
            seeds: ancestry.seeds,
        })
    }

    /// Validates and stores a block, switching the active chain to it if it
    /// now has the most work. `now` is the local clock in Unix seconds.
    pub fn accept_block(&mut self, block: &Block, now: u64) -> Result<Accepted, ChainError> {
        let hash = block.id();
        if let Some(known) = self.index.get(&hash).copied() {
            if known.invalid {
                return Err(ChainError::KnownInvalid);
            }
            // Stored earlier but never made the tip (for example a crash
            // between the two writes below): finish the job now.
            if self.beats_tip(&known) {
                if let Some(plan) = self.choose(hash)? {
                    let (connected, disconnected) = self.commit(plan)?;
                    return Ok(Accepted::NewTip {
                        connected,
                        disconnected,
                    });
                }
            }
            return Ok(Accepted::AlreadyKnown);
        }
        let parent_hash = block.header.prev_hash;
        let parent = *self.index.get(&parent_hash).ok_or(ChainError::Orphan)?;
        if parent.invalid {
            return Err(ChainError::InvalidParent);
        }

        // Proof of work is checked here, before anything is stored. A
        // peer's fork deeper than a few blocks gets here only once its
        // headers showed it beats the tip (headers-first presync, ADR 0074).
        let recent = self.ancestors(&parent_hash, MEDIAN_TIME_SPAN);
        let ancestry = self.ancestry(&parent_hash)?;
        let native_seed = self.native_seed(&parent_hash, parent.height + 1)?;
        let context = HeaderContext {
            recent: &recent,
            ancestry: &ancestry,
            native_seed,
        };
        // The proof's work output seeds the block's draws (ADR 0114). The
        // chain's engines never defer a check, so it is always there; a
        // proof check that gave none is refused, never seeded by a guess.
        let work = {
            let mut checks = crate::node::lock(&self.checks);
            let checks = &mut *checks;
            let mut engines = Remembered {
                pow: &mut checks.pow,
                passed: &mut checks.randomx_passed,
            };
            check_header_contextual(
                &block.header,
                &block.pow_proof,
                &parent_hash,
                &context,
                &mut engines,
                now,
                self.params,
            )?
            .ok_or_else(|| ChainError::Corrupt("a proof check gave no work output".into()))?
        };
        // The signature budget first: it bounds the key checks `check_block`
        // runs on new stakes.
        keystead_consensus::ffg::check_block_data(block, self.params)?;
        check_block(block, &parent.header.filter_root)?;
        // Attestations and evidence are checked when the block connects,
        // against its branch's finality state.

        let added = counted_work(block, &parent.header, parent.height, &ancestry, self.params)?;
        // A RandomX block naming a seed other than the native one names a
        // merged seed (a native proof can't): its state is kept.
        let seed_state = if block.header.algo == RANDOMX && block.header.extra != native_seed {
            Some(
                ancestry
                    .seeds
                    .apply(&block.header.extra, ancestry.height)?
                    .0,
            )
        } else {
            None
        };
        let mut last_of_algo = parent.last_of_algo;
        last_of_algo[usize::from(block.header.algo)] = Some(hash);
        let entry = IndexEntry {
            header: block.header,
            height: parent.height + 1,
            chain_work: parent
                .chain_work
                .checked_add(U512::from(added))
                .ok_or_else(|| ChainError::Corrupt("chain work overflow".into()))?,
            invalid: false,
            last_of_algo,
            merged: block.pow_proof != PowProof::Native,
            last_merged: if seed_state.is_some() {
                Some(hash)
            } else {
                parent.last_merged
            },
            proof_digest: block.pow_proof.digest(),
            seed: *draw_seed(&block.header, &work).as_hash(),
        };
        let mut ops = vec![
            WriteOp::Put(Column::Blocks, hash.0.to_vec(), block.to_bytes()),
            WriteOp::Put(Column::Index, hash.0.to_vec(), entry.to_bytes()),
        ];
        // Kept apart so headers can be served with their proofs without
        // reading whole blocks; a native proof is just its tag.
        if entry.merged {
            ops.push(WriteOp::Put(
                Column::Proofs,
                hash.0.to_vec(),
                block.pow_proof.to_bytes(),
            ));
        }
        if let Some(state) = &seed_state {
            ops.push(WriteOp::Put(
                Column::Seeds,
                hash.0.to_vec(),
                state.to_bytes(),
            ));
        }
        self.store.write(ops)?;
        self.index.insert(hash, entry);

        let Some(plan) = self.choose(hash)? else {
            return Ok(Accepted::SideChain);
        };
        let (connected, disconnected) = self.commit(plan)?;
        Ok(Accepted::NewTip {
            connected,
            disconnected,
        })
    }

    /// Works out everything making `new_tip` the tip would do, writing
    /// nothing: the old chain stays active until [`Self::commit`], so a
    /// branch can be evaluated (`finality.md` §9) and dropped.
    fn plan(&self, new_tip: Hash256) -> Result<Planned, ChainError> {
        let missing = || ChainError::Corrupt("indexed block has no data".into());

        // Walk back from the new tip to where it joins the active chain.
        let mut rest = Vec::new();
        let mut cursor = new_tip;
        let fork_height = loop {
            let entry = self.index.get(&cursor).ok_or_else(missing)?;
            if self.hash_at(entry.height) == Some(cursor) {
                break entry.height;
            }
            rest.push(cursor);
            cursor = entry.header.prev_hash;
        };
        rest.reverse();
        if let Some(bad) = rest.iter().position(|h| self.index[h].invalid) {
            return Ok(Planned::Invalid {
                blocks: rest[bad..].to_vec(),
                error: ChainError::InvalidParent,
            });
        }
        let underflow = || ChainError::Corrupt("supply totals underflow".into());
        // Undo records and snapshots made while planning are not in the
        // store; later blocks of the branch may need them (`staged`).
        // `connected` and `disconnected` end up describing what happened to
        // each block's *transactions*: a block whose body is cancelled by
        // its child's votes is listed as disconnected, and one whose body
        // is restored is listed as connected. That is what the mempool needs.
        let mut branch = Vec::new();
        let mut ops = Vec::new();
        let mut overlay = Overlay::new();
        let mut deleg = DelegOverlay::default();
        let mut staged = Staged::default();
        let mut totals = self.totals;
        let mut connected = Vec::new();
        let mut disconnected = Vec::new();
        for (offset, hash) in self.active[fork_height as usize + 1..]
            .iter()
            .enumerate()
            .rev()
        {
            let height = fork_height + 1 + offset as u64;
            let block = self.block(hash)?.ok_or_else(missing)?;
            let undo = self.undo_of(hash, &staged)?;
            disconnect_block(&block, &undo.spent, &mut OverlayView(&mut overlay));
            // Its burns of coins its body didn't create come back (those it
            // did went with the body).
            for (outpoint, entry, own) in &undo.burned {
                if !own {
                    overlay.insert(*outpoint, Some(*entry));
                }
            }
            // Delegation state: the burns', the body's, then the votes'.
            deleg.apply(&undo.deleg_burns, false);
            deleg.apply(&undo.deleg_body, false);
            deleg.apply(&undo.deleg_votes, false);
            totals = totals
                .apply(undo.minted, undo.reserved, undo.reserve_drawn, false)
                .ok_or_else(underflow)?;
            if undo.voided_parent {
                // This block had cancelled its parent's transactions. With
                // it gone, they stand again: put them back.
                let parent_hash = block.header.prev_hash;
                let parent = self.block(&parent_hash)?.ok_or_else(missing)?;
                let parent_undo = self.undo_of(&parent_hash, &staged)?;
                let parent_minted = parent_undo.minted;
                self.apply_body(&parent, height - 1, &mut overlay, &parent_undo.payouts)
                    .map_err(|e| {
                        ChainError::Corrupt(format!("restoring a cancelled block: {e}"))
                    })?;
                // Its burns of its own outputs come back with them.
                for (outpoint, _, own) in &parent_undo.burned {
                    if *own {
                        overlay.insert(*outpoint, None);
                    }
                }
                deleg.apply(&parent_undo.deleg_body, true);
                deleg.apply(&parent_undo.deleg_burns, true);
                totals = Totals {
                    minted: totals
                        .minted
                        .checked_add(parent_minted)
                        .ok_or_else(underflow)?,
                    reserved: totals
                        .reserved
                        .checked_sub(parent_minted)
                        .ok_or_else(underflow)?,
                };
                connected.push(parent);
            }
            ops.push(WriteOp::Delete(Column::Undo, hash.0.to_vec()));
            // Recomputed if this block is ever connected again.
            ops.push(WriteOp::Delete(Column::Meta, state_key(hash)));
            self.delete_served(hash, &staged, &mut ops)?;
            disconnected.push(block);
        }

        for (i, hash) in rest.iter().enumerate() {
            self.planned.set(self.planned.get() + 1);
            let block = self.block(hash)?.ok_or_else(missing)?;
            let height = fork_height + 1 + branch.len() as u64;
            let Connected {
                outcome,
                voided_parent,
                snapshot,
                stake_root,
                stake_set,
                payouts,
                deleg_votes,
                deleg_body,
                ffg,
                burned,
                deleg_burns,
            } = match self.connect_one(&block, height, &mut overlay, &mut deleg, &staged, totals) {
                Ok(connected) => connected,
                Err(ChainError::Invalid(e)) => {
                    // Nothing has been written: the old chain stays active.
                    return Ok(Planned::Invalid {
                        blocks: rest[i..].to_vec(),
                        error: ChainError::Invalid(e),
                    });
                }
                Err(e) => return Err(e),
            };
            let voided = voided_parent.is_some();
            if let Some((parent, parent_minted)) = voided_parent {
                // The parent's reward is not issued after all. It joins the
                // Staking Reserve, so total issuance stays on schedule.
                totals = Totals {
                    minted: totals
                        .minted
                        .checked_sub(parent_minted)
                        .ok_or_else(underflow)?,
                    reserved: totals
                        .reserved
                        .checked_add(parent_minted)
                        .ok_or_else(underflow)?,
                };
                disconnected.push(parent);
            }
            // Each epoch's first block keeps its finality state, so any
            // block's replays from at most one epoch (`crate::finality`).
            let l = self.params.ffg.checkpoint_interval;
            if height.is_multiple_of(l) {
                ops.push(WriteOp::Put(Column::Meta, state_key(hash), ffg.to_bytes()));
                // Older ones are thinned to one per FFG_STATE_STRIDE epochs:
                // a replay is then at most that many epochs of blocks, and
                // the store grows 1/FFG_STATE_STRIDE as fast. Only below
                // the fork, where the old chain's hashes are this branch's.
                let old = height.saturating_sub(FFG_STATE_STRIDE * l);
                if old > 0 && old <= fork_height && !(old / l).is_multiple_of(FFG_STATE_STRIDE) {
                    if let Some(old_hash) = self.hash_at(old) {
                        ops.push(WriteOp::Delete(Column::Meta, state_key(&old_hash)));
                    }
                }
            }
            staged.ffg.insert(*hash, ffg);
            if let Some(snapshot) = snapshot {
                ops.push(WriteOp::Put(
                    Column::Meta,
                    snapshot_key(hash),
                    snapshot.to_bytes(),
                ));
                staged.snapshots.insert(*hash, snapshot);
            }
            if let Some(root) = stake_root {
                ops.push(WriteOp::Put(
                    Column::Meta,
                    stake_root_key(hash),
                    root.to_bytes(),
                ));
                staged.stake_roots.insert(*hash, root);
            }
            // What light clients are served, built now so serving is a
            // lookup (header-v4 §5).
            let reply = VotesReply {
                votes: block.votes.clone(),
                tail: block.tail_proof(),
                parent_cancelled: voided,
            };
            ops.push(WriteOp::Put(
                Column::Serve,
                votes_key(hash),
                reply.to_bytes(),
            ));
            if let Some(set) = stake_set {
                self.store_period_pages(&block, height, set, &mut staged, &mut ops)?;
            }
            totals = totals
                .apply(
                    outcome.minted,
                    outcome.reserved,
                    outcome.reserve_drawn,
                    true,
                )
                .ok_or_else(|| ChainError::Corrupt("supply totals overflow".into()))?;
            // Cannot happen under the emission schedule; checked anyway
            // because the hard cap is the one rule that must never break.
            let supply = totals.minted.checked_add(totals.reserved);
            if supply.is_none_or(|s| s > MAX_SUPPLY) {
                return Ok(Planned::Invalid {
                    blocks: rest[i..].to_vec(),
                    error: ChainError::Invalid(BlockError::SupplyCapExceeded),
                });
            }
            let undo = Undo {
                spent: outcome.spent,
                minted: outcome.minted,
                reserved: outcome.reserved,
                reserve_drawn: outcome.reserve_drawn,
                payouts,
                voided_parent: voided,
                deleg_votes,
                deleg_body,
                burned,
                deleg_burns,
            };
            ops.push(WriteOp::Put(Column::Undo, hash.0.to_vec(), undo.to_bytes()));
            staged.undos.insert(*hash, undo);
            connected.push(block);
            branch.push(*hash);
        }
        Ok(Planned::Ready(Box::new(Plan {
            tip: new_tip,
            branch,
            fork_height,
            ops,
            overlay,
            deleg,
            staged,
            totals,
            connected,
            disconnected,
        })))
    }

    /// Writes a [`Plan`]: its branch becomes the active chain.
    fn commit(&mut self, plan: Box<Plan>) -> Result<(Vec<Block>, Vec<Block>), ChainError> {
        let Plan {
            tip,
            branch,
            fork_height,
            mut ops,
            overlay,
            deleg,
            staged,
            totals,
            connected,
            disconnected,
            ..
        } = *plan;
        // Each coin the plan changes moves the running totals by what it
        // held before (read from the store, not yet written) and after.
        // They are display figures, never consensus: if they ever fail to
        // add up (they drifted somehow), they are worked out again by a scan
        // after the write rather than holding the chain up (review M3).
        let mut fund_totals = Some(self.fund_totals);
        for (outpoint, entry) in overlay {
            if let Some(bytes) = self.store.get(Column::Utxo, &outpoint.to_bytes())? {
                let old = UtxoEntry::from_bytes(&bytes)?;
                fund_totals =
                    fund_totals.and_then(|t| t.sub(FundTotals::of(self.params, outpoint, &old)));
            }
            if let Some(new) = &entry {
                fund_totals =
                    fund_totals.and_then(|t| t.add(FundTotals::of(self.params, outpoint, new)));
            }
            // The stake index changes in the same write as the coin set.
            ops.push(
                match entry.as_ref().and_then(|e| Stake::from_utxo(outpoint, e)) {
                    Some(stake) => {
                        WriteOp::Put(Column::Stakes, outpoint.to_bytes(), stake.to_bytes())
                    }
                    None => WriteOp::Delete(Column::Stakes, outpoint.to_bytes()),
                },
            );
            ops.push(match entry {
                Some(e) => WriteOp::Put(Column::Utxo, outpoint.to_bytes(), e.to_bytes()),
                None => WriteOp::Delete(Column::Utxo, outpoint.to_bytes()),
            });
        }
        deleg.into_ops(&mut ops);
        ops.push(WriteOp::Put(Column::Meta, KEY_TIP.to_vec(), tip.0.to_vec()));
        ops.push(WriteOp::Put(
            Column::Meta,
            KEY_TOTALS.to_vec(),
            totals.to_bytes(),
        ));
        if let Some(fund_totals) = &fund_totals {
            ops.push(WriteOp::Put(
                Column::Meta,
                KEY_FUND_TOTALS.to_vec(),
                fund_totals_value(&tip, fund_totals),
            ));
        }
        let finalized = staged
            .ffg
            .get(&tip)
            .map_or(0, |after| after.state.finalized.epoch);
        let own_final = self.own_final.max(finalized);
        if own_final > self.own_final {
            ops.push(WriteOp::Put(
                Column::Meta,
                KEY_OWN_FINAL.to_vec(),
                own_final.to_bytes(),
            ));
        }
        self.store.write(ops)?;
        let fund_totals = match fund_totals {
            Some(t) => t,
            None => {
                let scanned = FundTotals::scan(self.store.as_ref(), self.params)?;
                self.store.write(vec![WriteOp::Put(
                    Column::Meta,
                    KEY_FUND_TOTALS.to_vec(),
                    fund_totals_value(&tip, &scanned),
                )])?;
                scanned
            }
        };
        self.own_final = own_final;
        {
            let mut cache = self.ffg_cache.borrow_mut();
            for (hash, state) in &staged.ffg {
                cache.put_state(*hash, state.clone());
            }
        }

        self.active.truncate(fork_height as usize + 1);
        self.active.extend(branch);
        self.totals = totals;
        self.fund_totals = fund_totals;
        Ok((connected, disconnected))
    }

    /// Stores a voter period's light-client pages at its first block
    /// (header-v4 §5): the stake transactions of the window before it, and
    /// the stakes behind its root. Then drops the stake sets of the period
    /// that has just left `light_max_reorg`, unless the assumed checkpoint
    /// needs it. Pruned sets are never rebuilt: after a reorganisation
    /// deeper than that, or onto a lower but heavier tip, a recent root's
    /// set may be missing here, and the client asks another peer (§5).
    fn store_period_pages(
        &self,
        block: &Block,
        height: u64,
        set: StakeSet,
        staged: &mut Staged,
        ops: &mut Vec<WriteOp>,
    ) -> Result<(), ChainError> {
        let hash = block.id();
        let vp = self.params.voter_period;
        // The window's blocks, lowest first, cancelled ones included.
        let mut window = Vec::new();
        let mut cursor = block.header.prev_hash;
        for _ in 0..vp.min(height) {
            window.push(cursor);
            cursor = self.header_of(&cursor)?.prev_hash;
        }
        window.reverse();
        let mut entries = Vec::new();
        for (offset, window_hash) in window.iter().enumerate() {
            let window_block = self
                .block(window_hash)?
                .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
            for (index, tx) in window_block.txs.iter().enumerate() {
                if !is_stake_tx(tx) {
                    continue;
                }
                let (branch, _) = window_block
                    .tx_branch(index)
                    .ok_or_else(|| ChainError::Corrupt("transaction index out of range".into()))?;
                entries.push(StakeDiffEntry {
                    height: height - window.len() as u64 + offset as u64,
                    tx: tx.clone(),
                    // At most MAX_BLOCK_TXS, far inside u32.
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    branch,
                });
            }
        }
        let diff = diff_pages(entries, set.root.ffg);
        let set = set_pages(
            set.drawn,
            set.rest,
            &set.registry,
            &set.root,
            &set.ffg,
            set.lists,
        );
        for (page, content) in diff.iter().enumerate() {
            ops.push(WriteOp::Put(
                Column::Serve,
                diff_key(&hash, page as u32),
                content.to_bytes(),
            ));
        }
        for (page, content) in set.iter().enumerate() {
            ops.push(WriteOp::Put(
                Column::Serve,
                set_key(&hash, page as u32),
                content.to_bytes(),
            ));
        }
        // At most a few pages each: a block is 1 MB, a page 1 MB.
        let counts = PageCounts {
            diff: u32::try_from(diff.len()).unwrap_or(u32::MAX),
            set: u32::try_from(set.len()).unwrap_or(u32::MAX),
        };
        ops.push(WriteOp::Put(
            Column::Serve,
            counts_key(&hash),
            counts.to_bytes(),
        ));
        staged.page_counts.insert(hash, counts);

        // Headers within light_max_reorg of this tip carry roots fixed at
        // or after `keep`; the period before it has just left.
        let keep = voter_period_start(
            height.saturating_sub(self.params.light_max_reorg()),
            self.params,
        );
        if keep < 2 * vp {
            return Ok(());
        }
        let old = keep - vp;
        if self.checkpoint_heights().contains(&old) {
            return Ok(());
        }
        let mut old_hash = hash;
        for _ in old..height {
            old_hash = self.header_of(&old_hash)?.prev_hash;
        }
        let mut counts = self.page_counts(&old_hash, staged)?;
        for page in 0..counts.set {
            ops.push(WriteOp::Delete(Column::Serve, set_key(&old_hash, page)));
        }
        counts.set = 0;
        ops.push(WriteOp::Put(
            Column::Serve,
            counts_key(&old_hash),
            counts.to_bytes(),
        ));
        staged.page_counts.insert(old_hash, counts);
        Ok(())
    }

    /// Removes a disconnected block's served data.
    fn delete_served(
        &self,
        hash: &Hash256,
        staged: &Staged,
        ops: &mut Vec<WriteOp>,
    ) -> Result<(), ChainError> {
        ops.push(WriteOp::Delete(Column::Serve, votes_key(hash)));
        let counts = self.page_counts(hash, staged)?;
        for page in 0..counts.diff {
            ops.push(WriteOp::Delete(Column::Serve, diff_key(hash, page)));
        }
        for page in 0..counts.set {
            ops.push(WriteOp::Delete(Column::Serve, set_key(hash, page)));
        }
        ops.push(WriteOp::Delete(Column::Serve, counts_key(hash)));
        Ok(())
    }

    /// How many pages a period's first block stored; none for any other.
    fn page_counts(&self, hash: &Hash256, staged: &Staged) -> Result<PageCounts, ChainError> {
        if let Some(counts) = staged.page_counts.get(hash) {
            return Ok(*counts);
        }
        match self.store.get(Column::Serve, &counts_key(hash))? {
            Some(bytes) => Ok(PageCounts::from_bytes(&bytes)?),
            None => Ok(PageCounts::default()),
        }
    }

    fn header_of(&self, hash: &Hash256) -> Result<BlockHeader, ChainError> {
        Ok(self
            .index
            .get(hash)
            .ok_or_else(|| ChainError::Corrupt("block index has a gap".into()))?
            .header)
    }

    /// The heights whose stake sets the assumed checkpoint needs kept: its
    /// period's first block, and the one before (header-v4 §4.1).
    fn checkpoint_heights(&self) -> Vec<u64> {
        match self.params.assumed_checkpoint {
            Some(c) => vec![c.height, c.height.saturating_sub(self.params.voter_period)],
            None => Vec::new(),
        }
    }

    /// How many `StakeDiff` and `StakeSet` pages are stored for a block,
    /// on any branch: none unless it opened a voter period, and no sets
    /// once they are pruned.
    pub fn served_page_counts(&self, block: &Hash256) -> Result<PageCounts, ChainError> {
        self.page_counts(block, &Staged::default())
    }

    /// A stored `StakeSet` page by the period's first block, on any branch
    /// and whatever its age: what is actually in the store.
    pub fn stored_stake_set_page(
        &self,
        period_start: &Hash256,
        page: u32,
    ) -> Result<Option<SetPage>, ChainError> {
        match self
            .store
            .get(Column::Serve, &set_key(period_start, page))?
        {
            Some(bytes) => Ok(Some(SetPage::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// The `Votes` reply for a block on the active chain (header-v4 §5).
    pub fn votes_reply(&self, hash: &Hash256) -> Result<Option<VotesReply>, ChainError> {
        if !self.is_active(hash) {
            return Ok(None);
        }
        match self.store.get(Column::Serve, &votes_key(hash))? {
            Some(bytes) => Ok(Some(VotesReply::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// A `StakeDiff` page for a voter period's first block on the active
    /// chain.
    pub fn stake_diff_page(
        &self,
        period_start: &Hash256,
        page: u32,
    ) -> Result<Option<DiffPage>, ChainError> {
        if !self.is_active(period_start) {
            return Ok(None);
        }
        match self
            .store
            .get(Column::Serve, &diff_key(period_start, page))?
        {
            Some(bytes) => Ok(Some(DiffPage::from_bytes(&bytes)?)),
            None => Ok(None),
        }
    }

    /// A `StakeSet` page for `root`, if it is the root of a recent period
    /// on the active chain (within `light_max_reorg` of the tip) or one the
    /// assumed checkpoint needs. The empty root has one empty page.
    pub fn stake_set_page(&self, root: &Hash256, page: u32) -> Result<Option<SetPage>, ChainError> {
        if *root == StakeRoot::empty().hash() {
            return Ok((page == 0).then(|| {
                let (registry, ffg) = (MemoryDeleg::default(), FfgState::genesis());
                let lists = SetLists::of(&registry, &ffg);
                let mut pages = set_pages(
                    Vec::new(),
                    Vec::new(),
                    &registry,
                    &StakeRoot::empty(),
                    &ffg,
                    lists,
                );
                pages.remove(0)
            }));
        }
        let vp = self.params.voter_period;
        let tip = self.height();
        let newest = voter_period_start(tip, self.params);
        let oldest = voter_period_start(
            tip.saturating_sub(self.params.light_max_reorg()),
            self.params,
        );
        let mut heights: Vec<u64> = (oldest..=newest).step_by(vp as usize).collect();
        // The checkpoint's sets only on the chain through its block.
        if let Some(c) = self.params.assumed_checkpoint {
            if self.hash_at(c.height) == Some(c.hash) {
                heights.extend(self.checkpoint_heights());
            }
        }
        for height in heights {
            let Some(hash) = self.hash_at(height) else {
                continue;
            };
            let Some(bytes) = self.store.get(Column::Meta, &stake_root_key(&hash))? else {
                continue;
            };
            if StakeRoot::from_bytes(&bytes)?.hash() != *root {
                continue;
            }
            if let Some(bytes) = self.store.get(Column::Serve, &set_key(&hash, page))? {
                return Ok(Some(SetPage::from_bytes(&bytes)?));
            }
        }
        Ok(None)
    }

    /// The index of the set behind `root` (ADR 0082), where
    /// [`Chain::stake_set_page`] would serve its pages.
    pub fn stake_set_index(&self, root: &Hash256) -> Result<Option<SetIndex>, ChainError> {
        Ok(self.stake_set_page(root, 0)?.and_then(|page| page.index))
    }

    fn undo_of(&self, hash: &Hash256, staged: &Staged) -> Result<Undo, ChainError> {
        if let Some(undo) = staged.undos.get(hash) {
            return Ok(undo.clone());
        }
        let bytes = self
            .store
            .get(Column::Undo, &hash.0)?
            .ok_or_else(|| ChainError::Corrupt("active block has no undo record".into()))?;
        Ok(Undo::from_bytes(&bytes)?)
    }

    /// The voting snapshot that governs votes on `block` (at `height`): the
    /// one fixed at the first block of the voter period **before** its own
    /// (header-v4 §2), so every block of a period knows its voters a whole
    /// period ahead. Periods that can't have voters read as empty, and so do
    /// the first two, whose snapshot would be fixed at or before genesis.
    fn snapshot_for(
        &self,
        block: &Hash256,
        height: u64,
        staged: &Staged,
    ) -> Result<Arc<Snapshot>, ChainError> {
        self.snapshot_fixed(
            block,
            height,
            snapshot_fixed_at(height, self.params),
            staged,
        )
    }

    /// The snapshot fixed at height `first` on the branch through `block`
    /// (at `height`, at or above `first`); empty when `first` is `None`.
    fn snapshot_fixed(
        &self,
        block: &Hash256,
        height: u64,
        first: Option<u64>,
        staged: &Staged,
    ) -> Result<Arc<Snapshot>, ChainError> {
        let Some(first) = first else {
            return Ok(Arc::new(Snapshot::default()));
        };
        // Walk back to the first block of the period before (less than two
        // periods).
        let mut cursor = *block;
        let mut at = height;
        while at > first {
            cursor = self
                .index
                .get(&cursor)
                .ok_or_else(|| ChainError::Corrupt("block index has a gap".into()))?
                .header
                .prev_hash;
            at -= 1;
        }
        if let Some(snapshot) = staged.snapshots.get(&cursor) {
            return Ok(Arc::clone(snapshot));
        }
        // The same snapshot serves a whole epoch of blocks, votes and
        // templates: decode it once.
        if let Some(snapshot) = self.snapshot_cache.borrow().get(&cursor) {
            return Ok(Arc::clone(snapshot));
        }
        let bytes = self
            .store
            .get(Column::Meta, &snapshot_key(&cursor))?
            .ok_or_else(|| ChainError::Corrupt("voter period has no snapshot".into()))?;
        let snapshot = Arc::new(Snapshot::from_bytes(&bytes)?);
        let mut cache = self.snapshot_cache.borrow_mut();
        // Enough for the current, next and previous periods on competing
        // branches.
        if cache.len() >= 12 {
            cache.clear();
        }
        cache.insert(cursor, Arc::clone(&snapshot));
        Ok(snapshot)
    }

    /// Every stake that exists in store + overlay. Reads the stake index
    /// (bounded by the number of stakes, each of which locks at least the
    /// minimum stake) rather than every coin: scanning all coins here would
    /// let cheap dust outputs make every epoch boundary arbitrarily slow.
    fn stakes_with(&self, overlay: &Overlay) -> Result<Vec<Stake>, ChainError> {
        let mut stakes: BTreeMap<OutPoint, Stake> = self
            .stakes()?
            .into_iter()
            .map(|stake| (stake.outpoint, stake))
            .collect();
        for (outpoint, entry) in overlay {
            match entry.as_ref().and_then(|e| Stake::from_utxo(*outpoint, e)) {
                Some(stake) => stakes.insert(*outpoint, stake),
                None => stakes.remove(outpoint),
            };
        }
        Ok(stakes.into_values().collect())
    }
    /// Whether a block with snapshot `voters` is subject to voting: its
    /// voter period had enough eligible stakes (before absence, ADR 0054).
    fn in_force(&self, voters: &Snapshot) -> bool {
        voters.voting_active()
    }

    /// The stakes left out of the snapshot `carrier` fixes (for the period
    /// after the one it opens), whose eligible stakes are `eligible`: those
    /// that were on committees in the period just ended and never had a vote
    /// carried, within ADR 0054's limits. Judged only when voting was active
    /// in the period just ended and is active in the target period.
    /// `carrier`'s parent is the last block of the period just ended.
    fn absent_after_period(
        &self,
        carrier: &Block,
        parent_hash: &Hash256,
        parent_height: u64,
        eligible: &Snapshot,
        staged: &Staged,
    ) -> Result<BTreeSet<OutPoint>, ChainError> {
        if !eligible.voting_active() {
            return Ok(BTreeSet::new());
        }
        let voters = self.snapshot_for(parent_hash, parent_height, staged)?;
        if !voters.voting_active() {
            return Ok(BTreeSet::new());
        }
        let period_first = voter_period_start(parent_height, self.params);
        let mut attendance = Attendance::default();
        // Walk the ended period from its last block down. Each block's votes
        // are in the block after it.
        let mut carried = carrier.votes.clone();
        let mut voted = *parent_hash;
        let mut height = parent_height;
        loop {
            // Voting is active for the whole period (checked above), so every
            // block in it was voted on, and a child carrying fewer than the
            // required votes waited out the timeout (Attendance relies on it).
            attendance.record(&voters, &self.seed_of(&voted)?, &carried);
            if height == period_first {
                break;
            }
            let block = self
                .block(&voted)?
                .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
            carried = block.votes;
            voted = block.header.prev_hash;
            height -= 1;
        }
        Ok(attendance.left_out(eligible, self.params))
    }

    /// Runs full consensus validation of one block against store + overlay,
    /// and records its effects in the overlay. In order:
    /// 1. the block's votes decide its parent's fate (and may cancel the
    ///    parent's transactions);
    /// 2. if the block opens a voter period, the voting snapshot is taken;
    /// 3. the block's own transactions are applied, its coinbase paying the
    ///    voters it carried.
    ///
    /// `before` is the supply totals before this block.
    fn connect_one(
        &self,
        block: &Block,
        height: u64,
        overlay: &mut Overlay,
        deleg: &mut DelegOverlay,
        staged: &Staged,
        before: Totals,
    ) -> Result<Connected, ChainError> {
        let VotingEffects {
            voters,
            in_force,
            reserve,
            voided_parent,
            snapshot,
            stake_root,
            stake_set,
            deleg_votes,
            ffg,
            missed_finality,
            cancel_burned,
        } = self.voting_effects(block, height, overlay, deleg, staged, before)?;

        // The header commits to the stake root fixed at its period's first
        // block (spec §4.3, §4.10): this block's own, if it opens the period.
        let expected = match stake_root {
            Some(root) => root,
            None => self.stored_stake_root(&block.header.prev_hash, height - 1, staged)?,
        };
        if block.header.stake_root != expected.hash() && !self.forged(&block.header.stake_root) {
            return Err(BlockError::BadStakeRoot.into());
        }

        let payouts = if in_force {
            StakingPayouts::compute(
                &voters,
                &self.seed_of(&block.header.prev_hash)?,
                &block.votes,
                subsidy_parts(height, self.params).staking,
                reserve,
                self.params,
                &|stake| missed_finality.contains(stake),
            )
        } else {
            StakingPayouts::none()
        };
        // Records are checked against every stake at their point in the
        // block, so take the stakes before its transactions run.
        let has_records = block.txs.iter().any(is_record_tx);
        let stakes_before = if has_records {
            Some(self.stakes_with(overlay)?)
        } else {
            None
        };
        let outcome = self.apply_body(block, height, overlay, &payouts)?;
        let deleg_body = self.body_delegation(block, height, stakes_before, deleg, staged)?;
        // Burns (`finality.md` §4 step 6, §8): after the transactions, so
        // they cover outputs the block itself created; with any restored
        // stake a cancellation of the parent burned.
        let mut burned = cancel_burned;
        let early: BTreeSet<OutPoint> = burned.iter().map(|(o, _, _)| *o).collect();
        for burn in ffg.burns.iter().filter(|b| !early.contains(&b.outpoint)) {
            let entry = match overlay.get(&burn.outpoint) {
                Some(pending) => *pending,
                None => self.utxo(&burn.outpoint)?,
            }
            .ok_or_else(|| ChainError::Corrupt("a burned coin isn't in the coin set".into()))?;
            overlay.insert(burn.outpoint, None);
            burned.push((burn.outpoint, entry, burn.own));
        }
        let mut view = ChainDeleg::new(&*self.store, deleg);
        for burn in ffg.burns.iter().filter(|b| !early.contains(&b.outpoint)) {
            stake_spent(&mut view, &burn.outpoint);
        }
        let deleg_burns = view.finish()?;
        Ok(Connected {
            outcome,
            voided_parent,
            snapshot,
            stake_root,
            stake_set,
            payouts,
            deleg_votes,
            deleg_body,
            ffg,
            burned,
            deleg_burns,
        })
    }

    /// The delegation side of a block's transactions (spec §2.2), in block
    /// order, once they have been applied: each stake they spend ends its
    /// delegation, and each record is checked and applied against the
    /// stakes as they stand after its own transaction. `stakes_before` is
    /// every stake before the block's transactions, taken only when the
    /// block carries records.
    fn body_delegation(
        &self,
        block: &Block,
        height: u64,
        stakes_before: Option<Vec<Stake>>,
        deleg: &mut DelegOverlay,
        staged: &Staged,
    ) -> Result<DelegChanges, ChainError> {
        let mut stakes: Option<BTreeMap<OutPoint, Stake>> =
            stakes_before.map(|all| all.into_iter().map(|s| (s.outpoint, s)).collect());
        // The cap's base: the eligible total of the snapshot governing this
        // block's period.
        let eligible_total = if stakes.is_some() {
            self.snapshot_fixed(
                &block.header.prev_hash,
                height - 1,
                snapshot_fixed_at(height, self.params),
                staged,
            )?
            .eligible_total()
        } else {
            Amount::ZERO
        };
        let ctx = RecordContext {
            params: self.params,
            height,
            eligible_total,
        };
        let mut view = ChainDeleg::new(&*self.store, deleg);
        let mut weights = stakes.as_ref().map(|all| Weights::new(&view, all));
        for (index, tx) in block.txs.iter().enumerate().skip(1) {
            let txid = tx.txid();
            if tx.outputs.iter().any(|o| o.kind == OutputKind::Unbonding) {
                for input in &tx.inputs {
                    if let (Some(stakes), Some(weights)) = (stakes.as_mut(), weights.as_mut()) {
                        if let Some(stake) = stakes.remove(&input.prevout) {
                            weights.spent(&view, &stake);
                        }
                    }
                    stake_spent(&mut view, &input.prevout);
                }
            }
            let (Some(stakes), Some(weights)) = (stakes.as_mut(), weights.as_mut()) else {
                continue;
            };
            for (vout, output) in tx.outputs.iter().enumerate() {
                let outpoint = OutPoint {
                    txid,
                    // At most 2,000 outputs (spec §3.2).
                    vout: vout as u32,
                };
                let entry = UtxoEntry {
                    output: *output,
                    height,
                    coinbase: false,
                };
                if let Some(stake) = Stake::from_utxo(outpoint, &entry) {
                    weights.created(&stake);
                    stakes.insert(outpoint, stake);
                }
            }
            let invalid = |source| BlockError::Tx {
                index,
                txid,
                source,
            };
            let records = tx_records(tx).map_err(|e| invalid(TxError::Record(e)))?;
            if let (false, Some(anchor)) = (records.is_empty(), tx.inputs.first()) {
                if let Err(e) =
                    apply_records(&mut view, &records, &anchor.prevout, stakes, weights, &ctx)
                {
                    // A record judged on a failed read proves nothing about
                    // the block (review M1): report the read, not the block.
                    if let Some(read) = view.take_error() {
                        return Err(read.into());
                    }
                    return Err(invalid(TxError::Record(e)).into());
                }
            }
        }
        Ok(view.finish()?)
    }

    /// Everything a block's votes decide before its own transactions run:
    /// the verdict on its parent (and the parent's cancellation, applied to
    /// `overlay`), and, at a voter period's first block, the snapshot and
    /// stake root it fixes. Shared by connecting a block and by the miner's
    /// template, so both compute the stake root the same way.
    fn voting_effects(
        &self,
        block: &Block,
        height: u64,
        overlay: &mut Overlay,
        deleg: &mut DelegOverlay,
        staged: &Staged,
        before: Totals,
    ) -> Result<VotingEffects, ChainError> {
        let parent_hash = block.header.prev_hash;
        let parent = *self
            .index
            .get(&parent_hash)
            .ok_or_else(|| ChainError::Corrupt("block index has a gap".into()))?;
        let voters = self.snapshot_for(&parent_hash, parent.height, staged)?;
        let in_force = self.in_force(&voters);
        let verdict = check_votes(
            &block.votes,
            &parent_hash,
            &parent.draw_seed(),
            parent.header.time,
            block.header.time,
            &voters,
            in_force,
            self.params,
        )?;
        let mut reserve = before.reserved;
        let mut minted = before.minted;
        let mut voided_parent = None;
        let mut restored = BTreeSet::new();
        if verdict == Verdict::Rejected {
            // The cancellation takes effect before this block's own
            // transactions, so a block that cancels could otherwise carry a
            // payment conflicting with one it has just undone.
            if block.txs.len() != 1 {
                return Err(BlockError::CancellingBlockHasTransactions.into());
            }
            let parent_block = self
                .block(&parent_hash)?
                .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
            let parent_undo = self.undo_of(&parent_hash, staged)?;
            disconnect_block(&parent_block, &parent_undo.spent, &mut OverlayView(overlay));
            restored = parent_undo.spent.iter().map(|(o, _)| *o).collect();
            // Its records never took effect; its burns of older coins stand
            // (`finality.md` §8), and the delegations they ended stay ended.
            deleg.apply(&parent_undo.deleg_body, false);
            deleg.apply(&parent_undo.deleg_burns, true);
            // Everything the parent issued returns to the reserve.
            reserve = reserve
                .checked_add(parent_undo.minted)
                .ok_or_else(|| ChainError::Corrupt("staking reserve overflow".into()))?;
            minted = minted
                .checked_sub(parent_undo.minted)
                .ok_or_else(|| ChainError::Corrupt("supply totals underflow".into()))?;
            voided_parent = Some((parent_block, parent_undo.minted));
        }

        // Finality (`finality.md` §4): the parent's state, its body undone
        // if these votes cancel it, the epoch transition, the snapshot point
        // the stake root commits, then the block's attestations and body.
        let parent_ffg = self.ffg_after(&parent_hash, staged)?;
        // A burned stake stays in its snapshot, but its votes are invalid
        // from the block after the burn (§8): every stake of a banned key
        // was burned.
        if !parent_ffg.state.banned.is_empty()
            && block.votes.iter().any(|v| {
                voters
                    .stake(&v.stake)
                    .is_some_and(|s| parent_ffg.state.banned.contains(&s.ffg_key))
            })
        {
            return Err(BlockError::BadFinalityData("a vote by a burned stake").into());
        }
        let (ffg, ffg_snapshot, missed_finality) = self.ffg_step(
            &parent_ffg,
            block,
            height,
            verdict == Verdict::Rejected,
            true,
            true,
        )?;

        // A block opening a voter period fixes the snapshot of the period
        // after it (header-v4 §2): stakes eligible at that period's start,
        // from the UTXO set as it stands after this block's votes on its
        // parent and before its own transactions. None is taken for a period
        // that can't have voters (epoch 0, or before the network's voting
        // start, ADR 0036, keyed to the target period); such periods read as
        // empty.
        //
        // Every period's first block also fixes the stake root (spec §4.10,
        // header-v4 §3): the drawn set (the voters, or every eligible stake
        // where voting isn't active) and the rest of the unspent stakes.
        //
        // Delegation (spec §3): the parent's committee seats, then, at an
        // epoch's first block, the boundary steps; the snapshot and root
        // read what they leave.
        // A cancellation's burns of restored stakes (§8 step 2) take effect
        // here, at §4 step 1, so the snapshot and root below never count
        // them (review M1); their delegations end with them.
        let mut view = ChainDeleg::new(&*self.store, deleg);
        let mut cancel_burned = Vec::new();
        for burn in ffg.burns.iter().filter(|b| restored.contains(&b.outpoint)) {
            let entry = overlay
                .get(&burn.outpoint)
                .copied()
                .flatten()
                .ok_or_else(|| {
                    ChainError::Corrupt("a restored stake isn't in the coin set".into())
                })?;
            overlay.insert(burn.outpoint, None);
            stake_spent(&mut view, &burn.outpoint);
            cancel_burned.push((burn.outpoint, entry, burn.own));
        }
        if in_force {
            record_seats(&mut view, &voters, &parent.draw_seed(), &block.votes);
        }
        let target = height + self.params.voter_period;
        let (snapshot, stake_root, stake_set) = if height.is_multiple_of(self.params.voter_period) {
            let all = self.stakes_with(overlay)?;
            if height.is_multiple_of(self.params.epoch_length) {
                let map: BTreeMap<OutPoint, Stake> = all.iter().map(|s| (s.outpoint, *s)).collect();
                epoch_boundary(&mut view, &map, height, minted, self.params).map_err(|e| {
                    ChainError::Corrupt(format!("delegation state at an epoch boundary: {e}"))
                })?;
            }
            let all: Vec<Stake> = all.into_iter().map(|s| with_voter(&view, s)).collect();
            let eligible = Snapshot::at_period_start(all.clone(), target, self.params);
            let active = eligible.voting_active();
            let snapshot = if snapshot_fixed_at(target, self.params) == Some(height) {
                let absent = self.absent_after_period(
                    block,
                    &parent_hash,
                    parent.height,
                    &eligible,
                    staged,
                )?;
                Some(Arc::new(eligible.clone().without(&absent)))
            } else {
                None
            };
            let drawn = snapshot.as_deref().unwrap_or(&eligible).stakes();
            let in_drawn: BTreeSet<OutPoint> = drawn.iter().map(|s| s.outpoint).collect();
            let rest: Vec<Stake> = all
                .into_iter()
                .filter(|s| !in_drawn.contains(&s.outpoint))
                .collect();
            let registry_state = MemoryDeleg {
                nodes: view.all_nodes().into_iter().collect(),
                entries: view.all_entries().into_iter().collect(),
                tombs: view.all_tombs().into_iter().collect(),
                meta: view.meta(),
            };
            let ffg_snapshot =
                ffg_snapshot.ok_or_else(|| ChainError::Corrupt("no finality snapshot".into()))?;
            // The registry's and finality state's lists, hashed once: the
            // root and the served index both use them (ADR 0082, review L4).
            let lists = SetLists::of(&registry_state, &ffg_snapshot);
            let (registry, registry_count) = lists.registry.root();
            let ffg_commitment = FfgChunks::commitment(&ffg_snapshot.head(), &lists.ffg);
            let extras = RootExtras {
                minted: minted.units(),
                registry,
                registry_count,
                ffg: ffg_commitment,
            };
            let root = StakeRoot::compute(drawn, &rest, active, extras)
                .ok_or_else(|| ChainError::Corrupt("stake amounts overflow".into()))?;
            let mut drawn = drawn.to_vec();
            drawn.sort_unstable_by_key(|s| s.outpoint);
            let mut rest = rest;
            rest.sort_unstable_by_key(|s| s.outpoint);
            let set = StakeSet {
                root,
                drawn,
                rest,
                registry: registry_state,
                ffg: ffg_snapshot,
                lists,
            };
            (snapshot, Some(root), Some(set))
        } else {
            (None, None, None)
        };
        let deleg_votes = view.finish()?;
        Ok(VotingEffects {
            voters,
            in_force,
            reserve,
            voided_parent,
            snapshot,
            stake_root,
            stake_set,
            deleg_votes,
            ffg: Arc::new(ffg),
            missed_finality,
            cancel_burned,
        })
    }

    /// The finality state after `hash`, on its own branch: staged, cached,
    /// or replayed from the nearest stored epoch state (`crate::finality`).
    fn ffg_after(&self, hash: &Hash256, staged: &Staged) -> Result<Arc<FfgAfter>, ChainError> {
        let l = self.params.ffg.checkpoint_interval;
        let mut pending = Vec::new();
        let mut cursor = *hash;
        let base = loop {
            if let Some(state) = staged.ffg.get(&cursor) {
                break state.clone();
            }
            if let Some(state) = self.ffg_cache.borrow().state(&cursor) {
                break state;
            }
            let entry = self
                .index
                .get(&cursor)
                .ok_or_else(|| ChainError::Corrupt("block index has a gap".into()))?;
            if entry.height == 0 {
                break Arc::new(FfgAfter::genesis());
            }
            if entry.height.is_multiple_of(l) {
                if let Some(bytes) = self.store.get(Column::Meta, &state_key(&cursor))? {
                    break Arc::new(FfgAfter::from_bytes(&bytes)?);
                }
            }
            pending.push((cursor, entry.height));
            cursor = entry.header.prev_hash;
        };
        let mut state = base;
        for (hash, height) in pending.into_iter().rev() {
            let block = self
                .block(&hash)?
                .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
            let cancels = self.undo_of(&hash, staged)?.voided_parent;
            // Accepted already: its signatures needn't be checked again.
            let (next, _, _) = self.ffg_step(&state, &block, height, cancels, false, false)?;
            state = Arc::new(next);
            self.ffg_cache.borrow_mut().put_state(hash, state.clone());
        }
        Ok(state)
    }

    /// One block's finality steps (`finality.md` §4): from the state after
    /// its parent, the parent's body undone if `cancels_parent`, the epoch
    /// transition, then (after the snapshot point, whose state is returned
    /// for a voter period's first block when `snapshot`: its root commits it
    /// and its `StakeSet` pages carry it) its attestations, its body and its
    /// evidence (§8).
    fn ffg_step(
        &self,
        parent: &FfgAfter,
        block: &Block,
        height: u64,
        cancels_parent: bool,
        verify: bool,
        snapshot: bool,
    ) -> Result<(FfgAfter, Option<FfgState>, BTreeSet<OutPoint>), ChainError> {
        let params = self.params;
        let l = params.ffg.checkpoint_interval;
        let branch = BranchView {
            chain: self,
            tip: block.header.prev_hash,
            tip_height: height - 1,
        };
        let mut state = parent.state.clone();
        let mut burns = Vec::new();
        if cancels_parent {
            burns = state.cancel_body(params, height, parent.body.clone(), &parent.burns)?;
        }
        if height.is_multiple_of(l) {
            state.transition(params, height / l, &branch);
        }
        // The state at the snapshot point, which a period's stake root
        // commits (§14) and its `StakeSet` pages carry.
        // Cloned only where wanted (review L1): replays and estimates
        // don't keep it.
        let snapshot =
            (snapshot && height.is_multiple_of(params.voter_period)).then(|| state.clone());
        // The reward rule reads the same point (§7).
        let missed: BTreeSet<OutPoint> = block
            .votes
            .iter()
            .map(|v| v.stake)
            .filter(|stake| state.vote_unpaid(params, height, stake))
            .collect();
        if !block.attestations.is_empty() {
            let committees = self.committees_around(&state, height, &branch);
            let lookup = |e: u64, j: u32| {
                committees
                    .get(&e)
                    .and_then(|all| all.get(j as usize).cloned())
            };
            for attestation in &block.attestations {
                state.apply_attestation(params, height, attestation, &branch, &lookup, verify)?;
            }
        }
        let body = state.apply_body(params, height, &body_events(block))?;
        for evidence in &block.evidence {
            burns.extend(state.apply_evidence(params, height, evidence, &body, verify)?);
        }
        Ok((FfgAfter { state, body, burns }, snapshot, missed))
    }

    /// The committees of the two epochs a block at `height` may carry votes
    /// for (§4 rule 1), from `state` (after that block's transition) on the
    /// branch `branch` ends; cached by epoch and seed.
    fn committees_around(
        &self,
        state: &FfgState,
        height: u64,
        branch: &BranchView<'_>,
    ) -> BTreeMap<u64, Arc<Vec<Vec<u32>>>> {
        let params = self.params;
        let epoch = height / params.ffg.checkpoint_interval;
        let mut committees = BTreeMap::new();
        for e in [epoch.checked_sub(1), Some(epoch)].into_iter().flatten() {
            let Some(seed) = FfgState::seed(params, e, branch) else {
                continue;
            };
            let cached = self.ffg_cache.borrow().committees(e, &seed);
            let found = match cached {
                Some(found) => found,
                None => {
                    let computed = Arc::new(state.committees(params, e, &seed));
                    self.ffg_cache
                        .borrow_mut()
                        .put_committees(e, seed, computed.clone());
                    computed
                }
            };
            committees.insert(e, found);
        }
        committees
    }

    /// The finality state the next block on the tip checks attestations
    /// against (§4 step 4): the tip's, after the epoch transition if the
    /// next block opens an epoch. Cached per tip.
    fn next_ffg(&self) -> Result<Arc<FfgState>, ChainError> {
        let tip = self.tip_hash();
        if let Some((at, state)) = self.next_ffg.borrow().as_ref() {
            if *at == tip {
                return Ok(state.clone());
            }
        }
        let height = self.height() + 1;
        let mut state = self.ffg_after(&tip, &Staged::default())?.state.clone();
        if height.is_multiple_of(self.params.ffg.checkpoint_interval) {
            let branch = BranchView {
                chain: self,
                tip,
                tip_height: height - 1,
            };
            state.transition(
                self.params,
                height / self.params.ffg.checkpoint_interval,
                &branch,
            );
        }
        let state = Arc::new(state);
        *self.next_ffg.borrow_mut() = Some((tip, state.clone()));
        Ok(state)
    }

    /// Checks an attestation as the next block on the tip would (§4), the
    /// signature only if `verify` (the pool checks a relayed vote's outside
    /// the chain's lock), and returns its voters' keys, with whether each
    /// one's vote is already counted there (`finality.md` f6: what the
    /// attestation pool takes and what templates still need).
    pub fn check_next_attestation(
        &self,
        attestation: &Attestation,
        verify: bool,
    ) -> Result<Vec<(FfgKey, bool)>, ChainError> {
        let params = self.params;
        let tip = self.tip_hash();
        let height = self.height() + 1;
        let state = self.next_ffg()?;
        let branch = BranchView {
            chain: self,
            tip,
            tip_height: height - 1,
        };
        let committees = self.committees_around(&state, height, &branch);
        let lookup = |e: u64, j: u32| {
            committees
                .get(&e)
                .and_then(|all| all.get(j as usize).cloned())
        };
        let members =
            state.check_attestation(params, height, attestation, &branch, &lookup, verify)?;
        let bit = FfgState::vote_flag(params, height, attestation.data.target_epoch);
        Ok(members
            .iter()
            .filter_map(|&i| state.validators.get(i as usize))
            .map(|v| (v.key, v.flags & bit != 0))
            .collect())
    }

    /// The vote finality key `key` should sign now (`finality.md` §4, the
    /// honest voter's rule), if any: its validator sits on a committee of
    /// the tip's epoch whose slot the tip has reached. With the committee,
    /// the key's position in it and the committee's size.
    pub fn finality_duty(&self, key: &FfgKey) -> Result<Option<FinalityDuty>, ChainError> {
        let params = self.params;
        let l = params.ffg.checkpoint_interval;
        let tip = self.tip_hash();
        let height = self.height();
        let after = self.ffg_after(&tip, &Staged::default())?;
        let state = &after.state;
        let Some(index) = state.index_of(key) else {
            return Ok(None);
        };
        let epoch = height / l;
        let branch = BranchView {
            chain: self,
            tip,
            tip_height: height,
        };
        // The tip's epoch's committees, as a block in it reads them.
        let committees = self.committees_around(state, height, &branch);
        let Some(all) = committees.get(&epoch) else {
            return Ok(None);
        };
        for (j, members) in all.iter().enumerate() {
            let Some(position) = members.iter().position(|&m| m == index) else {
                continue;
            };
            let committee = j as u32;
            if height < FfgState::slot_height(params, epoch, committee) {
                return Ok(None);
            }
            let Some(data) = honest_vote(params, state, epoch, committee, &branch) else {
                return Ok(None);
            };
            return Ok(Some(FinalityDuty {
                committee,
                position,
                size: members.len(),
                data,
            }));
        }
        Ok(None)
    }

    /// The finality keys whose votes block `hash` carries, with what each
    /// voted (`finality.md` f6: a wallet watching for its own key signing
    /// elsewhere). Signatures aren't checked again: the block was accepted.
    pub fn attesters(&self, hash: &Hash256) -> Result<Vec<(FfgKey, VoteData)>, ChainError> {
        Ok(self
            .indexed_votes(hash)?
            .into_iter()
            .flat_map(|vote| {
                let data = vote.data;
                vote.keys.into_iter().map(move |key| (key, data))
            })
            .collect())
    }

    /// Each attestation block `hash` carries, by key: its signers' keys in
    /// ascending order, its vote and its aggregate signature, as evidence
    /// names a vote (`finality.md` §8). Any branch's block: read on its own
    /// branch. Signatures aren't checked again: the block was accepted.
    pub fn indexed_votes(
        &self,
        hash: &Hash256,
    ) -> Result<Vec<keystead_consensus::ffg::IndexedVote>, ChainError> {
        self.indexed_votes_with(hash, &Staged::default())
    }

    /// The votes a recent block on a side branch carries, read on its own
    /// branch's estimated state (f8 review H1: a side block has no undo
    /// record, and its attestations were never checked). Each aggregate is
    /// kept only if its signature verifies over the keys the branch's
    /// committee names, so it is a real statement by those keys; what that
    /// branch's registry holds is otherwise unchecked, which is why
    /// evidence is checked again in full on this chain before a block
    /// carries it. Empty when the branch can't be estimated, or the block
    /// may cancel its parent.
    pub fn side_votes(
        &self,
        hash: &Hash256,
    ) -> Result<Vec<keystead_consensus::ffg::IndexedVote>, ChainError> {
        let params = self.params;
        let gap = || ChainError::Corrupt("block index has a gap".into());
        let entry = *self.index.get(hash).ok_or_else(gap)?;
        let block = self
            .block(hash)?
            .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
        if block.attestations.is_empty()
            || entry.height == 0
            || block.votes.iter().filter(|v| !v.approve).count()
                >= keystead_consensus::vote::REJECTS_TO_CANCEL
        {
            return Ok(Vec::new());
        }
        let Some(parent) = self.estimate_ffg(block.header.prev_hash)? else {
            return Ok(Vec::new());
        };
        let height = entry.height;
        let mut state = parent.state.clone();
        let branch = BranchView {
            chain: self,
            tip: block.header.prev_hash,
            tip_height: height - 1,
        };
        if height.is_multiple_of(params.ffg.checkpoint_interval) {
            state.transition(params, height / params.ffg.checkpoint_interval, &branch);
        }
        let committees = self.committees_around(&state, height, &branch);
        let lookup = |e: u64, j: u32| {
            committees
                .get(&e)
                .and_then(|all| all.get(j as usize).cloned())
        };
        // Only keys possession-proven on this chain: a vote naming any
        // other couldn't be evidence here, and a side branch's own keys
        // could otherwise crowd real votes out of the store (f8 re-review
        // N3, N4).
        let proven = self
            .ffg_after(&self.tip_hash(), &Staged::default())?
            .state
            .proven
            .clone();
        let mut out = Vec::new();
        for attestation in &block.attestations {
            let Ok(members) =
                state.check_attestation(params, height, attestation, &branch, &lookup, false)
            else {
                continue;
            };
            let mut keys: Vec<FfgKey> = members
                .iter()
                .filter_map(|&i| state.validators.get(i as usize).map(|v| v.key))
                .collect();
            keys.sort_unstable();
            keys.dedup();
            if keys.len() != members.len()
                || keys.is_empty()
                || keys.len() > params.ffg.max_evidence_signers
                || !keys.iter().all(|k| proven.contains_key(k))
            {
                continue;
            }
            let root = params.ffg_root("vote", &attestation.data.to_bytes());
            if !keystead_consensus::bls::fast_aggregate_verify(&keys, &root, &attestation.sig) {
                continue;
            }
            out.push(keystead_consensus::ffg::IndexedVote {
                keys,
                data: attestation.data,
                sig: attestation.sig,
            });
        }
        Ok(out)
    }

    /// As [`Self::indexed_votes`], with a branch's staged states.
    fn indexed_votes_with(
        &self,
        hash: &Hash256,
        staged: &Staged,
    ) -> Result<Vec<keystead_consensus::ffg::IndexedVote>, ChainError> {
        let params = self.params;
        let gap = || ChainError::Corrupt("block index has a gap".into());
        let entry = *self.index.get(hash).ok_or_else(gap)?;
        let block = self
            .block(hash)?
            .ok_or_else(|| ChainError::Corrupt("indexed block has no data".into()))?;
        if block.attestations.is_empty() || entry.height == 0 {
            return Ok(Vec::new());
        }
        let height = entry.height;
        let parent = self.ffg_after(&block.header.prev_hash, staged)?;
        let cancels = self.undo_of(hash, staged)?.voided_parent;
        let mut state = parent.state.clone();
        if cancels {
            state.cancel_body(params, height, parent.body.clone(), &parent.burns)?;
        }
        let branch = BranchView {
            chain: self,
            tip: block.header.prev_hash,
            tip_height: height - 1,
        };
        if height.is_multiple_of(params.ffg.checkpoint_interval) {
            state.transition(params, height / params.ffg.checkpoint_interval, &branch);
        }
        let committees = self.committees_around(&state, height, &branch);
        let lookup = |e: u64, j: u32| {
            committees
                .get(&e)
                .and_then(|all| all.get(j as usize).cloned())
        };
        let mut out = Vec::new();
        for attestation in &block.attestations {
            let members =
                state.check_attestation(params, height, attestation, &branch, &lookup, false)?;
            let mut keys: Vec<FfgKey> = members
                .iter()
                .filter_map(|&i| state.validators.get(i as usize).map(|v| v.key))
                .collect();
            keys.sort_unstable();
            keys.dedup();
            // Committees hold distinct validators, one per key; if a key
            // ever repeated, the aggregate wouldn't match the list (f8
            // review L1): left out.
            if keys.len() != members.len() {
                continue;
            }
            out.push(keystead_consensus::ffg::IndexedVote {
                keys,
                data: attestation.data,
                sig: attestation.sig,
            });
        }
        Ok(out)
    }

    /// Whether the Unbonding output `outpoint` may be spent in the next
    /// block (`finality.md` §2, D2): its withdrawable epoch reached, or no
    /// longer tracked.
    pub fn unbonding_withdrawable_next(&self, outpoint: &OutPoint) -> Result<bool, ChainError> {
        let state = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        let next = self.height() + 1;
        Ok(state
            .state
            .unbonding_spendable(outpoint, next / self.params.ffg.checkpoint_interval))
    }

    /// The pieces of `evidence` the next block on the tip could carry, in
    /// order, each checked in full (keys, possession, signatures, something
    /// left to burn) after the ones before it, as that block would check
    /// them (`finality.md` §8), within the per-block limits. Its body is
    /// taken as empty. A body can't take away what a burn needs (it can
    /// spend a stake only into an Unbonding output, which burns too), but
    /// it is applied before the evidence, and a new stake in it makes its
    /// finality key possession-proven, which invalidates a piece carrying
    /// an inline proof for that key: the template leaves such transactions
    /// for a later block (`miner::build_template_carrying`).
    ///
    /// The block's signature budget (§11, `max_bls_per_block`) is shared:
    /// `used` is what the block spends on its other finality data (one
    /// check per attestation), and a piece is taken only while the total,
    /// counted as `ffg::check_data` counts it (two per piece, one per
    /// inline proof), stays within it. Pieces without inline proofs are
    /// tried first, then the rest, each in the order given.
    ///
    /// Returns the pieces taken and those refused (a piece not reached
    /// within the limits, or left out for want of budget, is neither: it
    /// stays pending). A cancelling block carries none (`miner`): this
    /// state doesn't undo the parent's body.
    ///
    /// `checked` says what the same check, signatures included, made of a
    /// piece on a copy of this tip's [`Self::next_evidence_state`], done
    /// outside the chain's lock: `Some(true)` passed, `Some(false)` refused,
    /// `None` not checked. The caller must give only answers for the
    /// current tip. The signature checks don't depend on the pieces before
    /// (evidence never changes which keys are possession-proven), and a
    /// piece refused on that state is refused after more burns too, so a
    /// passed piece is applied here without its signatures, a refused one
    /// isn't applied, and only an unchecked one is checked in full here.
    ///
    /// The answer depends only on the tip, `used` and `evidence` (not on
    /// `checked`, which only saves work), so the last one is kept and
    /// given again while those are the same.
    #[allow(clippy::type_complexity)]
    pub fn next_evidence(
        &self,
        evidence: &[keystead_consensus::ffg::Evidence],
        used: usize,
        checked: &dyn Fn(&keystead_consensus::ffg::Evidence) -> Option<bool>,
    ) -> Result<
        (
            Vec<keystead_consensus::ffg::Evidence>,
            Vec<keystead_consensus::ffg::Evidence>,
        ),
        ChainError,
    > {
        let tip = self.tip_hash();
        if let Some(pick) = self.evidence_pick.borrow().as_ref() {
            if pick.tip == tip && pick.used == used && pick.offered == evidence {
                return Ok((pick.taken.clone(), pick.refused.clone()));
            }
        }
        let (taken, refused) = self.pick_evidence(evidence, used, checked)?;
        *self.evidence_pick.borrow_mut() = Some(EvidencePick {
            tip,
            used,
            offered: evidence.to_vec(),
            taken: taken.clone(),
            refused: refused.clone(),
        });
        Ok((taken, refused))
    }

    /// How many pieces [`Self::next_evidence`] has checked with their
    /// signatures, under the chain's lock (cached answers and pieces
    /// checked beforehand not counted). For tests.
    #[doc(hidden)]
    pub fn evidence_checks(&self) -> u64 {
        self.evidence_checks.get()
    }

    /// [`Self::next_evidence`], worked out.
    #[allow(clippy::type_complexity)]
    fn pick_evidence(
        &self,
        evidence: &[keystead_consensus::ffg::Evidence],
        used: usize,
        checked: &dyn Fn(&keystead_consensus::ffg::Evidence) -> Option<bool>,
    ) -> Result<
        (
            Vec<keystead_consensus::ffg::Evidence>,
            Vec<keystead_consensus::ffg::Evidence>,
        ),
        ChainError,
    > {
        let params = self.params;
        let height = self.height() + 1;
        let base = self.next_ffg()?;
        let mut state: Option<FfgState> = None;
        let body = keystead_consensus::ffg_state::BodyUndo::default();
        let (mut taken, mut refused) = (Vec::new(), Vec::new());
        let mut spent = used;
        let ordered = evidence
            .iter()
            .filter(|p| p.pops.is_empty())
            .chain(evidence.iter().filter(|p| !p.pops.is_empty()));
        for piece in ordered {
            if taken.len() == params.ffg.max_evidence_per_block {
                break;
            }
            if keystead_consensus::ffg::check_data(&[], std::slice::from_ref(piece), 0, params)
                .is_err()
            {
                refused.push(piece.clone());
                continue;
            }
            // Within what the block has left (saturating: anything that
            // large is over the budget anyway).
            let with = spent.saturating_add(2).saturating_add(piece.pops.len());
            if with > params.ffg.max_bls_per_block {
                continue;
            }
            // Cheap first (f8 review M2): a piece whose shared keys are all
            // burned already burns nothing, and needs no state copied.
            let now = state.as_ref().unwrap_or(&base);
            let shared = piece
                .first
                .keys
                .iter()
                .filter(|k| piece.second.keys.binary_search(k).is_ok());
            if shared.clone().all(|k| now.banned.contains(k)) {
                refused.push(piece.clone());
                continue;
            }
            let verify = match checked(piece) {
                Some(true) => false,
                Some(false) => {
                    refused.push(piece.clone());
                    continue;
                }
                None => {
                    self.evidence_checks
                        .set(self.evidence_checks.get().saturating_add(1));
                    true
                }
            };
            let mut trial = now.clone();
            if trial
                .apply_evidence(params, height, piece, &body, verify)
                .is_ok()
            {
                state = Some(trial);
                spent = with;
                taken.push(piece.clone());
            } else {
                refused.push(piece.clone());
            }
        }
        Ok((taken, refused))
    }

    /// Whether evidence naming `key` in the next block on the tip would
    /// burn something (ADR 0080, review H2, M1): not banned, and holding
    /// coins. A key with coins is possession-proven, since its stake's
    /// deposit signature proved it. One set per tip, so a stream of relayed
    /// votes or evidence costs a lookup each.
    pub fn burnable(&self, key: &FfgKey) -> Result<bool, ChainError> {
        let tip = self.tip_hash();
        if let Some((at, keys)) = self.burnable.borrow().as_ref() {
            if *at == tip {
                return Ok(keys.contains(key));
            }
        }
        let keys = Arc::new(
            self.next_ffg()?
                .burnable_keys(self.params, self.height() + 1),
        );
        let found = keys.contains(key);
        *self.burnable.borrow_mut() = Some((tip, keys));
        Ok(found)
    }

    /// The keys the next block on the tip could burn once finality is on:
    /// those with something to burn, unbanned (`FfgState::staked_keys`).
    /// The evidence gatherer keeps pieces burning one of them before
    /// others (ADR 0109): a piece whose keys are burned, or not on this
    /// chain, is worth nothing here.
    pub fn staked_keys(&self) -> Result<Arc<BTreeSet<FfgKey>>, ChainError> {
        let tip = self.tip_hash();
        if let Some((at, keys)) = self.staked.borrow().as_ref() {
            if *at == tip {
                return Ok(keys.clone());
            }
        }
        let keys = Arc::new(self.next_ffg()?.staked_keys(self.params, self.height() + 1));
        *self.staked.borrow_mut() = Some((tip, keys.clone()));
        Ok(keys)
    }

    /// The lowest target epoch evidence in the next block on the tip may
    /// name (ADR 0109, `FfgState::evidence_floor`): `None` while finality
    /// has never switched on, when no evidence is valid. Node policy keeps
    /// and relays only votes and evidence at or above it.
    pub fn evidence_floor(&self) -> Result<Option<u64>, ChainError> {
        Ok(self.next_ffg()?.evidence_floor())
    }

    /// The state evidence in the next block on the tip is checked against,
    /// and that block's height: so relayed evidence can be checked outside
    /// the chain's lock (ADR 0080, review H2).
    pub fn next_evidence_state(&self) -> Result<(Arc<FfgState>, u64), ChainError> {
        Ok((self.next_ffg()?, self.height() + 1))
    }

    /// Whether evidence on the active chain burned the finality key `key`
    /// (`finality.md` §8): a stake with it can't be created.
    pub fn finality_key_burned(&self, key: &[u8; 48]) -> Result<bool, ChainError> {
        let state = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        Ok(state.state.banned.contains(key))
    }

    /// The epoch of the tip's realised justified checkpoint: the source an
    /// honest vote uses now (§4).
    pub fn justified_epoch(&self) -> Result<u64, ChainError> {
        let after = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        Ok(after.state.current_justified.epoch)
    }

    /// The finality keys burned by evidence as of `hash`, on its own
    /// branch: only that set copied, not the whole finality state (the
    /// vote pool's per-tip check, `Node::tip_voters`).
    pub fn banned_keys_at(&self, hash: &Hash256) -> Result<BTreeSet<FfgKey>, ChainError> {
        Ok(self
            .ffg_after(hash, &Staged::default())?
            .state
            .banned
            .iter()
            .copied()
            .collect())
    }

    /// The finality state after `hash`, on its own branch.
    pub fn finality_state_at(&self, hash: &Hash256) -> Result<FfgState, ChainError> {
        Ok(self.ffg_after(hash, &Staged::default())?.state.clone())
    }

    /// The weak-subjectivity period at the tip, in blocks (`finality.md`
    /// §9 rule 2), read without copying the state.
    pub fn weak_subjectivity_blocks(&self) -> Result<u64, ChainError> {
        let after = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        Ok(after
            .state
            .weak_subjectivity_blocks(self.params, self.height()))
    }

    /// What `getfinalityinfo` shows, read without copying the state: on,
    /// the justified and finalized epochs, and the signing weights of the
    /// previous and current epoch ([`FfgState::signing_weights`]).
    pub fn finality_signing(&self) -> Result<FinalitySigning, ChainError> {
        Ok(self.finality_signing_with(false)?.0)
    }

    /// [`Self::finality_signing`], and with `by_key` its weights key by key
    /// ([`FfgState::signing_by_key`]) for `getfinalityinfo true`, from one
    /// reading of the state, so the keys add up to the totals.
    pub fn finality_signing_with(
        &self,
        by_key: bool,
    ) -> Result<(FinalitySigning, Option<Vec<KeySigning>>), ChainError> {
        let after = self.ffg_after(&self.tip_hash(), &Staged::default())?;
        let s = &after.state;
        let height = self.height();
        let info = FinalitySigning {
            on: s.on,
            justified_epoch: s.current_justified.epoch,
            finalized_epoch: s.finalized.epoch,
            weights: s.signing_weights(self.params, height),
        };
        Ok((info, by_key.then(|| s.signing_by_key(self.params, height))))
    }

    /// The finality state at the tip.
    pub fn finality_state(&self) -> Result<FfgState, ChainError> {
        Ok(self
            .ffg_after(&self.tip_hash(), &Staged::default())?
            .state
            .clone())
    }

    /// The stake root fixed at the first block of `height`'s voter period,
    /// where `block` is a block at `height` on the branch in question (the
    /// root may be staged, not yet stored). Genesis's period has the empty
    /// root.
    fn stored_stake_root(
        &self,
        block: &Hash256,
        height: u64,
        staged: &Staged,
    ) -> Result<StakeRoot, ChainError> {
        let first = voter_period_start(height, self.params);
        if first == 0 {
            return Ok(StakeRoot::empty());
        }
        let mut cursor = *block;
        let mut at = height;
        while at > first {
            cursor = self
                .index
                .get(&cursor)
                .ok_or_else(|| ChainError::Corrupt("block index has a gap".into()))?
                .header
                .prev_hash;
            at -= 1;
        }
        if let Some(root) = staged.stake_roots.get(&cursor) {
            return Ok(*root);
        }
        let bytes = self
            .store
            .get(Column::Meta, &stake_root_key(&cursor))?
            .ok_or_else(|| ChainError::Corrupt("voter period has no stake root".into()))?;
        Ok(StakeRoot::from_bytes(&bytes)?)
    }

    /// The stake root a new block on the tip must carry (spec §4.10):
    /// `block` is the template, with its votes chosen, and `height` its
    /// height. At a period's first block this depends on the votes it
    /// carries (they decide the parent's cancellation and who is absent),
    /// so it is computed exactly as connecting the block would.
    pub fn template_stake_root(&self, block: &Block, height: u64) -> Result<Hash256, ChainError> {
        #[cfg(feature = "forging")]
        if let Some(root) = self.forged_root {
            return Ok(root);
        }
        let root = if height.is_multiple_of(self.params.voter_period) {
            let mut overlay = Overlay::default();
            let mut deleg = DelegOverlay::default();
            let staged = Staged::default();
            self.voting_effects(
                block,
                height,
                &mut overlay,
                &mut deleg,
                &staged,
                self.totals(),
            )?
            .stake_root
            .ok_or_else(|| ChainError::Corrupt("a period's first block has no root".into()))?
        } else {
            self.stored_stake_root(&block.header.prev_hash, height - 1, &Staged::default())?
        };
        Ok(root.hash())
    }

    /// Applies a block's transactions to the overlay. `payouts` are the
    /// staking rewards its coinbase must pay.
    fn apply_body(
        &self,
        block: &Block,
        height: u64,
        overlay: &mut Overlay,
        payouts: &StakingPayouts,
    ) -> Result<ConnectOutcome, ChainError> {
        // Load the coins this block spends so consensus runs on plain memory.
        let mut view = MemoryUtxos::default();
        for input in block.txs.iter().flat_map(|tx| &tx.inputs) {
            let entry = match overlay.get(&input.prevout) {
                Some(pending) => *pending,
                None => self.utxo(&input.prevout)?,
            };
            if let Some(entry) = entry {
                view.add(input.prevout, entry);
            }
        }
        let outcome = connect_block(block, height, &mut view, self.params, payouts)?;
        for (outpoint, _) in &outcome.spent {
            overlay.insert(*outpoint, None);
        }
        // Every preloaded coin was spent, so what remains is what was created.
        for (outpoint, entry) in view.0 {
            overlay.insert(outpoint, Some(entry));
        }
        Ok(outcome)
    }

    /// Which of `txs`, in block order in a block on the tip, carry records
    /// (`docs/spec/delegation.md` §2) that would fail there: node policy for
    /// the mempool and the miner, so a template never holds one. With
    /// `votes` (the block's own, stamped `time`), the block's votes phase
    /// runs first, as connecting it would (seats, and an epoch boundary's
    /// steps, which can remove a node a record names); without, records
    /// are checked against the tip's state. A transaction whose records
    /// fail changes nothing; the others are applied in turn, with the
    /// stakes their own transactions spend and create.
    pub fn failing_records(
        &self,
        votes: Option<(&[Vote], u64)>,
        txs: &[keystead_consensus::Tx],
    ) -> Result<BTreeSet<Hash256>, ChainError> {
        let mut failing = BTreeSet::new();
        if txs.iter().all(|tx| !is_record_tx(tx)) {
            return Ok(failing);
        }
        let height = self.height() + 1;
        let tip = self.tip_hash();
        let mut overlay = Overlay::default();
        let mut deleg = DelegOverlay::default();
        if let Some((votes, time)) = votes {
            let probe = Block {
                pow_proof: PowProof::Native,
                header: BlockHeader {
                    prev_hash: tip,
                    time,
                    ..self
                        .entry(&tip)
                        .ok_or_else(|| ChainError::Corrupt("the tip isn't indexed".into()))?
                        .header
                },
                txs: Vec::new(),
                votes: votes.to_vec(),
                extensions: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            };
            // Votes that don't hold make the template fail anyway; judge
            // the records against the tip's state then.
            if self
                .voting_effects(
                    &probe,
                    height,
                    &mut overlay,
                    &mut deleg,
                    &Staged::default(),
                    self.totals(),
                )
                .is_err()
            {
                overlay = Overlay::default();
                deleg = DelegOverlay::default();
            }
        }
        let mut stakes: BTreeMap<OutPoint, Stake> = self
            .stakes_with(&overlay)?
            .into_iter()
            .map(|s| (s.outpoint, s))
            .collect();
        let eligible_total = self
            .snapshot_fixed(
                &tip,
                height - 1,
                snapshot_fixed_at(height, self.params),
                &Staged::default(),
            )?
            .eligible_total();
        let ctx = RecordContext {
            params: self.params,
            height,
            eligible_total,
        };
        let mut weights = {
            let view = ChainDeleg::new(&*self.store, &mut deleg);
            let weights = Weights::new(&view, &stakes);
            view.finish()?;
            weights
        };
        for tx in txs {
            let txid = tx.txid();
            // A transaction spending what a dropped one made goes too.
            if tx.inputs.iter().any(|i| failing.contains(&i.prevout.txid)) {
                failing.insert(txid);
                continue;
            }
            let records = match tx_records(tx) {
                Ok(records) => records,
                Err(_) => {
                    failing.insert(txid);
                    continue;
                }
            };
            // The whole transaction as a trial, so one whose records fail
            // leaves nothing behind (review M2), undone from journals rather
            // than copies (review N1).
            weights.begin();
            let mut removed = Vec::new();
            let mut added = Vec::new();
            let mut view = ChainDeleg::new(&*self.store, &mut deleg);
            if tx.outputs.iter().any(|o| o.kind == OutputKind::Unbonding) {
                for input in &tx.inputs {
                    if let Some(stake) = stakes.remove(&input.prevout) {
                        weights.spent(&view, &stake);
                        removed.push(stake);
                    }
                    stake_spent(&mut view, &input.prevout);
                }
            }
            for (vout, output) in tx.outputs.iter().enumerate() {
                let outpoint = OutPoint {
                    txid,
                    vout: vout as u32,
                };
                let entry = UtxoEntry {
                    output: *output,
                    height,
                    coinbase: false,
                };
                if let Some(stake) = Stake::from_utxo(outpoint, &entry) {
                    weights.created(&stake);
                    stakes.insert(outpoint, stake);
                    added.push(outpoint);
                }
            }
            let applied = match (records.is_empty(), tx.inputs.first()) {
                (true, _) => Ok(()),
                (false, Some(anchor)) => apply_records(
                    &mut view,
                    &records,
                    &anchor.prevout,
                    &stakes,
                    &mut weights,
                    &ctx,
                ),
                (false, None) => Err(keystead_consensus::delegation::RecordError::Malformed),
            };
            if applied.is_ok() {
                view.finish()?;
                weights.commit();
            } else {
                view.rollback()?;
                weights.rollback();
                for outpoint in added {
                    stakes.remove(&outpoint);
                }
                for stake in removed {
                    stakes.insert(stake.outpoint, stake);
                }
                failing.insert(txid);
            }
        }
        Ok(failing)
    }

    /// Whether `tx`'s records pass the checks that need no stake set
    /// ([`precheck_records`]) on the tip: what a relay checks first, so a
    /// record failing them costs a few lookups (review N2).
    pub fn precheck_records(&self, tx: &keystead_consensus::Tx) -> Result<bool, ChainError> {
        let (Ok(records), Some(anchor)) = (tx_records(tx), tx.inputs.first()) else {
            return Ok(!is_record_tx(tx));
        };
        let ctx = RecordContext {
            params: self.params,
            height: self.height() + 1,
            eligible_total: Amount::ZERO,
        };
        let vote_key_of = |stake: &OutPoint| {
            self.utxo(stake)
                .ok()
                .flatten()
                .and_then(|entry| Stake::from_utxo(*stake, &entry))
                .map(|s| s.vote_key)
        };
        let mut overlay = DelegOverlay::default();
        let view = ChainDeleg::new(&*self.store, &mut overlay);
        let passed = precheck_records(&view, &records, &anchor.prevout, vote_key_of, &ctx).is_ok();
        view.finish()?;
        Ok(passed)
    }

    /// The delegation state at the tip (`docs/spec/delegation.md` §3): the
    /// registry, every stake's delegation, the tombstones and the epoch's
    /// figures.
    pub fn delegation_state(&self) -> Result<MemoryDeleg, ChainError> {
        let mut overlay = DelegOverlay::default();
        let view = ChainDeleg::new(&*self.store, &mut overlay);
        let state = MemoryDeleg {
            nodes: view.all_nodes().into_iter().collect(),
            entries: view.all_entries().into_iter().collect(),
            tombs: view.all_tombs().into_iter().collect(),
            meta: view.meta(),
        };
        view.finish()?;
        Ok(state)
    }

    /// The new coins an active-chain block's own coinbase issued (its PoW
    /// share and the staking rewards it paid), whether or not its child
    /// cancelled it: what a release puts in its assumed checkpoint
    /// (`docs/spec/delegation.md` §5).
    pub fn block_issued(&self, block: &Hash256) -> Result<Amount, ChainError> {
        Ok(self.undo_of(block, &Staged::default())?.minted)
    }

    /// Whether a stored, connected block is subject to voting.
    pub fn voting_in_force(&self, block: &Hash256) -> Result<bool, ChainError> {
        let height = self
            .entry(block)
            .ok_or_else(|| ChainError::Corrupt("unknown block".into()))?
            .height;
        let voters = self.snapshot_for(block, height, &Staged::default())?;
        Ok(self.in_force(&voters))
    }

    /// The staking rewards the next block must pay if it carries `votes`
    /// (already chosen and ordered) on the current tip. `cancels` says
    /// whether those votes cancel the tip, which returns the tip's
    /// issuance to the reserve first.
    pub fn next_payouts(
        &self,
        votes: &[Vote],
        cancels: bool,
    ) -> Result<StakingPayouts, ChainError> {
        let tip = self.tip_hash();
        if !self.voting_in_force(&tip)? {
            return Ok(StakingPayouts::none());
        }
        let mut reserve = self.totals.reserved;
        if cancels {
            let returned = self.undo_of(&tip, &Staged::default())?.minted;
            reserve = reserve
                .checked_add(returned)
                .ok_or_else(|| ChainError::Corrupt("staking reserve overflow".into()))?;
        }
        // The next block's snapshot point: the tip's state and the
        // transition (a cancellation of the tip changes no validator's
        // flags, which is all `vote_unpaid` reads besides stakes the
        // snapshot fixed long before).
        let state = self.next_ffg()?;
        let height = self.height() + 1;
        Ok(StakingPayouts::compute(
            &*self.voters_for(&tip)?,
            &self.seed_of(&tip)?,
            votes,
            subsidy_parts(height, self.params).staking,
            reserve,
            self.params,
            &|stake| state.vote_unpaid(self.params, height, stake),
        ))
    }

    /// The yearly staking yield the next block would pay, in hundredths of
    /// a percent of the amount staked, and the amount staked that sets it
    /// (the current voter period's). Zero when voting is not in force
    /// (nothing is paid then).
    pub fn staking_rate(&self) -> Result<(u64, Amount), ChainError> {
        let tip = self.tip_hash();
        let staked = self.voters_for(&tip)?.total();
        if !self.voting_in_force(&tip)? {
            return Ok((0, staked));
        }
        let pool = staking_pool(
            subsidy_parts(self.height() + 1, self.params).staking,
            staked,
            self.totals.reserved,
            self.params,
        );
        Ok((apr_basis_points(pool, staked, self.params), staked))
    }
    /// The voting snapshot governing votes on an already-stored block.
    pub fn voters_for(&self, block: &Hash256) -> Result<Arc<Snapshot>, ChainError> {
        let height = self
            .entry(block)
            .ok_or_else(|| ChainError::Corrupt("unknown block".into()))?
            .height;
        self.snapshot_for(block, height, &Staged::default())
    }

    /// True if `block` is on the active chain and its votes cancelled its
    /// parent: the verdict recorded when the block was connected, read from
    /// its undo record rather than worked out again. `None` for a block
    /// not on the active chain. Cheap enough to answer untrusted peers with
    /// (ADR 0034); [`Chain::body_voided`] re-runs the judgement instead.
    pub fn cancelled_parent(&self, block: &Hash256) -> Result<Option<bool>, ChainError> {
        if !self.is_active(block) {
            return Ok(None);
        }
        Ok(Some(self.undo_of(block, &Staged::default())?.voided_parent))
    }

    /// True if `block` is on the active chain and the next block's votes
    /// cancelled its transactions.
    pub fn body_voided(&self, block: &Hash256) -> Result<bool, ChainError> {
        let Some(entry) = self.entry(block) else {
            return Ok(false);
        };
        if !self.is_active(block) {
            return Ok(false);
        }
        let Some(child_hash) = self.hash_at(entry.height + 1) else {
            return Ok(false);
        };
        let Some(child) = self.block(&child_hash)? else {
            return Ok(false);
        };
        // The same judgement consensus made when the child was connected.
        let voters = self.snapshot_for(block, entry.height, &Staged::default())?;
        let in_force = self.in_force(&voters);
        let verdict = check_votes(
            &child.votes,
            block,
            &entry.draw_seed(),
            entry.header.time,
            child.header.time,
            &voters,
            in_force,
            self.params,
        )?;
        Ok(verdict == Verdict::Rejected)
    }
    fn mark_invalid(&mut self, hashes: &[Hash256]) -> Result<(), ChainError> {
        let mut ops = Vec::new();
        for hash in hashes {
            if let Some(entry) = self.index.get_mut(hash) {
                entry.invalid = true;
                ops.push(WriteOp::Put(
                    Column::Index,
                    hash.0.to_vec(),
                    entry.to_bytes(),
                ));
            }
        }
        self.store.write(ops)?;
        Ok(())
    }
}

impl ChainError {
    /// True when the block's proof of work itself failed (ADR 0072): work
    /// short of its target, a wrong KawPow mix, a bad AuxPoW or Monero
    /// proof, a merged block's nonzero nonce, or a proof kind its algorithm
    /// can't use. The peer that sent it is banned. Cheaper refusals and a
    /// local engine failure aren't this.
    pub fn is_proof_failure(&self) -> bool {
        matches!(
            self,
            ChainError::Invalid(
                BlockError::InsufficientWork
                    | BlockError::BadMix
                    | BlockError::BadAuxPow(_)
                    | BlockError::BadMoneroProof(_)
                    | BlockError::MergedNonce
                    | BlockError::ProofNotAllowed(_)
            )
        )
    }

    /// True when the block itself broke a rule (as opposed to a local
    /// storage problem or a block we simply cannot place yet).
    pub fn is_invalid_block(&self) -> bool {
        match self {
            // Not a fault: the block may be valid once our clock catches up,
            // and an honest peer with a slightly faster clock relays it.
            ChainError::Invalid(BlockError::TimeTooNew) => false,
            // Not a fault either: this node couldn't build a RandomX cache or
            // a KawPow context (memory). A cache miss never refuses a block
            // (multi-algo §8.2); it's retried, and the peer isn't blamed.
            ChainError::Invalid(BlockError::PowEngine(_)) => false,
            ChainError::Invalid(_) | ChainError::InvalidParent | ChainError::KnownInvalid => true,
            _ => false,
        }
    }
}

#[cfg(test)]
#[path = "chain_next_evidence_tests.rs"]
mod next_evidence_tests;
