//! Following the Monero chain and finding the wallet's money with its view
//! key (ADR 0059, ADR 0098 #15; XMR stage 2).
//!
//! monero-oxide parses blocks and finds outputs; it checks that a batch's
//! blocks link to each other and hold the transactions they list. Its
//! review for this stage (2026-10-30) left the rest to the wallet, done
//! here:
//! - **Two operators agree:** the newest block a batch reaches is the one a
//!   second operator names at that height; the target is the newest block
//!   two operators have reached (one alone can't move it).
//! - **Each batch links to the chain already kept**; when it doesn't, the
//!   chain was reorganised: the wallet steps back and forgets what it found
//!   above, never further than the blocks it remembers.
//! - **Output indexes are checked** block after block (a node's word for the
//!   first one is only taken on the first batch, and then from two
//!   operators), so a wrong one is caught before spending needs it.
//! - **Every output key is kept**, so the same key paid twice (the "burning
//!   bug") counts once; outputs are keyed by transaction and index, so a
//!   rescan never counts one twice.
//! - **Spends:** each found output's key image (`keyimage`), matched against
//!   every input of every later transaction.
//! - **Locks:** 10 blocks (ADR 0059), 60 for a miner's output, and any
//!   timelock a payment carries.
//! - **A hard fork the library doesn't know** stops the scan with "update
//!   needed", never "no money".
//! - **A transaction too heavy to scan** stops the scan rather than tie up
//!   the computer (one crafted block could otherwise take minutes).
//!
//! The state (heights, hashes, outputs, key images) is kept by the caller,
//! plain like the other coins' histories (ADR 0122 covers encrypting all
//! local history together). It never holds a private key.

use std::collections::VecDeque;

use monero_interface::ScannableBlock;
use monero_wallet::address::SubaddressIndex;
use monero_wallet::extra::Extra;
use monero_wallet::transaction::{Input, Pruned, Timelock, Transaction};
use monero_wallet::{ScanError, Scanner};
use serde::{Deserialize, Serialize};

use crate::address::XmrAccount;
use crate::keyimage::{key_image, output_secret};
use crate::keys::XmrKeys;
use crate::node::{trust_of, ChainSource, NodeError, Trust, BATCH};

/// Blocks before a received output can be spent (ADR 0059: 10
/// confirmations, Monero's own rule).
pub const CONFIRMATIONS: u64 = 10;
/// Blocks before a miner's output can be spent (Monero's coinbase rule).
pub const MINER_CONFIRMATIONS: u64 = 60;
/// How many recent block hashes are remembered: how deep a reorganisation
/// the wallet can step back through by itself.
pub const RECENT: usize = 120;
/// How many minor subaddresses of account 0 are watched at least: as many
/// as Monero's `wallet2` looks ahead, so a phrase used there finds the
/// same payments here (review of subaddresses, H2).
pub const WATCHED_MINORS: u32 = WALLET2_MINOR_LOOKAHEAD;
/// The furthest past the highest paid minor a subaddress is handed out for
/// receiving (ADR 0059 #4): inside Monero's `wallet2` lookahead of 200, with
/// margin, so another wallet restoring the phrase finds every payment.
pub const RECEIVE_GAP: u32 = 150;
/// `wallet2`'s default minor lookahead, which [`RECEIVE_GAP`] stays inside.
pub const WALLET2_MINOR_LOOKAHEAD: u32 = 200;
/// The most minors ever watched: a bound on the scanner's table, far past
/// any real wallet.
const MAX_WATCHED_MINORS: u32 = 100_000;
/// The most outputs kept: far more than a wallet holds; past it the scan
/// stops and says so.
pub const MAX_OUTPUTS: usize = 20_000;
/// The most scanning work one block may ask, in key exchanges (each
/// output against each transaction key its transaction carries, as the
/// library computes them, about 50 µs each): a few seconds. Real blocks are
/// far smaller (at most 16 outputs a transaction; a busy pool's miner
/// transaction a few thousand). Over it, scanning stops at that block until
/// the user allows it (`allow_heavy`), never silently for good (review of
/// stage 2, M1).
pub const MAX_BLOCK_WORK: usize = 100_000;
/// The most scanning work one step may ask; past it the step ends early
/// and the next goes on.
const MAX_STEP_WORK: usize = 200_000;
/// Seconds of leeway on a payment's time lock, as Monero's wallet allows.
/// Public so the app's history judges a lock as the balance does.
pub const TIME_LOCK_LEEWAY: u64 = 120;

/// One output paid to the wallet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owned {
    pub tx: [u8; 32],
    pub index: u64,
    /// Its position among all RingCT outputs (needed to spend it).
    pub global_index: u64,
    /// Atomic units (piconero).
    pub amount: u64,
    pub major: u32,
    pub minor: u32,
    pub height: u64,
    /// A miner's output: 60 blocks before it can be spent.
    pub miner: bool,
    pub lock: Lock,
    /// Its one-time key, kept for the burning-bug check.
    pub key: [u8; 32],
    pub key_image: [u8; 32],
    /// The transaction and height that spent it, once seen.
    pub spent: Option<([u8; 32], u64)>,
    /// monero-oxide's record of the output (its key offset, amount and
    /// mask), which spending it needs (XMR stage 3). Not a spend key, but
    /// it reveals the amount: kept with the rest of the scan state (ADR
    /// 0122 covers encrypting local history).
    #[serde(default)]
    pub wallet_output: Vec<u8>,
    /// The ring chosen for it, once, and reused for every attempt to spend
    /// it: choosing again after a failure would let a node narrow down
    /// which ring member is real (review of stage 3, H2).
    #[serde(default)]
    pub ring: Option<Vec<u8>>,
    /// A payment of this wallet's spending it, handed out but not yet seen
    /// in a block: its transaction and when it was signed. Not spendable
    /// meanwhile; a node's "accepted" is never taken as spent (review M1).
    #[serde(default)]
    pub pending: Option<([u8; 32], u64)>,
    /// The verified tip `ring` was chosen at: a reorganisation back past it
    /// may have taken its decoys away (review of stage 3, M-D).
    #[serde(default)]
    pub ring_tip: u64,
    /// Attempts to choose a ring that asked nodes for outputs and failed.
    /// Each asks with the real output among the candidates, so a retry
    /// waits for the user (review of stage 3, H-A).
    #[serde(default)]
    pub ring_tries: u8,
    /// Payments of this wallet's that spent this output and were given up
    /// (their hashes): signed, so still valid, and anyone holding their
    /// bytes can hand them out later. The output's money counts again, and
    /// the next payment must spend one of each such payment's outputs, so
    /// the two share a key image and at most one is ever mined (XMR review
    /// #1; `send::choose_inputs`). A mark is dropped from the others once
    /// one of its payment's outputs is seen spent in a block.
    #[serde(default)]
    pub given_up: Vec<[u8; 32]>,
}

/// A timelock a payment carries beyond the 10 blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lock {
    None,
    /// Spendable from this block number.
    Block(u64),
    /// Spendable from this Unix time.
    Time(u64),
}

/// What the wallet knows of the chain and its money.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanState {
    /// The next block to scan.
    pub next: u64,
    /// The most recent batches scanned, oldest first: (first block, last
    /// block, the last block's hash as computed here from its contents).
    pub recent: VecDeque<(u64, u64, [u8; 32])>,
    /// The global index the next RingCT output will have, once known.
    pub next_ringct: Option<u64>,
    pub outputs: Vec<Owned>,
    /// Where scanning began: with no batch kept to compare and `next` past
    /// it, the kept history was trimmed, so a reorganisation can't be
    /// followed safely (review of stage 2, M2).
    pub start: u64,
    /// The newest scanned block's time, by the chain: what payments' time
    /// locks are judged by, not this computer's clock (review, L2).
    pub tip_time: u64,
    /// A block the user allowed to be scanned however heavy.
    #[serde(default)]
    pub allow_heavy: Option<u64>,
    /// The subaddresses of account 0 handed out for receiving, as (minor,
    /// when last handed out): each receive gets a fresh one (ADR 0059 #4).
    #[serde(default)]
    pub issued: Vec<(u32, u64)>,
    /// The scan has reached the nodes' tip at least once since it began:
    /// only then does it know which subaddresses have been paid.
    #[serde(default)]
    pub caught_up: bool,
    /// Given-up marks (XMR review #1) of outputs a step back forgot, by
    /// output key: put back on the output when it is found again, so a
    /// reorganisation or a re-check never drops one.
    #[serde(default)]
    pub kept_marks: Vec<([u8; 32], Vec<[u8; 32]>)>,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum SyncError {
    #[error("not enough Monero nodes answered ({answered} of {needed} needed)")]
    TooFewNodes { answered: usize, needed: usize },
    #[error(transparent)]
    Node(#[from] NodeError),
    #[error("Monero nodes disagree about the chain, so nothing new is shown")]
    Disagree,
    #[error("a Monero node gave inconsistent data ({0}); it will be asked again")]
    Inconsistent(&'static str),
    #[error(
        "Monero's chain was reorganised deeper than this wallet can follow by itself; \
         it needs to scan again from an earlier block"
    )]
    TooDeep,
    #[error("Monero has a newer protocol than this wallet knows: update Keystead to see new XMR")]
    UpdateNeeded,
    #[error(
        "Monero block {0} asks for far more work to scan than usual, so scanning stopped there; \
         you can let it scan that block anyway (it may take a while)"
    )]
    TooHeavy(u64),
    #[error("the Monero keys couldn't be used")]
    Keys,
    #[error("this wallet holds more Monero outputs than it keeps track of")]
    TooManyOutputs,
}

/// How many operators must agree, among public nodes ([`Trust::Operators`];
/// the user's own node alone is [`Trust::Own`]).
pub const AGREEING: usize = 2;

/// What one step did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Scanned these blocks.
    Scanned { from: u64, to: u64 },
    /// Nothing new: up to the newest block two operators have.
    UpToDate { tip: u64 },
    /// Stepped back from a reorganisation to this block.
    SteppedBack { to: u64 },
}

/// The XMR balance, in atomic units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Balance {
    pub spendable: u64,
    /// Received and not spent, still locked: shown as "Not spendable yet".
    pub locked: u64,
}

impl ScanState {
    /// A wallet that starts scanning at block `start` (its creation or
    /// restore height, ADR 0059 #5).
    pub fn new(start: u64) -> ScanState {
        ScanState {
            next: start,
            recent: VecDeque::new(),
            next_ringct: None,
            outputs: Vec::new(),
            start,
            tip_time: 0,
            allow_heavy: None,
            issued: Vec::new(),
            caught_up: false,
            kept_marks: Vec::new(),
        }
    }

    /// Puts kept given-up marks back on outputs found again.
    fn restore_marks(&mut self) {
        if self.kept_marks.is_empty() {
            return;
        }
        for (key, marks) in std::mem::take(&mut self.kept_marks) {
            match self.outputs.iter_mut().find(|o| o.key == key) {
                Some(o) => {
                    for h in marks {
                        if !o.given_up.contains(&h) {
                            o.given_up.push(h);
                        }
                    }
                }
                None => self.kept_marks.push((key, marks)),
            }
        }
    }

    /// The highest minor of account 0 that has received money.
    fn highest_paid_minor(&self) -> u32 {
        self.outputs
            .iter()
            .filter(|o| o.major == 0)
            .map(|o| o.minor)
            .max()
            .unwrap_or(0)
    }

    /// How many minors of account 0 the scan watches: every one handed out,
    /// and as far past the highest paid as `wallet2` looks
    /// ([`WALLET2_MINOR_LOOKAHEAD`]; handing out stops sooner, at
    /// [`RECEIVE_GAP`]).
    pub fn watched_minors(&self) -> u32 {
        watched_for(&self.outputs, &self.issued)
    }

    /// The subaddress minor to hand out for a receive at `now` (ADR 0059 #4):
    /// the next one past every minor handed out or paid, never more than
    /// [`RECEIVE_GAP`] past the highest paid; at that cap, the one handed
    /// out longest ago that has received nothing, handed out again.
    pub fn next_receive(&mut self, now: u64) -> u32 {
        let paid = self.highest_paid_minor();
        let issued = self.issued.iter().map(|(m, _)| *m).max().unwrap_or(0);
        let next = issued.max(paid).saturating_add(1);
        if next <= paid.saturating_add(RECEIVE_GAP).min(MAX_WATCHED_MINORS) {
            self.issued.push((next, now));
            return next;
        }
        let outputs = &self.outputs;
        let unpaid = self
            .issued
            .iter_mut()
            .filter(|(m, _)| !outputs.iter().any(|o| o.major == 0 && o.minor == *m))
            .min_by_key(|(m, at)| (*at, *m));
        match unpaid {
            Some(entry) => {
                entry.1 = now;
                entry.0
            }
            // Every one handed out has been paid: the gap can't be full.
            // Never reached; the first subaddress is still safe.
            None => 1,
        }
    }

    /// The newest block the wallet has verified (none before the first
    /// batch).
    pub fn verified_tip(&self) -> Option<u64> {
        self.next.checked_sub(1).filter(|_| self.next > self.start)
    }

    /// The balance as of the newest verified block, never a height a node
    /// only claims (review, L3); time locks by that block's time.
    pub fn balance(&self) -> Balance {
        let Some(tip) = self.verified_tip() else {
            return Balance::default();
        };
        self.balance_at(tip, self.tip_time)
    }

    fn balance_at(&self, tip: u64, chain_time: u64) -> Balance {
        let mut balance = Balance::default();
        // A payment on its way out counts nowhere: its change comes back as
        // an output of its own once it is in a block.
        for o in self
            .outputs
            .iter()
            .filter(|o| o.spent.is_none() && o.pending.is_none())
        {
            let depth = if o.miner {
                MINER_CONFIRMATIONS
            } else {
                CONFIRMATIONS
            };
            let deep = tip.saturating_add(1) >= o.height.saturating_add(depth);
            let unlocked = match o.lock {
                Lock::None => true,
                // Monero unlocks a block lock one block early (its
                // CRYPTONOTE_LOCKED_TX_ALLOWED_DELTA_BLOCKS, review L1).
                Lock::Block(n) => tip.saturating_add(1) >= n,
                Lock::Time(t) => chain_time.saturating_add(TIME_LOCK_LEEWAY) >= t,
            };
            let slot = if deep && unlocked {
                &mut balance.spendable
            } else {
                &mut balance.locked
            };
            *slot = slot.saturating_add(o.amount);
        }
        balance
    }

    /// One step: fetch up to [`BATCH`] blocks past what is kept, check them
    /// as the module says, and scan them with `keys`. Call it until it
    /// returns [`Step::UpToDate`].
    pub fn step(
        &mut self,
        keys: &XmrKeys,
        sources: &[&dyn ChainSource],
    ) -> Result<Step, SyncError> {
        // The newest block two operators have reached (or the user's own
        // node, believed alone).
        let trust = trust_of(sources)?;
        let agreeing = trust.agreeing();
        let alone = trust == Trust::Own;
        let mut tips: Vec<(usize, u64)> = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for (i, s) in sources.iter().enumerate() {
            if seen.contains(&s.operator()) {
                continue;
            }
            if let Ok(tip) = s.tip() {
                seen.push(s.operator());
                tips.push((i, tip));
            }
        }
        if tips.len() < agreeing {
            return Err(SyncError::TooFewNodes {
                answered: tips.len(),
                needed: agreeing,
            });
        }
        let mut heights: Vec<u64> = tips.iter().map(|(_, t)| *t).collect();
        heights.sort_unstable_by(|a, b| b.cmp(a));
        let target = heights[agreeing - 1];
        if self.next > target {
            self.caught_up = true;
            return Ok(Step::UpToDate { tip: target });
        }
        let end = target.min(self.next.saturating_add(BATCH - 1));
        // Fetched from the first operator that reached `end`; confirmed by
        // another.
        let reached: Vec<usize> = tips
            .iter()
            .filter(|(_, t)| *t >= end)
            .map(|(i, _)| *i)
            .collect();
        let mut last_error = SyncError::TooFewNodes {
            answered: reached.len(),
            needed: agreeing,
        };
        let account = XmrAccount::from_keys(keys).map_err(|_| SyncError::Keys)?;
        for (n, &from) in reached.iter().enumerate() {
            let others: Vec<&dyn ChainSource> = reached
                .iter()
                .enumerate()
                .filter(|(m, _)| *m != n)
                .map(|(_, &i)| sources[i])
                .collect();
            match self.try_batch(keys, &account, sources[from], &others, alone, end) {
                Ok(step) => return Ok(step),
                // A deep reorganisation, a hard fork or a heavy block is the
                // chain's, not one node's doing.
                Err(
                    e @ (SyncError::TooDeep
                    | SyncError::UpdateNeeded
                    | SyncError::TooManyOutputs
                    | SyncError::TooHeavy(_)),
                ) => return Err(e),
                Err(e) => last_error = e,
            }
        }
        Err(last_error)
    }

    fn try_batch(
        &mut self,
        keys: &XmrKeys,
        account: &XmrAccount,
        from: &dyn ChainSource,
        others: &[&dyn ChainSource],
        // The user's own node, believed alone: nothing to confirm against.
        alone: bool,
        end: u64,
    ) -> Result<Step, SyncError> {
        let start = self.next;
        let blocks = from.blocks(start..=end)?;
        if u64::try_from(blocks.len()).ok() != Some(end - start + 1) {
            return Err(SyncError::Inconsistent("not the blocks asked for"));
        }
        for (i, b) in blocks.iter().enumerate() {
            if u64::try_from(b.block.number()).ok() != Some(start + i as u64) {
                return Err(SyncError::Inconsistent("a block with the wrong number"));
            }
        }
        // The newest block, named the same by a second operator, first of
        // all: the batch links block to block, so this vouches for all of
        // it, and nothing below is acted on without it (review, H1).
        let last = blocks[blocks.len() - 1].block.hash();
        if !alone && !others.iter().any(|o| o.block_hash(end).ok() == Some(last)) {
            return Err(SyncError::Disagree);
        }
        // Links to the chain kept? If not, it was reorganised: stepped back
        // only when another operator, too, no longer has the kept block.
        let previous = blocks[0].block.header.previous;
        match self.recent.back() {
            Some((_, n, hash)) if *n + 1 == start => {
                if *hash != previous {
                    let (n, hash) = (*n, *hash);
                    let orphaned = alone
                        || others
                            .iter()
                            .any(|o| o.block_hash(n).is_ok_and(|h| h != hash));
                    if !orphaned {
                        return Err(SyncError::Disagree);
                    }
                    return self.step_back();
                }
            }
            // History was kept and is all stepped back through, or trimmed:
            // older outputs can't be checked against the new chain.
            None if self.next > self.start => return Err(SyncError::TooDeep),
            // The first batch: the block before it, from a second operator.
            _ if start > 0 => {
                let confirmed = alone
                    || others
                        .iter()
                        .any(|o| o.block_hash(start - 1).ok() == Some(previous));
                if !confirmed {
                    return Err(SyncError::Disagree);
                }
            }
            _ => {}
        }
        // The output indexes, block after block. The first batch takes its
        // starting index from the node only when a second operator gives
        // the same for that block.
        let mut next_ringct = self.next_ringct;
        let mut blocks_meta: Vec<([u8; 32], Option<u64>, u64)> = Vec::with_capacity(blocks.len());
        for (i, b) in blocks.iter().enumerate() {
            let count = ringct_outputs(b);
            blocks_meta.push((
                b.block.hash(),
                b.output_index_for_first_ringct_output,
                count,
            ));
            match (b.output_index_for_first_ringct_output, next_ringct, count) {
                (None, _, 0) => {}
                (None, _, _) | (Some(_), _, 0) => {
                    return Err(SyncError::Inconsistent("output indexes missing or extra"))
                }
                (Some(first), Some(expected), _) if first != expected => {
                    return Err(SyncError::Inconsistent("output indexes don't follow on"))
                }
                (Some(first), None, _) => {
                    let number = start + i as u64;
                    let agreed = alone
                        || others.iter().any(|o| {
                            o.blocks(number..=number).ok().is_some_and(|bs| {
                                bs.first()
                                    .and_then(|x| x.output_index_for_first_ringct_output)
                                    == Some(first)
                            })
                        });
                    if !agreed {
                        return Err(SyncError::Disagree);
                    }
                }
                (Some(_), Some(_), _) => {}
            }
            if let Some(first) = b.output_index_for_first_ringct_output {
                next_ringct = Some(first + count);
            }
        }
        // Scan, then keep it all only once the scanned blocks are done.
        let mut found = self.outputs.clone();
        let mut watched = self.watched_minors();
        let mut scanner = account.scanner(watched);
        let mut scanned_to;
        let mut tip_time;
        loop {
            let mut step_work = 0usize;
            scanned_to = end;
            tip_time = self.tip_time;
            for (i, b) in blocks.iter().cloned().enumerate() {
                let height = start + i as u64;
                let work = block_work(&b);
                if work > MAX_BLOCK_WORK && self.allow_heavy != Some(height) {
                    if i == 0 {
                        return Err(SyncError::TooHeavy(height));
                    }
                    // Stop before it; the next step comes back to it.
                    scanned_to = height - 1;
                    break;
                }
                step_work = step_work.saturating_add(work);
                if step_work > MAX_STEP_WORK && i > 0 {
                    scanned_to = height - 1;
                    break;
                }
                tip_time = b.block.header.timestamp;
                spends(&b, height, &mut found);
                let miner_tx = b.block.miner_transaction().hash();
                let outputs = match scanner.scan(b) {
                    Ok(t) => t.ignore_additional_timelock(),
                    Err(ScanError::UnsupportedProtocol(_)) => return Err(SyncError::UpdateNeeded),
                    Err(_) => {
                        return Err(SyncError::Inconsistent("a block that couldn't be scanned"))
                    }
                };
                for o in outputs {
                    let key = o.key().compress().to_bytes();
                    let tx = o.transaction();
                    let index = o.index_in_transaction();
                    // Found again on a rescan: counted once.
                    if found.iter().any(|f| f.tx == tx && f.index == index) {
                        continue;
                    }
                    // The same key paid again (the burning bug): one of them
                    // can ever be spent, so one counts, the larger, as Monero's
                    // wallet keeps (review, L4).
                    let amount = o.commitment().amount;
                    if let Some(same) = found.iter_mut().find(|f| f.key == key) {
                        if same.spent.is_none() && amount > same.amount {
                            same.tx = tx;
                            same.index = index;
                            same.global_index = o.index_on_blockchain();
                            same.amount = amount;
                            same.height = height;
                            // Its record and any ring were the smaller one's
                            // (review of stage 3, M-C).
                            same.wallet_output = o.serialize();
                            same.ring = None;
                            same.ring_tip = 0;
                            same.ring_tries = 0;
                        }
                        continue;
                    }
                    let offset = zeroize::Zeroizing::new(<[u8; 32]>::from(o.key_offset()));
                    let secret = output_secret(keys.spend(), &offset).map_err(|_| {
                        SyncError::Inconsistent("an output that isn't the wallet's")
                    })?;
                    let Ok(image) = key_image(&secret, &key) else {
                        // Not provably the wallet's: never counted.
                        continue;
                    };
                    let (major, minor) = o
                        .subaddress()
                        .map_or((0, 0), |s| (s.account(), s.address()));
                    if found.len() >= MAX_OUTPUTS {
                        return Err(SyncError::TooManyOutputs);
                    }
                    found.push(Owned {
                        tx,
                        index,
                        global_index: o.index_on_blockchain(),
                        amount,
                        major,
                        minor,
                        height,
                        miner: tx == miner_tx,
                        lock: match o.additional_timelock() {
                            Timelock::None => Lock::None,
                            Timelock::Block(n) => Lock::Block(u64::try_from(n).unwrap_or(u64::MAX)),
                            Timelock::Time(t) => Lock::Time(t),
                        },
                        key,
                        key_image: image,
                        spent: None,
                        wallet_output: o.serialize(),
                        ring: None,
                        pending: None,
                        ring_tip: 0,
                        ring_tries: 0,
                        given_up: Vec::new(),
                    });
                }
            }
            // A payment found in this batch may widen what is watched: the batch
            // is scanned again with the wider set, so a later payment in it to a
            // newly watched minor isn't missed (review of subaddresses, H1).
            // Outputs found already are counted once; spends are marked once.
            let wider = watched_for(&found, &self.issued);
            if wider > watched {
                watched = wider;
                scanner = account.scanner(watched);
                continue;
            }
            break;
        }
        // Stopped early: the output indexes and hash kept are those of the
        // last block scanned, recomputed from the blocks.
        let (next_ringct, last) = if scanned_to == end {
            (next_ringct, last)
        } else {
            (
                self.ringct_after(start, scanned_to, &blocks_meta),
                blocks_meta[(scanned_to - start) as usize].0,
            )
        };
        self.outputs = found;
        self.restore_marks();
        self.next_ringct = next_ringct;
        // The last block's hash as computed here from its contents, never a
        // node's word for it.
        self.recent.push_back((start, scanned_to, last));
        while self.recent.len() > RECENT {
            self.recent.pop_front();
        }
        self.next = scanned_to + 1;
        self.tip_time = tip_time;
        Ok(Step::Scanned {
            from: start,
            to: scanned_to,
        })
    }

    /// The next RingCT index after block `to`, from the batch's per-block
    /// (hash, first index, count).
    fn ringct_after(
        &self,
        start: u64,
        to: u64,
        meta: &[([u8; 32], Option<u64>, u64)],
    ) -> Option<u64> {
        let mut next = self.next_ringct;
        for (hash_first_count, _) in meta.iter().zip(start..=to) {
            if let (_, Some(first), count) = hash_first_count {
                next = Some(first + count);
            }
        }
        next
    }

    /// After the sources changed (the user's own node set, changed or
    /// dropped; XMR review #3): forgets every kept batch but the oldest,
    /// and what was found in them, as a step back does, so the next steps
    /// fetch those blocks again from the sources now in use and must link
    /// to the oldest batch kept (if they don't, the scan says it must start
    /// again from an earlier block). Outputs found before the oldest kept
    /// batch aren't checked again: only a scan from the start does that.
    /// Returns the block scanning goes on from, if anything was forgotten.
    pub fn recheck_recent(&mut self) -> Option<u64> {
        let mut from = None;
        while self.recent.len() > 1 {
            match self.step_back() {
                Ok(Step::SteppedBack { to }) => from = Some(to),
                _ => break,
            }
        }
        from
    }

    /// Lets block `height` be scanned however heavy it is (the user's
    /// choice, after [`SyncError::TooHeavy`]).
    pub fn allow_heavy_block(&mut self, height: u64) {
        self.allow_heavy = Some(height);
    }

    /// The chain no longer links to the newest batch kept: forget that
    /// batch, and everything found from it on, and scan again from its
    /// first block. Each step goes one batch further back; with none left
    /// to step back through, the next batch is confirmed by two operators
    /// as a first one is.
    fn step_back(&mut self) -> Result<Step, SyncError> {
        let Some((from, _, _)) = self.recent.pop_back() else {
            return Err(SyncError::TooDeep);
        };
        for o in self
            .outputs
            .iter()
            .filter(|o| o.height >= from && !o.given_up.is_empty())
        {
            self.kept_marks.push((o.key, o.given_up.clone()));
        }
        self.outputs.retain(|o| o.height < from);
        let time = self.tip_time;
        for o in &mut self.outputs {
            // Only this wallet can spend its outputs: a spend undone is its
            // own payment, likely waiting to be mined again, so it stays off
            // the balance (review of stage 3, M-E).
            if let Some((tx, h)) = o.spent {
                if h >= from {
                    o.spent = None;
                    o.pending = Some((tx, time));
                }
            }
            // A ring chosen at or above the step back may point at outputs
            // of abandoned blocks: chosen again, which reveals nothing, as
            // the old one named a chain that is gone (M-D).
            if o.ring.is_some() && o.ring_tip >= from {
                o.ring = None;
                o.ring_tip = 0;
                o.ring_tries = 0;
            }
        }
        self.next = from;
        // The index of the first output after the step back isn't known
        // any more: taken again from two operators.
        self.next_ringct = None;
        Ok(Step::SteppedBack { to: from })
    }
}

/// RingCT outputs in a block: those of version-2 transactions, the miner's
/// included.
fn ringct_outputs(b: &ScannableBlock) -> u64 {
    let of = |tx: &Transaction<Pruned>| match tx {
        Transaction::V2 { prefix, .. } => prefix.outputs.len() as u64,
        Transaction::V1 { .. } => 0,
    };
    let miner = match b.block.miner_transaction() {
        Transaction::V2 { prefix, .. } => prefix.outputs.len() as u64,
        Transaction::V1 { .. } => 0,
    };
    b.transactions.iter().map(of).sum::<u64>() + miner
}

/// The scanning work `b` asks, as the library computes it: each output of
/// each transaction against each transaction key in its extra field, plus
/// one (its additional keys, when it has them).
fn block_work(b: &ScannableBlock) -> usize {
    let of = |outputs: usize, extra: &[u8]| {
        let keys = Extra::read(&mut &extra[..])
            .ok()
            .and_then(|e| e.keys())
            .map_or(0, |(keys, _)| keys.len());
        outputs.saturating_mul(keys + 1)
    };
    let miner = b.block.miner_transaction().prefix();
    b.transactions
        .iter()
        .map(|tx| of(tx.prefix().outputs.len(), &tx.prefix().extra))
        .fold(of(miner.outputs.len(), &miner.extra), usize::saturating_add)
}

/// The minors of account 0 watched for `outputs` and the subaddresses
/// handed out: see [`ScanState::watched_minors`].
fn watched_for(outputs: &[Owned], issued: &[(u32, u64)]) -> u32 {
    let paid = outputs
        .iter()
        .filter(|o| o.major == 0)
        .map(|o| o.minor)
        .max()
        .unwrap_or(0);
    let issued = issued.iter().map(|(m, _)| *m).max().unwrap_or(0);
    WATCHED_MINORS
        .max(paid.saturating_add(WALLET2_MINOR_LOOKAHEAD))
        .max(issued)
        .min(MAX_WATCHED_MINORS)
}

/// Marks as spent every kept output whose key image an input of `b` uses.
fn spends(b: &ScannableBlock, height: u64, outputs: &mut [Owned]) {
    // The block lists its transactions' hashes in order, and the library
    // checked the transactions against them.
    for (tx, id) in b.transactions.iter().zip(b.block.transactions.iter()) {
        let id = *id;
        for input in &tx.prefix().inputs {
            if let Input::ToKey { key_image, .. } = input {
                mark_spent(outputs, key_image.to_bytes(), id, height);
            }
        }
    }
}

/// Marks the output with key image `image` spent by `tx` at `height`. If a
/// given-up payment spent it too, that payment (whether it is `tx`, mined
/// after all, or another of the wallet's, which now conflicts with it) can
/// never be mined any more: its mark is dropped from the outputs still
/// unspent. The spent output keeps its marks, so a step back that undoes
/// this spend still finds them (XMR review #1).
pub(crate) fn mark_spent(outputs: &mut [Owned], image: [u8; 32], tx: [u8; 32], height: u64) {
    let mut settled: Vec<[u8; 32]> = Vec::new();
    for o in outputs.iter_mut().filter(|o| o.key_image == image) {
        if o.spent.is_none() {
            o.spent = Some((tx, height));
            o.pending = None;
            settled.extend_from_slice(&o.given_up);
        }
    }
    if settled.is_empty() {
        return;
    }
    for o in outputs.iter_mut().filter(|o| o.spent.is_none()) {
        o.given_up.retain(|h| !settled.contains(h));
    }
}

/// Watches the primary address and the first `minors` subaddresses of
/// account 0 (ADR 0059 #4).
impl XmrAccount {
    pub(crate) fn scanner(&self, minors: u32) -> Scanner {
        let mut scanner = Scanner::new(self.pair().clone());
        for minor in 1..=minors {
            if let Some(index) = SubaddressIndex::new(0, minor) {
                scanner.register_subaddress(index);
            }
        }
        scanner
    }
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use curve25519_dalek::edwards::EdwardsPoint;
    use curve25519_dalek::scalar::Scalar;
    use monero_ed25519::CompressedPoint;
    use monero_wallet::block::{Block, BlockHeader};
    use monero_wallet::transaction::{Output, TransactionPrefix};

    use super::*;

    fn keys() -> XmrKeys {
        XmrKeys::from_seed(&[9; 64]).unwrap()
    }

    /// A chain of blocks `base..base + len`, the block before `base` hashing
    /// to `before`; `tag` makes a fork's blocks differ; each block has one
    /// miner output, RingCT index `first_index + (height - base)`.
    fn chain(
        base: u64,
        len: u64,
        tag: u8,
        before: [u8; 32],
        first_index: u64,
    ) -> Vec<ScannableBlock> {
        let mut out: Vec<ScannableBlock> = Vec::new();
        let mut previous = before;
        for height in base..base + len {
            let key = EdwardsPoint::mul_base(&Scalar::from(height * 31 + u64::from(tag)))
                .compress()
                .to_bytes();
            let miner = Transaction::V2 {
                prefix: TransactionPrefix {
                    additional_timelock: Timelock::Block(height as usize + 60),
                    inputs: vec![Input::Gen(height as usize)],
                    outputs: vec![Output {
                        amount: Some(1),
                        key: CompressedPoint::from(key),
                        view_tag: Some(0),
                    }],
                    extra: vec![],
                },
                proofs: None,
            };
            let header = BlockHeader {
                hardfork_version: 16,
                hardfork_signal: 16,
                timestamp: 1_700_000_000 + height,
                previous,
                nonce: u32::from(tag),
            };
            let block = Block::new(header, miner, vec![]).unwrap();
            previous = block.hash();
            out.push(ScannableBlock {
                block,
                transactions: vec![],
                output_index_for_first_ringct_output: Some(first_index + (height - base)),
            });
        }
        out
    }

    struct Fake {
        op: &'static str,
        base: u64,
        before: [u8; 32],
        chain: Vec<ScannableBlock>,
        /// Names another hash for this block.
        lie_at: Option<u64>,
        /// Stands for the user's own node.
        own: bool,
    }

    impl Fake {
        fn new(op: &'static str, base: u64, before: [u8; 32], chain: Vec<ScannableBlock>) -> Fake {
            Fake {
                op,
                base,
                before,
                chain,
                lie_at: None,
                own: false,
            }
        }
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
        fn tip(&self) -> Result<u64, NodeError> {
            Ok(self.base + self.chain.len() as u64 - 1)
        }
        fn block_hash(&self, n: u64) -> Result<[u8; 32], NodeError> {
            if self.lie_at == Some(n) {
                return Ok([0xee; 32]);
            }
            if n + 1 == self.base {
                return Ok(self.before);
            }
            let i = n
                .checked_sub(self.base)
                .ok_or(NodeError::Node("before".into()))?;
            self.chain
                .get(i as usize)
                .map(|b| b.block.hash())
                .ok_or(NodeError::Node("past the tip".into()))
        }
        fn blocks(&self, range: RangeInclusive<u64>) -> Result<Vec<ScannableBlock>, NodeError> {
            let from = (*range.start() - self.base) as usize;
            let to = (*range.end() - self.base) as usize;
            self.chain
                .get(from..=to)
                .map(<[ScannableBlock]>::to_vec)
                .ok_or(NodeError::Node("out of range".into()))
        }
    }

    const BEFORE: [u8; 32] = [7; 32];

    fn run(state: &mut ScanState, sources: &[&dyn ChainSource]) -> Vec<Step> {
        let mut steps = Vec::new();
        for _ in 0..20 {
            let step = state.step(&keys(), sources).unwrap();
            let done = matches!(step, Step::UpToDate { .. });
            steps.push(step);
            if done {
                break;
            }
        }
        steps
    }

    #[test]
    fn two_operators_agreeing_scan_to_the_newest_block_both_have() {
        let a = Fake::new("A", 100, BEFORE, chain(100, 45, 0, BEFORE, 5_000));
        let b = Fake::new("B", 100, BEFORE, chain(100, 50, 0, BEFORE, 5_000));
        let mut state = ScanState::new(100);
        let steps = run(&mut state, &[&a, &b]);
        assert_eq!(
            steps,
            vec![
                Step::Scanned { from: 100, to: 119 },
                Step::Scanned { from: 120, to: 139 },
                Step::Scanned { from: 140, to: 144 },
                Step::UpToDate { tip: 144 },
            ],
            "only as far as the second operator has"
        );
        assert_eq!(state.next_ringct, Some(5_045));
        assert_eq!(state.recent.back().unwrap().2, a.chain[44].block.hash());
    }

    #[test]
    fn one_operator_alone_or_a_disagreeing_one_moves_nothing() {
        let a = Fake::new("A", 100, BEFORE, chain(100, 30, 0, BEFORE, 0));
        let mut state = ScanState::new(100);
        assert_eq!(
            state.step(&keys(), &[&a]),
            Err(SyncError::TooFewNodes {
                answered: 1,
                needed: 2
            })
        );
        // Two URLs of one operator are one answer.
        let a2 = Fake::new("A", 100, BEFORE, chain(100, 30, 0, BEFORE, 0));
        assert!(matches!(
            state.step(&keys(), &[&a, &a2]),
            Err(SyncError::TooFewNodes { answered: 1, .. })
        ));
        // A second operator that only misnames one block: its blocks are
        // the same as A's, so they're fetched from it and A confirms them.
        let mut b = Fake::new("B", 100, BEFORE, chain(100, 30, 0, BEFORE, 0));
        b.lie_at = Some(119);
        assert!(matches!(
            state.clone().step(&keys(), &[&a, &b]),
            Ok(Step::Scanned { from: 100, to: 119 })
        ));
        // A second operator on another chain: neither confirms the other.
        let fork = Fake::new("B", 100, BEFORE, chain(100, 30, 1, BEFORE, 0));
        let before = state.clone();
        assert_eq!(state.step(&keys(), &[&a, &fork]), Err(SyncError::Disagree));
        assert_eq!(state, before, "nothing kept");
        // A first batch whose parent the other operator doesn't confirm.
        let c = Fake::new("C", 100, [8; 32], chain(100, 30, 0, [8; 32], 0));
        assert_eq!(state.step(&keys(), &[&a, &c]), Err(SyncError::Disagree));
    }

    /// The user's own node scans to its own tip alone, and
    /// follows its own reorganisation; never beside a public node.
    #[test]
    fn the_own_node_alone_scans_and_is_never_mixed() {
        let mut mine = Fake::new(
            "your own node",
            100,
            BEFORE,
            chain(100, 45, 0, BEFORE, 5_000),
        );
        mine.own = true;
        let mut state = ScanState::new(100);
        let steps = run(&mut state, &[&mine]);
        assert_eq!(
            steps,
            vec![
                Step::Scanned { from: 100, to: 119 },
                Step::Scanned { from: 120, to: 139 },
                Step::Scanned { from: 140, to: 144 },
                Step::UpToDate { tip: 144 },
            ]
        );
        assert_eq!(state.next_ringct, Some(5_045));
        // Its chain reorganised above 140: it is believed alone.
        let mut forked = chain(100, 40, 0, BEFORE, 5_000);
        let fork_parent = forked[39].block.hash();
        forked.extend(chain(140, 10, 1, fork_parent, 5_040));
        let mut moved = Fake::new("your own node", 100, BEFORE, forked);
        moved.own = true;
        let mut after = state.clone();
        assert!(matches!(
            after.step(&keys(), &[&moved]),
            Ok(Step::SteppedBack { .. })
        ));
        // Mixed with a public node: refused, nothing kept.
        let public = Fake::new("A", 100, BEFORE, chain(100, 45, 0, BEFORE, 5_000));
        let before = state.clone();
        assert!(matches!(
            state.step(&keys(), &[&mine, &public]),
            Err(SyncError::Node(_))
        ));
        assert_eq!(state, before);
    }

    fn with_bad_index(at: usize) -> Vec<ScannableBlock> {
        let mut w = chain(100, 40, 0, BEFORE, 1_000);
        w[at].output_index_for_first_ringct_output = Some(9);
        w
    }

    #[test]
    fn output_indexes_must_follow_on_and_agree() {
        let a = Fake::new("A", 100, BEFORE, chain(100, 40, 0, BEFORE, 1_000));
        let b = Fake::new("B", 100, BEFORE, chain(100, 40, 0, BEFORE, 1_000));
        let mut state = ScanState::new(100);
        assert!(matches!(
            state.step(&keys(), &[&a, &b]),
            Ok(Step::Scanned { .. })
        ));
        let after_first = state.clone();
        // One operator's next batch claims indexes that don't follow on:
        // the other operator's copy is used instead.
        let bad = Fake::new("A", 100, BEFORE, with_bad_index(25));
        assert!(matches!(
            state.step(&keys(), &[&bad, &b]),
            Ok(Step::Scanned { from: 120, to: 139 })
        ));
        // Both wrong: nothing kept.
        let mut both = after_first.clone();
        let bad_b = Fake::new("B", 100, BEFORE, with_bad_index(25));
        assert!(matches!(
            both.step(&keys(), &[&bad, &bad_b]),
            Err(SyncError::Inconsistent(_))
        ));
        assert_eq!(both, after_first);
        // A first batch whose starting index another operator gives
        // differently.
        let other = Fake::new("B", 100, BEFORE, chain(100, 40, 0, BEFORE, 2_000));
        assert_eq!(
            ScanState::new(100).step(&keys(), &[&a, &other]),
            Err(SyncError::Disagree)
        );
    }

    #[test]
    fn a_reorganisation_steps_back_and_follows_the_new_chain() {
        let a1 = Fake::new("A", 100, BEFORE, chain(100, 60, 0, BEFORE, 0));
        let b1 = Fake::new("B", 100, BEFORE, chain(100, 60, 0, BEFORE, 0));
        let mut state = ScanState::new(100);
        run(&mut state, &[&a1, &b1]);
        assert_eq!(state.next, 160);
        // An output found above the fork, and a spend there of one below.
        state.outputs.push(owned(150, 5, None));
        state.outputs.push(owned(110, 7, Some(([1; 32], 151))));
        // The new chain: the same up to 139, another from 140 on.
        let mut fork = chain(100, 40, 0, BEFORE, 0);
        let tip139 = fork[39].block.hash();
        fork.extend(chain(140, 30, 1, tip139, 40));
        let a2 = Fake::new("A", 100, BEFORE, fork.clone());
        let b2 = Fake::new("B", 100, BEFORE, fork.clone());
        assert_eq!(
            state.step(&keys(), &[&a2, &b2]),
            Ok(Step::SteppedBack { to: 140 })
        );
        assert_eq!(state.next, 140);
        assert_eq!(
            state.outputs.len(),
            1,
            "the output above the fork is forgotten"
        );
        assert_eq!(state.outputs[0].spent, None, "and the spend above it");
        run(&mut state, &[&a2, &b2]);
        assert_eq!(state.next, 170);
        assert_eq!(state.recent.back().unwrap().2, fork[69].block.hash());
    }

    #[test]
    fn a_protocol_the_library_doesn_t_know_says_update() {
        let mut blocks = chain(100, 5, 0, BEFORE, 0);
        // Block 102 rebuilt with hard fork 17, the rest re-linked.
        let mut previous = blocks[1].block.hash();
        for b in blocks.iter_mut().skip(2) {
            let mut header = b.block.header.clone();
            header.previous = previous;
            if b.block.number() == 102 {
                header.hardfork_version = 17;
            }
            b.block = Block::new(header, b.block.miner_transaction().clone(), vec![]).unwrap();
            previous = b.block.hash();
        }
        let a = Fake::new("A", 100, BEFORE, blocks.clone());
        let b = Fake::new("B", 100, BEFORE, blocks);
        assert_eq!(
            ScanState::new(100).step(&keys(), &[&a, &b]),
            Err(SyncError::UpdateNeeded)
        );
    }

    fn owned(height: u64, amount: u64, spent: Option<([u8; 32], u64)>) -> Owned {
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
            spent,
            wallet_output: Vec::new(),
            ring: None,
            pending: None,
            ring_tip: 0,
            ring_tries: 0,
            given_up: Vec::new(),
        }
    }

    #[test]
    fn balances_follow_the_locks() {
        let mut state = ScanState::new(0);
        let mut miner = owned(100, 1_000, None);
        miner.miner = true;
        let mut by_block = owned(100, 100, None);
        by_block.lock = Lock::Block(200);
        let mut by_time = owned(100, 10, None);
        by_time.lock = Lock::Time(5_000);
        state.outputs = vec![
            owned(100, 1, None),
            owned(100, 2, Some(([0; 32], 105))),
            miner,
            by_block,
            by_time,
        ];
        // At block 108: under 10 confirmations, everything is locked.
        assert_eq!(
            state.balance_at(108, 9_999),
            Balance {
                spendable: 0,
                locked: 1_111
            }
        );
        // At 109 (10 confirmations): the plain one, and the timed one once
        // its time has come.
        assert_eq!(
            state.balance_at(109, 9_999),
            Balance {
                spendable: 11,
                locked: 1_100
            }
        );
        assert_eq!(
            state.balance_at(109, 0),
            Balance {
                spendable: 1,
                locked: 1_110
            }
        );
        // The miner's after 60; the block lock at 200.
        assert_eq!(
            state.balance_at(159, 9_999),
            Balance {
                spendable: 1_011,
                locked: 100
            }
        );
        assert_eq!(
            state.balance_at(200, 9_999),
            Balance {
                spendable: 1_111,
                locked: 0
            }
        );
    }

    #[test]
    fn an_input_using_a_kept_key_image_spends_it() {
        let mut outputs = vec![owned(100, 5, None), owned(101, 6, None)];
        let image = outputs[1].key_image;
        let tx: Transaction<Pruned> = Transaction::V2 {
            prefix: TransactionPrefix {
                additional_timelock: Timelock::None,
                inputs: vec![Input::ToKey {
                    amount: None,
                    key_offsets: vec![1],
                    key_image: CompressedPoint::from(image),
                }],
                outputs: vec![],
                extra: vec![],
            },
            proofs: None,
        };
        let mut b = chain(120, 1, 0, BEFORE, 0).remove(0);
        b.block = Block::new(
            b.block.header.clone(),
            b.block.miner_transaction().clone(),
            vec![[4; 32]],
        )
        .unwrap();
        b.transactions = vec![tx];
        spends(&b, 120, &mut outputs);
        assert_eq!(outputs[0].spent, None);
        assert_eq!(outputs[1].spent, Some(([4; 32], 120)));
    }

    // The stage-2 review's findings, each pinned.

    fn to_tip(state: &mut ScanState, sources: &[&dyn ChainSource]) -> Vec<Step> {
        let mut steps = Vec::new();
        for _ in 0..30 {
            match state.step(&keys(), sources) {
                Ok(Step::UpToDate { .. }) => break,
                Ok(step) => steps.push(step),
                Err(_) => break,
            }
        }
        steps
    }

    /// H1: a node on another chain, asked first every time, can never make
    /// the wallet step back; the honest operators carry it to the tip.
    #[test]
    fn one_node_alone_can_t_make_the_wallet_step_back() {
        let honest = chain(100, 60, 0, BEFORE, 0);
        let a = Fake::new("A", 100, BEFORE, honest.clone());
        let b = Fake::new("B", 100, BEFORE, honest.clone());
        let mut state = ScanState::new(100);
        to_tip(&mut state, &[&a, &b]);
        assert_eq!(state.next, 160);
        state.outputs.push(owned(150, 5, None));
        // The hostile node claims a longer chain forking at 140.
        let mut lie = chain(100, 40, 0, BEFORE, 0);
        lie.extend(chain(140, 40, 9, honest[39].block.hash(), 40));
        let h = Fake::new("H", 100, BEFORE, lie);
        let mut longer = honest.clone();
        longer.extend(chain(160, 10, 0, honest[59].block.hash(), 60));
        let a2 = Fake::new("A", 100, BEFORE, longer.clone());
        let b2 = Fake::new("B", 100, BEFORE, longer);
        let steps = to_tip(&mut state, &[&h, &a2, &b2]);
        assert!(
            !steps.iter().any(|s| matches!(s, Step::SteppedBack { .. })),
            "{steps:?}"
        );
        assert_eq!(state.next, 170);
        assert_eq!(state.outputs.len(), 1, "nothing forgotten");
    }

    /// M2: with the kept history gone and the scan past its start, a
    /// reorganisation is too deep to follow, never quietly accepted.
    #[test]
    fn a_reorganisation_past_what_is_kept_is_too_deep() {
        let a = Fake::new("A", 100, BEFORE, chain(100, 40, 0, BEFORE, 0));
        let b = Fake::new("B", 100, BEFORE, chain(100, 40, 0, BEFORE, 0));
        let mut state = ScanState::new(100);
        to_tip(&mut state, &[&a, &b]);
        state.recent.clear();
        let fork = chain(100, 50, 3, BEFORE, 0);
        let a2 = Fake::new("A", 100, BEFORE, fork.clone());
        let b2 = Fake::new("B", 100, BEFORE, fork);
        assert_eq!(state.step(&keys(), &[&a2, &b2]), Err(SyncError::TooDeep));
    }

    /// A chain whose block `heavy_at` asks more than a block's budget.
    fn with_heavy(heavy_at: u64) -> Vec<ScannableBlock> {
        let mut blocks = chain(100, 30, 0, BEFORE, 0);
        let mut previous = BEFORE;
        let mut index = 0;
        for b in blocks.iter_mut() {
            let mut header = b.block.header.clone();
            header.previous = previous;
            let mut miner = b.block.miner_transaction().clone();
            if b.block.number() as u64 == heavy_at {
                let point = |n: u64| {
                    EdwardsPoint::mul_base(&Scalar::from(n))
                        .compress()
                        .to_bytes()
                };
                let mut extra = Vec::new();
                for k in 0..250u64 {
                    extra.push(1u8);
                    extra.extend_from_slice(&point(k + 1));
                }
                let outputs = (0..400u64)
                    .map(|n| Output {
                        amount: Some(1),
                        key: CompressedPoint::from(point(10_000 + n)),
                        view_tag: Some(0),
                    })
                    .collect();
                if let Transaction::V2 { prefix, .. } = &mut miner {
                    *prefix = TransactionPrefix {
                        additional_timelock: prefix.additional_timelock,
                        inputs: prefix.inputs.clone(),
                        outputs,
                        extra,
                    };
                }
            }
            b.block = Block::new(header, miner, vec![]).unwrap();
            b.output_index_for_first_ringct_output = Some(index);
            index += ringct_outputs(b);
            previous = b.block.hash();
        }
        blocks
    }

    /// M1: work counted as the library does it; a heavy block stops the
    /// scan at that block (said, and the user may allow it), and a step
    /// that reaches one ends just before it.
    #[test]
    fn a_heavy_block_stops_the_scan_there_and_can_be_allowed() {
        let blocks = with_heavy(105);
        assert_eq!(block_work(&blocks[5]), 400 * 251);
        assert!(block_work(&blocks[4]) <= 1);
        let a = Fake::new("A", 100, BEFORE, blocks.clone());
        let b = Fake::new("B", 100, BEFORE, blocks);
        let mut state = ScanState::new(100);
        assert_eq!(
            state.step(&keys(), &[&a, &b]),
            Ok(Step::Scanned { from: 100, to: 104 })
        );
        assert_eq!(
            state.step(&keys(), &[&a, &b]),
            Err(SyncError::TooHeavy(105))
        );
        assert_eq!(state.next, 105, "stopped at it, not past it");
        state.allow_heavy_block(105);
        assert_eq!(state.allow_heavy, Some(105));
    }

    #[test]
    fn the_balance_uses_only_the_verified_tip_and_the_chain_s_time() {
        let mut state = ScanState::new(100);
        assert_eq!(state.balance(), Balance::default());
        let mut o = owned(100, 7, None);
        o.lock = Lock::Time(1_000);
        state.outputs.push(o);
        state.next = 120;
        state.tip_time = 879;
        // Deep enough, but the chain's time + 120 s is short of the lock.
        assert_eq!(
            state.balance(),
            Balance {
                spendable: 0,
                locked: 7
            }
        );
        state.tip_time = 880;
        assert_eq!(
            state.balance(),
            Balance {
                spendable: 7,
                locked: 0
            }
        );
        // A block lock unlocks a block early, as Monero's does.
        let mut by_block = owned(100, 3, None);
        by_block.lock = Lock::Block(120);
        state.outputs = vec![by_block];
        assert_eq!(
            state.balance(),
            Balance {
                spendable: 3,
                locked: 0
            }
        );
        let _ = BlockHeader {
            hardfork_version: 16,
            hardfork_signal: 16,
            timestamp: 0,
            previous: [0; 32],
            nonce: 0,
        };
    }

    /// A step back past this wallet's own spend leaves the output off the
    /// balance as pending, and forgets rings chosen above it (review of
    /// stage 3, M-D, M-E).
    #[test]
    fn a_step_back_keeps_an_undone_spend_pending_and_drops_new_rings() {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.tip_time = 77;
        state.recent.push_back((100, 179, [1; 32]));
        state.recent.push_back((180, 199, [2; 32]));
        let mut spent = owned(150, 9, Some(([5; 32], 185)));
        spent.ring = Some(vec![1]);
        spent.ring_tip = 170;
        let mut fresh = owned(160, 8, None);
        fresh.ring = Some(vec![2]);
        fresh.ring_tip = 190;
        fresh.ring_tries = 0;
        state.outputs = vec![spent, fresh, owned(190, 7, None)];
        assert_eq!(state.step_back().unwrap(), Step::SteppedBack { to: 180 });
        assert_eq!(state.outputs.len(), 2);
        assert_eq!(state.outputs[0].spent, None);
        assert_eq!(state.outputs[0].pending, Some(([5; 32], 77)));
        assert_eq!(state.outputs[0].ring, Some(vec![1]));
        assert_eq!(state.outputs[1].ring, None);
    }

    /// XMR review #3: a change of source forgets every kept batch but the
    /// oldest, so those blocks are fetched again from the new source.
    #[test]
    fn a_change_of_source_scans_the_recent_blocks_again() {
        let mut state = ScanState::new(100);
        state.next = 220;
        state.recent.push_back((100, 179, [1; 32]));
        state.recent.push_back((180, 199, [2; 32]));
        state.recent.push_back((200, 219, [3; 32]));
        state.outputs = vec![
            owned(150, 9, None),
            owned(185, 8, None),
            owned(210, 7, None),
        ];
        state.outputs[2].given_up = vec![[6; 32]];
        assert_eq!(state.recheck_recent(), Some(180));
        assert_eq!(state.next, 180);
        assert_eq!(state.recent.len(), 1);
        assert_eq!(state.outputs.len(), 1, "found above it: looked for again");
        // A given-up mark on an output forgotten is kept, and put back once
        // it is found again.
        assert_eq!(state.kept_marks, vec![([210; 32], vec![[6; 32]])]);
        state.outputs.push(owned(210, 7, None));
        state.restore_marks();
        assert!(state.kept_marks.is_empty());
        assert_eq!(state.outputs[1].given_up, vec![[6; 32]]);
        state.outputs.pop();
        // Nothing more to forget.
        assert_eq!(state.recheck_recent(), None);
        assert_eq!(state.next, 180);
    }

    /// ADR 0059 #4: a fresh subaddress each receive, never more than 150
    /// past the highest paid (inside wallet2's lookahead of 200); at the
    /// cap, the oldest unpaid one again; every one handed out is watched.
    #[test]
    fn subaddresses_are_handed_out_inside_other_wallets_lookahead() {
        const _: () = assert!(RECEIVE_GAP < WALLET2_MINOR_LOOKAHEAD);
        let mut state = ScanState::new(100);
        for want in 1..=RECEIVE_GAP {
            assert_eq!(state.next_receive(u64::from(want)), want);
        }
        assert_eq!(state.watched_minors(), WALLET2_MINOR_LOOKAHEAD);
        // The cap: the oldest unpaid again, then the next oldest.
        assert_eq!(state.next_receive(1_000), 1);
        assert_eq!(state.next_receive(1_001), 2);
        // Minor 10 is paid: the gap moves on from it.
        let mut paid = owned(150, 5, None);
        paid.minor = 10;
        state.outputs.push(paid);
        assert_eq!(state.watched_minors(), 10 + WALLET2_MINOR_LOOKAHEAD);
        for want in RECEIVE_GAP + 1..=10 + RECEIVE_GAP {
            assert_eq!(state.next_receive(2_000), want);
        }
        // At the cap again: never past 160, and never the paid one.
        for _ in 0..500 {
            let m = state.next_receive(3_000);
            assert!(m <= 10 + RECEIVE_GAP && m != 10, "{m}");
        }
        // Money at a minor another wallet handed out past every one handed
        // out here: the next is past it, and the gap moves on from it.
        let mut far = owned(151, 5, None);
        far.minor = 170;
        state.outputs.push(far);
        assert_eq!(state.next_receive(4_000), 171);
        assert_eq!(state.watched_minors(), 170 + WALLET2_MINOR_LOOKAHEAD);
    }

    /// A payment far up widens the watch, never narrows it below what was
    /// handed out; a batch is scanned again whenever it widens.
    #[test]
    fn the_watch_follows_the_highest_paid_minor() {
        let mut outputs = vec![owned(150, 5, None)];
        assert_eq!(watched_for(&outputs, &[]), WALLET2_MINOR_LOOKAHEAD);
        outputs[0].minor = 180;
        assert_eq!(watched_for(&outputs, &[]), 180 + WALLET2_MINOR_LOOKAHEAD);
        // A payment at 360 is inside it; after it, 560 is.
        outputs.push(owned(151, 5, None));
        outputs[1].minor = 360;
        assert_eq!(watched_for(&outputs, &[]), 560);
        // Handed out past it: still watched.
        assert_eq!(watched_for(&outputs, &[(900, 1)]), 900);
        // Never past the bound.
        outputs[1].minor = u32::MAX;
        assert_eq!(watched_for(&outputs, &[]), MAX_WATCHED_MINORS);
    }
}
