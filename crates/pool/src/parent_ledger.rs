//! The parent coins' ledger (docs/design/merged-mining-pool.md §3;
//! docs/plans/asic-lanes.md, B): when a share on an ASIC lane is also a
//! BTC testnet4 or LTC testnet
//! block, the pool earns that block's coinbase, in that coin. It is split
//! as the KSTD lanes' rewards are (`fee::split`: 0.5% dev fund, 0.5% LP
//! fund, the rest by the lane's PPLNS window), held until the parent's
//! coinbase matures, then credited per miner and per coin.
//!
//! Kept apart from the KSTD ledger (its own file beside it), since every
//! amount here is in another coin's base units, paid on another chain, to
//! addresses the miners give for that chain. Integer base units only;
//! rounding as `fee::split` documents (dust to the LP fund).
//!
//! An independent pool's parent ledger (payout plan §4) splits by
//! `FeePolicy::Independent` instead: the operator's fee and the rounding
//! dust in one `operator` balance per coin, nothing to the funds, paid to
//! the operator's fee address on that chain. The file records its mode
//! when it is made and refuses to be read as the other's
//! ([`ParentLedger::from_json_as`]); one from before the modes is the
//! official pool's. An independent pool's file is wrapped
//! (`{"version": 2, "independent": {...}}`), so a `kstd-pool` from before
//! the modes, which would read it as the official pool's and save it back
//! without the operator's fee, refuses it instead (review of 445b87e, M1).
//!
//! A miner who hasn't given an address for a coin keeps a balance in it
//! until they do (ADR 0099). Addresses are given only by a
//! message signed with the miner's KSTD key ([`ParentLedger::register`]),
//! never by a mining login: anyone can log in as any KSTD address, so a
//! login that set addresses would let them redirect someone else's coins
//! (review of part B, finding 1).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::fee::{PoolMode, Split};
use crate::parent_chain::ParentCoin;
use keystead_consensus::LockHash;

/// Blocks before a parent coinbase can be spent: `COINBASE_MATURITY` in
/// both Bitcoin Core's and Litecoin Core's `consensus/consensus.h` (read
/// from their source, not a document). A spend is valid in a block at
/// least this many blocks above the coinbase's; the pool credits once the
/// tip is that far up.
pub const PARENT_COINBASE_MATURITY: u64 = 100;
/// The most found blocks kept: the oldest settled ones go first.
pub const MAX_PARENT_BLOCKS: usize = 10_000;
/// The smallest output a payout makes, in base units: under both chains'
/// relay dust limits for the outputs the pool pays.
pub const DUST: u64 = 1_000;
/// Miners with signed payout addresses on record, at most.
pub const MAX_REGISTERED: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParentState {
    /// Found; its coinbase not yet mature.
    Pending,
    /// Matured on the parent's best chain: credited.
    Credited,
    /// Not on the parent's best chain at maturity: never credited.
    Orphaned,
}

/// A parent block the pool found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentBlock {
    pub coin: ParentCoin,
    /// As the parent's RPC shows it.
    pub hash: String,
    pub height: u64,
    /// The coinbase's value, in the coin's base units.
    pub reward: u64,
    pub dev: u64,
    pub lp: u64,
    /// An independent pool's operator fee (0, and absent from the file, for
    /// the official pool).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub operator: u64,
    /// Each miner's part, by their KSTD lock (hex): miners are known by
    /// their KSTD address on every lane.
    pub miners: BTreeMap<String, u64>,
    pub state: ParentState,
}

/// What the parent chain says, as settling needs it.
pub trait ParentView {
    fn height(&self) -> Result<u64, String>;
    /// The hash at `height` on the best chain, as RPC shows it.
    fn hash_at(&self, height: u64) -> Result<Option<String>, String>;
}

impl ParentView for crate::parent_chain::ParentRpc {
    fn height(&self) -> Result<u64, String> {
        crate::parent_chain::ParentRpc::height(self)
    }
    fn hash_at(&self, height: u64) -> Result<Option<String>, String> {
        crate::parent_chain::ParentRpc::hash_at(self, height)
    }
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// The version of an independent pool's parent ledger file. An official
/// pool's file stays as it was (no version: version 1), so older binaries
/// still read it; an independent pool's is wrapped under
/// [`IndependentFile`]'s `independent` key, so it has none of the fields
/// an older binary requires (`blocks`, `balances`, `funds`, `addresses`)
/// and that binary refuses it as malformed.
pub const INDEPENDENT_FILE_VERSION: u32 = 2;

/// An independent pool's parent ledger as saved.
#[derive(Serialize)]
struct IndependentFile<'a> {
    version: u32,
    independent: &'a ParentLedger,
}

/// ... and as read back: nothing else beside it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndependentFileIn {
    version: u32,
    independent: ParentLedger,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentLedger {
    /// Which pool this ledger is, fixed when it is made (absent in files
    /// from before the modes: the official pool's).
    #[serde(default)]
    pub mode: PoolMode,
    pub blocks: Vec<ParentBlock>,
    /// Matured, unpaid: per coin, per miner (KSTD lock, hex).
    pub balances: BTreeMap<ParentCoin, BTreeMap<String, u64>>,
    /// Matured, unpaid: per coin, the dev and LP funds' parts (the
    /// official pool).
    pub funds: BTreeMap<ParentCoin, (u64, u64)>,
    /// Matured, unpaid: per coin, the operator's fee (an independent pool).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub operator: BTreeMap<ParentCoin, u64>,
    /// Each miner's payout address per coin, as their signed message gave
    /// it (checked for that coin's network before it is kept).
    pub addresses: BTreeMap<ParentCoin, BTreeMap<String, String>>,
    /// Per miner (KSTD lock, hex): the time in their latest signed message
    /// (a message no later than it is refused, so an old one can't be
    /// replayed), and the hash of the token that reads their parent coins'
    /// figures.
    #[serde(default)]
    pub registered: BTreeMap<String, Registration>,
    /// Payout plans reserved and not yet recorded as paid, by number.
    #[serde(default)]
    pub plans: BTreeMap<u64, ParentPlan>,
    #[serde(default)]
    pub next_plan: u64,
    /// Per coin, a merge of the pool address's small coins sent and not yet
    /// settled: its fee is already charged to the miners (as on KSTD, ADR
    /// 0099), recorded before it is sent so a retry can't charge again.
    #[serde(default)]
    pub merges: BTreeMap<ParentCoin, ParentMerge>,
}

/// A merge of the pool address's coins into one, sent and not yet seen in
/// a block (or seen never to have gone through).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentMerge {
    /// As the parent's RPC shows it.
    pub txid: String,
    /// The coins it spends: (txid as RPC shows it, output index).
    pub inputs: Vec<(String, u32)>,
    /// Its network fee, in base units.
    pub fee: u64,
    /// What each miner (KSTD lock, hex) was charged for it: adds up to `fee`.
    pub charged: BTreeMap<String, u64>,
    /// The signed transaction, so a merge the node dropped can be sent
    /// again rather than refunded while peers may still mine it.
    #[serde(default)]
    pub hex: String,
}

/// A miner's latest signed payout addresses, as [`ParentLedger::register`]
/// recorded them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    /// The time the message carried (seconds since 1970).
    pub time: u64,
    /// SHA-256 of the read token, hex: the token itself is only ever with
    /// the miner's wallet.
    pub token_hash: String,
}

/// Who a payout output pays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Payee {
    /// A miner, by KSTD lock (hex).
    Miner(String),
    DevFund,
    LpFund,
    /// An independent pool's operator, at its fee address on that chain.
    Operator,
}

/// One output of a parent payout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanOutput {
    pub payee: Payee,
    /// The address on the parent chain.
    pub address: String,
    /// What it is owed, in base units (before its part of the network fee,
    /// for a miner).
    pub amount: u64,
}

/// A batch payout in one parent coin: what it pays, reserved out of the
/// balances when it is made so it is never paid twice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentPlan {
    pub id: u64,
    pub coin: ParentCoin,
    pub outputs: Vec<PlanOutput>,
    pub total: u64,
    /// Once handed to the parent's node: the transaction and the coins it
    /// spends, recorded before it is sent.
    pub sent: Option<SentPlan>,
    /// The coins an earlier send of this plan spent, kept by `unsend`: a
    /// new send must spend them too, so the two transactions conflict and
    /// at most one is ever mined, even if the first still sits in other
    /// nodes' mempools (review of part B, finding 3).
    #[serde(default)]
    pub conflicts: Vec<(String, u32)>,
    /// The txids of earlier sends `unsend` set aside: one of them may still
    /// be mined, and then the plan is paid (re-review of part B, M1).
    #[serde(default)]
    pub earlier: Vec<String>,
    /// Change too small to keep that the plan's transaction gives to the
    /// network fee, taken from the LP fund's part (an independent pool's:
    /// the operator's) when the plan is recorded paid: a loss the LP fund
    /// bears, at most `DUST - 1` (ADR 0111). The same for
    /// every send of the plan: a resend spends exactly the same coins.
    #[serde(default)]
    pub burned: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentPlan {
    /// As the parent's RPC shows it.
    pub txid: String,
    /// The coins it spends: (txid as RPC shows it, output index).
    pub inputs: Vec<(String, u32)>,
    pub fee: u64,
    /// See [`ParentPlan::burned`].
    #[serde(default)]
    pub burned: u64,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParentLedgerError {
    #[error("this parent block is already in the ledger")]
    Duplicate,
    #[error("the split doesn't add up to the reward")]
    BadSplit,
    #[error("nothing is owed at or over the threshold to anyone with an address")]
    NothingToPay,
    #[error("there is no payout plan {0} waiting")]
    NoSuchPlan(u64),
    #[error(
        "payout plan {0} was already sent: record it with `paid` once it is in a block, or `unsend` it if the node shows it never went through"
    )]
    AlreadySent(u64),
    #[error("payout plan {0} hasn't been sent")]
    NotSent(u64),
    #[error("payout plan {0} was sent before and may still be mined: send it again (it spends the same coins) rather than releasing it")]
    SentBefore(u64),
    #[error("a resend of plan {0} must give the same dust to the fee as the first send")]
    BurnedChanged(u64),
    #[error("the LP fund's part can't cover the {0} units of dust the plan gives to the fee")]
    BurnedTooMuch(u64),
    #[error("a {0} plan is already waiting: pay or release it first")]
    PlanWaiting(&'static str),
    #[error("the record of found blocks is full of blocks still maturing")]
    Full,
    #[error("a later signed message is already on record")]
    StaleRegistration,
    #[error("too many miners have registered addresses")]
    TooManyRegistered,
    #[error("the plan numbers have run out")]
    PlanNumbers,
    #[error("a {0} merge is waiting to be settled: pay or merge again once it is in a block")]
    MergeWaiting(&'static str),
    #[error("the parent ledger is an {ledger} pool's, not an {wanted} pool's: a pool never switches mode mid-ledger")]
    WrongMode {
        ledger: &'static str,
        wanted: &'static str,
    },
    #[error("the miners' {0} balances can't cover the merge's fee")]
    MergeFee(&'static str),
}

impl ParentLedger {
    /// A new, empty parent ledger for a pool in `mode`.
    pub fn new(mode: PoolMode) -> ParentLedger {
        ParentLedger {
            mode,
            ..ParentLedger::default()
        }
    }

    fn check_mode(&self, wanted: PoolMode) -> Result<(), ParentLedgerError> {
        if self.mode != wanted {
            return Err(ParentLedgerError::WrongMode {
                ledger: self.mode.name(),
                wanted: wanted.name(),
            });
        }
        Ok(())
    }

    /// What the part that bears dust given to a payout's fee holds for
    /// `coin`: the LP fund's (ADR 0111), or an independent pool's operator's.
    pub fn dust_payer_owed(&self, coin: ParentCoin) -> u64 {
        match self.mode {
            PoolMode::Official => self.funds.get(&coin).map_or(0, |f| f.1),
            PoolMode::Independent => self.operator.get(&coin).copied().unwrap_or(0),
        }
    }

    fn take_dust(&mut self, coin: ParentCoin, burned: u64) {
        match self.mode {
            PoolMode::Official => {
                let f = self.funds.entry(coin).or_default();
                f.1 = f.1.saturating_sub(burned);
            }
            PoolMode::Independent => {
                let o = self.operator.entry(coin).or_default();
                *o = o.saturating_sub(burned);
            }
        }
    }

    /// Records a block found, with its reward's split. Refused for a split
    /// of the other mode's kind.
    pub fn found(
        &mut self,
        coin: ParentCoin,
        hash: String,
        height: u64,
        reward: u64,
        split: Split<LockHash>,
    ) -> Result<(), ParentLedgerError> {
        if self.blocks.iter().any(|b| b.coin == coin && b.hash == hash) {
            return Err(ParentLedgerError::Duplicate);
        }
        let miners: u128 = split.miners.values().map(|v| u128::from(*v)).sum();
        if miners + u128::from(split.dev) + u128::from(split.lp) + u128::from(split.operator)
            != u128::from(reward)
        {
            return Err(ParentLedgerError::BadSplit);
        }
        let funds = split.dev != 0 || split.lp != 0;
        if (self.mode == PoolMode::Independent && funds)
            || (self.mode == PoolMode::Official && split.operator != 0)
        {
            return Err(ParentLedgerError::WrongMode {
                ledger: self.mode.name(),
                wanted: if funds { "official" } else { "independent" },
            });
        }
        if self.blocks.len() >= MAX_PARENT_BLOCKS {
            if let Some(i) = self
                .blocks
                .iter()
                .position(|b| b.state != ParentState::Pending)
            {
                self.blocks.remove(i);
            } else {
                // Every block kept still pending: refuse rather than grow
                // without bound (its duplicate check needs them kept).
                return Err(ParentLedgerError::Full);
            }
        }
        self.blocks.push(ParentBlock {
            coin,
            hash,
            height,
            reward,
            dev: split.dev,
            lp: split.lp,
            operator: split.operator,
            miners: split
                .miners
                .into_iter()
                .map(|(k, v)| (hex::encode(k.0), v))
                .collect(),
            state: ParentState::Pending,
        });
        Ok(())
    }

    /// Settles `coin`'s pending blocks against its chain: a block whose
    /// coinbase has matured is credited if the best chain still has it at
    /// its height, and orphaned if not. The chain is asked first; nothing
    /// changes on an error.
    pub fn settle(&mut self, coin: ParentCoin, view: &dyn ParentView) -> Result<usize, String> {
        let tip = view.height()?;
        let mut answers = Vec::new();
        for (i, b) in self.blocks.iter().enumerate() {
            if b.coin != coin || b.state != ParentState::Pending {
                continue;
            }
            if tip < b.height.saturating_add(PARENT_COINBASE_MATURITY) {
                continue;
            }
            let ours = view.hash_at(b.height)?.as_deref() == Some(b.hash.as_str());
            answers.push((i, ours));
        }
        let settled = answers.len();
        for (i, ours) in answers {
            let b = &mut self.blocks[i];
            if ours {
                b.state = ParentState::Credited;
                let balances = self.balances.entry(coin).or_default();
                for (miner, amount) in &b.miners {
                    let owed = balances.entry(miner.clone()).or_default();
                    *owed = owed.saturating_add(*amount);
                }
                let funds = self.funds.entry(coin).or_default();
                funds.0 = funds.0.saturating_add(b.dev);
                funds.1 = funds.1.saturating_add(b.lp);
                if b.operator > 0 {
                    let o = self.operator.entry(coin).or_default();
                    *o = o.saturating_add(b.operator);
                }
            } else {
                b.state = ParentState::Orphaned;
            }
        }
        Ok(settled)
    }

    /// Records the payout addresses in `miner`'s signed message (the
    /// signature and each address's network already checked by the
    /// caller): each coin's address is set, or cleared when the message
    /// gives none. Refused unless `time` is later than the last message on
    /// record, so an old message can't be replayed.
    pub fn register(
        &mut self,
        miner: LockHash,
        time: u64,
        addresses: &[(ParentCoin, Option<String>)],
        token_hash: String,
    ) -> Result<(), ParentLedgerError> {
        let key = hex::encode(miner.0);
        match self.registered.get(&key) {
            Some(r) if r.time >= time => return Err(ParentLedgerError::StaleRegistration),
            None if self.registered.len() >= MAX_REGISTERED => {
                return Err(ParentLedgerError::TooManyRegistered)
            }
            _ => {}
        }
        for (coin, address) in addresses {
            let book = self.addresses.entry(*coin).or_default();
            match address {
                Some(a) => {
                    book.insert(key.clone(), a.clone());
                }
                None => {
                    book.remove(&key);
                }
            }
        }
        self.registered
            .insert(key, Registration { time, token_hash });
        Ok(())
    }

    /// Whether `token_hash` reads `miner`'s parent coins' figures.
    pub fn token_matches(&self, miner: &LockHash, token_hash: &str) -> bool {
        self.registered
            .get(&hex::encode(miner.0))
            .is_some_and(|r| r.token_hash == token_hash)
    }

    /// Everything `coin` owes: matured balances, the funds' parts, and
    /// plans reserved but not yet recorded as paid.
    pub fn owed(&self, coin: ParentCoin) -> u64 {
        let miners: u64 = self
            .balances
            .get(&coin)
            .map_or(0, |b| b.values().fold(0u64, |s, v| s.saturating_add(*v)));
        let (dev, lp) = self.funds.get(&coin).copied().unwrap_or_default();
        let operator = self.operator.get(&coin).copied().unwrap_or(0);
        let planned = self
            .plans
            .values()
            .filter(|p| p.coin == coin)
            .fold(0u64, |s, p| s.saturating_add(p.total));
        miners
            .saturating_add(dev)
            .saturating_add(lp)
            .saturating_add(operator)
            .saturating_add(planned)
    }

    /// What `coin`'s miners are owed in matured balances (not the funds',
    /// nor what plans hold): what a merge's fee may be charged to.
    pub fn miners_owed(&self, coin: ParentCoin) -> u64 {
        self.balances
            .get(&coin)
            .map_or(0, |b| b.values().fold(0u64, |s, v| s.saturating_add(*v)))
    }

    /// Records a merge about to be sent and charges its `fee` to `coin`'s
    /// miners by balance (rounded down, the remainder from the largest
    /// balance, so the parts add up to `fee` exactly), never to the funds
    /// (ADR 0099 #3). Refused while a plan or another merge for the coin
    /// waits: a plan's coins and a merge's must never be the same ones.
    pub fn begin_merge(
        &mut self,
        coin: ParentCoin,
        txid: String,
        inputs: Vec<(String, u32)>,
        fee: u64,
        hex: String,
    ) -> Result<(), ParentLedgerError> {
        if self.merges.contains_key(&coin) {
            return Err(ParentLedgerError::MergeWaiting(coin.ticker()));
        }
        if self.plans.values().any(|p| p.coin == coin) {
            return Err(ParentLedgerError::PlanWaiting(coin.ticker()));
        }
        let sum = self.miners_owed(coin);
        if sum < fee {
            return Err(ParentLedgerError::MergeFee(coin.ticker()));
        }
        let mut balances = self.balances.get(&coin).cloned().unwrap_or_default();
        let mut charged = BTreeMap::new();
        if fee > 0 {
            for (miner, balance) in &balances {
                let part = (u128::from(fee) * u128::from(*balance) / u128::from(sum)) as u64;
                charged.insert(miner.clone(), part);
            }
            let taken: u64 = charged.values().sum();
            let largest = balances
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(m, _)| m.clone())
                .ok_or(ParentLedgerError::MergeFee(coin.ticker()))?;
            let part = charged.entry(largest.clone()).or_default();
            *part += fee - taken;
            for (miner, part) in &charged {
                let b = balances
                    .get_mut(miner)
                    .filter(|b| **b >= *part)
                    .ok_or(ParentLedgerError::MergeFee(coin.ticker()))?;
                *b -= part;
            }
            charged.retain(|_, p| *p > 0);
            balances.retain(|_, b| *b > 0);
        }
        self.balances.insert(coin, balances);
        self.merges.insert(
            coin,
            ParentMerge {
                txid,
                inputs,
                fee,
                charged,
                hex,
            },
        );
        Ok(())
    }

    /// `coin`'s waiting merge is settled: in a block, it is only forgotten;
    /// if the chain shows it never went through, each miner gets back
    /// exactly what it was charged. Returns what was given back.
    pub fn end_merge(&mut self, coin: ParentCoin, went_through: bool) -> u64 {
        let Some(merge) = self.merges.remove(&coin) else {
            return 0;
        };
        if went_through {
            return 0;
        }
        let balances = self.balances.entry(coin).or_default();
        let mut back = 0u64;
        for (miner, part) in merge.charged {
            let b = balances.entry(miner).or_default();
            *b = b.saturating_add(part);
            back = back.saturating_add(part);
        }
        back
    }

    /// Reserves a payout plan for `coin`: every miner owed at least
    /// `threshold` who has given an address, and the funds' parts if their
    /// addresses are known (otherwise those stay owed: the fund addresses
    /// on each chain are the owner's to give, DECISION #7). What the plan
    /// pays leaves the balances now, so making another can't pay it again.
    /// One plan per coin at a time. The official pool's only.
    pub fn plan(
        &mut self,
        coin: ParentCoin,
        threshold: u64,
        dev_fund: Option<&str>,
        lp_fund: Option<&str>,
    ) -> Result<ParentPlan, ParentLedgerError> {
        self.check_mode(PoolMode::Official)?;
        self.make_plan(
            coin,
            threshold,
            &[(Payee::DevFund, dev_fund), (Payee::LpFund, lp_fund)],
        )
    }

    /// An independent pool's plan for `coin`: as [`ParentLedger::plan`],
    /// with the operator's fee to `operator` (its fee address on that
    /// chain) in place of the funds' parts.
    pub fn plan_independent(
        &mut self,
        coin: ParentCoin,
        threshold: u64,
        operator: &str,
    ) -> Result<ParentPlan, ParentLedgerError> {
        self.check_mode(PoolMode::Independent)?;
        self.make_plan(coin, threshold, &[(Payee::Operator, Some(operator))])
    }

    /// What the fee part `payee` (not a miner) is owed in `coin`.
    fn fee_owed(&mut self, coin: ParentCoin, payee: &Payee) -> Option<&mut u64> {
        match payee {
            Payee::DevFund => Some(&mut self.funds.entry(coin).or_default().0),
            Payee::LpFund => Some(&mut self.funds.entry(coin).or_default().1),
            Payee::Operator => Some(self.operator.entry(coin).or_default()),
            Payee::Miner(_) => None,
        }
    }

    fn make_plan(
        &mut self,
        coin: ParentCoin,
        threshold: u64,
        fees: &[(Payee, Option<&str>)],
    ) -> Result<ParentPlan, ParentLedgerError> {
        if self.plans.values().any(|p| p.coin == coin) {
            return Err(ParentLedgerError::PlanWaiting(coin.ticker()));
        }
        let addresses = self.addresses.get(&coin).cloned().unwrap_or_default();
        let mut outputs = Vec::new();
        if let Some(balances) = self.balances.get(&coin) {
            for (miner, amount) in balances {
                if *amount >= threshold.max(1) {
                    if let Some(address) = addresses.get(miner) {
                        outputs.push(PlanOutput {
                            payee: Payee::Miner(miner.clone()),
                            address: address.clone(),
                            amount: *amount,
                        });
                    }
                }
            }
        }
        // A fee part too small to be an output stays owed until it grows
        // (review of part B, finding 5).
        for (payee, address) in fees {
            let owed = match payee {
                Payee::DevFund => self.funds.get(&coin).map_or(0, |f| f.0),
                Payee::LpFund => self.funds.get(&coin).map_or(0, |f| f.1),
                Payee::Operator => self.operator.get(&coin).copied().unwrap_or(0),
                Payee::Miner(_) => 0,
            };
            if let (Some(address), true) = (address, owed >= DUST) {
                outputs.push(PlanOutput {
                    payee: payee.clone(),
                    address: address.to_string(),
                    amount: owed,
                });
            }
        }
        if !outputs.iter().any(|o| matches!(o.payee, Payee::Miner(_))) {
            return Err(ParentLedgerError::NothingToPay);
        }
        // Reserved: out of the balances.
        for o in &outputs {
            match &o.payee {
                Payee::Miner(m) => {
                    if let Some(b) = self.balances.get_mut(&coin) {
                        b.remove(m);
                    }
                }
                fee => {
                    if let Some(owed) = self.fee_owed(coin, fee) {
                        *owed = 0;
                    }
                }
            }
        }
        let id = self.next_plan;
        let next = id.checked_add(1).ok_or(ParentLedgerError::PlanNumbers)?;
        if self.plans.contains_key(&id) {
            return Err(ParentLedgerError::PlanNumbers);
        }
        self.next_plan = next;
        let total = outputs.iter().fold(0u64, |s, o| s.saturating_add(o.amount));
        let plan = ParentPlan {
            id,
            coin,
            outputs,
            total,
            sent: None,
            conflicts: Vec::new(),
            earlier: Vec::new(),
            burned: 0,
        };
        self.plans.insert(id, plan.clone());
        Ok(plan)
    }

    /// Puts a plan never sent back into the balances.
    pub fn release(&mut self, id: u64) -> Result<ParentPlan, ParentLedgerError> {
        let plan = self
            .plans
            .get(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        if plan.sent.is_some() {
            return Err(ParentLedgerError::AlreadySent(id));
        }
        // Sent once: that transaction may still be mined from another
        // node's mempool, so its amounts can't go back to be paid again by
        // another plan. It can only be sent again, spending the same coins.
        if !plan.conflicts.is_empty() {
            return Err(ParentLedgerError::SentBefore(id));
        }
        let plan = self
            .plans
            .remove(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        for o in &plan.outputs {
            match &o.payee {
                Payee::Miner(m) => {
                    let b = self
                        .balances
                        .entry(plan.coin)
                        .or_default()
                        .entry(m.clone())
                        .or_default();
                    *b = b.saturating_add(o.amount);
                }
                fee => {
                    if let Some(owed) = self.fee_owed(plan.coin, fee) {
                        *owed = owed.saturating_add(o.amount);
                    }
                }
            }
        }
        Ok(plan)
    }

    /// Records a plan as sent, before it is handed to the node.
    pub fn mark_sent(&mut self, id: u64, sent: SentPlan) -> Result<(), ParentLedgerError> {
        let plan = self
            .plans
            .get_mut(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        if plan.sent.is_some() {
            return Err(ParentLedgerError::AlreadySent(id));
        }
        if !plan.conflicts.is_empty() && sent.burned != plan.burned {
            return Err(ParentLedgerError::BurnedChanged(id));
        }
        let coin = plan.coin;
        let lp = self.dust_payer_owed(coin);
        if sent.burned > lp {
            return Err(ParentLedgerError::BurnedTooMuch(sent.burned));
        }
        let plan = self
            .plans
            .get_mut(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        plan.burned = sent.burned;
        plan.sent = Some(sent);
        Ok(())
    }

    /// A sent plan the node never took: it can be sent again (spending the
    /// same coins, kept in `conflicts`) or released.
    pub fn unsend(&mut self, id: u64) -> Result<SentPlan, ParentLedgerError> {
        let plan = self
            .plans
            .get_mut(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        let sent = plan.sent.take().ok_or(ParentLedgerError::NotSent(id))?;
        for input in &sent.inputs {
            if !plan.conflicts.contains(input) {
                plan.conflicts.push(input.clone());
            }
        }
        if !plan.earlier.contains(&sent.txid) {
            plan.earlier.push(sent.txid.clone());
        }
        Ok(sent)
    }

    /// The plans for `coin` handed to the node at least once and not yet
    /// recorded paid (sent now, or sent before and set aside by `unsend`).
    pub fn sent_plans(&self, coin: ParentCoin) -> impl Iterator<Item = &ParentPlan> {
        self.plans
            .values()
            .filter(move |p| p.coin == coin && (p.sent.is_some() || !p.conflicts.is_empty()))
    }

    /// A sent plan now in a block: done.
    /// A plan one of whose sends is now in a block: done. A plan set aside
    /// by `unsend` counts too (its earlier send may have been mined after
    /// all); the caller checks the chain first. The dust its transaction
    /// gave to the fee comes off the LP fund's part.
    pub fn paid(&mut self, id: u64) -> Result<ParentPlan, ParentLedgerError> {
        let plan = self
            .plans
            .get(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        if plan.sent.is_none() && plan.conflicts.is_empty() {
            return Err(ParentLedgerError::NotSent(id));
        }
        let (coin, burned) = (plan.coin, plan.burned);
        let lp = self.dust_payer_owed(coin);
        if burned > lp {
            return Err(ParentLedgerError::BurnedTooMuch(burned));
        }
        let plan = self
            .plans
            .remove(&id)
            .ok_or(ParentLedgerError::NoSuchPlan(id))?;
        if burned > 0 {
            self.take_dust(coin, burned);
        }
        Ok(plan)
    }

    /// The ledger as saved: an official pool's as before the modes, an
    /// independent pool's wrapped ([`INDEPENDENT_FILE_VERSION`]).
    pub fn to_json(&self) -> String {
        match self.mode {
            PoolMode::Official => serde_json::to_string_pretty(self),
            PoolMode::Independent => serde_json::to_string_pretty(&IndependentFile {
                version: INDEPENDENT_FILE_VERSION,
                independent: self,
            }),
        }
        .unwrap_or_else(|_| "{}".into())
    }

    /// Reads a saved ledger as [`ParentLedger::from_json`] does, refused
    /// unless it is a `mode` pool's (one from before the modes is the
    /// official pool's).
    pub fn from_json_as(text: &str, mode: PoolMode) -> Result<ParentLedger, String> {
        let ledger = ParentLedger::from_json(text)?;
        ledger.check_mode(mode).map_err(|e| e.to_string())?;
        Ok(ledger)
    }

    /// Reads a saved ledger, checking what the code relies on (review of
    /// part B, finding 6): each plan filed under its own number, adding up
    /// to its total, the next number past them all, and no address on
    /// record without a signed message behind it.
    pub fn from_json(text: &str) -> Result<ParentLedger, String> {
        let malformed = |e: serde_json::Error| format!("the parent ledger is malformed: {e}");
        let value: serde_json::Value = serde_json::from_str(text).map_err(malformed)?;
        let mut ledger: ParentLedger = if value.get("independent").is_some() {
            let file: IndependentFileIn = serde_json::from_value(value).map_err(malformed)?;
            if file.version != INDEPENDENT_FILE_VERSION
                || file.independent.mode != PoolMode::Independent
            {
                return Err(format!(
                    "the parent ledger is malformed: an independent pool's file is version \
                     {INDEPENDENT_FILE_VERSION} and says so inside"
                ));
            }
            file.independent
        } else {
            let ledger: ParentLedger = serde_json::from_value(value).map_err(malformed)?;
            // Unwrapped, an independent pool's file would read on a
            // binary from before the modes as the official pool's.
            if ledger.mode != PoolMode::Official {
                return Err(
                    "the parent ledger is malformed: an independent pool's file must be \
                     wrapped, as this version writes it"
                        .into(),
                );
            }
            ledger
        };
        for (id, plan) in &ledger.plans {
            if plan.id != *id {
                return Err(format!(
                    "the parent ledger files plan {} under {id}",
                    plan.id
                ));
            }
            let sum = plan
                .outputs
                .iter()
                .try_fold(0u64, |s, o| s.checked_add(o.amount));
            if sum != Some(plan.total) {
                return Err(format!(
                    "parent plan {id}'s outputs don't add up to its total"
                ));
            }
            if *id >= ledger.next_plan {
                return Err(format!(
                    "parent plan {id} is at or past the next plan number"
                ));
            }
        }
        for (coin, merge) in &ledger.merges {
            let sum = merge
                .charged
                .values()
                .try_fold(0u64, |s, v| s.checked_add(*v));
            if sum != Some(merge.fee)
                || merge.inputs.len() < 2
                || merge.inputs.len() > crate::parent_payout::MAX_INPUTS
            {
                return Err(format!(
                    "the parent ledger's {} merge doesn't add up",
                    coin.ticker()
                ));
            }
        }
        // Neither mode holds the other's fees.
        let fees = match ledger.mode {
            PoolMode::Official => {
                ledger.operator.values().any(|v| *v != 0)
                    || ledger.blocks.iter().any(|b| b.operator != 0)
            }
            PoolMode::Independent => {
                ledger.funds.values().any(|f| *f != (0, 0))
                    || ledger.blocks.iter().any(|b| b.dev != 0 || b.lp != 0)
            }
        };
        // ... nor do its waiting plans pay them (review of 445b87e, L1).
        let foreign = |p: &Payee| match ledger.mode {
            PoolMode::Official => *p == Payee::Operator,
            PoolMode::Independent => matches!(p, Payee::DevFund | Payee::LpFund),
        };
        let fees = fees
            || ledger
                .plans
                .values()
                .any(|plan| plan.outputs.iter().any(|o| foreign(&o.payee)));
        if fees {
            return Err(format!(
                "the parent ledger holds fees an {} pool doesn't take",
                ledger.mode.name()
            ));
        }
        if ledger.blocks.len() > MAX_PARENT_BLOCKS || ledger.registered.len() > MAX_REGISTERED {
            return Err("the parent ledger holds more than it can".into());
        }
        // Addresses from before they had to be signed are not trusted.
        let registered = ledger.registered.clone();
        for book in ledger.addresses.values_mut() {
            book.retain(|miner, _| registered.contains_key(miner));
        }
        Ok(ledger)
    }

    /// Saved to `path` as the KSTD ledger is: a new file, flushed, renamed
    /// over the old one.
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
}

/// Where the parent ledger is kept beside the KSTD ledger at `path`.
pub fn path_beside(path: &std::path::Path) -> std::path::PathBuf {
    let mut name = path.file_stem().unwrap_or_default().to_os_string();
    name.push(".parents.json");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fee;

    struct Chain {
        tip: u64,
        hashes: BTreeMap<u64, String>,
    }

    impl ParentView for Chain {
        fn height(&self) -> Result<u64, String> {
            Ok(self.tip)
        }
        fn hash_at(&self, height: u64) -> Result<Option<String>, String> {
            Ok(self.hashes.get(&height).cloned())
        }
    }

    fn split(reward: u64) -> Split<LockHash> {
        fee::split(reward, &[(LockHash([1; 32]), 3), (LockHash([2; 32]), 1)])
    }

    #[test]
    fn a_block_matures_into_balances_and_the_funds_parts() {
        let mut l = ParentLedger::default();
        l.found(
            ParentCoin::Btc,
            "aa".into(),
            10,
            5_000_000_000,
            split(5_000_000_000),
        )
        .unwrap();
        assert_eq!(
            l.found(
                ParentCoin::Btc,
                "aa".into(),
                10,
                5_000_000_000,
                split(5_000_000_000)
            ),
            Err(ParentLedgerError::Duplicate)
        );
        let mut chain = Chain {
            tip: 109,
            hashes: [(10, "aa".to_string())].into(),
        };
        // One block short of maturity: nothing yet.
        assert_eq!(l.settle(ParentCoin::Btc, &chain).unwrap(), 0);
        assert_eq!(l.owed(ParentCoin::Btc), 0);
        chain.tip = 110;
        assert_eq!(l.settle(ParentCoin::Btc, &chain).unwrap(), 1);
        assert_eq!(l.blocks[0].state, ParentState::Credited);
        // Every base unit accounted for: the 1% to the funds, the rest by
        // weight (3 : 1).
        assert_eq!(l.owed(ParentCoin::Btc), 5_000_000_000);
        let (dev, lp) = l.funds[&ParentCoin::Btc];
        assert_eq!(dev, 25_000_000);
        assert_eq!(lp, 25_000_000);
        let b = &l.balances[&ParentCoin::Btc];
        assert_eq!(b[&hex::encode([1u8; 32])], 3_712_500_000);
        assert_eq!(b[&hex::encode([2u8; 32])], 1_237_500_000);
        // Settled once only, and another coin's chain doesn't touch it.
        assert_eq!(l.settle(ParentCoin::Btc, &chain).unwrap(), 0);
        assert_eq!(l.owed(ParentCoin::Ltc), 0);
    }

    #[test]
    fn a_block_the_chain_lost_is_orphaned_and_never_credited() {
        let mut l = ParentLedger::default();
        l.found(
            ParentCoin::Ltc,
            "bb".into(),
            7,
            1_250_000_000,
            split(1_250_000_000),
        )
        .unwrap();
        let chain = Chain {
            tip: 500,
            hashes: [(7, "cc".to_string())].into(),
        };
        assert_eq!(l.settle(ParentCoin::Ltc, &chain).unwrap(), 1);
        assert_eq!(l.blocks[0].state, ParentState::Orphaned);
        assert_eq!(l.owed(ParentCoin::Ltc), 0);
    }

    #[test]
    fn a_split_that_doesnt_add_up_is_refused() {
        let mut l = ParentLedger::default();
        assert_eq!(
            l.found(ParentCoin::Btc, "aa".into(), 1, 1000, split(999)),
            Err(ParentLedgerError::BadSplit)
        );
    }

    /// A ledger with one credited BTC block: miner 1 owed 3,712,500,000,
    /// miner 2 owed 1,237,500,000, the funds 25,000,000 each.
    fn credited() -> ParentLedger {
        let mut l = ParentLedger::default();
        l.found(
            ParentCoin::Btc,
            "aa".into(),
            10,
            5_000_000_000,
            split(5_000_000_000),
        )
        .unwrap();
        let chain = Chain {
            tip: 110,
            hashes: [(10, "aa".to_string())].into(),
        };
        l.settle(ParentCoin::Btc, &chain).unwrap();
        l
    }

    #[test]
    fn a_plan_pays_miners_with_addresses_and_reserves_what_it_pays() {
        let mut l = credited();
        // Nobody has given an address yet: nothing to pay.
        assert_eq!(
            l.plan(ParentCoin::Btc, 1, None, None),
            Err(ParentLedgerError::NothingToPay)
        );
        l.register(
            LockHash([1; 32]),
            1,
            &[(ParentCoin::Btc, Some("tb1qminer1".into()))],
            "t".into(),
        )
        .unwrap();
        let owed = l.owed(ParentCoin::Btc);
        let plan = l.plan(ParentCoin::Btc, 1, Some("tb1qdev"), None).unwrap();
        // Miner 1 and the dev fund; miner 2 (no address) and the LP fund
        // (no address given) stay owed.
        assert_eq!(plan.outputs.len(), 2);
        assert_eq!(plan.total, 3_712_500_000 + 25_000_000);
        assert_eq!(l.owed(ParentCoin::Btc), owed, "reserved, still owed");
        assert_eq!(
            l.balances[&ParentCoin::Btc].get(&hex::encode([1u8; 32])),
            None
        );
        // One plan per coin at a time.
        assert_eq!(
            l.plan(ParentCoin::Btc, 1, None, None),
            Err(ParentLedgerError::PlanWaiting("BTC"))
        );
        // Released: back in the balances, as before.
        let before_release = l.clone();
        l.release(plan.id).unwrap();
        assert_eq!(l.balances, credited_with_address().balances);
        assert_eq!(l.funds, credited_with_address().funds);
        assert_ne!(l, before_release);
    }

    #[test]
    fn a_merge_fee_is_charged_to_the_miners_by_balance_and_given_back_if_it_never_went_through() {
        let mut l = credited();
        let btc = ParentCoin::Btc;
        let (m1, m2) = (hex::encode([1u8; 32]), hex::encode([2u8; 32]));
        let owed = l.owed(btc);
        let funds = l.funds[&btc];
        // 3:1 balances: 1,001 splits 750 / 250, and the 1 left over comes
        // from the larger balance.
        l.begin_merge(
            btc,
            "ab".into(),
            vec![("cd".into(), 0)],
            1_001,
            String::new(),
        )
        .unwrap();
        let merge = l.merges[&btc].clone();
        assert_eq!(merge.charged[&m1], 751);
        assert_eq!(merge.charged[&m2], 250);
        assert_eq!(merge.charged.values().sum::<u64>(), 1_001);
        assert_eq!(l.owed(btc), owed - 1_001, "the fee leaves what is owed");
        assert_eq!(l.funds[&btc], funds, "never the funds'");
        // One at a time, and never beside a plan.
        assert_eq!(
            l.begin_merge(btc, "ef".into(), vec![], 1, String::new()),
            Err(ParentLedgerError::MergeWaiting("BTC"))
        );
        // Never went through: each gets back exactly what it paid.
        assert_eq!(l.end_merge(btc, false), 1_001);
        assert_eq!(l.owed(btc), owed);
        assert_eq!(l.balances, credited().balances);
        assert!(l.merges.is_empty());
        // In a block: only forgotten.
        l.begin_merge(btc, "ab".into(), two(), 4, String::new())
            .unwrap();
        assert_eq!(l.end_merge(btc, true), 0);
        assert_eq!(l.owed(btc), owed - 4);
        assert_eq!(l.end_merge(btc, true), 0, "nothing waiting");
    }

    #[test]
    fn a_merge_is_refused_beside_a_plan_or_past_what_the_miners_hold() {
        let mut l = credited_with_address();
        let btc = ParentCoin::Btc;
        let miners = l.miners_owed(btc);
        assert_eq!(miners, 3_712_500_000 + 1_237_500_000);
        assert_eq!(
            l.begin_merge(btc, "ab".into(), vec![], miners + 1, String::new()),
            Err(ParentLedgerError::MergeFee("BTC"))
        );
        let plan = l.plan(btc, 1, None, None).unwrap();
        assert_eq!(
            l.begin_merge(btc, "ab".into(), vec![], 1, String::new()),
            Err(ParentLedgerError::PlanWaiting("BTC"))
        );
        l.release(plan.id).unwrap();
        // Another coin's merge doesn't stand in the way.
        assert_eq!(
            l.begin_merge(ParentCoin::Ltc, "ab".into(), vec![], 1, String::new()),
            Err(ParentLedgerError::MergeFee("LTC"))
        );
        l.begin_merge(btc, "ab".into(), two(), 1, String::new())
            .unwrap();
        // Kept, and checked when read back.
        let back = ParentLedger::from_json(&l.to_json()).unwrap();
        assert_eq!(back.merges, l.merges);
        let mut bad = l.clone();
        bad.merges.get_mut(&btc).unwrap().fee = 2;
        assert!(ParentLedger::from_json(&bad.to_json()).is_err());
        let mut bad = l.clone();
        bad.merges.get_mut(&btc).unwrap().inputs.clear();
        assert!(ParentLedger::from_json(&bad.to_json()).is_err());
    }

    fn two() -> Vec<(String, u32)> {
        vec![("cd".into(), 0), ("cd".into(), 1)]
    }

    fn credited_with_address() -> ParentLedger {
        let mut l = credited();
        l.register(
            LockHash([1; 32]),
            1,
            &[(ParentCoin::Btc, Some("tb1qminer1".into()))],
            "t".into(),
        )
        .unwrap();
        l
    }

    #[test]
    fn a_sent_plan_is_never_released_or_sent_twice() {
        let mut l = credited_with_address();
        let plan = l.plan(ParentCoin::Btc, 1, None, None).unwrap();
        let sent = SentPlan {
            txid: "ff".into(),
            inputs: vec![("ee".into(), 0)],
            fee: 141,
            burned: 0,
        };
        l.mark_sent(plan.id, sent.clone()).unwrap();
        assert_eq!(
            l.mark_sent(plan.id, sent.clone()),
            Err(ParentLedgerError::AlreadySent(plan.id))
        );
        assert_eq!(
            l.release(plan.id),
            Err(ParentLedgerError::AlreadySent(plan.id))
        );
        // Never went through: unsent, then it can be sent again.
        assert_eq!(l.unsend(plan.id).unwrap(), sent);
        // Set aside, it can still be recorded paid: its send may be mined
        // after all, from another node's mempool (re-review, M1). The
        // caller checks the chain first.
        assert!(l.clone().paid(plan.id).is_ok());
        assert_eq!(l.plans[&plan.id].earlier, vec!["ff".to_string()]);
        l.mark_sent(plan.id, sent).unwrap();
        // In a block: paid, and no longer owed.
        let owed = l.owed(ParentCoin::Btc);
        l.paid(plan.id).unwrap();
        assert_eq!(l.owed(ParentCoin::Btc), owed - plan.total);
        assert_eq!(l.paid(plan.id), Err(ParentLedgerError::NoSuchPlan(plan.id)));
    }

    #[test]
    fn the_ledger_saves_and_reads_back() {
        let mut l = ParentLedger::default();
        l.found(ParentCoin::Btc, "aa".into(), 10, 100_000, split(100_000))
            .unwrap();
        l.register(
            LockHash([1; 32]),
            1,
            &[(ParentCoin::Btc, Some("tb1qexample".into()))],
            "t".into(),
        )
        .unwrap();
        let back = ParentLedger::from_json(&l.to_json()).unwrap();
        assert_eq!(back, l);
        assert!(ParentLedger::from_json("{\"blocks\": 3}").is_err());
        assert_eq!(
            path_beside(std::path::Path::new("/x/pool-ledger.json")),
            std::path::Path::new("/x/pool-ledger.parents.json")
        );
    }

    #[test]
    fn only_a_later_signed_message_changes_the_addresses() {
        let miner = LockHash([1; 32]);
        let mut l = credited();
        l.register(
            miner,
            100,
            &[(ParentCoin::Btc, Some("tb1qmine".into()))],
            "h1".into(),
        )
        .unwrap();
        // The same or an older message again (a replay): refused, nothing
        // changes.
        for time in [100, 99, 0] {
            assert_eq!(
                l.register(
                    miner,
                    time,
                    &[(ParentCoin::Btc, Some("tb1qthief".into()))],
                    "h2".into()
                ),
                Err(ParentLedgerError::StaleRegistration)
            );
        }
        assert_eq!(
            l.addresses[&ParentCoin::Btc][&hex::encode(miner.0)],
            "tb1qmine"
        );
        assert!(l.token_matches(&miner, "h1"));
        assert!(!l.token_matches(&miner, "h2"));
        assert!(!l.token_matches(&LockHash([2; 32]), "h1"));
        // A later one changes them; giving none clears that coin's.
        l.register(miner, 101, &[(ParentCoin::Btc, None)], "h3".into())
            .unwrap();
        assert!(!l.addresses[&ParentCoin::Btc].contains_key(&hex::encode(miner.0)));
        assert!(l.token_matches(&miner, "h3"));
    }

    #[test]
    fn addresses_without_a_signed_message_are_dropped_on_load() {
        let mut l = credited_with_address();
        // As a ledger from before signing was required would hold it.
        l.addresses
            .entry(ParentCoin::Ltc)
            .or_default()
            .insert(hex::encode([2u8; 32]), "tltc1qold".into());
        let back = ParentLedger::from_json(&l.to_json()).unwrap();
        assert_eq!(back.addresses[&ParentCoin::Btc].len(), 1);
        assert!(back.addresses[&ParentCoin::Ltc].is_empty());
    }

    #[test]
    fn a_saved_ledger_that_doesnt_add_up_is_refused() {
        let mut l = credited_with_address();
        let plan = l.plan(ParentCoin::Btc, 1, None, None).unwrap();
        let good = l.to_json();
        assert!(ParentLedger::from_json(&good).is_ok());
        let mut bad = l.clone();
        bad.plans.get_mut(&plan.id).unwrap().total += 1;
        assert!(ParentLedger::from_json(&bad.to_json()).is_err());
        let mut bad = l.clone();
        bad.next_plan = plan.id;
        assert!(ParentLedger::from_json(&bad.to_json()).is_err());
        let mut bad = l.clone();
        let p = bad.plans.remove(&plan.id).unwrap();
        bad.plans.insert(plan.id + 7, p);
        bad.next_plan = plan.id + 8;
        assert!(ParentLedger::from_json(&bad.to_json()).is_err());
        // Plan numbers that would run out are refused, not wrapped.
        let mut l = credited_with_address();
        l.next_plan = u64::MAX;
        assert_eq!(
            l.plan(ParentCoin::Btc, 1, None, None),
            Err(ParentLedgerError::PlanNumbers)
        );
    }

    #[test]
    fn a_fund_part_under_dust_stays_owed() {
        let mut l = credited_with_address();
        l.funds.insert(ParentCoin::Btc, (DUST - 1, DUST));
        let plan = l
            .plan(ParentCoin::Btc, 1, Some("tb1qdev"), Some("tb1qlp"))
            .unwrap();
        assert!(!plan.outputs.iter().any(|o| o.payee == Payee::DevFund));
        assert!(plan.outputs.iter().any(|o| o.payee == Payee::LpFund));
        assert_eq!(l.funds[&ParentCoin::Btc], (DUST - 1, 0));
    }

    #[test]
    fn an_unsent_plan_remembers_the_coins_it_spent() {
        let mut l = credited_with_address();
        let plan = l.plan(ParentCoin::Btc, 1, None, None).unwrap();
        let sent = SentPlan {
            txid: "ff".into(),
            inputs: vec![("ee".into(), 0), ("dd".into(), 1)],
            fee: 141,
            burned: 0,
        };
        l.mark_sent(plan.id, sent.clone()).unwrap();
        l.unsend(plan.id).unwrap();
        l.mark_sent(
            plan.id,
            SentPlan {
                txid: "aa".into(),
                inputs: vec![("ee".into(), 0)],
                fee: 141,
                burned: 0,
            },
        )
        .unwrap();
        l.unsend(plan.id).unwrap();
        assert_eq!(l.plans[&plan.id].conflicts, sent.inputs, "each coin once");
        // Never released: its amounts can't be planned again elsewhere.
        assert_eq!(
            l.release(plan.id),
            Err(ParentLedgerError::SentBefore(plan.id))
        );
    }

    #[test]
    fn dust_given_to_the_fee_comes_off_the_lp_funds_part() {
        let mut l = credited_with_address();
        let plan = l.plan(ParentCoin::Btc, 1, None, None).unwrap();
        let lp = l.funds[&ParentCoin::Btc].1;
        let sent = |burned| SentPlan {
            txid: "ff".into(),
            inputs: vec![("ee".into(), 0)],
            fee: 141,
            burned,
        };
        // More than the LP fund's part: refused.
        assert_eq!(
            l.mark_sent(plan.id, sent(lp + 1)),
            Err(ParentLedgerError::BurnedTooMuch(lp + 1))
        );
        l.mark_sent(plan.id, sent(400)).unwrap();
        // A resend must give the same dust (it spends the same coins).
        l.unsend(plan.id).unwrap();
        assert_eq!(
            l.mark_sent(plan.id, sent(0)),
            Err(ParentLedgerError::BurnedChanged(plan.id))
        );
        l.mark_sent(plan.id, sent(400)).unwrap();
        let owed = l.owed(ParentCoin::Btc);
        l.paid(plan.id).unwrap();
        // Off the books: the plan, and the dust from the LP fund's part.
        assert_eq!(l.funds[&ParentCoin::Btc].1, lp - 400);
        assert_eq!(l.owed(ParentCoin::Btc), owed - plan.total - 400);
    }

    #[test]
    fn a_full_record_of_maturing_blocks_refuses_more() {
        let mut l = ParentLedger::default();
        for i in 0..MAX_PARENT_BLOCKS {
            l.found(
                ParentCoin::Btc,
                format!("{i:x}"),
                10,
                100_000,
                split(100_000),
            )
            .unwrap();
        }
        assert_eq!(
            l.found(ParentCoin::Btc, "new".into(), 10, 100_000, split(100_000)),
            Err(ParentLedgerError::Full)
        );
    }

    /// Payout plan §4.4: an independent pool's parent ledger splits by its
    /// own fee, and its plans pay the operator's fee address, never the
    /// funds; dust a payout gives to the fee comes off the operator's part.
    #[test]
    fn an_independent_parent_ledger_pays_the_operator_not_the_funds() {
        let btc = ParentCoin::Btc;
        let mut l = ParentLedger::new(PoolMode::Independent);
        let fee = fee::FeePolicy::Independent { bp: 100 };
        let weights = [(LockHash([1; 32]), 3), (LockHash([2; 32]), 1)];
        // The official split is refused in it.
        assert!(matches!(
            l.found(btc, "aa".into(), 10, 5_000_000_000, split(5_000_000_000)),
            Err(ParentLedgerError::WrongMode { .. })
        ));
        l.found(
            btc,
            "aa".into(),
            10,
            5_000_000_003,
            fee.split(5_000_000_003, &weights),
        )
        .unwrap();
        let chain = Chain {
            tip: 110,
            hashes: [(10, "aa".to_string())].into(),
        };
        l.settle(btc, &chain).unwrap();
        // 1% is 50,000,000; 4,950,000,003 by 3:1 leaves 1 to the operator.
        assert_eq!(l.operator[&btc], 50_000_001);
        assert_eq!(l.funds.get(&btc).copied().unwrap_or_default(), (0, 0));
        assert_eq!(l.balances[&btc][&hex::encode([1u8; 32])], 3_712_500_002);
        assert_eq!(l.owed(btc), 5_000_000_003);
        l.register(
            LockHash([1; 32]),
            1,
            &[(btc, Some("tb1qminer1".into()))],
            "t".into(),
        )
        .unwrap();
        // The official pool's plan is refused; the operator's pays it.
        assert!(matches!(
            l.plan(btc, 1, Some("tb1qdev"), Some("tb1qlp")),
            Err(ParentLedgerError::WrongMode { .. })
        ));
        let plan = l.plan_independent(btc, 1, "tb1qoperator").unwrap();
        assert_eq!(plan.outputs.len(), 2);
        assert!(!plan
            .outputs
            .iter()
            .any(|o| matches!(o.payee, Payee::DevFund | Payee::LpFund)));
        let op = plan
            .outputs
            .iter()
            .find(|o| o.payee == Payee::Operator)
            .unwrap();
        assert_eq!(
            (op.address.as_str(), op.amount),
            ("tb1qoperator", 50_000_001)
        );
        assert_eq!(l.operator[&btc], 0);
        assert_eq!(l.owed(btc), 5_000_000_003, "reserved, still owed");
        // Released: owed to the operator again.
        l.release(plan.id).unwrap();
        assert_eq!(l.operator[&btc], 50_000_001);
        // A plan without the operator's output: dust off the operator's part.
        l.operator.insert(btc, DUST - 1);
        let plan = l.plan_independent(btc, 1, "tb1qoperator").unwrap();
        assert!(!plan.outputs.iter().any(|o| o.payee == Payee::Operator));
        assert_eq!(l.dust_payer_owed(btc), DUST - 1);
        let sent = SentPlan {
            txid: "ff".into(),
            inputs: vec![("ee".into(), 0)],
            fee: 141,
            burned: 400,
        };
        l.mark_sent(plan.id, sent).unwrap();
        l.paid(plan.id).unwrap();
        assert_eq!(l.operator[&btc], DUST - 1 - 400);
        // Saved and read back as its own mode only.
        let text = l.to_json();
        assert_eq!(
            ParentLedger::from_json_as(&text, PoolMode::Independent).unwrap(),
            l
        );
        assert!(ParentLedger::from_json_as(&text, PoolMode::Official).is_err());
    }

    #[test]
    fn a_parent_ledger_keeps_its_mode_and_an_old_one_is_official() {
        let l = credited_with_address();
        let text = l.to_json();
        assert!(ParentLedger::from_json_as(&text, PoolMode::Official).is_ok());
        let refused = ParentLedger::from_json_as(&text, PoolMode::Independent).unwrap_err();
        assert!(refused.contains("never switches mode"), "{refused}");
        // From before the modes: no "mode" at all.
        let old = text.replace("\"mode\": \"official\",", "");
        assert_ne!(old, text);
        assert_eq!(
            ParentLedger::from_json_as(&old, PoolMode::Official).unwrap(),
            l
        );
        assert!(ParentLedger::from_json_as(&old, PoolMode::Independent).is_err());
        // Relabelled by hand, its fund parts give it away.
        let edited = text.replace("\"mode\": \"official\"", "\"mode\": \"independent\"");
        assert!(ParentLedger::from_json(&edited).is_err());
    }

    /// `ParentLedger` as `kstd-pool` defined it before the modes (445b87e^),
    /// field for field: what an older binary reads a file as.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct BeforeModes {
        blocks: Vec<ParentBlock>,
        balances: BTreeMap<ParentCoin, BTreeMap<String, u64>>,
        funds: BTreeMap<ParentCoin, (u64, u64)>,
        addresses: BTreeMap<ParentCoin, BTreeMap<String, String>>,
        #[serde(default)]
        registered: BTreeMap<String, Registration>,
        #[serde(default)]
        plans: BTreeMap<u64, ParentPlan>,
        #[serde(default)]
        next_plan: u64,
        #[serde(default)]
        merges: BTreeMap<ParentCoin, ParentMerge>,
    }

    /// Review of 445b87e, M1: a binary from before the modes refuses an
    /// independent pool's parent ledger (it would read it as the official
    /// pool's and save it back without the operator's fee), and still reads
    /// an official one. This version reads both, and refuses an
    /// independent ledger saved unwrapped, or wrapped under another version.
    #[test]
    fn an_independent_parent_ledger_is_refused_by_older_binaries() {
        let btc = ParentCoin::Btc;
        let mut independent = ParentLedger::new(PoolMode::Independent);
        independent.operator.insert(btc, 12_345);
        let text = independent.to_json();
        assert!(text.contains("\"version\": 2"), "{text}");
        assert!(serde_json::from_str::<BeforeModes>(&text).is_err());
        assert_eq!(
            ParentLedger::from_json_as(&text, PoolMode::Independent).unwrap(),
            independent
        );
        // The official pool's file is as it was: older binaries read it.
        let official = credited_with_address();
        let text = official.to_json();
        assert!(!text.contains("\"version\""), "{text}");
        let old = serde_json::from_str::<BeforeModes>(&text).unwrap();
        assert_eq!(old.funds, official.funds);
        // Unwrapped, an independent ledger is refused here too ...
        let flat = serde_json::to_string_pretty(&independent).unwrap();
        let refused = ParentLedger::from_json(&flat).unwrap_err();
        assert!(refused.contains("wrapped"), "{refused}");
        // ... as is a wrapper of another version, one around an official
        // ledger, or one with anything beside it.
        let wrapped = independent.to_json();
        assert!(
            ParentLedger::from_json(&wrapped.replace("\"version\": 2", "\"version\": 3")).is_err()
        );
        let around_official = format!(
            "{{\"version\": 2, \"independent\": {}}}",
            ParentLedger::new(PoolMode::Official).to_json()
        );
        assert!(ParentLedger::from_json(&around_official).is_err());
        let extra = wrapped.replacen('{', "{\"funds\": {},", 1);
        assert!(ParentLedger::from_json(&extra).is_err());
    }

    /// Review of 445b87e, L1: a waiting plan paying the other mode's fees
    /// (the operator in an official ledger, a fund in an independent one)
    /// is refused on load.
    #[test]
    fn plans_paying_the_other_modes_fees_are_refused_on_load() {
        let plan = |payee: Payee| ParentPlan {
            id: 0,
            coin: ParentCoin::Btc,
            outputs: vec![PlanOutput {
                payee,
                address: "tb1qsomeone".into(),
                amount: 5_000,
            }],
            total: 5_000,
            sent: None,
            conflicts: vec![],
            earlier: vec![],
            burned: 0,
        };
        let ledger = |mode: PoolMode, payee: Payee| {
            let mut l = ParentLedger::new(mode);
            l.plans.insert(0, plan(payee));
            l.next_plan = 1;
            l
        };
        let fine = [
            ledger(PoolMode::Official, Payee::DevFund),
            ledger(PoolMode::Official, Payee::LpFund),
            ledger(PoolMode::Independent, Payee::Operator),
            ledger(PoolMode::Independent, Payee::Miner("01".into())),
        ];
        for l in fine {
            assert_eq!(ParentLedger::from_json(&l.to_json()).unwrap(), l);
        }
        for bad in [
            ledger(PoolMode::Official, Payee::Operator),
            ledger(PoolMode::Independent, Payee::DevFund),
            ledger(PoolMode::Independent, Payee::LpFund),
        ] {
            let refused = ParentLedger::from_json(&bad.to_json()).unwrap_err();
            assert!(refused.contains("fees an"), "{refused}");
        }
    }
}
