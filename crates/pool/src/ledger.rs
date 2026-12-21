//! What the pool owes (merged-mining-pool.md §3.2, ADR 0099): blocks it found, waiting to
//! mature; miners' balances once they have; the funds' 1% fee (the official
//! pool) or the operator's fee (an independent pool, payout plan §4); and
//! the **unsigned** payout plan built from them.
//!
//! - The ledger file records which pool it is ([`PoolMode`]) when it is
//!   made, and refuses to be read as the other ([`Ledger::from_json_as`]):
//!   a pool never switches mode mid-ledger. Files from before the mode was
//!   recorded are the official pool's.
//!
//! - A found block's split is fixed when it is found (its PPLNS window then),
//!   but credited only once its coinbase has matured on the chain, and only
//!   if the chain still has it at that height. One the chain no longer has
//!   is orphaned and its credits are never made.
//! - Nothing here holds or uses a key. A payout plan is a list of outputs
//!   for the operator to build, sign and send elsewhere (the signing is the
//!   owner's to decide: `docs/plans/pool-payouts.md`). [`Ledger::reserve`]
//!   takes what a plan pays out of the balances under the plan's number, so
//!   a second plan can't pay it again; [`Ledger::paid`] records that number
//!   once the payment is in a block (once only), and [`Ledger::release`]
//!   gives a plan that was never sent back to the balances.
//! - Holding miners' balances until payout is custody
//!   (`docs/design/merged-mining-pool.md` §3.2, ADR 0099): regtest and testnet only
//!   until trigger 2's review.

use std::collections::BTreeMap;

use keystead_common::fixed::mul_div_ceil_u128;
use keystead_common::{Hash256, COIN};
use keystead_consensus::LockHash;
use serde::{Deserialize, Serialize};

pub use crate::fee::PoolMode;
use crate::fee::Split;

/// Where a found block stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockState {
    /// In the chain, coinbase not yet mature.
    Pending,
    /// Matured and credited.
    Credited,
    /// The chain no longer has it: its credits were never made.
    Orphaned,
}

/// A block the pool found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundBlock {
    pub hash: Hash256,
    pub height: u64,
    pub algo: u8,
    /// What the block paid the pool, in base units.
    pub reward: u64,
    pub dev: u64,
    pub lp: u64,
    /// An independent pool's operator fee (0 for the official pool).
    pub operator: u64,
    /// Each miner's part, by payout lock.
    pub miners: BTreeMap<LockHash, u64>,
    pub state: BlockState,
    /// When the pool found it, in Unix seconds (the stats' last block);
    /// `None` for blocks recorded before this was kept.
    pub found_at: Option<u64>,
}

/// What the chain says, for settling blocks.
pub trait ChainView {
    /// The best block's height.
    fn height(&self) -> Result<u64, String>;
    /// The hash of the block at `height` on the best chain, if any.
    fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String>;
    /// Whether the stakers cancelled the block's transactions (3 of 5
    /// committee votes rejecting it; ADR 0008): its coinbase, the pool's
    /// reward included, never happened, though the block stays in the chain.
    fn voided(&self, hash: &Hash256) -> Result<bool, String>;
}

/// What the chain said of one pending block, read before the ledger is
/// locked (review of the pool, M8).
pub struct Answer {
    hash: Hash256,
    mature: bool,
    /// In the best chain at its height, and its coinbase not cancelled.
    stands: bool,
}

/// One output of a payout plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoutOutput {
    pub to: LockHash,
    pub amount: u64,
}

/// What should be paid now: miners at or over the threshold, and the
/// funds' fees (the official pool) or the operator's (an independent one).
/// Unsigned; nothing is paid by making one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayoutPlan {
    /// The plan's number: [`Ledger::paid`] and [`Ledger::release`] name it.
    pub id: u64,
    pub miners: Vec<PayoutOutput>,
    /// The funds' outputs: amount 0 (not paid) in an independent pool's plan.
    pub dev_fund: PayoutOutput,
    pub lp_fund: PayoutOutput,
    /// An independent pool's fee, to the operator's fee address; `None` in
    /// the official pool's plans.
    pub operator: Option<PayoutOutput>,
    pub total: u64,
}

/// Where a plan's fee outputs go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Funds {
    /// The official pool: the consensus dev-fund and LP locks.
    Official { dev: LockHash, lp: LockHash },
    /// An independent pool: the operator's fee address.
    Independent { operator: LockHash },
}

impl Funds {
    /// The official pool's: the network's consensus fund locks.
    pub fn official(params: &keystead_consensus::Params) -> Funds {
        Funds::Official {
            dev: params.dev_fund_lock,
            lp: params.lp_lock,
        }
    }

    pub fn mode(&self) -> PoolMode {
        match self {
            Funds::Official { .. } => PoolMode::Official,
            Funds::Independent { .. } => PoolMode::Independent,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LedgerError {
    #[error("the pool already recorded block {0}")]
    Duplicate(Hash256),
    #[error("payout plan {0} was already paid")]
    AlreadyPaid(u64),
    #[error("there is no payout plan {0} waiting to be paid")]
    NoSuchPlan(u64),
    #[error("nothing is owed at or over the threshold")]
    NothingToPay,
    #[error("a miner's output can't cover its part of the fee")]
    FeeTooLarge,
    #[error(
        "payout plan {0} was already sent: record it with `paid` once it is in a block, or          `unsend` it if the node shows it never went through"
    )]
    AlreadySent(u64),
    #[error(
        "a merge of the pool's coins or a payout is waiting to be mined, or that merge was \
         charged already"
    )]
    MergeWaiting,
    #[error("the miners were already charged for that transaction's fee")]
    AlreadyCharged,
    #[error(
        "a plan is reserved: pay or release it first (its miners would pay no part of the fee)"
    )]
    PlanReserved,
    #[error("this ledger is an {ledger} pool's, not an {wanted} pool's: a pool never switches mode mid-ledger")]
    WrongMode {
        ledger: &'static str,
        wanted: &'static str,
    },
}

/// A plan's batch, once handed to the node (review C1): recorded before it
/// is sent, so the same plan is never signed and sent twice, and never
/// released while its payment may still confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub txid: Hash256,
    /// The coins it spends: it went through once they are spent, and never
    /// can while they are all unspent and it isn't waiting to be mined.
    pub inputs: Vec<keystead_consensus::OutPoint>,
}

/// A merge of the pool address's coins (`kstd-pool consolidate`), recorded
/// with what each miner was charged for its fee before it is sent: a retry
/// while it waits can't charge them again, and the charges are given back
/// exactly if the node shows it never went through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge {
    pub sent: Sent,
    pub charged: BTreeMap<LockHash, u64>,
}

/// The payout threshold (ADR 0099 #2): 10 KSTD on every network.
pub const DEFAULT_THRESHOLD: u64 = 10 * COIN;

/// How often the pool pays: hourly on mainnet (owner 2026-12-16,
/// `tools/seed-node/mainnet-pool.sh`'s timer), every 3 hours on test
/// networks (owner 2026-11-19; `tools/seed-node/kstd-payout.timer`).
pub fn payout_every_secs(network: keystead_consensus::Network) -> u64 {
    match network {
        keystead_consensus::Network::Mainnet => 60 * 60,
        _ => 3 * 60 * 60,
    }
}

impl PayoutPlan {
    /// The plan with the payment's network `fee` taken from the miners'
    /// outputs (ADR 0099 #3): each pays its share by amount,
    /// rounded up, so the transaction's fee is the sum of the parts
    /// (returned; at most one unit per output over `fee`). The funds'
    /// outputs pay none, so their 0.5% / 0.5% stays exact. Refused if an
    /// output can't cover its part and still pay something.
    pub fn with_fee(&self, fee: u64) -> Result<(PayoutPlan, u64), LedgerError> {
        if fee == 0 {
            return Ok((self.clone(), 0));
        }
        let sum: u128 = self.miners.iter().map(|o| u128::from(o.amount)).sum();
        if sum == 0 {
            return Err(LedgerError::FeeTooLarge);
        }
        let mut out = self.clone();
        let mut taken: u64 = 0;
        for o in &mut out.miners {
            let part = mul_div_ceil_u128(u128::from(fee), u128::from(o.amount), sum)
                .and_then(|p| u64::try_from(p).ok())
                .ok_or(LedgerError::FeeTooLarge)?;
            o.amount = o
                .amount
                .checked_sub(part)
                .filter(|a| *a > 0)
                .ok_or(LedgerError::FeeTooLarge)?;
            taken = taken.checked_add(part).ok_or(LedgerError::FeeTooLarge)?;
        }
        out.total = out.total.saturating_sub(taken);
        Ok((out, taken))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    /// Which pool this ledger is, fixed when it is made.
    pub mode: PoolMode,
    pub blocks: Vec<FoundBlock>,
    /// Matured and unpaid, per miner.
    pub balances: BTreeMap<LockHash, u64>,
    /// Matured and unpaid fund fees (the official pool).
    pub dev_owed: u64,
    pub lp_owed: u64,
    /// Matured and unpaid operator fee (an independent pool).
    pub operator_owed: u64,
    /// Plans made and not yet paid or released, by number: what they pay
    /// is out of the balances above, so no other plan pays it too.
    pub reserved: BTreeMap<u64, PayoutPlan>,
    /// The numbers of plans paid, most recent last (at most
    /// [`MAX_PAID_KEPT`]): a second "paid" for one is refused.
    pub paid_plans: Vec<u64>,
    /// The next plan's number.
    pub next_plan: u64,
    /// Plans whose batch was handed to the node, by number (review C1).
    pub sent: BTreeMap<u64, Sent>,
    /// A merge sent and not yet seen through.
    pub merge: Option<Merge>,
    /// Transactions whose fee the miners were charged outside a batch,
    /// most recent last (at most [`MAX_PAID_KEPT`]): never charged twice.
    pub fees_charged: Vec<Hash256>,
}

/// The most found blocks kept in the record; older settled ones go first.
pub const MAX_BLOCKS: usize = 10_000;
/// The largest ledger file read back.
pub const MAX_LEDGER_BYTES: usize = 64 * 1024 * 1024;
/// Paid plans' numbers remembered; plans waiting, at most.
pub const MAX_PAID_KEPT: usize = 10_000;
pub const MAX_RESERVED: usize = 1_000;
/// Outputs in one saved plan, at most.
const MAX_PLAN_OUTPUTS: usize = 100_000;

#[derive(Serialize, Deserialize)]
struct BlockFile {
    hash: String,
    height: u64,
    algo: u8,
    reward: u64,
    dev: u64,
    lp: u64,
    // An independent pool's; absent in the official pool's files.
    #[serde(default, skip_serializing_if = "is_zero")]
    operator: u64,
    miners: Vec<(String, u64)>,
    state: BlockState,
    // Absent in files written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    found_at: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct OutputFile {
    to: String,
    amount: u64,
}

#[derive(Serialize, Deserialize)]
struct PlanFile {
    id: u64,
    miners: Vec<OutputFile>,
    dev_fund: OutputFile,
    lp_fund: OutputFile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operator: Option<OutputFile>,
    total: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

#[derive(Serialize, Deserialize)]
struct SentFile {
    id: u64,
    txid: String,
    inputs: Vec<(String, u32)>,
}

#[derive(Serialize, Deserialize)]
struct LedgerFile {
    // 2 for the official pool's; 3 for an independent pool's, so a
    // kstd-pool from before the modes refuses it rather than read its
    // operator fee as nothing.
    version: u32,
    // Absent before the modes: the official pool's.
    #[serde(default)]
    mode: PoolMode,
    blocks: Vec<BlockFile>,
    balances: Vec<(String, u64)>,
    dev_owed: u64,
    lp_owed: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    operator_owed: u64,
    // Version 2: the payout plans' record (a version 1 file has none).
    #[serde(default)]
    reserved: Vec<PlanFile>,
    #[serde(default)]
    paid_plans: Vec<u64>,
    #[serde(default)]
    next_plan: u64,
    // Plans sent and not yet recorded paid (review C1; absent before).
    #[serde(default)]
    sent: Vec<SentFile>,
    // A merge waiting, and the fees charged outside batches (absent before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merge: Option<MergeFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fees_charged: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct MergeFile {
    txid: String,
    inputs: Vec<(String, u32)>,
    charged: Vec<(String, u64)>,
}

impl Ledger {
    /// A new, empty ledger for a pool in `mode`.
    pub fn new(mode: PoolMode) -> Ledger {
        Ledger {
            mode,
            ..Ledger::default()
        }
    }

    fn check_mode(&self, wanted: PoolMode) -> Result<(), LedgerError> {
        if self.mode != wanted {
            return Err(LedgerError::WrongMode {
                ledger: self.mode.name(),
                wanted: wanted.name(),
            });
        }
        Ok(())
    }

    /// Records a block the pool found, with its split fixed now. Refused
    /// for a split of the other mode's kind (fund parts in an independent
    /// pool's ledger, an operator fee in the official pool's).
    pub fn found(
        &mut self,
        hash: Hash256,
        height: u64,
        algo: u8,
        reward: u64,
        split: Split<LockHash>,
    ) -> Result<(), LedgerError> {
        if self.blocks.iter().any(|b| b.hash == hash) {
            return Err(LedgerError::Duplicate(hash));
        }
        let kind = if split.operator == 0 {
            PoolMode::Official
        } else {
            PoolMode::Independent
        };
        let funds = split.dev != 0 || split.lp != 0;
        if (self.mode == PoolMode::Independent && funds)
            || (self.mode == PoolMode::Official && kind == PoolMode::Independent)
        {
            return Err(LedgerError::WrongMode {
                ledger: self.mode.name(),
                wanted: if funds { "official" } else { "independent" },
            });
        }
        if self.blocks.len() >= MAX_BLOCKS {
            if let Some(i) = self
                .blocks
                .iter()
                .position(|b| b.state != BlockState::Pending)
            {
                self.blocks.remove(i);
            }
        }
        self.blocks.push(FoundBlock {
            hash,
            height,
            algo,
            reward,
            dev: split.dev,
            lp: split.lp,
            operator: split.operator,
            miners: split.miners,
            state: BlockState::Pending,
            found_at: None,
        });
        Ok(())
    }

    /// Records when the block `hash` was found, in Unix seconds.
    pub fn stamp(&mut self, hash: &Hash256, unix_secs: u64) {
        if let Some(b) = self.blocks.iter_mut().find(|b| b.hash == *hash) {
            b.found_at = Some(unix_secs);
        }
    }

    /// When the pool last found a block that wasn't orphaned, in Unix
    /// seconds, if it has recorded one.
    pub fn last_found_at(&self) -> Option<u64> {
        self.blocks
            .iter()
            .filter(|b| b.state != BlockState::Orphaned)
            .filter_map(|b| b.found_at)
            .max()
    }

    /// Asks the chain about every pending block (no lock of the ledger's
    /// is needed meanwhile). A chain that can't be asked gives no answers.
    pub fn ask(&self, chain: &dyn ChainView, maturity: u64) -> Result<Vec<Answer>, String> {
        let tip = chain.height()?;
        let mut answers = Vec::new();
        for b in self
            .blocks
            .iter()
            .filter(|b| b.state == BlockState::Pending)
        {
            let mature = tip.saturating_add(1) >= b.height.saturating_add(maturity);
            if !mature {
                continue;
            }
            let stands = chain.hash_at(b.height)? == Some(b.hash) && !chain.voided(&b.hash)?;
            answers.push(Answer {
                hash: b.hash,
                mature,
                stands,
            });
        }
        Ok(answers)
    }

    /// Settles pending blocks from the chain's answers: once a block's
    /// coinbase has matured (`maturity` blocks, the network's own rule), it
    /// is credited if it is still in the chain and its coinbase wasn't
    /// cancelled, and orphaned otherwise. Before that it stays pending
    /// whatever the chain shows, so a reorganisation that passes, or a node
    /// briefly behind, never loses a block (review M6).
    pub fn apply(&mut self, answers: &[Answer]) {
        for a in answers.iter().filter(|a| a.mature) {
            let Some(i) = self
                .blocks
                .iter()
                .position(|b| b.hash == a.hash && b.state == BlockState::Pending)
            else {
                continue;
            };
            if !a.stands {
                self.blocks[i].state = BlockState::Orphaned;
                continue;
            }
            let block = self.blocks[i].clone();
            for (miner, amount) in &block.miners {
                let b = self.balances.entry(*miner).or_insert(0);
                *b = b.saturating_add(*amount);
            }
            self.dev_owed = self.dev_owed.saturating_add(block.dev);
            self.lp_owed = self.lp_owed.saturating_add(block.lp);
            self.operator_owed = self.operator_owed.saturating_add(block.operator);
            self.blocks[i].state = BlockState::Credited;
        }
    }

    /// [`Ledger::ask`] then [`Ledger::apply`].
    pub fn settle(&mut self, chain: &dyn ChainView, maturity: u64) -> Result<(), String> {
        let answers = self.ask(chain, maturity)?;
        self.apply(&answers);
        Ok(())
    }

    /// What should be paid now, to every miner owed at least `threshold`,
    /// and the fees, paid whatever their size: the funds' to `funds`'
    /// consensus fund locks (the official pool), or the operator's to its
    /// fee address (an independent pool). Only what `funds` names is paid:
    /// [`Ledger::reserve`] refuses `funds` of the other mode.
    pub fn payout_plan(&self, threshold: u64, funds: Funds) -> PayoutPlan {
        let miners: Vec<PayoutOutput> = self
            .balances
            .iter()
            .filter(|(_, a)| **a >= threshold.max(1))
            .map(|(to, amount)| PayoutOutput {
                to: *to,
                amount: *amount,
            })
            .collect();
        let total = miners.iter().fold(0u64, |s, o| s.saturating_add(o.amount));
        let (dev_fund, lp_fund, operator) = match funds {
            Funds::Official { dev, lp } => (
                PayoutOutput {
                    to: dev,
                    amount: self.dev_owed,
                },
                PayoutOutput {
                    to: lp,
                    amount: self.lp_owed,
                },
                None,
            ),
            Funds::Independent { operator } => (
                PayoutOutput {
                    to: operator,
                    amount: 0,
                },
                PayoutOutput {
                    to: operator,
                    amount: 0,
                },
                Some(PayoutOutput {
                    to: operator,
                    amount: self.operator_owed,
                }),
            ),
        };
        let total = total
            .saturating_add(dev_fund.amount)
            .saturating_add(lp_fund.amount)
            .saturating_add(operator.as_ref().map_or(0, |o| o.amount));
        PayoutPlan {
            id: self.next_plan,
            miners,
            dev_fund,
            lp_fund,
            operator,
            total,
        }
    }

    /// Makes the plan [`Ledger::payout_plan`] gives and reserves it: what it
    /// pays leaves the balances now, under the plan's number, so no later
    /// plan can pay it again (review of the pool: a plan run twice paid
    /// twice). Refused when nothing is owed, or too many plans wait, or for
    /// `funds` of the other mode.
    pub fn reserve(&mut self, threshold: u64, funds: Funds) -> Result<PayoutPlan, LedgerError> {
        self.check_mode(funds.mode())?;
        let plan = self.payout_plan(threshold, funds);
        let next = self.next_plan.checked_add(1);
        if plan.total == 0 || self.reserved.len() >= MAX_RESERVED || next.is_none() {
            return Err(LedgerError::NothingToPay);
        }
        // The plan comes from the balances themselves (one output per
        // miner, each at most its balance), so these never underflow.
        for o in &plan.miners {
            if let Some(b) = self.balances.get_mut(&o.to) {
                *b = b.saturating_sub(o.amount);
                if *b == 0 {
                    self.balances.remove(&o.to);
                }
            }
        }
        self.dev_owed = self.dev_owed.saturating_sub(plan.dev_fund.amount);
        self.lp_owed = self.lp_owed.saturating_sub(plan.lp_fund.amount);
        if let Some(o) = &plan.operator {
            self.operator_owed = self.operator_owed.saturating_sub(o.amount);
        }
        self.reserved.insert(plan.id, plan.clone());
        self.next_plan = next.unwrap_or(self.next_plan);
        Ok(plan)
    }

    /// Plan `id`'s payment is in a block: it is no longer owed. Refused for
    /// a plan already marked paid, or one never reserved (or released).
    pub fn paid(&mut self, id: u64) -> Result<PayoutPlan, LedgerError> {
        if self.paid_plans.contains(&id) {
            return Err(LedgerError::AlreadyPaid(id));
        }
        let plan = self
            .reserved
            .remove(&id)
            .ok_or(LedgerError::NoSuchPlan(id))?;
        self.sent.remove(&id);
        self.paid_plans.push(id);
        if self.paid_plans.len() > MAX_PAID_KEPT {
            self.paid_plans.remove(0);
        }
        Ok(plan)
    }

    /// What the miners' unreserved balances add up to: the most
    /// [`Ledger::charge_miners`] can take.
    pub fn miners_owed(&self) -> u64 {
        self.balances
            .values()
            .fold(0u64, |s, v| s.saturating_add(*v))
    }

    /// A network fee the pool address paid outside a batch (merging its
    /// coins, `kstd-pool consolidate`) taken from the miners' balances,
    /// each its share by amount, rounded up, as a batch's fee is (ADR 0099
    /// #3): the funds pay none, so their 0.5% / 0.5% stays exact, and the
    /// address still holds what the ledger owes. Returns what was taken
    /// (at most one unit per miner over `fee`; the rounding stays with the
    /// pool). Refused, changing nothing, if the balances can't cover it, or
    /// while a plan is reserved: the miners in it would pay no part
    /// (review of consolidate, finding 3).
    fn charge_miners(&mut self, fee: u64) -> Result<BTreeMap<LockHash, u64>, LedgerError> {
        let sum = u128::from(self.miners_owed());
        if fee == 0 {
            return Ok(BTreeMap::new());
        }
        if !self.reserved.is_empty() {
            return Err(LedgerError::PlanReserved);
        }
        if sum < u128::from(fee) {
            return Err(LedgerError::FeeTooLarge);
        }
        let mut balances = self.balances.clone();
        let mut parts = BTreeMap::new();
        let mut taken: u64 = 0;
        for (miner, balance) in balances.iter_mut() {
            let part = mul_div_ceil_u128(u128::from(fee), u128::from(*balance), sum)
                .and_then(|p| u64::try_from(p).ok())
                .ok_or(LedgerError::FeeTooLarge)?
                .min(*balance);
            *balance -= part;
            taken = taken.checked_add(part).ok_or(LedgerError::FeeTooLarge)?;
            if part > 0 {
                parts.insert(*miner, part);
            }
        }
        if taken < fee {
            return Err(LedgerError::FeeTooLarge);
        }
        balances.retain(|_, b| *b > 0);
        self.balances = balances;
        Ok(parts)
    }

    fn note_fee(&mut self, txid: Hash256) {
        self.fees_charged.push(txid);
        if self.fees_charged.len() > MAX_PAID_KEPT {
            self.fees_charged.remove(0);
        }
    }

    /// Records a merge about to be sent and charges the miners its `fee`
    /// ([`Ledger::charge_miners`]). Refused while another merge or a sent
    /// plan waits, or for a transaction already charged. Returns what was
    /// taken.
    pub fn begin_merge(&mut self, sent: Sent, fee: u64) -> Result<u64, LedgerError> {
        if self.merge.is_some() || !self.sent.is_empty() || self.fees_charged.contains(&sent.txid) {
            return Err(LedgerError::MergeWaiting);
        }
        let charged = self.charge_miners(fee)?;
        let taken = charged.values().sum();
        self.note_fee(sent.txid);
        self.merge = Some(Merge { sent, charged });
        Ok(taken)
    }

    /// The waiting merge is settled: once in a block it is only forgotten;
    /// if the node shows it never went through, each miner gets back
    /// exactly what it was charged. Returns what was given back.
    pub fn end_merge(&mut self, went_through: bool) -> u64 {
        let Some(merge) = self.merge.take() else {
            return 0;
        };
        if went_through {
            return 0;
        }
        self.fees_charged.retain(|t| *t != merge.sent.txid);
        let mut back = 0u64;
        for (miner, part) in merge.charged {
            let b = self.balances.entry(miner).or_insert(0);
            *b = b.saturating_add(part);
            back = back.saturating_add(part);
        }
        back
    }

    /// A network fee the pool address paid in `txid` outside a batch that
    /// the ledger never charged (a merge by a kstd-pool before merges were
    /// charged): charged to the miners now, once per transaction.
    pub fn charge_fee_of(&mut self, txid: Hash256, fee: u64) -> Result<u64, LedgerError> {
        if self.fees_charged.contains(&txid) {
            return Err(LedgerError::AlreadyCharged);
        }
        let taken = self.charge_miners(fee)?.values().sum();
        self.note_fee(txid);
        Ok(taken)
    }

    /// Plan `id` was never sent: what it would have paid is owed again.
    /// Refused for a plan already paid.
    pub fn release(&mut self, id: u64) -> Result<PayoutPlan, LedgerError> {
        if self.paid_plans.contains(&id) {
            return Err(LedgerError::AlreadyPaid(id));
        }
        // A sent batch may still confirm: releasing it would pay twice.
        if self.sent.contains_key(&id) {
            return Err(LedgerError::AlreadySent(id));
        }
        let plan = self
            .reserved
            .remove(&id)
            .ok_or(LedgerError::NoSuchPlan(id))?;
        for o in &plan.miners {
            let b = self.balances.entry(o.to).or_insert(0);
            *b = b.saturating_add(o.amount);
        }
        self.dev_owed = self.dev_owed.saturating_add(plan.dev_fund.amount);
        self.lp_owed = self.lp_owed.saturating_add(plan.lp_fund.amount);
        if let Some(o) = &plan.operator {
            self.operator_owed = self.operator_owed.saturating_add(o.amount);
        }
        Ok(plan)
    }

    /// Records plan `id`'s batch as handed to the node, before it is sent.
    /// Refused for a plan not waiting, or already sent.
    pub fn mark_sent(&mut self, id: u64, sent: Sent) -> Result<(), LedgerError> {
        if !self.reserved.contains_key(&id) {
            return Err(LedgerError::NoSuchPlan(id));
        }
        if self.sent.contains_key(&id) {
            return Err(LedgerError::AlreadySent(id));
        }
        self.sent.insert(id, sent);
        Ok(())
    }

    /// Plan `id`'s batch never went through (its caller has checked: not
    /// waiting to be mined, and every coin it spends still unspent): it can
    /// be sent again or released.
    pub fn unsend(&mut self, id: u64) -> Option<Sent> {
        self.sent.remove(&id)
    }

    /// Saved to `path`: written to a new file, flushed, then renamed over
    /// the old one, so a crash never leaves half a ledger.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        let tmp = path.with_extension("tmp");
        // Never through a link: a stale temp file (or a planted link) is
        // removed, and the new one must not exist yet (re-review of the
        // mainnet pool script: a link could aim the write at the key).
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(self.to_json().as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    }

    /// The ledger as JSON, for saving (hashes and locks as hex).
    pub fn to_json(&self) -> String {
        let file = LedgerFile {
            version: match self.mode {
                PoolMode::Official => 2,
                PoolMode::Independent => 3,
            },
            mode: self.mode,
            blocks: self
                .blocks
                .iter()
                .map(|b| BlockFile {
                    hash: hex::encode(b.hash.0),
                    height: b.height,
                    algo: b.algo,
                    reward: b.reward,
                    dev: b.dev,
                    lp: b.lp,
                    operator: b.operator,
                    miners: b
                        .miners
                        .iter()
                        .map(|(k, v)| (hex::encode(k.0), *v))
                        .collect(),
                    state: b.state,
                    found_at: b.found_at,
                })
                .collect(),
            balances: self
                .balances
                .iter()
                .map(|(k, v)| (hex::encode(k.0), *v))
                .collect(),
            dev_owed: self.dev_owed,
            lp_owed: self.lp_owed,
            operator_owed: self.operator_owed,
            reserved: self
                .reserved
                .values()
                .map(|p| {
                    let out = |o: &PayoutOutput| OutputFile {
                        to: hex::encode(o.to.0),
                        amount: o.amount,
                    };
                    PlanFile {
                        id: p.id,
                        miners: p.miners.iter().map(out).collect(),
                        dev_fund: out(&p.dev_fund),
                        lp_fund: out(&p.lp_fund),
                        operator: p.operator.as_ref().map(out),
                        total: p.total,
                    }
                })
                .collect(),
            paid_plans: self.paid_plans.clone(),
            next_plan: self.next_plan,
            sent: self
                .sent
                .iter()
                .map(|(id, s)| SentFile {
                    id: *id,
                    txid: hex::encode(s.txid.0),
                    inputs: s
                        .inputs
                        .iter()
                        .map(|o| (hex::encode(o.txid.0), o.vout))
                        .collect(),
                })
                .collect(),
            merge: self.merge.as_ref().map(|m| MergeFile {
                txid: hex::encode(m.sent.txid.0),
                inputs: m
                    .sent
                    .inputs
                    .iter()
                    .map(|o| (hex::encode(o.txid.0), o.vout))
                    .collect(),
                charged: m
                    .charged
                    .iter()
                    .map(|(k, v)| (hex::encode(k.0), *v))
                    .collect(),
            }),
            fees_charged: self.fees_charged.iter().map(|t| hex::encode(t.0)).collect(),
        };
        serde_json::to_string_pretty(&file).unwrap_or_default()
    }

    /// A saved ledger back, as [`Ledger::from_json`] reads it, refused
    /// unless it is a `mode` pool's: a pool never switches mode mid-ledger
    /// (payout plan §4.2). One from before the modes is the official pool's.
    pub fn from_json_as(text: &str, mode: PoolMode) -> Result<Ledger, String> {
        let ledger = Ledger::from_json(text)?;
        ledger.check_mode(mode).map_err(|e| e.to_string())?;
        Ok(ledger)
    }

    /// A saved ledger back, refusing anything malformed (a hostile or damaged
    /// file is never half read), and anything over [`MAX_LEDGER_BYTES`].
    pub fn from_json(text: &str) -> Result<Ledger, String> {
        if text.len() > MAX_LEDGER_BYTES {
            return Err("the ledger file is too large".into());
        }
        let file: LedgerFile =
            serde_json::from_str(text).map_err(|_| "the ledger file is malformed".to_string())?;
        // Pending blocks are never evicted, so a full record can hold more.
        // An independent pool's file is version 3 and an official one's
        // below; neither holds the other's fees.
        let independent = file.mode == PoolMode::Independent;
        if !(1..=3).contains(&file.version)
            || independent != (file.version == 3)
            || (independent && (file.dev_owed != 0 || file.lp_owed != 0))
            || (!independent && file.operator_owed != 0)
            || file.blocks.len() > 2 * MAX_BLOCKS
            || file.reserved.len() > MAX_RESERVED
            || file.paid_plans.len() > MAX_PAID_KEPT
            || file
                .reserved
                .iter()
                .any(|p| p.miners.len() > MAX_PLAN_OUTPUTS)
        {
            return Err("the ledger file is malformed".into());
        }
        let key = |text: &str| -> Result<[u8; 32], String> {
            let bytes = hex::decode(text).map_err(|_| "a bad key in the ledger".to_string())?;
            bytes
                .try_into()
                .map_err(|_| "a bad key in the ledger".to_string())
        };
        // Neither mode's blocks or plans hold the other's fees, as the
        // file's totals don't (review of 445b87e, L1).
        let mode = file.mode;
        let other_fees = || {
            format!(
                "the ledger file holds fees an {} pool doesn't take",
                mode.name()
            )
        };
        let mut blocks = Vec::with_capacity(file.blocks.len());
        for b in file.blocks {
            if (independent && (b.dev != 0 || b.lp != 0)) || (!independent && b.operator != 0) {
                return Err(other_fees());
            }
            let mut miners = BTreeMap::new();
            for (k, v) in b.miners {
                miners.insert(LockHash(key(&k)?), v);
            }
            blocks.push(FoundBlock {
                hash: Hash256(key(&b.hash)?),
                height: b.height,
                algo: b.algo,
                reward: b.reward,
                dev: b.dev,
                lp: b.lp,
                operator: b.operator,
                miners,
                state: b.state,
                found_at: b.found_at,
            });
        }
        let mut balances = BTreeMap::new();
        for (k, v) in file.balances {
            balances.insert(LockHash(key(&k)?), v);
        }
        let mut reserved = BTreeMap::new();
        for p in file.reserved {
            let out = |o: OutputFile| -> Result<PayoutOutput, String> {
                Ok(PayoutOutput {
                    to: LockHash(key(&o.to)?),
                    amount: o.amount,
                })
            };
            let mut miners = Vec::with_capacity(p.miners.len());
            for o in p.miners {
                miners.push(out(o)?);
            }
            let plan = PayoutPlan {
                id: p.id,
                miners,
                dev_fund: out(p.dev_fund)?,
                lp_fund: out(p.lp_fund)?,
                operator: p.operator.map(out).transpose()?,
                total: p.total,
            };
            let foreign = if independent {
                plan.dev_fund.amount != 0 || plan.lp_fund.amount != 0
            } else {
                plan.operator.is_some()
            };
            if foreign {
                return Err(other_fees());
            }
            // A plan's number is below the next one's, and named once; its
            // total is what its outputs add up to.
            let sum = plan
                .miners
                .iter()
                .try_fold(0u64, |s, o| s.checked_add(o.amount))
                .and_then(|s| s.checked_add(plan.dev_fund.amount))
                .and_then(|s| s.checked_add(plan.lp_fund.amount))
                .and_then(|s| s.checked_add(plan.operator.as_ref().map_or(0, |o| o.amount)));
            if plan.id >= file.next_plan
                || sum != Some(plan.total)
                || reserved.insert(plan.id, plan).is_some()
            {
                return Err("the ledger file is malformed".into());
            }
        }
        if file
            .paid_plans
            .iter()
            .any(|id| *id >= file.next_plan || reserved.contains_key(id))
        {
            return Err("the ledger file is malformed".into());
        }
        // A sent batch belongs to a plan waiting, once, with a bounded list.
        let mut sent = BTreeMap::new();
        for f in file.sent {
            if !reserved.contains_key(&f.id) || f.inputs.len() > crate::payout::MAX_INPUTS {
                return Err("the ledger file is malformed".into());
            }
            let mut inputs = Vec::with_capacity(f.inputs.len());
            for (txid, vout) in f.inputs {
                inputs.push(keystead_consensus::OutPoint {
                    txid: Hash256(key(&txid)?),
                    vout,
                });
            }
            let entry = Sent {
                txid: Hash256(key(&f.txid)?),
                inputs,
            };
            if sent.insert(f.id, entry).is_some() {
                return Err("the ledger file is malformed".into());
            }
        }
        let merge = match file.merge {
            None => None,
            Some(f) => {
                if f.inputs.len() > crate::payout::MAX_INPUTS || f.charged.len() > MAX_PLAN_OUTPUTS
                {
                    return Err("the ledger file is malformed".into());
                }
                let mut inputs = Vec::with_capacity(f.inputs.len());
                for (txid, vout) in f.inputs {
                    inputs.push(keystead_consensus::OutPoint {
                        txid: Hash256(key(&txid)?),
                        vout,
                    });
                }
                let mut charged = BTreeMap::new();
                for (lock, amount) in f.charged {
                    if charged.insert(LockHash(key(&lock)?), amount).is_some() {
                        return Err("the ledger file is malformed".into());
                    }
                }
                Some(Merge {
                    sent: Sent {
                        txid: Hash256(key(&f.txid)?),
                        inputs,
                    },
                    charged,
                })
            }
        };
        if file.fees_charged.len() > MAX_PAID_KEPT {
            return Err("the ledger file is malformed".into());
        }
        let mut fees_charged = Vec::with_capacity(file.fees_charged.len());
        for txid in &file.fees_charged {
            fees_charged.push(Hash256(key(txid)?));
        }
        Ok(Ledger {
            mode: file.mode,
            blocks,
            balances,
            dev_owed: file.dev_owed,
            lp_owed: file.lp_owed,
            operator_owed: file.operator_owed,
            reserved,
            paid_plans: file.paid_plans,
            next_plan: file.next_plan,
            sent,
            merge,
            fees_charged,
        })
    }

    /// Everything owed: matured balances and fund fees, and what plans
    /// waiting to be paid hold.
    pub fn owed(&self) -> u64 {
        self.balances
            .values()
            .fold(0u64, |s, v| s.saturating_add(*v))
            .saturating_add(self.dev_owed)
            .saturating_add(self.lp_owed)
            .saturating_add(self.operator_owed)
            .saturating_add(
                self.reserved
                    .values()
                    .fold(0u64, |s, p| s.saturating_add(p.total)),
            )
    }
}

/// Takes the lock beside the ledger file at `path` (`<ledger>.lock`), held
/// as long as the file returned is open: the running pool holds it, so
/// `kstd-pool plan` and `paid` refuse to change the file under it (the
/// pool's own copy would be saved over theirs).
pub fn lock_file(path: &std::path::Path) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .map_err(|e| format!("couldn't open the ledger's lock: {e}"))?;
    file.try_lock()
        .map_err(|_| "another kstd-pool is using this ledger: stop it first".to_string())?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fee::split;

    fn merge(n: u8) -> Sent {
        Sent {
            txid: Hash256([n; 32]),
            inputs: vec![keystead_consensus::OutPoint {
                txid: Hash256([n.wrapping_add(100); 32]),
                vout: 0,
            }],
        }
    }

    fn three_miners() -> Ledger {
        let mut book = Ledger::default();
        book.balances.insert(LockHash([1; 32]), 3_000);
        book.balances.insert(LockHash([2; 32]), 1_000);
        book.balances.insert(LockHash([3; 32]), 1);
        book.dev_owed = 500;
        book.lp_owed = 500;
        book
    }

    #[test]
    fn a_merge_fee_is_charged_to_the_miners_by_amount_never_the_funds() {
        let mut book = three_miners();
        let before = book.owed();
        let taken = book.begin_merge(merge(1), 101).unwrap();
        // Each its share, rounded up: 76 + 26 + 1.
        assert_eq!(taken, 103);
        assert_eq!(book.balances[&LockHash([1; 32])], 2_924);
        assert_eq!(book.balances[&LockHash([2; 32])], 974);
        assert!(!book.balances.contains_key(&LockHash([3; 32])));
        assert_eq!((book.dev_owed, book.lp_owed), (500, 500));
        assert_eq!(book.owed(), before - taken);
        // Kept across a save.
        assert_eq!(Ledger::from_json(&book.to_json()).unwrap(), book);
        // While it waits, nothing charges again: not a retry, not another.
        let kept = book.clone();
        assert_eq!(
            book.begin_merge(merge(1), 101),
            Err(LedgerError::MergeWaiting)
        );
        assert_eq!(
            book.begin_merge(merge(2), 101),
            Err(LedgerError::MergeWaiting)
        );
        assert_eq!(book, kept);
        // Never went through: each gets back exactly its part.
        assert_eq!(book.end_merge(false), 103);
        assert_eq!(book.owed(), before);
        assert_eq!(book.balances[&LockHash([3; 32])], 1);
        assert_eq!(book.merge, None);
        // Went through: only forgotten, and that one is never charged again.
        book.begin_merge(merge(1), 101).unwrap();
        assert_eq!(book.end_merge(true), 0);
        assert_eq!(book.owed(), before - 103);
        assert_eq!(
            book.begin_merge(merge(1), 101),
            Err(LedgerError::MergeWaiting)
        );
        assert_eq!(
            book.charge_fee_of(Hash256([1; 32]), 5),
            Err(LedgerError::AlreadyCharged)
        );
    }

    #[test]
    fn a_fee_charge_is_refused_when_it_cant_be_fair_or_was_made() {
        let mut book = three_miners();
        let kept = book.clone();
        // More than the miners are owed: refused, nothing changed.
        assert_eq!(
            book.charge_fee_of(Hash256([7; 32]), 4_002),
            Err(LedgerError::FeeTooLarge)
        );
        // A plan reserved: its miners would pay no part.
        let plan = book.payout_plan(1, off());
        book.reserved.insert(0, plan);
        assert_eq!(
            book.charge_fee_of(Hash256([7; 32]), 10),
            Err(LedgerError::PlanReserved)
        );
        book.reserved.clear();
        assert_eq!(book, kept);
        // Once per transaction.
        assert_eq!(book.charge_fee_of(Hash256([7; 32]), 10), Ok(12));
        assert_eq!(
            book.charge_fee_of(Hash256([7; 32]), 10),
            Err(LedgerError::AlreadyCharged)
        );
        assert_eq!(Ledger::from_json(&book.to_json()).unwrap(), book);
    }

    /// The stats' `last_block_secs`: the latest stamped block not
    /// orphaned, kept across a save; unstamped (older) blocks give none.
    #[test]
    fn the_last_block_time_is_kept_and_skips_orphans() {
        let mut ledger = Ledger::default();
        let one = split(1_000, &[(LockHash([1; 32]), 1)]);
        ledger
            .found(Hash256([1; 32]), 10, 0, 1_000, one.clone())
            .unwrap();
        assert_eq!(ledger.last_found_at(), None);
        ledger.stamp(&Hash256([1; 32]), 1_795_000_000);
        ledger.found(Hash256([2; 32]), 11, 0, 1_000, one).unwrap();
        ledger.stamp(&Hash256([2; 32]), 1_795_000_060);
        assert_eq!(ledger.last_found_at(), Some(1_795_000_060));
        let back = Ledger::from_json(&ledger.to_json()).unwrap();
        assert_eq!(back.last_found_at(), Some(1_795_000_060));
        ledger.blocks[1].state = BlockState::Orphaned;
        assert_eq!(ledger.last_found_at(), Some(1_795_000_000));
        // A file from before the field reads with no time.
        let old = back.to_json().replace("\"found_at\"", "\"ignored\"");
        assert_eq!(Ledger::from_json(&old).unwrap().last_found_at(), None);
    }

    struct Chain {
        tip: u64,
        hashes: BTreeMap<u64, Hash256>,
        voided: Vec<Hash256>,
    }

    impl ChainView for Chain {
        fn height(&self) -> Result<u64, String> {
            Ok(self.tip)
        }
        fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String> {
            Ok(self.hashes.get(&height).copied())
        }
        fn voided(&self, hash: &Hash256) -> Result<bool, String> {
            Ok(self.voided.contains(hash))
        }
    }

    fn m(n: u8) -> LockHash {
        LockHash([n; 32])
    }

    fn off() -> Funds {
        Funds::Official {
            dev: m(8),
            lp: m(9),
        }
    }

    #[test]
    fn a_block_is_credited_once_mature_and_orphans_never_are() {
        let mut ledger = Ledger::default();
        let (a, b) = (Hash256([1; 32]), Hash256([2; 32]));
        ledger
            .found(
                a,
                10,
                2,
                1_000_000,
                split(1_000_000, &[(m(1), 3), (m(2), 1)]),
            )
            .unwrap();
        ledger
            .found(b, 11, 2, 1_000_000, split(1_000_000, &[(m(1), 1)]))
            .unwrap();
        assert_eq!(
            ledger.found(a, 10, 2, 1, split(1, &[(m(1), 1)])),
            Err(LedgerError::Duplicate(a))
        );
        let mut chain = Chain {
            tip: 20,
            hashes: BTreeMap::from([(10, a), (11, Hash256([9; 32]))]),
            voided: Vec::new(),
        };
        // Maturity 100: nothing decided yet, though b is replaced for now:
        // a reorganisation may still bring it back.
        ledger.settle(&chain, 100).unwrap();
        assert_eq!(ledger.blocks[0].state, BlockState::Pending);
        assert_eq!(ledger.blocks[1].state, BlockState::Pending);
        assert_eq!(ledger.owed(), 0);
        chain.tip = 110;
        ledger.settle(&chain, 100).unwrap();
        assert_eq!(ledger.blocks[0].state, BlockState::Credited);
        assert_eq!(ledger.blocks[1].state, BlockState::Orphaned);
        assert_eq!(ledger.owed(), 1_000_000);
        assert_eq!(ledger.dev_owed, 5_000);
        // Settling again changes nothing.
        ledger.settle(&chain, 100).unwrap();
        assert_eq!(ledger.owed(), 1_000_000);
    }

    /// Review H1: a block whose coinbase the stakers cancelled stays in the
    /// chain under its hash, but is never credited.
    #[test]
    fn a_cancelled_coinbase_is_never_credited() {
        let mut ledger = Ledger::default();
        let a = Hash256([4; 32]);
        ledger
            .found(a, 10, 2, 1_000, split(1_000, &[(m(1), 1)]))
            .unwrap();
        let chain = Chain {
            tip: 200,
            hashes: BTreeMap::from([(10, a)]),
            voided: vec![a],
        };
        ledger.settle(&chain, 100).unwrap();
        assert_eq!(ledger.blocks[0].state, BlockState::Orphaned);
        assert_eq!(ledger.owed(), 0);
    }

    #[test]
    fn a_payout_plan_pays_only_what_is_owed_over_the_threshold() {
        let mut ledger = Ledger::default();
        ledger.balances.insert(m(1), 500);
        ledger.balances.insert(m(2), 50);
        ledger.dev_owed = 7;
        ledger.lp_owed = 9;
        let plan = ledger.reserve(100, off()).unwrap();
        assert_eq!(
            plan.miners,
            vec![PayoutOutput {
                to: m(1),
                amount: 500
            }]
        );
        assert_eq!(plan.total, 516);
        // Still owed until paid, but no longer in a balance.
        assert_eq!(ledger.owed(), 566);
        assert_eq!(ledger.balances.get(&m(1)), None);
        ledger.paid(plan.id).unwrap();
        assert_eq!(ledger.balances.get(&m(2)), Some(&50));
        assert_eq!((ledger.dev_owed, ledger.lp_owed), (0, 0));
        assert_eq!(ledger.owed(), 50);
    }

    /// Hourly on mainnet (owner 2026-12-16), every 3 hours elsewhere.
    #[test]
    fn mainnet_pays_hourly() {
        use keystead_consensus::Network;
        assert_eq!(payout_every_secs(Network::Mainnet), 3_600);
        assert_eq!(payout_every_secs(Network::Testnet), 10_800);
        assert_eq!(payout_every_secs(Network::Regtest), 10_800);
    }

    /// Review of the pool: running one plan twice would have paid twice.
    /// The plan's balances are reserved when it is made, so a second plan
    /// doesn't pay them again, and "paid" is taken once per plan.
    /// Review C1: a sent plan can't be sent again or released (its payment
    /// may still confirm), only paid, or unsent; the record survives a save.
    #[test]
    fn a_sent_plan_is_never_sent_again_or_released() {
        let mut ledger = Ledger::default();
        ledger.balances.insert(m(1), 500);
        let plan = ledger.reserve(100, off()).unwrap();
        let sent = Sent {
            txid: Hash256([7; 32]),
            inputs: vec![keystead_consensus::OutPoint {
                txid: Hash256([6; 32]),
                vout: 1,
            }],
        };
        assert_eq!(
            ledger.mark_sent(99, sent.clone()),
            Err(LedgerError::NoSuchPlan(99))
        );
        ledger.mark_sent(plan.id, sent.clone()).unwrap();
        assert_eq!(
            ledger.mark_sent(plan.id, sent.clone()),
            Err(LedgerError::AlreadySent(plan.id))
        );
        assert_eq!(
            ledger.release(plan.id),
            Err(LedgerError::AlreadySent(plan.id))
        );
        // Saved and read back with its record.
        let back = Ledger::from_json(&ledger.to_json()).unwrap();
        assert_eq!(back, ledger);
        assert_eq!(back.sent[&plan.id], sent);
        // A record for a plan not waiting is refused on reading.
        let mut stray = ledger.clone();
        stray.sent.insert(42, sent.clone());
        assert!(Ledger::from_json(&stray.to_json()).is_err());
        // Unsent, it can be released; paid, the record goes with it.
        let mut unsent = ledger.clone();
        assert_eq!(unsent.unsend(plan.id), Some(sent));
        unsent.release(plan.id).unwrap();
        ledger.paid(plan.id).unwrap();
        assert!(ledger.sent.is_empty());
    }

    #[test]
    fn the_same_payout_is_never_planned_or_paid_twice() {
        let mut ledger = Ledger::default();
        ledger.balances.insert(m(1), 500);
        ledger.dev_owed = 7;
        let first = ledger.reserve(100, off()).unwrap();
        // Nothing left to plan: the second plan would have repeated it.
        assert_eq!(ledger.reserve(100, off()), Err(LedgerError::NothingToPay));
        ledger.paid(first.id).unwrap();
        assert_eq!(
            ledger.paid(first.id),
            Err(LedgerError::AlreadyPaid(first.id))
        );
        assert_eq!(
            ledger.release(first.id),
            Err(LedgerError::AlreadyPaid(first.id))
        );
        assert_eq!(ledger.owed(), 0);
        // A plan never sent goes back to the balances, and can't then be
        // marked paid.
        ledger.balances.insert(m(2), 300);
        let second = ledger.reserve(100, off()).unwrap();
        assert_ne!(second.id, first.id);
        ledger.release(second.id).unwrap();
        assert_eq!(ledger.balances.get(&m(2)), Some(&300));
        assert_eq!(
            ledger.paid(second.id),
            Err(LedgerError::NoSuchPlan(second.id))
        );
        assert_eq!(ledger.paid(99), Err(LedgerError::NoSuchPlan(99)));
        // A hand-edited record whose paid plan is past the next number is
        // refused (review L7).
        let text = ledger.to_json();
        let edited = text.replacen("\"next_plan\": 2", "\"next_plan\": 0", 1);
        assert_ne!(edited, text);
        assert!(Ledger::from_json(&edited).is_err());
        // The record survives a restart.
        let third = ledger.reserve(100, off()).unwrap();
        let mut back = Ledger::from_json(&ledger.to_json()).unwrap();
        assert_eq!(back, ledger);
        back.paid(third.id).unwrap();
        assert_eq!(back.paid(first.id), Err(LedgerError::AlreadyPaid(first.id)));
    }

    /// ADR 0099 #3: each miner's output pays its share of the fee by
    /// amount, rounded up; the funds' outputs pay none.
    #[test]
    fn a_payouts_fee_comes_from_the_miners_outputs_by_amount() {
        let mut ledger = Ledger::default();
        ledger.balances.insert(m(1), 3_000);
        ledger.balances.insert(m(2), 1_000);
        ledger.dev_owed = 20;
        ledger.lp_owed = 21;
        let plan = ledger.payout_plan(1, off());
        let (with, fee) = plan.with_fee(101).unwrap();
        // 101 x 3/4 = 75.75, rounded up to 76; 101 x 1/4 = 25.25, to 26.
        assert_eq!(fee, 102);
        assert_eq!(with.miners[0].amount, 3_000 - 76);
        assert_eq!(with.miners[1].amount, 1_000 - 26);
        assert_eq!((with.dev_fund.amount, with.lp_fund.amount), (20, 21));
        assert_eq!(with.total, plan.total - fee);
        assert_eq!(plan.with_fee(0).unwrap(), (plan.clone(), 0));
        assert_eq!(plan.with_fee(4_000), Err(LedgerError::FeeTooLarge));
        let funds_only = Ledger {
            dev_owed: 5,
            ..Ledger::default()
        }
        .payout_plan(1, off());
        assert_eq!(funds_only.with_fee(1), Err(LedgerError::FeeTooLarge));
    }

    #[test]
    fn a_saved_ledger_reads_back_and_a_bad_one_is_refused() {
        let mut ledger = Ledger::default();
        ledger
            .found(Hash256([3; 32]), 5, 3, 777, split(777, &[(m(4), 1)]))
            .unwrap();
        ledger.balances.insert(m(5), 42);
        ledger.dev_owed = 1;
        let back = Ledger::from_json(&ledger.to_json()).unwrap();
        assert_eq!(back, ledger);
        for bad in ["", "{}", "{\"version\":2}", "not json"] {
            assert!(Ledger::from_json(bad).is_err(), "{bad}");
        }
        let short = ledger.to_json().replace(&hex::encode([5u8; 32]), "05");
        assert!(Ledger::from_json(&short).is_err());
    }

    fn indep() -> Funds {
        Funds::Independent { operator: m(7) }
    }

    /// Payout plan §4.2: an independent pool's ledger keeps the operator's
    /// fee beside the miners' balances, pays it as one output to the fee
    /// address, and never pays the funds.
    #[test]
    fn an_independent_ledger_owes_and_pays_the_operator_not_the_funds() {
        let mut ledger = Ledger::new(PoolMode::Independent);
        let a = Hash256([1; 32]);
        let fee = crate::fee::FeePolicy::Independent { bp: 200 };
        ledger
            .found(
                a,
                10,
                2,
                1_000_001,
                fee.split(1_000_001, &[(m(1), 3), (m(2), 1)]),
            )
            .unwrap();
        // The official pool's split doesn't go in it.
        assert!(matches!(
            ledger.found(Hash256([2; 32]), 11, 2, 1_000, split(1_000, &[(m(1), 1)])),
            Err(LedgerError::WrongMode { .. })
        ));
        let chain = Chain {
            tip: 200,
            hashes: BTreeMap::from([(10, a)]),
            voided: Vec::new(),
        };
        ledger.settle(&chain, 100).unwrap();
        // 2% of 1,000,001 is 20,000; 980,001 by 3:1 is 735,000 and 245,000,
        // and the 1 left over is the operator's.
        assert_eq!((ledger.dev_owed, ledger.lp_owed), (0, 0));
        assert_eq!(ledger.operator_owed, 20_001);
        assert_eq!(ledger.balances[&m(1)], 735_000);
        assert_eq!(ledger.owed(), 1_000_001);
        // The official pool's fund locks are refused for it.
        assert!(matches!(
            ledger.reserve(1, off()),
            Err(LedgerError::WrongMode { .. })
        ));
        let plan = ledger.reserve(1, indep()).unwrap();
        assert_eq!(
            plan.operator,
            Some(PayoutOutput {
                to: m(7),
                amount: 20_001
            })
        );
        assert_eq!((plan.dev_fund.amount, plan.lp_fund.amount), (0, 0));
        assert_eq!(plan.total, 1_000_001);
        assert_eq!(ledger.operator_owed, 0);
        assert_eq!(ledger.owed(), 1_000_001, "reserved, still owed");
        // The network fee comes from the miners' outputs only.
        let (with, taken) = plan.with_fee(100).unwrap();
        assert_eq!(with.operator, plan.operator);
        assert_eq!(with.total, plan.total - taken);
        // Saved and read back, with its plan; released, owed again.
        let back = Ledger::from_json_as(&ledger.to_json(), PoolMode::Independent).unwrap();
        assert_eq!(back, ledger);
        ledger.release(plan.id).unwrap();
        assert_eq!(ledger.operator_owed, 20_001);
        ledger.reserve(1, indep()).unwrap();
        ledger.paid(plan.id + 1).unwrap();
        assert_eq!(ledger.owed(), 0);
    }

    /// Payout plan §4.2: a ledger made in one mode refuses the other; one
    /// from before the modes reads as the official pool's.
    #[test]
    fn a_ledger_keeps_its_mode_and_an_old_one_is_official() {
        let mut official = Ledger::default();
        official.balances.insert(m(1), 5);
        official.dev_owed = 3;
        let text = official.to_json();
        assert!(text.contains("\"mode\": \"official\""));
        assert!(Ledger::from_json_as(&text, PoolMode::Official).is_ok());
        let refused = Ledger::from_json_as(&text, PoolMode::Independent).unwrap_err();
        assert!(refused.contains("never switches mode"), "{refused}");

        let mut independent = Ledger::new(PoolMode::Independent);
        independent.operator_owed = 9;
        let text = independent.to_json();
        assert!(text.contains("\"version\": 3"));
        assert!(Ledger::from_json_as(&text, PoolMode::Independent).is_ok());
        assert!(Ledger::from_json_as(&text, PoolMode::Official).is_err());
        // Its fees can't be edited into the other mode's.
        let edited = text.replace("\"mode\": \"independent\"", "\"mode\": \"official\"");
        assert!(Ledger::from_json(&edited).is_err());
        let edited = text.replace("\"version\": 3", "\"version\": 2");
        assert!(Ledger::from_json(&edited).is_err());

        // A version 2 file with no mode, as every ledger before this was.
        let old = r#"{"version": 2, "blocks": [], "balances": [], "dev_owed": 4, "lp_owed": 6,
            "reserved": [], "paid_plans": [], "next_plan": 0}"#;
        let back = Ledger::from_json_as(old, PoolMode::Official).unwrap();
        assert_eq!(
            (back.mode, back.dev_owed, back.lp_owed),
            (PoolMode::Official, 4, 6)
        );
        assert!(Ledger::from_json_as(old, PoolMode::Independent).is_err());
    }

    /// Review of 445b87e, L1: a block or a waiting plan holding the other
    /// mode's fees is refused on load, as the file's totals are.
    #[test]
    fn blocks_and_plans_of_the_other_mode_are_refused_on_load() {
        let block = |dev: u64, lp: u64, operator: u64| FoundBlock {
            hash: Hash256([1; 32]),
            height: 10,
            algo: 0,
            reward: 100 + dev + lp + operator,
            dev,
            lp,
            operator,
            miners: BTreeMap::from([(m(1), 100)]),
            state: BlockState::Pending,
            found_at: None,
        };
        let plan = |fund: u64, operator: Option<u64>| PayoutPlan {
            id: 0,
            miners: vec![PayoutOutput {
                to: m(1),
                amount: 50,
            }],
            dev_fund: PayoutOutput {
                to: m(2),
                amount: fund,
            },
            lp_fund: PayoutOutput {
                to: m(3),
                amount: 0,
            },
            operator: operator.map(|amount| PayoutOutput { to: m(4), amount }),
            total: 50 + fund + operator.unwrap_or(0),
        };
        let ledger = |mode: PoolMode, b: FoundBlock, p: PayoutPlan| Ledger {
            mode,
            blocks: vec![b],
            reserved: BTreeMap::from([(0, p)]),
            next_plan: 1,
            ..Ledger::default()
        };
        // Each mode's own kind loads.
        let own = ledger(PoolMode::Official, block(1, 1, 0), plan(7, None));
        assert_eq!(Ledger::from_json(&own.to_json()).unwrap(), own);
        let own = ledger(PoolMode::Independent, block(0, 0, 2), plan(0, Some(7)));
        assert_eq!(Ledger::from_json(&own.to_json()).unwrap(), own);
        // An operator's fee in an official pool's block or plan.
        for bad in [
            ledger(PoolMode::Official, block(1, 1, 2), plan(7, None)),
            ledger(PoolMode::Official, block(1, 1, 0), plan(7, Some(3))),
            ledger(PoolMode::Official, block(1, 1, 0), plan(7, Some(0))),
            // The funds' fees in an independent pool's block or plan.
            ledger(PoolMode::Independent, block(1, 0, 2), plan(0, Some(7))),
            ledger(PoolMode::Independent, block(0, 1, 2), plan(0, Some(7))),
            ledger(PoolMode::Independent, block(0, 0, 2), plan(5, Some(7))),
        ] {
            let refused = Ledger::from_json(&bad.to_json()).unwrap_err();
            assert!(refused.contains("fees an"), "{refused}");
        }
    }
}
