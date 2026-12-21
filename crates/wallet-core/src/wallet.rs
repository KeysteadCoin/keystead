//! The wallet: addresses, balance, history, sending.
//!
//! Chain data comes through [`ChainSource`]. The wallet never takes the
//! source's word for which blocks matter: it checks each block's filter
//! against the header's `filter_root` and fetches every block that matches
//! one of its addresses or coins, so a source cannot hide a payment.
//!
//! State lives in two files: `wallet.json` (the encrypted recovery phrase)
//! and `wallet.db` (addresses, coins and history, all of which can be
//! rebuilt from the phrase and the chain).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use keystead_common::address::{self, AddressError};
use keystead_common::{Amount, Decode, Encode, Hash256};
use keystead_consensus::bls::{FfgKey, FfgSig};
use keystead_consensus::ffg::VoteData;
use keystead_consensus::filter::chain_filter_hash;
use keystead_consensus::hashlock::{HashLock, Spend, WITNESS_HASHLOCK};
use keystead_consensus::pow::MEDIAN_TIME_SPAN;
use keystead_consensus::stake::Stake;
use keystead_consensus::vote::Vote;
use keystead_consensus::{
    Block, LockHash, Network, OutPoint, OutputKind, Params, SpendCondition, SpendPath, Tx, TxIn,
    TxOut, Witness,
};
use rusqlite::{params, Connection, OptionalExtension};

use crate::family::{self, FamilyError, FamilyRecord, Holder};
use crate::hd::{HdRoot, KeyChain};
use crate::inheritance::{self, ClaimCode, CodeError, HeirCode, PlanNote};
use crate::keys::{inheritance_policy, sign_input, sign_policy_input, KeyError};
use crate::keystore::{self, KdfParams, KeystoreError};
use crate::message::{self, MessageError};
use crate::phrase::RecoveryPhrase;
use crate::rollback::{Pin, PinStore, Pinned, Protection, WalletPins};
use crate::safety::{
    SafetyError, SafetySettings, SafetyState, SafetyStore, ScheduledSend, SAFETY_WAIT_SECS,
};
use crate::slip39::Slip39Error;
use crate::source::{ChainSource, SourceError};
use crate::swap;
use crate::swap_note::{find_notes, SwapNote, NOTE_LEN};

/// Delegating stakes' block votes to a helper node (ADR 0075; test
/// networks only).
mod delegation;
pub use delegation::{DelegationStake, PreparedDelegation};
mod helper;
pub use helper::{commission_bp, HelperTerms, PreparedNodeRecord};
/// Atomic swaps (ADR 0088, 0090) and the dollar bucket of spending safety.
mod swaps;
pub use swaps::{pays_offer_fee, SWAP_RECORDS_FILE};
/// Bitcoin payments and swap contracts, signed only here (ADR 0090,
/// review M3).
mod btc;
/// Solana: the standard account's address (phase 8, S2; ADR 0091).
mod sol;
pub use btc::{
    swap_depth, usd_asset, PreparedBtcSend, RecoveredBtcSwap, BTC, BTC_SWAP_DEPTH, LTC,
    LTC_SWAP_DEPTH,
};
pub use sol::{PreparedSolSend, SOL};
/// Dogecoin: the account's first address (phase 8; ADR 0098).
mod doge;
/// Ethereum: the first account's address, for ETH and USDC, and their
/// payments (phase 8; ADR 0098).
mod eth;
/// Monero: the account's primary address (phase 8; ADR 0059, 0098).
mod xmr;
pub use eth::{
    EthAccount, EthReplace, EthSendRequest, PreparedEthReplace, PreparedEthSend, ETH,
    REPLACE_PERCENT, USDC,
};
pub use xmr::{
    xmr_give_up_due, xmr_resend_due, PreparedXmrSend, XmrSession, XMR, XMR_GIVE_UP_SECS,
    XMR_MAINNET_GIVE_UP_BLOCKS, XMR_MAINNET_GIVE_UP_SECS, XMR_MAINNET_RESEND_SECS,
};
/// The address book, labels on own addresses, and stake names: local
/// display text only (ADR 0095).
mod labels;
#[cfg(test)]
mod rollback_tests;
pub use labels::{clean_label, Contact, OwnAddress, MAX_CONTACTS, MAX_LABEL_CHARS};

/// Unused addresses kept ready beyond the last used one. A restored wallet
/// finds its funds as long as no more than this many addresses in a row
/// were handed out and never paid.
pub const LOOKAHEAD: u32 = 20;
/// Unpaid chat request addresses open at once past the last paid receive
/// address ([`Wallet::request_address`]): well below [`LOOKAHEAD`], leaving
/// room for the Receive screen's address after them.
pub const MAX_OPEN_REQUESTS: usize = 10;
/// Meta key: which open request address is handed out next past the cap.
const REQUEST_TURN_KEY: &str = "request_turn";
/// Fee paid per byte of transaction. Twice the node's relay minimum.
pub const FEE_PER_BYTE: u64 = 2;
/// Lowest fee rate a payment may set: the node's relay minimum
/// (`MIN_RELAY_FEE_PER_BYTE`), below which nobody would pass it on.
pub const MIN_FEE_PER_BYTE: u64 = 1;
/// Highest fee rate a payment may set (ADR 0030): 500 times the default, a
/// guard against a mistyped fee rather than a market price.
pub const MAX_FEE_PER_BYTE: u64 = 1_000;
/// Most coins one payment may spend when they are chosen by hand. About
/// 72 KB of inputs, inside the 100 KB transaction limit.
pub const MAX_CHOSEN_COINS: usize = 500;
/// Change smaller than this is not worth an output; it is added to the fee.
pub const DUST: u64 = 1_000;
/// Block hashes remembered for detecting reorganisations.
const REORG_MEMORY: u64 = 1_000;
/// The `withdrawable` table's mark for a coin the source no longer has
/// ([`crate::source::Withdrawable::Gone`]).
const GONE: i64 = -2;

/// The encrypted wallet file in a wallet folder.
pub const KEYSTORE_FILE: &str = "wallet.json";
const DB_FILE: &str = "wallet.db";
/// The `meta` row pinning the safety file's generation (pentest F-18).
const SAFETY_PIN: &str = "safety_pin";
/// This folder's ID in the rollback pin (ADR 0086 #17), kept in the
/// database too (encrypted, keyed from the seed: it can be put back, never
/// edited), which is the authority: a reset keeps it, and a safety file
/// with another ID is not this folder's (re-review N1).
const ROLLBACK_FOLDER: &str = "rollback_folder";

#[derive(Debug, thiserror::Error)]
pub enum WalletError {
    #[error(transparent)]
    Keystore(#[from] KeystoreError),
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error("wallet database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("could not reach the network: {0}")]
    Source(#[from] SourceError),
    #[error("no wallet exists in this folder yet")]
    NoWallet,
    #[error("confirm your recovery phrase before receiving money")]
    BackupNotConfirmed,
    #[error("the amount must be more than zero")]
    ZeroAmount,
    #[error(
        "not enough money: you can spend {available}, but this needs {needed} including the fee"
    )]
    InsufficientFunds { available: Amount, needed: Amount },
    #[error("the smallest amount you can stake is {minimum}")]
    StakeTooSmall { minimum: Amount },
    #[error("that stake was not found, or is already being unlocked")]
    NoSuchStake,
    #[error("the chain data received does not check out ({0}); not using it")]
    SourceMismatch(&'static str),
    #[error("wallet data is damaged: {0}")]
    Corrupt(String),
    /// ADR 0086 #17: the folder is an older copy from before this wallet's
    /// history was encrypted here (a plain database where the pin says it
    /// was sealed). Refused, and nothing changed: a plain database can be
    /// made by anyone who can write the folder.
    #[error(
        "this wallet's files are an older copy, from before its history was encrypted on \
         this computer, so they can't be trusted. Nothing was changed. To use this wallet \
         here, restore it from its recovery words."
    )]
    RolledBackBeforeEncryption,
    /// A finality signing history that can't be read or isn't this
    /// network's (ADR 0079).
    #[error("{0}")]
    SigningHistory(String),
    #[error(transparent)]
    Safety(#[from] SafetyError),
    #[error(transparent)]
    Message(#[from] MessageError),
    #[error("that address does not belong to this wallet")]
    NotOurAddress,
    #[error("a name needs 1 to {MAX_LABEL_CHARS} characters")]
    BadLabel,
    #[error("the address book is full ({MAX_CONTACTS} people); remove someone first")]
    AddressBookFull,
    #[error(
        "{MAX_OPEN_REQUESTS} of your addresses are still waiting to be paid; use one of those first"
    )]
    TooManyOpenAddresses,
    #[error("while an inheritance plan is on, payments to you all go to the plan's one address")]
    PlanAddressOnly,
    #[error(
        "the fee must be between {MIN_FEE_PER_BYTE} and {MAX_FEE_PER_BYTE} base units per byte"
    )]
    FeeRateOutOfRange,
    #[error(
        "one of the chosen coins cannot be spent: it is already being spent, is staked or \
         unlocking, is a reward that is not spendable yet, or is not this wallet's"
    )]
    CoinNotAvailable,
    #[error("the same coin was chosen twice")]
    CoinChosenTwice,
    #[error("choose at most {MAX_CHOSEN_COINS} coins for one payment")]
    TooManyCoins,
    #[error(
        "your money is spread over too many small coins for one transaction (at most \
         {MAX_CHOSEN_COINS} fit), so up to {can_send} can be used now; to use it all, first \
         combine small coins on the Send money screen"
    )]
    TooManySmallCoins { can_send: Amount },
    #[error("there are not enough small coins to be worth combining")]
    NothingToCombine,
    #[error(
        "an earlier payment that the network dropped could still go through, and the money it \
         used cannot be spent again yet to rule that out; try again once that money is spendable"
    )]
    DroppedNotCancellable,
    #[error(transparent)]
    Recovery(#[from] Slip39Error),
    #[error(transparent)]
    FamilyNames(#[from] FamilyError),
    #[error("{0}")]
    Family(String),
    #[error(transparent)]
    Code(#[from] CodeError),
    #[error("{0}")]
    Inheritance(String),
    /// An atomic swap step that can't be done (ADR 0088, 0090).
    #[error("{0}")]
    Swap(String),
    /// The app's sealed swap records (ADR 0090 #5).
    #[error(transparent)]
    Sealed(#[from] crate::sealed::SealedError),
    /// The Bitcoin wallet refused (its message is plain words).
    #[error("{0}")]
    Bitcoin(String),
    /// A SOL payment refused (plain words).
    #[error("{0}")]
    Sol(String),
    /// ETH or USDC refused (plain words).
    #[error("{0}")]
    Eth(String),
    /// DOGE refused (plain words).
    #[error("{0}")]
    Doge(String),
    /// XMR refused (plain words).
    #[error("{0}")]
    Xmr(String),
    /// A delegation refused (plain words).
    #[error("{0}")]
    Delegation(String),
    /// Running a helper node refused (plain words).
    #[error("{0}")]
    Helper(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Balance {
    /// Everything the wallet owns, including change still on its way back
    /// from a payment that has not confirmed yet.
    pub total: Amount,
    /// What can be sent right now.
    pub spendable: Amount,
    /// Mining rewards still maturing.
    pub immature: Amount,
    /// Locked in staking. Owned, but must be unstaked before spending.
    pub staked: Amount,
    /// Unstaked and waiting out the unlock delay.
    pub unlocking: Amount,
    /// Change expected back from unconfirmed payments (included in `total`).
    pub pending_change: Amount,
    /// Payments from others that are on their way but not yet in a block.
    /// NOT included in `total`: until confirmed they can still fail.
    pub incoming: Amount,
    /// Inheritances this wallet is heir to whose wait isn't over (ADR
    /// 0051). NOT included in `total`: the owner can still move them.
    pub waiting: Amount,
    /// Inheritances whose wait is over, until claimed. NOT included in
    /// `total`: the owner can still take them back.
    pub claimable: Amount,
    /// Stake and unlocking coins burned because their finality key signed
    /// two conflicting votes (`finality.md` §8). NOT included in `total`:
    /// they no longer exist.
    pub burned: Amount,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub txid: Hash256,
    /// `None` while unconfirmed.
    pub height: Option<u64>,
    /// Once confirmed, when this wallet got the block if it was following
    /// the chain then, else the block's own stamp; the time of sending
    /// before that.
    pub time: u64,
    /// Paid to this wallet's addresses by the transaction.
    pub received: Amount,
    /// Taken from this wallet's coins by the transaction.
    pub sent: Amount,
    /// Known only for transactions this wallet made.
    pub fee: Option<Amount>,
    /// True for a mining or staking reward, which cannot be spent until it
    /// matures.
    pub mined: bool,
    /// True when everything this wallet got from the block's reward was
    /// payment for its stakes' votes, not for finding the block. (When it
    /// was both, the entry counts as mined.)
    pub staking_reward: bool,
    /// Set when the transaction moved this wallet's own coins into or out
    /// of staking rather than paying anyone.
    pub staking: Option<StakingMove>,
    /// True when it only moved an inheritance this wallet is heir to (the
    /// owner's own coins, ADR 0051): no payment to or from this wallet.
    pub inheritance: bool,
}

/// One transaction as its Details view shows it (ADR 0029).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryDetail {
    pub entry: HistoryEntry,
    /// Who this wallet paid. Known only for payments made from this
    /// install: one found while syncing a restored wallet has `None`.
    pub recipient: Option<LockHash>,
    /// True for a payment that went only to this wallet's own addresses.
    pub to_self: bool,
    /// What moved: the payment (without fee), the amount received, the
    /// reward, or the coins moved into or out of staking. `None` only for
    /// a payment to ourselves that a reorg or a rejected block took back
    /// out of its block: how much went where is not known until it is in
    /// a block again.
    pub amount: Option<Amount>,
    /// This wallet's receiving addresses the transaction paid. Empty for a
    /// payment not yet in a block.
    pub paid_to: Vec<LockHash>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StakingMove {
    Staked(Amount),
    Unstaked(Amount),
}

/// One of this wallet's stakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalletStake {
    pub outpoint: OutPoint,
    pub amount: Amount,
    /// Block that locked it.
    pub height: u64,
    /// First block at which it counts for voting and rewards.
    pub eligible_from: u64,
}

/// Coins that have been unstaked and are waiting to become spendable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnlockingCoin {
    /// The unstaking transaction that made it.
    pub txid: Hash256,
    pub amount: Amount,
    /// First block at which the coins can be spent. While they wait in
    /// finality's exit queue (`finality.md` §2), the earliest they could:
    /// it moves later while they wait.
    pub spendable_from: u64,
}

/// A signed staking or unstaking transaction, ready for confirmation. It
/// only moves this wallet's own coins into or out of a stake. Its
/// transaction is read-only, so it cannot be swapped for a payment.
#[derive(Clone, Debug)]
pub struct PreparedStaking {
    tx: Tx,
    pub action: StakingMove,
    pub fee: Amount,
    /// Ordinary change coming back (staking only).
    pub change: Amount,
    /// Which voting key the new stake uses (staking only).
    vote_index: Option<u32>,
}

impl PreparedStaking {
    pub fn tx(&self) -> &Tx {
        &self.tx
    }
}

impl HistoryEntry {
    /// True if this wallet paid for the transaction.
    pub fn is_outgoing(&self) -> bool {
        !self.sent.is_zero()
    }

    /// The amount that left the wallet for someone else (excluding the fee),
    /// or that arrived from someone else.
    pub fn amount(&self) -> Amount {
        if self.is_outgoing() {
            self.sent
                .checked_sub(self.received)
                .and_then(|net| net.checked_sub(self.fee.unwrap_or(Amount::ZERO)))
                .unwrap_or(Amount::ZERO)
        } else {
            self.received
        }
    }
}

/// The address for one request for money ([`Wallet::request_address`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestAddress {
    pub address: String,
    /// The inheritance plan's one address, which every request shares
    /// while the plan is on: the user should be told so.
    pub shared: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Height the wallet is now synced to.
    pub height: u64,
    /// Blocks whose filters were checked.
    pub blocks_scanned: u64,
    /// Blocks downloaded in full because their filter matched.
    pub blocks_fetched: u64,
    /// Blocks undone because the chain reorganised.
    pub blocks_rolled_back: u64,
    /// The pass reached the source's tip and did its closing steps. False
    /// when [`Wallet::sync_for`] ran out of time first: the next pass
    /// carries on from `height`.
    pub complete: bool,
}

/// A signed payment, ready to show the user for confirmation. Sending or
/// cancelling uses it up, so it cannot be given back after it was sent.
///
/// Only this crate can make one, and only after the spending-safety checks
/// have passed and counted it ([`Wallet::prepare_send`]); its fields are
/// read-only, so a caller cannot dress up one payment as another. If it is
/// not sent, give it back with [`Wallet::cancel_prepared`].
#[derive(Debug)]
pub struct PreparedSend {
    tx: Tx,
    recipient: LockHash,
    amount: Amount,
    fee: Amount,
    change: Amount,
    new_recipient: bool,
    lookalike_of: Option<String>,
    /// Its entry against the sending limit.
    spend_id: u64,
    /// The scheduled payment it completes, to put back if sending fails.
    scheduled: Option<ScheduledSend>,
    /// Coins chosen by hand (ADR 0030); 0 when chosen automatically.
    chosen_coins: usize,
    /// Dropped payments this one spends a coin of, so they can never
    /// confirm as well (ADR 0031).
    cancels_dropped: usize,
}

impl PreparedSend {
    pub fn tx(&self) -> &Tx {
        &self.tx
    }

    pub fn recipient(&self) -> LockHash {
        self.recipient
    }

    pub fn amount(&self) -> Amount {
        self.amount
    }

    pub fn fee(&self) -> Amount {
        self.fee
    }

    pub fn change(&self) -> Amount {
        self.change
    }

    /// True the first time this wallet pays this address: the UI warns.
    pub fn new_recipient(&self) -> bool {
        self.new_recipient
    }

    /// An address this wallet knows (its own, or one it has paid) that
    /// starts and ends like the recipient but is not it: the address-
    /// poisoning trick. The UI warns loudly.
    pub fn lookalike_of(&self) -> Option<&str> {
        self.lookalike_of.as_deref()
    }

    /// Whether it completes a scheduled payment.
    pub fn scheduled_id(&self) -> Option<u64> {
        self.scheduled.as_ref().map(|s| s.id)
    }

    /// What leaves the wallet in total.
    pub fn total(&self) -> Amount {
        self.amount.checked_add(self.fee).unwrap_or(self.amount)
    }

    /// How many coins were chosen by hand; 0 when chosen automatically.
    pub fn chosen_coins(&self) -> usize {
        self.chosen_coins
    }

    /// How many dropped payments this one makes invalid for good, by
    /// spending one of their coins (ADR 0031).
    pub fn cancels_dropped(&self) -> usize {
        self.cancels_dropped
    }
}

/// How a payment is put together (ADR 0030). The default, which Simple
/// mode always uses, is the standard fee and automatic coin choice. Every
/// spending-safety rule applies the same whatever is chosen here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SendOptions {
    /// Fee rate in base units per byte, from [`MIN_FEE_PER_BYTE`] to
    /// [`MAX_FEE_PER_BYTE`]. `None`: [`FEE_PER_BYTE`].
    pub fee_per_byte: Option<u64>,
    /// Spend exactly these coins, all of them, with any change coming back.
    /// Empty: choose automatically.
    pub coins: Vec<OutPoint>,
}

impl SendOptions {
    fn fee_rate(&self) -> Result<u64, WalletError> {
        match self.fee_per_byte {
            None => Ok(FEE_PER_BYTE),
            Some(rate) if (MIN_FEE_PER_BYTE..=MAX_FEE_PER_BYTE).contains(&rate) => Ok(rate),
            Some(_) => Err(WalletError::FeeRateOutOfRange),
        }
    }
}

/// One of this wallet's coins that a payment could spend, now or later
/// (stakes are listed separately), for choosing coins by hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WalletCoin {
    pub outpoint: OutPoint,
    pub amount: Amount,
    /// The address holding it.
    pub lock: LockHash,
    /// Block that created it.
    pub height: u64,
    pub state: CoinState,
    /// For an unlocking coin, the first block it can be spent at (the
    /// earliest, while it waits in finality's exit queue).
    pub unlocks_at: Option<u64>,
}

struct Coin {
    outpoint: OutPoint,
    output: TxOut,
    height: u64,
    coinbase: bool,
}

/// How many characters at each end of an address are compared for
/// look-alikes, after the network prefix and the fixed version character.
const LOOKALIKE_END: usize = 6;
/// How many of those `2 * LOOKALIKE_END` places must hold the same
/// character for a warning. The first and last 4 matching (8) always warn,
/// as before; so do 3 + 4 or 4 + 3, which used to pass and are cheap to
/// grind (pentest F-21). Two unrelated addresses share 6 or more of the 12
/// places (32 characters each) about once in 1.2 to 1.4 million pairs: rare
/// for one check, but a wallet comparing each payment with thousands of
/// known addresses will now and then warn on an honest one.
const LOOKALIKE_MATCHES: usize = 6;

/// Whether `other` starts and ends like `recipient` (most of the first and
/// last [`LOOKALIKE_END`] characters after the address's prefix, place by
/// place) without being it: the address-poisoning look-alike
/// (`wallet-safety.md` Part 2, ADR 0019). Both are addresses as written; a
/// different prefix never matches.
pub fn looks_alike(recipient: &str, other: &str) -> bool {
    // Addresses are ASCII; anything else is someone's text, and is never
    // cut inside a character (review: a chat request's "address").
    if !recipient.is_ascii() || !other.is_ascii() || recipient == other {
        return false;
    }
    let ends = |a: &str| {
        let (prefix, data) = a.rsplit_once('1').unwrap_or(("", a));
        let data = data.as_bytes();
        let n = data.len();
        (n > 2 * LOOKALIKE_END).then(|| {
            let places: Vec<u8> = data[1..=LOOKALIKE_END]
                .iter()
                .chain(&data[n - LOOKALIKE_END..])
                .copied()
                .collect();
            (prefix.to_string(), places)
        })
    };
    let (Some((prefix_a, a)), Some((prefix_b, b))) = (ends(recipient), ends(other)) else {
        return false;
    };
    prefix_a == prefix_b && a.iter().zip(&b).filter(|(x, y)| x == y).count() >= LOOKALIKE_MATCHES
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoinState {
    Spendable,
    /// A mining reward not yet mature.
    Maturing,
    Staked,
    /// Unstaked, still inside the unlock delay.
    Unlocking,
    /// Not a coin this wallet can spend or count: a data output, or an
    /// extension output (ADR 0047). The scan never records them; a stored
    /// one is left out of every total and never chosen.
    Unusable,
    /// An inheritance this wallet is heir to, whose wait isn't over (ADR
    /// 0051): not this wallet's to spend yet, and in no total but its own.
    Waiting,
    /// An inheritance whose wait is over: this wallet may claim it, but
    /// the owner can still take it back, so it is in no total and never
    /// chosen for a payment until claimed ([`Wallet::prepare_claim`]).
    Claimable,
    /// Burned: its finality key signed two conflicting votes, and evidence
    /// of it was put in a block (`finality.md` §8). Gone for good.
    Burned,
}

fn kind_code(kind: &OutputKind) -> u32 {
    match kind {
        OutputKind::Pay => 0,
        OutputKind::Stake { .. } => 1,
        OutputKind::Unbonding => 2,
        // Never recorded (the scan skips them, ADR 0047).
        OutputKind::Data(_) => 3,
        OutputKind::Extension(_) => 4,
    }
}

/// An epoch as SQLite's integer (epochs stay far below 2^63).
fn epoch_i64(epoch: u64) -> i64 {
    i64::try_from(epoch).unwrap_or(i64::MAX)
}

/// Records the keys `evidence` in the block at `height` burns: every key
/// both votes of a piece name (`finality.md` §8).
fn record_burned_keys(
    db: &rusqlite::Connection,
    evidence: &[keystead_consensus::ffg::Evidence],
    height: u64,
) -> Result<(), WalletError> {
    for piece in evidence {
        for key in piece
            .first
            .keys
            .iter()
            .filter(|k| piece.second.keys.contains(k))
        {
            record_burned_key(db, key, height)?;
        }
    }
    Ok(())
}

/// Records `key` as burned by height `height`, keeping the lowest height
/// known, so a reorg removes the record only with the block that burned it.
fn record_burned_key(
    db: &rusqlite::Connection,
    key: &[u8; 48],
    height: u64,
) -> Result<(), WalletError> {
    db.execute(
        "INSERT INTO burned_keys (key, height) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET height = MIN(height, excluded.height)",
        params![key.to_vec(), height],
    )?;
    Ok(())
}

/// The `meta` key: one past the highest swap counter this wallet knows of
/// (ADR 0090 #4), so a restore tries counters up to it plus
/// [`SWAP_COUNTER_LOOKAHEAD`].
const SWAP_NEXT: &str = "swap_next";
/// The `meta` key: the lowest height a swap lock registered late needs
/// read again from ([`Wallet::watch_swap_lock`]).
const SWAP_RESCAN_FROM: &str = "swap_rescan_from";
/// Swap counters tried beyond the highest known when looking for recovery
/// notes (ADR 0090 #4).
pub const SWAP_COUNTER_LOOKAHEAD: u32 = 100;
/// No swap counter reaches this (review L1): it bounds the note scan, and
/// a higher mark in `wallet.db` is taken as damage, not as swaps.
pub const MAX_SWAP_COUNTER: u32 = 1 << 20;

/// The counters a note scan tries: up to the highest known plus the
/// lookahead plus [`crate::safety::MAX_UNLOCKED_SWAP_COUNTERS`]. A wallet
/// restored from the phrase starts its own new counters one lookahead past
/// the highest it found (review H1), and at most that many counters are
/// handed out above the highest lock before the next one (ADR 0093,
/// pentest P-3): a later restore must still find it.
fn swap_scan_bound(next: u32) -> u32 {
    next.saturating_add(
        SWAP_COUNTER_LOOKAHEAD + crate::safety::MAX_UNLOCKED_SWAP_COUNTERS as u32 + 1,
    )
    .min(MAX_SWAP_COUNTER)
}
/// A data output carrying a swap recovery note (as [`NOTE_OUTPUT_SIZE`]).
const SWAP_NOTE_OUTPUT_SIZE: u64 = 8 + 32 + 1 + 4 + NOTE_LEN as u64;

fn meta_u32(db: &Connection, key: &str) -> Result<Option<u32>, WalletError> {
    Ok(db
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .and_then(|v| <[u8; 4]>::try_from(v.as_slice()).ok())
        .map(u32::from_le_bytes))
}

/// A rollback the safety clock hasn't seen yet (see [`Wallet::sync_for`]).
const REORG_UNCLOCKED: &str = "reorg_unclocked";

fn set_meta_u32(db: &Connection, key: &str, value: u32) -> Result<(), WalletError> {
    db.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value.to_le_bytes().to_vec()],
    )?;
    Ok(())
}

/// One past the highest swap counter known: from the `meta` row and from
/// the notes found, never past [`MAX_SWAP_COUNTER`] (a higher one is an
/// edit, and handing out counters then stops; review L1).
fn swap_next(db: &Connection) -> Result<u32, WalletError> {
    let noted: Option<u32> =
        db.query_row("SELECT MAX(counter) FROM swap_notes", [], |row| row.get(0))?;
    Ok(meta_u32(db, SWAP_NEXT)?
        .unwrap_or(0)
        .max(noted.map_or(0, |n| n.saturating_add(1)))
        .min(MAX_SWAP_COUNTER))
}

/// Remembers that counter `n` is in use.
fn raise_swap_next(db: &Connection, n: u32) -> Result<(), WalletError> {
    if n >= MAX_SWAP_COUNTER {
        return Err(WalletError::Swap("that swap number is out of range".into()));
    }
    let next = n.saturating_add(1);
    if meta_u32(db, SWAP_NEXT)?.is_none_or(|known| known < next) {
        set_meta_u32(db, SWAP_NEXT, next)?;
    }
    Ok(())
}

/// Watches `lock` from `from_height` (keeping the lower height if it is
/// already watched). Returns the height it was watched from before.
fn add_swap_watch(
    db: &Connection,
    lock: &LockHash,
    from_height: u64,
) -> Result<Option<u64>, WalletError> {
    let before: Option<u64> = db
        .query_row(
            "SELECT from_height FROM swap_watch WHERE lock = ?1",
            params![lock.0.to_vec()],
            |row| row.get(0),
        )
        .optional()?;
    db.execute(
        "INSERT INTO swap_watch (lock, from_height) VALUES (?1, ?2)
         ON CONFLICT(lock) DO UPDATE SET from_height = MIN(from_height, excluded.from_height)",
        params![lock.0.to_vec(), from_height],
    )?;
    Ok(before)
}

/// The HMAC-SHA-256 of a recovery-note row (review M1), under a key from
/// the seed: `wallet.db` isn't encrypted, so a row is used only if its MAC
/// checks out. It covers every column the restore reads.
fn swap_note_mac(
    root: &HdRoot,
    txid: &Hash256,
    counter: u32,
    vout: u32,
    lock: &LockHash,
    height: u64,
    note: &[u8],
) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    let key = root.swap_row_key();
    // HMAC takes a key of any length, so this cannot fail.
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(key.as_ref())
        .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
    mac.update(&txid.0);
    mac.update(&counter.to_le_bytes());
    mac.update(&vout.to_le_bytes());
    mac.update(&lock.0);
    mac.update(&height.to_le_bytes());
    mac.update(note);
    mac.finalize().into_bytes().into()
}

/// Looks for a swap recovery note in `tx`, one of this wallet's own
/// transactions, and keeps it only if the lock it rebuilds is an output of
/// `tx` (ADR 0090 #4; this rules out a wrong-key match, see
/// `swap_note.rs`): then the lock is watched from this block on. The row
/// is stored with its MAC (review M1). Counters are tried up to
/// [`swap_scan_bound`]; a false match at one counter (rare, and caught by
/// the check) doesn't hide the real one at another.
fn record_swap_notes(
    db: &Connection,
    root: &HdRoot,
    tx: &Tx,
    txid: &Hash256,
    height: u64,
) -> Result<(), WalletError> {
    let Some(data) = tx.outputs.iter().find_map(|o| match &o.kind {
        OutputKind::Data(data) if data.as_slice().len() == NOTE_LEN => Some(data.as_slice()),
        _ => None,
    }) else {
        return Ok(());
    };
    let bound = swap_scan_bound(swap_next(db)?);
    for (n, note) in find_notes(root, data, 0..bound) {
        let Ok(lock) = swap::own_lock(root, n, &note) else {
            continue;
        };
        let lock = lock.lock_hash();
        let Some(vout) = tx
            .outputs
            .iter()
            .position(|o| o.lock == lock && o.kind == OutputKind::Pay && !o.amount.is_zero())
        else {
            continue;
        };
        let mac = swap_note_mac(root, txid, n, vout as u32, &lock, height, data);
        db.execute(
            "INSERT INTO swap_notes (txid, counter, vout, lock, height, note, mac)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(txid) DO UPDATE SET height = excluded.height, counter = excluded.counter,
                 vout = excluded.vout, lock = excluded.lock, note = excluded.note,
                 mac = excluded.mac",
            params![
                txid.0.to_vec(),
                n,
                vout as u32,
                lock.0.to_vec(),
                height,
                data,
                mac.to_vec()
            ],
        )?;
        add_swap_watch(db, &lock, height)?;
        raise_swap_next(db, n)?;
        break;
    }
    Ok(())
}

/// The secret a claim through `input` reveals, if it spends a coin at the
/// hash lock `coin_lock` the claim way. Checked: the witness's program must
/// be that lock's, and the secret must hash to its hash.
fn swap_spend_secret(input: &TxIn, coin_lock: &LockHash) -> Option<[u8; 32]> {
    let SpendPath::Reserved {
        version,
        program,
        data,
    } = &input.witness.path
    else {
        return None;
    };
    if *version != WITNESS_HASHLOCK {
        return None;
    }
    let lock = HashLock::from_program(program).ok()?;
    if lock.lock_hash() != *coin_lock {
        return None;
    }
    match Spend::from_data(data) {
        Ok(Spend::Claim { secret, .. }) if swap::secret_hash(&secret) == lock.hash => Some(secret),
        _ => None,
    }
}

fn keep_secret(db: &Connection, secret: &[u8; 32]) -> Result<(), WalletError> {
    db.execute(
        "INSERT OR IGNORE INTO swap_secrets (hash, secret) VALUES (?1, ?2)",
        params![swap::secret_hash(secret).to_vec(), secret.to_vec()],
    )?;
    Ok(())
}

/// Keeps the secrets `tx` reveals by claiming watched swap coins.
fn learn_swap_secrets(db: &Connection, tx: &Tx) -> Result<(), WalletError> {
    for input in &tx.inputs {
        let lock: Option<Vec<u8>> = db
            .query_row(
                "SELECT lock FROM swap_coins WHERE txid = ?1 AND vout = ?2",
                params![input.prevout.txid.0.to_vec(), input.prevout.vout],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(lock) = lock {
            if let Some(secret) = swap_spend_secret(input, &lock_from(lock)?) {
                keep_secret(db, &secret)?;
            }
        }
    }
    Ok(())
}

/// Records what `tx`, in the block at `height`, did to watched swap locks:
/// coins paid to them, and spends of coins at them (with the spending
/// transaction, and a claim's secret). Whether it spent one.
fn apply_swap_events(
    db: &Connection,
    tx: &Tx,
    txid: &Hash256,
    height: u64,
) -> Result<bool, WalletError> {
    let mut spent_any = false;
    let mut tx_bytes: Option<Vec<u8>> = None;
    for (index, input) in tx.inputs.iter().enumerate() {
        let lock: Option<Vec<u8>> = db
            .query_row(
                "SELECT lock FROM swap_coins WHERE txid = ?1 AND vout = ?2",
                params![input.prevout.txid.0.to_vec(), input.prevout.vout],
                |row| row.get(0),
            )
            .optional()?;
        let Some(lock) = lock else {
            continue;
        };
        let secret = swap_spend_secret(input, &lock_from(lock)?);
        if let Some(secret) = &secret {
            keep_secret(db, secret)?;
        }
        let bytes = tx_bytes.get_or_insert_with(|| tx.to_bytes());
        db.execute(
            "UPDATE swap_coins SET spent_tx = ?1, spent_input = ?2, spent_height = ?3,
                 secret = ?4
             WHERE txid = ?5 AND vout = ?6",
            params![
                bytes.as_slice(),
                index as u32,
                height,
                secret.map(|s| s.to_vec()),
                input.prevout.txid.0.to_vec(),
                input.prevout.vout
            ],
        )?;
        spent_any = true;
    }
    for (vout, output) in tx.outputs.iter().enumerate() {
        if output.amount.is_zero() || output.is_extension() {
            continue;
        }
        let watched: Option<i64> = db
            .query_row(
                "SELECT 1 FROM swap_watch WHERE lock = ?1",
                params![output.lock.0.to_vec()],
                |row| row.get(0),
            )
            .optional()?;
        if watched.is_none() {
            continue;
        }
        db.execute(
            "INSERT INTO swap_coins (txid, vout, lock, height, coinbase, output)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(txid, vout) DO UPDATE SET
                 height = excluded.height, output = excluded.output",
            params![
                txid.0.to_vec(),
                vout as u32,
                output.lock.0.to_vec(),
                height,
                tx.is_coinbase(),
                output.to_bytes()
            ],
        )?;
    }
    Ok(spent_any)
}

/// Forgets what the block at `height` did to swap coins and notes (it was
/// disconnected, or its transactions cancelled). Secrets learned stay.
/// Forgets what the swap scan recorded at `height` and above.
fn forget_swap_height(db: &Connection, height: u64) -> Result<(), WalletError> {
    db.execute("DELETE FROM swap_coins WHERE height >= ?1", params![height])?;
    db.execute(
        "UPDATE swap_coins SET spent_tx = NULL, spent_input = NULL, spent_height = NULL,
             secret = NULL
         WHERE spent_height >= ?1",
        params![height],
    )?;
    db.execute("DELETE FROM swap_notes WHERE height >= ?1", params![height])?;
    Ok(())
}

/// A coin paid to a watched swap lock (ADR 0090), as the scan found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapCoin {
    pub outpoint: OutPoint,
    /// Its amount and lock (check it is the agreed amount, and a Pay coin
    /// that isn't a coinbase, before acting on it; ADR 0088 #13).
    pub output: TxOut,
    pub height: u64,
    pub coinbase: bool,
    /// Blocks it is deep, counting its own (1 in the latest block scanned).
    pub confirmations: u64,
    /// In final history, by the `final_height` given.
    pub is_final: bool,
    pub spend: Option<SwapCoinSpend>,
}

/// How a swap coin was spent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwapCoinSpend {
    /// The spending transaction, whole: its input [`Self::input`]'s
    /// witness says how (a claim carries the secret).
    pub tx: Tx,
    pub input: u32,
    pub height: u64,
    /// A claim's secret, checked against the lock's hash. `None`: a refund
    /// (or a claim whose witness didn't check out, which consensus would
    /// not have let into a block).
    pub secret: Option<[u8; 32]>,
    pub is_final: bool,
}

/// A swap found from a recovery note in one of this wallet's own lock
/// transactions (ADR 0090 #4), for the swap logic to resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredSwap {
    /// The swap's counter: its key is [`Wallet::swap_key`]`(counter)`, and
    /// as maker its secret [`Wallet::swap_secret`]`(counter)`.
    pub counter: u32,
    pub note: SwapNote,
    /// This wallet's own KSTD lock, rebuilt from the note and checked to
    /// be an output of the transaction carrying it. The other side's lock
    /// is on the other chain: its owner's key is `note.their_key` (refund),
    /// ours the claim key, with `note.hash` and `note.their_timeout`, for
    /// that chain's code to rebuild.
    pub lock: HashLock,
    /// The lock transaction and the lock's output in it.
    pub txid: Hash256,
    pub vout: u32,
    pub height: u64,
}

/// A claim or refund of a swap coin, signed and ready to send with
/// [`Wallet::send_swap_spend`]. It pays this wallet's own address, so it
/// counts against no limit (ADR 0090 #13); only this crate can make one.
pub struct PreparedSwapSpend {
    tx: Tx,
    amount: Amount,
    fee: Amount,
    claim: bool,
}

/// Redacted (review L4): a claim's witness holds the secret, which stays
/// private until the claim is broadcast, so no log or panic message shows
/// the transaction.
impl std::fmt::Debug for PreparedSwapSpend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSwapSpend")
            .field("amount", &self.amount)
            .field("fee", &self.fee)
            .field("claim", &self.claim)
            .finish_non_exhaustive()
    }
}

impl PreparedSwapSpend {
    pub fn tx(&self) -> &Tx {
        &self.tx
    }

    /// What arrives at this wallet's address.
    pub fn amount(&self) -> Amount {
        self.amount
    }

    pub fn fee(&self) -> Amount {
        self.fee
    }

    /// A claim (with the secret) rather than a refund.
    pub fn is_claim(&self) -> bool {
        self.claim
    }
}

/// The signing record's floor row (`Wallet::begin_finality_watch`): no
/// vote's encoding, so no vote ever matches it.
const FLOOR_ROW: &[u8] = b"floor";

/// Epochs the wallet watches for its finality key signing elsewhere before
/// it signs (`finality.md` §12, one signer per key).
pub const DOPPELGANGER_EPOCHS: u64 = 2;

/// The most extra epochs a watch adds, chosen at random at each start
/// (ADR 0112): two computers with one phrase started together would
/// otherwise finish their watches at once, each before seeing the other.
pub const DOPPELGANGER_EXTRA_MAX: u64 = 2;

/// Epochs the long watch lasts (ADR 0120), before its random extra: a key's
/// first watch on this computer when only the release-pinned seeds, not
/// peers in enough network groups, confirmed the chain. About 12 hours at
/// mainnet's 20-minute epochs (16 at testnet's 27): long enough to see the
/// key signing on another computer that is only on for part of a day.
/// Only epochs with a vote due count, as for the usual watch.
pub const LONG_WATCH_EPOCHS: u64 = 36;

/// `meta` key: the current watch is the long one (one byte, 1); absent
/// means the usual watch.
const FFG_LONG: &str = "ffg_long";

/// `meta` key: this watch's extra epochs (one byte, 0 to
/// [`DOPPELGANGER_EXTRA_MAX`]); absent means none.
const FFG_EXTRA: &str = "ffg_extra";

/// `meta` key: the epochs of the current watch in which this key had a
/// finality vote due (ADR 0112): their count and the latest, 8 bytes each,
/// little-endian. A watch ends only after as many such epochs as it lasts,
/// since a twin that has nothing to sign can't be seen signing.
const FFG_DUTIES: &str = "ffg_duties";

/// Whether this wallet signs finality votes now (`finality.md` §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalitySigning {
    /// Turned off on this computer: another computer signs, or none.
    Off,
    /// Watching for the key signing elsewhere until this epoch, then on.
    Watching(u64),
    On,
    /// The key signed a vote this wallet didn't: it never signs again until
    /// the user turns signing back on here.
    Stopped,
}

/// Bumped whenever the database layout changes. The database holds nothing
/// that cannot be rebuilt from the recovery phrase and the chain, so an old
/// layout is simply dropped and rescanned.
const SCHEMA: i64 = 7;
/// Encoded sizes, for working out fees before a transaction exists.
const TX_OVERHEAD: u64 = 16;
const INPUT_SIZE: u64 = 143;
/// A transaction spending a plan or claim coin is version 3 (ADR 0051): an
/// empty extensions list adds 4 bytes, and each witness a version byte. A
/// two-branch policy input is 185 bytes.
const V3_OVERHEAD: u64 = 4;
const POLICY_INPUT_SIZE: u64 = 185;
/// A data output carrying an inheritance plan note.
const NOTE_OUTPUT_SIZE: u64 = 8 + 32 + 1 + 4 + inheritance::NOTE_BYTES as u64;
/// The `addresses.chain` value of an inheritance this wallet is heir to;
/// `idx` is its place in the safety record's claim list. Not a key chain:
/// the heir's key comes from [`KeyChain::Heir`].
const CLAIM_ROWS: u32 = 5;
const PAY_OUTPUT_SIZE: u64 = 41;
/// Amount, lock, kind, vote key, reward lock, finality key and deposit
/// signature.
const STAKE_OUTPUT_SIZE: u64 = 250;
/// Voting keys checked beyond the last known one when a stake of ours
/// turns up on chain.
const VOTE_KEY_LOOKAHEAD: u32 = 20;

/// A wallet folder found older than its rollback pin (ADR 0086 #17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rollback {
    /// Its files are older than the last ones this computer pinned (or its
    /// wallet file says its history is not encrypted though it was).
    Older,
    /// It was last pinned on this computer, but the pin is gone.
    PinMissing,
}

/// Whether an existing folder went back (ADR 0086 #17), from the pin as
/// read (`valid`), the folder's safety file and this keychain's install.
///
/// - A valid pin and a file of this folder below its generation: older.
/// - A valid pin and no readable safety file: older (a pin proves there
///   was one; the missing file is reset on its own path too).
/// - A valid pin and a file with no folder ID (from before pins), a folder
///   ID that isn't the database's (another folder's file), or one last
///   pinned on another computer: older, a reset (review M4, re-review N1).
///   This computer's other store (keychain or fallback) is not another
///   computer (re-review N3).
/// - A valid pin without this folder's entry, the file last pinned here:
///   the entry was removed, [`Rollback::PinMissing`].
/// - No valid pin, the file last pinned here: the pin was deleted.
/// - Otherwise (first unlock after this update, a folder from another
///   computer with no pin here): taken.
fn judge_folder(
    valid: Option<&Pin>,
    on_disk: Result<Option<SafetyState>, SafetyError>,
    pins: &WalletPins,
    db_folder: Option<&str>,
) -> Option<Rollback> {
    let here = |state: &SafetyState| state.pinned_on() == Some(pins.install());
    let foreign = |state: &SafetyState| state.pinned_on().is_some_and(|i| !pins.is_local(i));
    match (valid, on_disk) {
        (Some(pin), Ok(Some(state))) => match state.folder() {
            None => Some(Rollback::Older),
            // Another folder's file (of this wallet, here or elsewhere).
            Some(folder) if db_folder.is_some_and(|d| d != folder) => Some(Rollback::Older),
            Some(folder) => match pin.generation(folder) {
                Some(g) if state.generation() < g => Some(Rollback::Older),
                None if here(&state) => Some(Rollback::PinMissing),
                _ if foreign(&state) => Some(Rollback::Older),
                _ => None,
            },
        },
        (Some(_), Ok(None) | Err(_)) => Some(Rollback::Older),
        (None, Ok(Some(state))) if here(&state) => Some(Rollback::PinMissing),
        _ => None,
    }
}

/// The pin of the wallet with `phrase` in `store`, and what it holds; on
/// a store that fails, no pins (the session runs on the folder's own pin)
/// and nothing read.
fn wallet_pins(
    store: Arc<dyn PinStore>,
    phrase: &RecoveryPhrase,
    network: Network,
) -> (Option<WalletPins>, Pinned) {
    match WalletPins::new(store, phrase.seed().as_ref(), network.name()) {
        Ok(pins) => match pins.read() {
            Ok(pinned) => (Some(pins), pinned),
            Err(_) => (None, Pinned::Nothing),
        },
        Err(_) => (None, Pinned::Nothing),
    }
}

pub struct Wallet {
    params: &'static Params,
    db: Connection,
    root: HdRoot,
    /// Public voting keys by index, filled in as needed. Public keys only.
    vote_keys: RefCell<Vec<[u8; 33]>>,
    /// Spending limits and scheduled sends (safety.json).
    safety: SafetyStore,
    /// The password-encrypted wallet file, for checking the password before
    /// a safety setting is loosened.
    keystore_path: PathBuf,
    /// The wallet file promises a safety file beside it (format 2, ADR
    /// 0052): a missing one is then a reset, whatever the database says.
    safety_marked: bool,
    /// The keys for the history kept at rest (ADR 0122), from the
    /// seed; this wallet's database is opened under one of them.
    at_rest: crate::at_rest::AtRest,
    /// The wallet file says the history beside it is encrypted (keystore
    /// format 3): a plain store is then not this wallet's.
    history_sealed: bool,
    /// The rollback pin outside the folder (ADR 0086 #17,
    /// [`crate::rollback`]); `None` without a pin store.
    pins: Option<WalletPins>,
    /// The pin's floors as last read or written.
    pin_floor: RefCell<Option<Pin>>,
    /// Whether the pin's generation is a floor for the safety file yet: not
    /// in a folder just made from the recovery phrase, until its first
    /// save puts the file above the pin.
    pin_generation_counts: Cell<bool>,
    /// Treat the next safety load as a rollback (the folder was found
    /// older than its pin).
    force_reset: Cell<bool>,
    /// What this unlock found, for the app to say.
    rolled_back: Option<Rollback>,
    /// [`Wallet::groups_confirmed_here`], once read this session.
    groups_here: Cell<Option<bool>>,
    /// A pin couldn't be written this session (the keychain failed).
    pin_trouble: Cell<bool>,
    /// Inheritances this wallet is heir to: each one's lock and wait, from
    /// the safety record (ADR 0051).
    claims: RefCell<Vec<(ClaimCode, LockHash)>>,
    /// This wallet's plans, read from their sealed notes (ADR 0051).
    plans_cache: RefCell<Option<Vec<PlanInfo>>>,
    /// Plan addresses that were paid but whose plan's note is gone.
    orphan_plan_locks: RefCell<Vec<LockHash>>,
    /// When a sync last ended at the chain's tip, by this computer's clock.
    /// Blocks the next sync takes on top of it arrived since then, so their
    /// history shows when this wallet got them (see [`LIVE_SYNC_SECS`]).
    at_tip_at: Cell<Option<u64>>,
}

/// A block a sync takes within this long of the last one that ended at the
/// tip is dated by this computer's clock, not by its own stamp. A stamp can
/// trail real time by an hour while the chain is slow (ADR 0070: templates
/// stamp at most 599 s after their parent), and a block found at 15:48
/// showed as found at 15:15 (testnet, 2026-11-09). Catching up or restoring
/// keeps the stamps: the clock then says only when the wallet caught up.
const LIVE_SYNC_SECS: u64 = 300;

/// ...and only if the block's own stamp is at most this far behind the
/// clock. "At the tip" means the tip of the wallet's source, which may
/// itself be catching up (a node starting or back from being offline): each
/// sync then ends at a tip that is days old, and without this bound every
/// block of the catch-up would be dated "now". Two hours is twice how far a
/// stamp can trail real time (the miner's `STALL_SECS`, an hour: after
/// that, blocks are stamped at real time again).
const LIVE_STAMP_LAG_SECS: u64 = 2 * 3_600;

/// When a block taken by a sync that began at `started` shows in history:
/// `started` while following the chain and the stamp is recent, else the
/// stamp.
fn history_time(live: bool, started: u64, stamp: u64) -> Option<u64> {
    (live && started.saturating_sub(stamp) <= LIVE_STAMP_LAG_SECS).then_some(started)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn units(amount: Amount) -> i64 {
    // Amounts never exceed the 21M cap (2.1e15), far inside i64.
    i64::try_from(amount.units()).unwrap_or(i64::MAX)
}

fn amount_from(units: i64) -> Amount {
    Amount::from_units(u64::try_from(units).unwrap_or(0))
}

fn hash_from(bytes: Vec<u8>) -> Result<Hash256, WalletError> {
    Hash256::from_bytes(&bytes).map_err(|e| WalletError::Corrupt(e.to_string()))
}

/// Fee for a transaction with single-key inputs and `output_bytes` of
/// outputs, at `rate` base units per byte. At most MAX_CHOSEN_COINS (or
/// every coin the wallet holds) times 143 bytes, times MAX_FEE_PER_BYTE:
/// far from overflowing.
fn fee_for(inputs: Inputs, output_bytes: u64, rate: u64) -> Amount {
    Amount::from_units((inputs.bytes() + output_bytes) * rate)
}

/// A transaction's inputs, for its size: how many spend with a single
/// key, and how many through an inheritance policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Inputs {
    direct: u64,
    policy: u64,
}

impl Inputs {
    fn direct(count: usize) -> Self {
        Inputs {
            direct: count as u64,
            policy: 0,
        }
    }

    /// `coins`' inputs, a coin at one of `policy_locks` spending through a
    /// policy.
    fn of(coins: &[Coin], policy_locks: &[LockHash]) -> Self {
        let policy = coins
            .iter()
            .filter(|c| policy_locks.contains(&c.output.lock))
            .count();
        Inputs {
            direct: (coins.len() - policy) as u64,
            policy: policy as u64,
        }
    }

    fn count(self) -> usize {
        (self.direct + self.policy) as usize
    }

    /// The transaction's bytes other than its outputs.
    fn bytes(self) -> u64 {
        if self.policy == 0 {
            TX_OVERHEAD + self.direct * INPUT_SIZE
        } else {
            TX_OVERHEAD
                + V3_OVERHEAD
                + self.direct * (INPUT_SIZE + 1)
                + self.policy * POLICY_INPUT_SIZE
        }
    }
}

/// The coins the next transaction must spend so that no dropped
/// transaction can ever confirm alongside it (ADR 0031): at least one coin
/// of every unsettled group, from `coins` (every unspent coin with its
/// state). Prefers a coin shared by several groups, then the smallest, to
/// add as little as possible to the new transaction.
///
/// A group holding a stake is a dropped unstake: only an unstake can spend
/// that stake, so no payment can pay twice alongside it, and it is skipped.
/// A group with no coin spendable yet cannot be cancelled now; the
/// transaction is refused rather than risk paying twice.
///
/// A group holding an inheritance's coin is a dropped claim (ADR 0051): it
/// only moved the inheritance to this wallet's own address, so it can't pay
/// anyone twice either, and it is skipped too.
fn pick_respend(
    groups: &[Vec<OutPoint>],
    coins: &[(OutPoint, Amount, CoinState)],
) -> Result<Vec<OutPoint>, WalletError> {
    let state_of = |outpoint: &OutPoint| {
        coins
            .iter()
            .find(|(o, ..)| o == outpoint)
            .map(|(_, amount, state)| (*amount, *state))
    };
    let mut open: Vec<&Vec<OutPoint>> = groups
        .iter()
        .filter(|group| {
            !group.iter().any(|o| {
                matches!(
                    state_of(o),
                    Some((
                        _,
                        CoinState::Staked | CoinState::Claimable | CoinState::Waiting
                    ))
                )
            })
        })
        .collect();
    let mut picked = Vec::new();
    while !open.is_empty() {
        let best = open
            .iter()
            .flat_map(|group| group.iter())
            .filter_map(|o| match state_of(o) {
                Some((amount, CoinState::Spendable)) => {
                    let covers = open.iter().filter(|g| g.contains(o)).count();
                    Some((covers, amount, *o))
                }
                _ => None,
            })
            // Most groups covered, then the smallest coin, then a fixed order.
            .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
        let Some((_, _, coin)) = best else {
            return Err(WalletError::DroppedNotCancellable);
        };
        picked.push(coin);
        open.retain(|group| !group.contains(&coin));
    }
    Ok(picked)
}

/// Whether a coin is worth combining at `rate`: worth at least ten times
/// what spending it adds to the fee, so the fee is never more than a tenth
/// of what is combined. Smaller coins (dust, possibly sent on purpose to
/// crowd the wallet) are left alone.
fn worth_combining(amount: Amount, rate: u64) -> bool {
    amount.units() >= INPUT_SIZE.saturating_mul(rate).saturating_mul(10).max(DUST)
}

/// The fee and change for spending coins worth `total` on `amount`, or
/// `None` if they are not enough. Change too small to be worth an output
/// joins the fee.
fn settle(
    total: Amount,
    amount: Amount,
    inputs: Inputs,
    output_bytes: u64,
    rate: u64,
) -> Option<(Amount, Amount)> {
    let fee_with_change = fee_for(inputs, output_bytes + PAY_OUTPUT_SIZE, rate);
    let fee_without = fee_for(inputs, output_bytes, rate);
    let after = |fee: Amount| {
        total
            .checked_sub(amount)
            .and_then(|rest| rest.checked_sub(fee))
    };
    if let Some(change) = after(fee_with_change).filter(|c| c.units() >= DUST) {
        return Some((fee_with_change, change));
    }
    after(fee_without).map(|leftover| {
        (
            fee_without.checked_add(leftover).unwrap_or(fee_without),
            Amount::ZERO,
        )
    })
}
/// One of this wallet's plans, as its notes describe it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanInfo {
    note: PlanNote,
    /// Its start note is in a block.
    started: bool,
    /// An end note exists, in a block or not.
    ending: bool,
    /// Its end note is (or was, by the safety record) in a block.
    ended: bool,
}

/// An active inheritance plan and what it covers (ADR 0051).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanStatus {
    pub plan: u32,
    /// False while the transaction starting it waits for a block: until
    /// then nothing is sent to the plan.
    pub confirmed: bool,
    /// The plan's address: where this wallet's money now goes.
    pub address: String,
    pub heir: [u8; 33],
    /// The heir's wait, in blocks.
    pub after: u32,
    /// Coins at the plan's address, not staked.
    pub covered: Amount,
    /// Staked coins at the plan's address. Their wait restarts only when
    /// they are unstaked and staked again.
    pub staked: Amount,
    /// This wallet's spendable coins outside the plan: a refresh moves
    /// them in.
    pub uncovered: Amount,
    /// Coins outside the plan that a refresh can't move yet: rewards still
    /// maturing and unstaked coins still unlocking. A refresh once they
    /// are spendable moves them in.
    pub uncovered_later: Amount,
    /// Stakes outside the plan (made before it started): not covered until
    /// unstaked and, once unlocked, moved in by a refresh.
    pub staked_outside: Amount,
    /// The first height the heir could claim any of the plan's coins
    /// (other than stakes).
    pub claimable_from: Option<u64>,
    /// The same for the plan's stakes, which a refresh can't restart.
    pub stakes_claimable_from: Option<u64>,
    /// From this height the wallet asks the owner to refresh.
    pub remind_from: Option<u64>,
    pub refresh_due: bool,
    /// For the heir's letter.
    pub claim_code: String,
}

/// An inheritance this wallet is heir to (ADR 0051).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimStatus {
    pub index: usize,
    pub after: u32,
    /// Coins whose wait isn't over.
    pub waiting: Amount,
    /// Coins this wallet can claim now.
    pub claimable: Amount,
    /// The owner's stakes at the plan's address, whatever their age. Once
    /// a stake's wait is over this wallet may unstake it, which keeps it at
    /// the plan's address and starts the wait again.
    pub staked: Amount,
    /// The owner's stakes whose wait is over: this wallet may unstake each
    /// with [`Wallet::prepare_unstake`]. Largest first.
    pub unstakable: Vec<OutPoint>,
    pub claimable_from: Option<u64>,
}

/// An inheritance being looked for (ADR 0051): read from the chain
/// without holding the wallet, between [`Wallet::start_claim`] and
/// [`Wallet::finish_claim`]. Every block read is checked against its header
/// and filter commitment, as a sync checks them.
#[derive(Debug)]
pub struct ClaimSearch {
    claim: ClaimCode,
    lock: LockHash,
    /// The last height read (or the one the search starts after).
    height: u64,
    /// That block's hash and filter root, once its header has been read.
    prev: Option<(Hash256, Hash256)>,
    /// How far [`ClaimSearch::search`] reads: the wallet's scan tip when
    /// the search began, or later ([`ClaimSearch::extend`]).
    until: u64,
    /// The last matching block judged for a stakers' cancellation, by the
    /// block on top of it then: (height, hash, cancelled). The finish asks
    /// again once it has read the block on top, which may have changed.
    judged: Option<(u64, Hash256, bool)>,
    /// The unspent coins found at the lock, to notice them being spent.
    found: BTreeSet<OutPoint>,
    /// What each block's filter is tested against: the lock and `found`.
    watch: Vec<Vec<u8>>,
    /// The transactions that made or spent them, in chain order.
    txs: Vec<ClaimTx>,
}

/// A transaction that made or spent coins at an inheritance's lock.
#[derive(Debug)]
struct ClaimTx {
    txid: Hash256,
    height: u64,
    time: u64,
    coinbase: bool,
    spends: Vec<OutPoint>,
    outputs: Vec<(u32, TxOut)>,
}

impl ClaimSearch {
    /// Reads the chain up to the block before the wallet's tip when the
    /// search began. The last block is read by [`Wallet::finish_claim`]:
    /// whether stakers cancelled a block is known only once the next one
    /// exists, so each block read here has one after it.
    pub fn search(&mut self, source: &dyn ChainSource) -> Result<(), WalletError> {
        self.read_to(self.until.saturating_sub(1), self.until, source)
    }

    /// Lets [`ClaimSearch::search`] read on to `until`, the wallet's scan
    /// tip now, so the finish has few blocks left to read while it holds
    /// the wallet.
    pub fn extend(&mut self, until: u64) {
        self.until = self.until.max(until);
    }

    /// How far [`ClaimSearch::search`] reads.
    pub fn until(&self) -> u64 {
        self.until
    }

    /// Reads the blocks after `self.height` up to `target`. A block below
    /// `known_tip` whose transactions a vote cancelled changed nothing.
    fn read_to(
        &mut self,
        target: u64,
        known_tip: u64,
        source: &dyn ChainSource,
    ) -> Result<(), WalletError> {
        let missing = |what| SourceError(format!("the network did not return {what}"));
        if self.height >= target {
            return Ok(());
        }
        let (mut prev_hash, mut prev_root) = match self.prev {
            Some(prev) => prev,
            None => {
                let hash = source
                    .block_hash(self.height)?
                    .ok_or_else(|| missing("a block hash"))?;
                let header = source
                    .header(&hash)?
                    .ok_or_else(|| missing("a block header"))?;
                let (header_id, header) = (header.id(), header.header);
                if header_id != hash {
                    return Err(WalletError::SourceMismatch(
                        "header does not match its hash",
                    ));
                }
                (hash, header.filter_root)
            }
        };
        for height in self.height + 1..=target {
            let hash = source
                .block_hash(height)?
                .ok_or_else(|| missing("a block hash"))?;
            let header = source
                .header(&hash)?
                .ok_or_else(|| missing("a block header"))?;
            let (header_id, header) = (header.id(), header.header);
            if header_id != hash || header.prev_hash != prev_hash {
                return Err(WalletError::SourceMismatch(
                    "headers do not link up; sync and try again",
                ));
            }
            let filter = source
                .filter(&hash)?
                .ok_or_else(|| missing("a block filter"))?;
            if chain_filter_hash(&filter.hash(), &prev_root) != header.filter_root {
                return Err(WalletError::SourceMismatch(
                    "block filter does not match the header",
                ));
            }
            if filter.matches_any(&header.prev_hash, self.watch.iter().map(Vec::as_slice)) {
                let voided = height < known_tip && source.body_voided(&hash)?;
                if height < known_tip {
                    self.judged = Some((height, hash, voided));
                }
                if !voided {
                    let block = source.block(&hash)?.ok_or_else(|| missing("a block"))?;
                    if block.header != header || block.compute_merkle_root() != header.merkle_root {
                        return Err(WalletError::SourceMismatch(
                            "block does not match its header",
                        ));
                    }
                    self.take(&block, height);
                }
            }
            prev_hash = hash;
            prev_root = header.filter_root;
            self.height = height;
            self.prev = Some((prev_hash, prev_root));
        }
        Ok(())
    }

    /// Keeps the transactions in `block` that make or spend coins at the
    /// lock.
    fn take(&mut self, block: &Block, height: u64) {
        for tx in &block.txs {
            let spends: Vec<OutPoint> = tx
                .inputs
                .iter()
                .map(|input| input.prevout)
                .filter(|prevout| self.found.remove(prevout))
                .collect();
            let outputs: Vec<(u32, TxOut)> = tx
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, o)| o.lock == self.lock && !o.amount.is_zero() && !o.is_extension())
                .map(|(vout, o)| (vout as u32, *o))
                .collect();
            if spends.is_empty() && outputs.is_empty() {
                continue;
            }
            let txid = tx.txid();
            self.found.extend(
                outputs
                    .iter()
                    .map(|(vout, _)| OutPoint { txid, vout: *vout }),
            );
            self.watch = std::iter::once(self.lock.0.to_vec())
                .chain(self.found.iter().map(|outpoint| {
                    let mut item = outpoint.txid.0.to_vec();
                    item.extend_from_slice(&outpoint.vout.to_le_bytes());
                    item
                }))
                .collect();
            self.txs.push(ClaimTx {
                txid,
                height,
                time: block.header.time,
                coinbase: tx.is_coinbase(),
                spends,
                outputs,
            });
        }
    }
}

/// Plan `note`'s policy: this wallet's plan key any time, the heir's key
/// after the wait.
fn plan_policy(root: &HdRoot, note: &PlanNote) -> Result<keystead_consensus::Policy, WalletError> {
    let owner = root.derive(KeyChain::Plan, note.plan)?.public_key();
    Ok(inheritance_policy(
        SpendCondition::single(owner),
        SpendCondition::single(note.heir),
        note.after,
    )?)
}

fn plan_lock(root: &HdRoot, note: &PlanNote) -> Result<LockHash, WalletError> {
    Ok(plan_policy(root, note)?.lock_hash())
}

/// An inheritance's policy, seen from the heir's side.
fn claim_policy(
    root: &HdRoot,
    claim: &ClaimCode,
) -> Result<keystead_consensus::Policy, WalletError> {
    let heir = root.derive(KeyChain::Heir, claim.heir_index)?.public_key();
    Ok(inheritance_policy(
        SpendCondition::single(claim.owner),
        SpendCondition::single(heir),
        claim.after,
    )?)
}
impl Wallet {
    pub fn exists(dir: &Path) -> bool {
        dir.join(KEYSTORE_FILE).exists()
    }

    /// The keys for this wallet's other history stores kept at rest
    /// (ADR 0122): the Bitcoin and Litecoin stores and the JSON
    /// histories, all under the one seed.
    pub fn at_rest(&self) -> &crate::at_rest::AtRest {
        &self.at_rest
    }

    /// The wallet file says the history beside it is encrypted (keystore
    /// format 3).
    pub fn history_sealed(&self) -> bool {
        self.history_sealed
    }

    /// Marks the wallet file as having its history encrypted, once the
    /// caller has encrypted every plain store beside it; from then on a
    /// plain store is never taken as this wallet's. `password` opens the
    /// wallet file (it is re-sealed under it, as format 3).
    pub fn mark_history_sealed(&mut self, password: &str) -> Result<(), WalletError> {
        if self.history_sealed {
            return Ok(());
        }
        keystore::mark_history_sealed(&self.keystore_path, password, self.params.network)?;
        self.history_sealed = true;
        // Pinned too (ADR 0086 #17): a wallet file from before this, put
        // back, is then sealed again on the next unlock.
        if let Some(pins) = self.pins.as_ref().filter(|_| !self.pin_trouble.get()) {
            let sealed = Pin {
                sealed: true,
                install: pins.install().to_string(),
                ..Pin::default()
            };
            match pins.raise(&sealed) {
                Ok(now) => *self.pin_floor.borrow_mut() = Some(now),
                Err(_) => self.pin_trouble.set(true),
            }
        }
        Ok(())
    }

    /// Creates a brand-new wallet and returns its recovery phrase, which
    /// the caller must show to the user exactly once.
    pub fn create(
        dir: &Path,
        network: Network,
        password: &str,
        kdf: KdfParams,
    ) -> Result<(Wallet, RecoveryPhrase), WalletError> {
        let phrase = RecoveryPhrase::generate()?;
        let wallet = Self::init(dir, network, &phrase, password, kdf, false, None)?;
        Ok((wallet, phrase))
    }

    /// [`Wallet::create`], pinned against a rollback of its folder in
    /// `pins` (ADR 0086 #17).
    pub fn create_pinned(
        dir: &Path,
        network: Network,
        password: &str,
        kdf: KdfParams,
        pins: Arc<dyn PinStore>,
    ) -> Result<(Wallet, RecoveryPhrase), WalletError> {
        let phrase = RecoveryPhrase::generate()?;
        let wallet = Self::init(dir, network, &phrase, password, kdf, false, Some(pins))?;
        Ok((wallet, phrase))
    }

    /// [`Wallet::restore`], pinned in `pins` (ADR 0086 #17). A restore is
    /// never treated as a rollback, whatever the pin says: whoever has the
    /// recovery words can do anything a safety rule could stop. It takes
    /// the pin's floors (the finality mark, the swap counter), so a restore
    /// on the same computer can't sign a contradicting vote or reuse a
    /// swap secret.
    pub fn restore_pinned(
        dir: &Path,
        network: Network,
        phrase: &RecoveryPhrase,
        password: &str,
        kdf: KdfParams,
        pins: Arc<dyn PinStore>,
    ) -> Result<Wallet, WalletError> {
        Self::init(dir, network, phrase, password, kdf, true, Some(pins))
    }

    /// Recreates a wallet from a recovery phrase the user already has.
    pub fn restore(
        dir: &Path,
        network: Network,
        phrase: &RecoveryPhrase,
        password: &str,
        kdf: KdfParams,
    ) -> Result<Wallet, WalletError> {
        // Typing the phrase in proves the user has it written down.
        Self::init(dir, network, phrase, password, kdf, true, None)
    }

    fn init(
        dir: &Path,
        network: Network,
        phrase: &RecoveryPhrase,
        password: &str,
        kdf: KdfParams,
        backup_confirmed: bool,
        pin_store: Option<Arc<dyn PinStore>>,
    ) -> Result<Wallet, WalletError> {
        std::fs::create_dir_all(dir).map_err(KeystoreError::Io)?;
        // The wallet file promises encrypted history where this build
        // encrypts it (format 3, ADR 0122).
        if crate::at_rest::ENABLED {
            keystore::create_with_history_sealed(
                &dir.join(KEYSTORE_FILE),
                phrase,
                password,
                network,
                kdf,
            )?;
        } else {
            keystore::create(&dir.join(KEYSTORE_FILE), phrase, password, network, kdf)?;
        }
        // A stale database from an earlier wallet in this folder would mix
        // two wallets' coins. The keystore was just created fresh, so any
        // database here belongs to nothing.
        let db_path = dir.join(DB_FILE);
        if db_path.exists() {
            std::fs::remove_file(&db_path).map_err(KeystoreError::Io)?;
        }
        // A safety file from a different wallet would read as damaged and
        // pause sending for a day. One this recovery phrase can open (the
        // same wallet restored here) is kept, settings and totals included.
        let safety = SafetyStore::new(dir, phrase.seed().as_ref(), network.name())?;
        if let Err(SafetyError::Tampered) = safety.load() {
            safety.remove()?;
        }
        // The new wallet file promises a safety file (ADR 0052): write it
        // now, not on first use. A restore without a usable one starts
        // unpaused; this wallet's own, kept above, keeps any pause.
        if safety.load()?.is_none() {
            safety.save(&SafetyState::default())?;
        }
        // The wallet file just written says history is encrypted where this
        // build encrypts it (format 3), so the new database is made so.
        let sealed = crate::at_rest::ENABLED;
        let mut wallet = Self::assemble(db_path, network, phrase, true, sealed, true)?;
        // The database remembers it too, as for a format-1 wallet file.
        wallet.set_meta("safety_file", &[1])?;
        wallet.set_meta("backup_confirmed", &[u8::from(backup_confirmed)])?;
        // A restore signs finality votes by default (ADR 0112, replacing
        // ADR 0079 #1), but only after its watch: the phrase may be signing
        // elsewhere, and a vote seen from the other computer stops this one
        // until the user turns it back on. The "restored" mark also holds
        // its first watch until four network groups agree (ADR 0079 #3).
        // The row and the mark in one transaction (review L1).
        if backup_confirmed {
            wallet.db.execute_batch("BEGIN IMMEDIATE")?;
            let marked = wallet
                .set_signer_row(true, None, false)
                .and_then(|()| wallet.set_meta("restored", &[1]));
            match marked {
                Ok(()) => wallet.db.execute_batch("COMMIT")?,
                Err(e) => {
                    let _ = wallet.db.execute_batch("ROLLBACK");
                    return Err(e);
                }
            }
        }
        if backup_confirmed {
            wallet.mark_phrase_checked()?;
        }
        if let Some(store) = pin_store {
            let (pins, pinned) = wallet_pins(store, phrase, network);
            wallet.attach_pins(pins, pinned, true, false)?;
        }
        Ok(wallet)
    }

    /// Unlocks an existing wallet with its password.
    pub fn open(dir: &Path, network: Network, password: &str) -> Result<Wallet, WalletError> {
        Self::open_with(dir, network, password, None)
    }

    /// [`Wallet::open`], checked against the rollback pin in `pins`
    /// (ADR 0086 #17): a folder older than its pin is opened, but its
    /// safety settings are reset with sending paused for 24 hours, the
    /// pin's floors kept, and [`Wallet::rolled_back`] says so.
    pub fn open_pinned(
        dir: &Path,
        network: Network,
        password: &str,
        pins: Arc<dyn PinStore>,
    ) -> Result<Wallet, WalletError> {
        Self::open_with(dir, network, password, Some(pins))
    }

    fn open_with(
        dir: &Path,
        network: Network,
        password: &str,
        pin_store: Option<Arc<dyn PinStore>>,
    ) -> Result<Wallet, WalletError> {
        if !Self::exists(dir) {
            return Err(WalletError::NoWallet);
        }
        let opened = keystore::open(&dir.join(KEYSTORE_FILE), password, network)?;
        // A build that can't read encrypted history can't open this one.
        if opened.history_sealed && !crate::at_rest::ENABLED {
            return Err(KeystoreError::UnsupportedVersion(3).into());
        }
        let pinning = pin_store.is_some();
        let (pins, pinned) = match pin_store {
            Some(store) => wallet_pins(store, &opened.phrase, network),
            None => (None, Pinned::Nothing),
        };
        // A wallet file from before its history was encrypted, put back
        // over one whose pin says it is (6.1's format 3): sealed again
        // before any store opens, so nothing reads the history as plain.
        let mut history_sealed = opened.history_sealed;
        let mut downgraded = false;
        if let Pinned::Valid(pin) = &pinned {
            if pin.sealed && !history_sealed && crate::at_rest::ENABLED {
                // The whole folder from before 6.1, plain database and all:
                // nothing here is to be trusted, and nothing is touched.
                // (Unreadable counts too: nothing is re-sealed on a guess.)
                if !matches!(
                    crate::at_rest::is_plain_sqlite(&dir.join(DB_FILE)),
                    Ok(false)
                ) {
                    return Err(WalletError::RolledBackBeforeEncryption);
                }
                keystore::mark_history_sealed(&dir.join(KEYSTORE_FILE), password, network)?;
                history_sealed = true;
                downgraded = true;
            }
        }
        let mut wallet = Self::assemble(
            dir.join(DB_FILE),
            network,
            &opened.phrase,
            opened.safety_marked,
            history_sealed,
            false,
        )?;
        if pinning {
            wallet.attach_pins(pins, pinned, false, downgraded)?;
        }
        Ok(wallet)
    }

    /// Joins the rollback pin to a wallet just opened or made (ADR 0086
    /// #17): decides whether the folder went back, then loads the safety
    /// state once, so a reset or the pin's floors take effect at once, and
    /// pins what results.
    ///
    /// - A folder made just now from the recovery phrase (`new_folder`) is
    ///   never a rollback; it takes the pin's floors.
    /// - An existing folder whose safety file is older than the pin, or
    ///   whose wallet file had to be sealed again (`downgraded`), went
    ///   back: [`Rollback::Older`].
    /// - An existing folder with no valid pin, whose safety file says it
    ///   was last pinned on this very keychain: the pin was deleted,
    ///   [`Rollback::PinMissing`]. From another computer, or never pinned
    ///   (the first unlock after this update): taken, and pinned.
    fn attach_pins(
        &mut self,
        pins: Option<WalletPins>,
        pinned: Pinned,
        new_folder: bool,
        downgraded: bool,
    ) -> Result<(), WalletError> {
        let Some(pins) = pins else {
            // The store failed: this session runs on the folder's own pin.
            self.pin_trouble.set(true);
            return Ok(());
        };
        let valid = match &pinned {
            Pinned::Valid(pin) => Some(pin.clone()),
            Pinned::Nothing | Pinned::Invalid => None,
        };
        if !new_folder {
            self.rolled_back = if downgraded {
                Some(Rollback::Older)
            } else {
                judge_folder(
                    valid.as_ref(),
                    self.safety.load(),
                    &pins,
                    self.db_folder()?.as_deref(),
                )
            };
        }
        self.force_reset.set(self.rolled_back.is_some());
        // A new folder's file is below the pin until its first save.
        self.pin_generation_counts.set(!new_folder);
        *self.pin_floor.borrow_mut() = valid;
        self.pins = Some(pins);
        if new_folder {
            // Taken as it is (a restore), with the pin's floors; saved, so
            // the file is past the pin and recorded as pinned here.
            let state = match self.safety.load() {
                Ok(Some(state)) => state,
                _ => self.load_safety()?,
            };
            self.save_safety(&state)?;
            self.pin_generation_counts.set(true);
            return self.settle_pin();
        }
        let state = self.load_safety()?;
        // Only that first load: the reset is done (a missing or damaged
        // file is reset on its own path, which doesn't look at this).
        self.force_reset.set(false);
        // Pinned here: written whenever the file is saved, and now if this
        // keychain doesn't hold it yet (the first unlock after this update,
        // or a folder from another computer).
        let install = self.pins.as_ref().map(|p| p.install().to_string());
        if state.pinned_on() != install.as_deref() || self.pin_floor.borrow().is_none() {
            self.save_safety(&state)?;
        }
        self.settle_pin()
    }

    /// The file is marked as pinned on this keychain only once the keychain
    /// holds this folder's entry (re-review N2): a first write that failed
    /// must not leave a file that reads, next time, as its pin deleted. So
    /// after the save that made the entry, one more save marks it.
    fn settle_pin(&self) -> Result<(), WalletError> {
        let Some(pins) = &self.pins else {
            return Ok(());
        };
        if self.pin_trouble.get() {
            return Ok(());
        }
        if let Ok(Some(state)) = self.safety.load() {
            if state.pinned_on() != Some(pins.install())
                && self.outside_generation(state.folder()).is_some()
            {
                self.save_safety(&state)?;
            }
        }
        Ok(())
    }

    /// The wallet folder (where the wallet file is).
    fn folder_path(&self) -> PathBuf {
        self.keystore_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    /// This folder's ID as the database records it.
    fn db_folder(&self) -> Result<Option<String>, WalletError> {
        Ok(self
            .meta(ROLLBACK_FOLDER)?
            .and_then(|v| String::from_utf8(v).ok())
            .filter(|id| crate::rollback::is_id(id)))
    }

    /// What this unlock found about the folder going back (ADR 0086 #17).
    pub fn rolled_back(&self) -> Option<Rollback> {
        self.rolled_back
    }

    /// Where this wallet's rollback pin is kept: `None` without a pin store,
    /// or when it couldn't be used this session ([`Wallet::pin_trouble`]).
    pub fn pin_protection(&self) -> Option<Protection> {
        self.pins.as_ref().map(WalletPins::protection)
    }

    /// The pin store failed this session (to open, or to take a write).
    pub fn pin_trouble(&self) -> bool {
        self.pin_trouble.get()
    }

    /// Whether this wallet's chain was confirmed by peers in enough network
    /// groups on this computer before (Block 2 A3-1, owner's option (a)):
    /// read from the pin store once a session. Without a pin store, or one
    /// that fails, never: the check then runs every session.
    pub fn groups_confirmed_here(&self) -> bool {
        if let Some(known) = self.groups_here.get() {
            return known;
        }
        let known = match &self.pins {
            Some(pins) if !self.pin_trouble.get() => pins.groups_confirmed().unwrap_or(false),
            _ => false,
        };
        self.groups_here.set(Some(known));
        known
    }

    /// Records that this wallet's chain was confirmed here. A failure is
    /// ignored, never an error, and not pin trouble (review L3: this record
    /// must not switch off the rollback pin's raises): the check just runs
    /// again next session.
    pub fn mark_groups_confirmed_here(&self) {
        self.groups_here.set(Some(true));
        if let Some(pins) = &self.pins {
            if !self.pin_trouble.get() {
                let _ = pins.mark_groups_confirmed();
            }
        }
    }

    /// Raises the pin outside the folder to `state` (only ever upward).
    /// A failure is noted, never an error: a keychain that stops answering
    /// must not stop a send or a finality vote.
    ///
    /// After the first failure in a session the store isn't called again
    /// (review M1): a keychain that hangs would otherwise stall every save,
    /// each sync, send and vote, by its timeout.
    fn raise_rollback_pin(&self, state: &SafetyState) {
        let Some(pins) = &self.pins else {
            return;
        };
        if self.pin_trouble.get() {
            return;
        }
        let pin = Pin {
            generations: state
                .folder()
                .map(|f| (f.to_string(), state.generation()))
                .into_iter()
                .collect(),
            tags: state
                .folder()
                .map(|f| (f.to_string(), pins.path_tag(&self.folder_path())))
                .into_iter()
                .collect(),
            finality: state.finality_mark(),
            swap_next: state.swap_next(),
            sealed: self.history_sealed,
            install: pins.install().to_string(),
        };
        match pins.raise(&pin) {
            Ok(now) => *self.pin_floor.borrow_mut() = Some(now),
            Err(_) => self.pin_trouble.set(true),
        }
    }

    /// The pinned generation of `folder` outside the folder, as last read.
    fn outside_generation(&self, folder: Option<&str>) -> Option<u64> {
        let floor = self.pin_floor.borrow();
        folder.and_then(|f| floor.as_ref()?.generation(f))
    }

    /// The pin's floors raised into `state`: the finality mark and the swap
    /// counter never go below what this computer last pinned. Whether
    /// anything rose.
    fn apply_pin_floors(&self, state: &mut SafetyState) -> bool {
        let Some(pin) = self.pin_floor.borrow().clone() else {
            return false;
        };
        let mut raised = false;
        if let Some(mark) = pin.finality {
            raised |= state.raise_finality_mark(mark.target, mark.source);
        }
        if pin.swap_next > state.swap_next() {
            state.raise_swap_floor(pin.swap_next);
            raised = true;
        }
        raised
    }

    /// The generation the safety file of `folder` must not be below: the
    /// folder's own pin, and the one outside it once it counts.
    fn generation_floor(&self, folder: Option<&str>) -> Result<Option<u64>, WalletError> {
        let inside = self.safety_pin()?;
        let outside = if self.pin_generation_counts.get() {
            self.outside_generation(folder)
        } else {
            None
        };
        Ok(match (inside, outside) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        })
    }

    fn assemble(
        db_path: PathBuf,
        network: Network,
        phrase: &RecoveryPhrase,
        safety_marked: bool,
        history_sealed: bool,
        new_database: bool,
    ) -> Result<Wallet, WalletError> {
        // Every wallet file lives in the database's folder.
        let dir = db_path.parent().map(Path::to_path_buf).unwrap_or_default();
        let dir = dir.as_path();
        let at_rest = crate::at_rest::AtRest::from_seed(phrase.seed().as_ref(), network.name());
        let db = if crate::at_rest::ENABLED {
            // Never set aside: it holds the finality signing record, which
            // must not be lost (`finality.md` §12). A plain one where the
            // wallet file says history is encrypted stops the unlock.
            at_rest.open_db(&db_path, history_sealed).map_err(|e| match e {
                crate::at_rest::AtRestError::Plain(_) => WalletError::Corrupt(
                    "the wallet's database isn't encrypted, though this wallet's history is: it may \
                     have been replaced. Nothing was changed."
                        .into(),
                ),
                other => WalletError::Corrupt(other.to_string()),
            })?
        } else {
            Connection::open(&db_path)?
        };
        let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version != SCHEMA {
            // `meta` (which remembers that the backup was confirmed) is kept,
            // and so are `ffg_signed` and `ffg_signer`: the finality signing
            // record must survive a rescan, or a wallet could sign a vote
            // contradicting one it signed before (`finality.md` §12). Never
            // add them to this list.
            db.execute_batch(
                "DROP TABLE IF EXISTS addresses; DROP TABLE IF EXISTS coins;
                 DROP TABLE IF EXISTS history; DROP TABLE IF EXISTS blocks;
                 DROP TABLE IF EXISTS incoming; DROP TABLE IF EXISTS dropped;
                 DROP TABLE IF EXISTS plan_notes; DROP TABLE IF EXISTS swap_coins;
                 DROP TABLE IF EXISTS swap_notes;",
            )?;
            db.execute_batch(&format!("PRAGMA user_version = {SCHEMA}"))?;
        }
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY, value BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS addresses (
                 chain INTEGER NOT NULL, idx INTEGER NOT NULL,
                 lock BLOB NOT NULL UNIQUE, used INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (chain, idx));
             CREATE TABLE IF NOT EXISTS coins (
                 txid BLOB NOT NULL, vout INTEGER NOT NULL,
                 amount INTEGER NOT NULL, lock BLOB NOT NULL,
                 height INTEGER NOT NULL, coinbase INTEGER NOT NULL,
                 kind INTEGER NOT NULL, output BLOB NOT NULL,
                 spent_txid BLOB, spent_height INTEGER,
                 reward INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (txid, vout));
             CREATE TABLE IF NOT EXISTS history (
                 txid BLOB PRIMARY KEY, height INTEGER, time INTEGER NOT NULL,
                 received INTEGER NOT NULL, sent INTEGER NOT NULL,
                 fee INTEGER, change INTEGER NOT NULL DEFAULT 0, recipient BLOB,
                 label TEXT, moved INTEGER);
             CREATE TABLE IF NOT EXISTS blocks (
                 height INTEGER PRIMARY KEY, hash BLOB NOT NULL,
                 filter_root BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS incoming (
                 txid BLOB PRIMARY KEY, amount INTEGER NOT NULL,
                 first_seen INTEGER NOT NULL);
             -- Coins of our own transactions that left the network's queue
             -- unconfirmed (ADR 0031). Until one of them is spent in a
             -- block, the next transaction spends one again, so the dropped
             -- one can never confirm as well.
             CREATE TABLE IF NOT EXISTS dropped (
                 dropped_txid BLOB NOT NULL, txid BLOB NOT NULL,
                 vout INTEGER NOT NULL,
                 PRIMARY KEY (dropped_txid, txid, vout));
             -- Sealed inheritance plan notes (ADR 0051), from this wallet's
             -- own transactions. Only this wallet's seed can make one, so
             -- an edit here can drop a plan but never add one.
             -- `height` is NULL until the note's transaction is in a block:
             -- only a confirmed start makes a plan take money.
             CREATE TABLE IF NOT EXISTS plan_notes (
                 note BLOB PRIMARY KEY, txid BLOB NOT NULL, height INTEGER);
             -- When each Unbonding coin may be spent under finality's rule
             -- (finality.md §2, D2), as the source last said: `epoch` is
             -- the finality epoch, 0 when free, -1 while pending; no row
             -- when the source can't tell.
             -- Finality keys burned by evidence in a block (finality.md
             -- §8), with that block's height: a stake carrying one is
             -- burned. Kept when the block's body is cancelled (evidence
             -- stands), dropped when the block is disconnected.
             CREATE TABLE IF NOT EXISTS burned_keys (
                 key BLOB PRIMARY KEY, height INTEGER NOT NULL);
             -- Finality votes this wallet's key signed or was seen signing
             -- (finality.md §12, signing protection): one per target epoch.
             CREATE TABLE IF NOT EXISTS ffg_signed (
                 target_epoch INTEGER PRIMARY KEY, source_epoch INTEGER NOT NULL,
                 data BLOB NOT NULL);
             -- Finality signing on this computer (§12, one signer per key):
             -- whether the user has it on, the epoch the current watch for
             -- the key signing elsewhere began, and whether that was seen.
             CREATE TABLE IF NOT EXISTS ffg_signer (
                 id INTEGER PRIMARY KEY CHECK (id = 1), enabled INTEGER NOT NULL,
                 watch_from INTEGER, stopped INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS withdrawable (
                 txid BLOB NOT NULL, vout INTEGER NOT NULL,
                 epoch INTEGER NOT NULL,
                 PRIMARY KEY (txid, vout));
             -- Swap locks the scan watches (ADR 0090): this wallet's own
             -- and the other side's. A cache: the app registers every open
             -- swap's locks again from its encrypted records at each start
             -- (`Wallet::watch_swap_lock`), and the scan adds the locks of
             -- recovery notes it finds. Kept across a rescan (not in the
             -- drop list above). `from_height`: the first block that could
             -- pay the lock.
             CREATE TABLE IF NOT EXISTS swap_watch (
                 lock BLOB PRIMARY KEY, from_height INTEGER NOT NULL);
             -- Coins paid to a watched swap lock, and how each was spent:
             -- the spending transaction whole (its witness carries the
             -- secret of a claim) and the secret, once checked against the
             -- lock's hash.
             CREATE TABLE IF NOT EXISTS swap_coins (
                 txid BLOB NOT NULL, vout INTEGER NOT NULL,
                 lock BLOB NOT NULL, height INTEGER NOT NULL,
                 coinbase INTEGER NOT NULL, output BLOB NOT NULL,
                 spent_tx BLOB, spent_input INTEGER, spent_height INTEGER,
                 secret BLOB,
                 PRIMARY KEY (txid, vout));
             -- Recovery notes (ADR 0090 #4) in this wallet's own
             -- transactions, each checked when found: the lock it rebuilds
             -- is output `vout` of the same transaction. `mac`: HMAC of the
             -- row under a key from the seed (review M1); a row whose MAC
             -- doesn't check out is ignored.
             CREATE TABLE IF NOT EXISTS swap_notes (
                 txid BLOB PRIMARY KEY, counter INTEGER NOT NULL,
                 vout INTEGER NOT NULL, lock BLOB NOT NULL,
                 height INTEGER NOT NULL, note BLOB NOT NULL, mac BLOB NOT NULL);
             -- Secrets revealed by claims of watched swap coins, in a block
             -- or still waiting for one, each checked against its hash.
             -- Public once revealed, and never undone by a reorganisation:
             -- a secret known stays usable.
             CREATE TABLE IF NOT EXISTS swap_secrets (
                 hash BLOB PRIMARY KEY, secret BLOB NOT NULL);
             -- The user's own names (ADR 0095), kept through rescans and
             -- schema changes: never in the lists that drop or clear
             -- tables above. Display text only.
             CREATE TABLE IF NOT EXISTS address_book (
                 lock BLOB PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS address_labels (
                 lock BLOB PRIMARY KEY, label TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS stake_names (
                 txid TEXT PRIMARY KEY, name TEXT NOT NULL);",
        )?;
        let params = network.params();
        let mut wallet = Wallet {
            params,
            db,
            root: HdRoot::new(phrase, network),
            vote_keys: RefCell::new(Vec::new()),
            safety: SafetyStore::new(dir, phrase.seed().as_ref(), network.name())?,
            keystore_path: dir.join(KEYSTORE_FILE),
            safety_marked,
            at_rest,
            history_sealed,
            pins: None,
            pin_floor: RefCell::new(None),
            pin_generation_counts: Cell::new(true),
            force_reset: Cell::new(false),
            rolled_back: None,
            pin_trouble: Cell::new(false),
            groups_here: Cell::new(None),
            claims: RefCell::new(Vec::new()),
            plans_cache: RefCell::new(None),
            orphan_plan_locks: RefCell::new(Vec::new()),
            at_tip_at: Cell::new(None),
        };
        // Scanning starts from genesis, which holds no coins.
        let genesis = params.genesis_block();
        // A database scanned against a different chain (for example a test
        // network that was reset) is useless: forget what it saw and rescan.
        let scanned_genesis: Option<Vec<u8>> = wallet
            .db
            .query_row("SELECT hash FROM blocks WHERE height = 0", [], |row| {
                row.get(0)
            })
            .optional()?;
        if scanned_genesis.is_some_and(|hash| hash != genesis.id().0) {
            wallet.db.execute_batch(
                "DELETE FROM coins; DELETE FROM history; DELETE FROM blocks;
                 DELETE FROM incoming; DELETE FROM dropped; DELETE FROM plan_notes;
                 DELETE FROM swap_coins; DELETE FROM swap_notes;
                 UPDATE addresses SET used = 0;",
            )?;
        }
        wallet.db.execute(
            "INSERT OR IGNORE INTO blocks (height, hash, filter_root) VALUES (0, ?1, ?2)",
            params![
                genesis.id().0.to_vec(),
                genesis.header.filter_root.0.to_vec()
            ],
        )?;
        // A wallet just created or restored here starts a new database: the
        // safety file kept beside it (the same wallet's, opened with its
        // phrase) is taken as it is, and its generation pinned (pentest
        // F-18). Whoever restores holds the recovery words, which no safety
        // rule can stop.
        if new_database {
            if let Some(state) = wallet.safety.load()? {
                wallet.write_safety_pin(state.generation())?;
            }
        }
        wallet.ensure_lookahead()?;
        wallet.load_claims()?;
        wallet.ensure_plan_rows()?;
        Ok(wallet)
    }

    /// Decrypts and returns the recovery phrase, for showing it to the
    /// user again. Requires the password even if the wallet is open.
    pub fn recovery_phrase(
        dir: &Path,
        network: Network,
        password: &str,
    ) -> Result<RecoveryPhrase, WalletError> {
        if !Self::exists(dir) {
            return Err(WalletError::NoWallet);
        }
        Ok(keystore::unlock(
            &dir.join(KEYSTORE_FILE),
            password,
            network,
        )?)
    }

    /// Blocks a mining reward waits before it can be spent.
    pub fn reward_maturity(&self) -> u64 {
        self.params.coinbase_maturity
    }

    pub fn network(&self) -> Network {
        self.params.network
    }

    /// The keys chat needs, from the recovery seed (which never leaves the
    /// wallet). See [`crate::hd::ChatKeys`].
    pub fn chat_keys(&self) -> crate::hd::ChatKeys {
        self.root.chat_keys()
    }

    fn set_meta(&mut self, key: &str, value: &[u8]) -> Result<(), WalletError> {
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, WalletError> {
        Ok(self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Signs a message with one of this wallet's own addresses, proving it
    /// controls that address (`docs/spec/signed-messages.md`). The key
    /// never leaves this crate; only the signature does.
    pub fn sign_message(&self, address: &str, message: &str) -> Result<String, WalletError> {
        let (chain, idx) = self.message_key(address)?;
        let key = self.root.derive(chain, idx)?;
        Ok(message::sign(&key, self.params.magic, message)?)
    }

    /// Whether [`Self::sign_message`] would sign `message` with `address`,
    /// without signing: checked before the user is asked to approve it, so
    /// they are never asked about a signature that can't be made.
    pub fn check_message(&self, address: &str, message: &str) -> Result<(), WalletError> {
        self.message_key(address)?;
        Ok(message::check(message)?)
    }

    /// The key chain and index of one of this wallet's spending addresses.
    fn message_key(&self, address: &str) -> Result<(KeyChain, u32), WalletError> {
        let lock = LockHash(address::decode(self.params.hrp, address.trim_ascii())?);
        let (chain, idx): (u32, u32) = self
            .db
            .query_row(
                "SELECT chain, idx FROM addresses WHERE lock = ?1",
                params![lock.0.to_vec()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(WalletError::NotOurAddress)?;
        // An inheritance's row is no key chain of this wallet's.
        let chain = KeyChain::from_number(chain).ok_or(WalletError::NotOurAddress)?;
        // Only spending addresses sign: voting keys are kept apart.
        if !matches!(chain, KeyChain::Receive | KeyChain::Change) {
            return Err(WalletError::NotOurAddress);
        }
        Ok((chain, idx))
    }

    /// Makes family-recovery pieces (ADR 0024/0025) and writes each one, as
    /// a printable page, into `folder`. `phrase` is this wallet's recovery
    /// phrase, unlocked with the password by the caller (so the slow key
    /// stretching runs without holding the wallet). The words never leave
    /// this crate except into those files. Existing files are never
    /// overwritten, and a failure leaves no page behind. Pages from an
    /// earlier set that are still on disk stay listed, so they can still be
    /// deleted through the app. Returns the paths written.
    pub fn make_family_pieces(
        &mut self,
        phrase: &RecoveryPhrase,
        threshold: u8,
        count: u8,
        names: &[String],
        folder: &Path,
    ) -> Result<Vec<PathBuf>, WalletError> {
        let names = family::check_names(names, count)?;
        // Paths are kept as text; one that is not valid Unicode could not be
        // found again to delete.
        if folder.to_str().is_none() {
            return Err(WalletError::Family(
                "choose a folder whose name uses ordinary letters".into(),
            ));
        }
        // The phrase must be this wallet's, or practice would never match.
        let first = HdRoot::new(phrase, self.params.network).derive(KeyChain::Receive, 0)?;
        if first.public_key() != self.root.derive(KeyChain::Receive, 0)?.public_key() {
            return Err(WalletError::Family(
                "that is not this wallet's recovery phrase".into(),
            ));
        }
        let pieces = phrase.family_pieces(threshold, count)?;
        let created_at = now();
        let mut written: Vec<PathBuf> = Vec::new();
        let undo = |written: &[PathBuf]| {
            for done in written {
                let _ = std::fs::remove_file(done);
            }
        };
        for (index, (piece, name)) in pieces.iter().zip(&names).enumerate() {
            let path = folder.join(family::file_name(index, count, name));
            let page = family::page(index, count, threshold, name, piece, created_at);
            let mut created = false;
            // Together the pages are the recovery phrase: only this user's
            // account may open them (pentest F-20), from the moment each
            // file exists.
            let result = crate::private_file::create_new_private(&path).and_then(|mut file| {
                use std::io::Write;
                created = true;
                file.write_all(page.as_bytes())?;
                file.sync_all()
            });
            if let Err(e) = result {
                // Leave nothing half done, including a half-written page.
                if created {
                    let _ = std::fs::remove_file(&path);
                }
                undo(&written);
                return Err(WalletError::Family(
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        format!(
                            "a file named \"{}\" is already in that folder; choose another folder",
                            family::file_name(index, count, name)
                        )
                    } else {
                        "could not write the pages to that folder".to_string()
                    },
                ));
            }
            written.push(path);
        }
        let saved = self.load_safety().and_then(|mut safety| {
            let mut files: Vec<String> = safety
                .family
                .take()
                .map(|old| old.files)
                .unwrap_or_default()
                .into_iter()
                .filter(|f| Path::new(f).exists())
                .collect();
            // Checked above: the folder path is valid Unicode.
            files.extend(written.iter().filter_map(|p| p.to_str().map(String::from)));
            safety.family = Some(FamilyRecord {
                threshold,
                count,
                created_at,
                holders: names
                    .into_iter()
                    .map(|name| Holder { name, given: false })
                    .collect(),
                files,
            });
            self.save_safety(&safety)
        });
        if let Err(e) = saved {
            // Pages with no record could never be deleted through the app.
            undo(&written);
            return Err(e);
        }
        Ok(written)
    }

    /// The current family split (names, ticks, files still on disk).
    pub fn family(&self) -> Result<Option<FamilyRecord>, WalletError> {
        Ok(self.load_safety()?.family)
    }

    /// Records whether the piece for holder `index` has been given out.
    pub fn mark_piece_given(&mut self, index: usize, given: bool) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        let holder = safety
            .family
            .as_mut()
            .and_then(|f| f.holders.get_mut(index))
            .ok_or_else(|| WalletError::Family("no such piece".into()))?;
        holder.given = given;
        self.save_safety(&safety)
    }

    /// Deletes the page files this wallet wrote, and only files that still
    /// look like one of its pages. Returns how many were removed; files
    /// already gone are fine. Deleting is not a secure wipe on most disks,
    /// which the app says.
    pub fn delete_family_files(&mut self) -> Result<usize, WalletError> {
        let mut safety = self.load_safety()?;
        let Some(family) = safety.family.as_mut() else {
            return Ok(0);
        };
        let mut removed = 0;
        let mut kept = Vec::new();
        for file in family.files.drain(..) {
            let path = Path::new(&file);
            if !path.exists() {
                continue;
            }
            if !family::is_page(path) {
                // Something else is there now: leave it alone, stop tracking.
                continue;
            }
            match std::fs::remove_file(path) {
                Ok(()) => removed += 1,
                Err(_) => kept.push(file),
            }
        }
        family.files = kept;
        self.save_safety(&safety)?;
        Ok(removed)
    }
    /// Practice recovery: whether these pieces rebuild **this** wallet. The
    /// rebuilt phrase is compared through its first receive key (no
    /// password needed) and then wiped; nothing is kept or moved.
    pub fn practice_family(&self, pieces: &[&str]) -> Result<bool, WalletError> {
        let phrase = RecoveryPhrase::from_family_pieces(pieces)?;
        let theirs = HdRoot::new(&phrase, self.params.network).derive(KeyChain::Receive, 0)?;
        let ours = self.root.derive(KeyChain::Receive, 0)?;
        Ok(theirs.public_key() == ours.public_key())
    }

    /// Whether the user has proven they wrote the recovery phrase down.
    pub fn backup_confirmed(&self) -> Result<bool, WalletError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'backup_confirmed'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.is_some_and(|v| v == [1]))
    }

    pub fn mark_backup_confirmed(&mut self) -> Result<(), WalletError> {
        self.set_meta("backup_confirmed", &[1])?;
        self.mark_phrase_checked()
    }

    /// Records that the user just proved they have the recovery phrase (the
    /// backup check, a restore, or a later check-up). Only the date is kept,
    /// never which words were asked.
    pub fn mark_phrase_checked(&mut self) -> Result<(), WalletError> {
        self.set_meta("phrase_checked", &now().to_le_bytes())
    }

    /// The newest transaction time the app has already notified about, so a
    /// later session tells only what is new. Not a security record.
    pub fn notices_seen_until(&self) -> Result<Option<u64>, WalletError> {
        Ok(self
            .meta("notices_seen_until")?
            .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
            .map(u64::from_le_bytes))
    }

    pub fn set_notices_seen_until(&mut self, time: u64) -> Result<(), WalletError> {
        self.set_meta("notices_seen_until", &time.to_le_bytes())
    }

    /// When the user last proved they have the recovery phrase.
    pub fn phrase_checked_at(&self) -> Result<Option<u64>, WalletError> {
        Ok(self
            .meta("phrase_checked")?
            .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
            .map(u64::from_le_bytes))
    }

    /// Derives addresses until each chain has [`LOOKAHEAD`] unused ones
    /// after its last used one.
    fn ensure_lookahead(&mut self) -> Result<(), WalletError> {
        for chain in [KeyChain::Receive, KeyChain::Change] {
            let last_used: Option<u32> = self.db.query_row(
                "SELECT MAX(idx) FROM addresses WHERE chain = ?1 AND used = 1",
                params![chain.number()],
                |row| row.get(0),
            )?;
            let count: u32 = self.db.query_row(
                "SELECT COUNT(*) FROM addresses WHERE chain = ?1",
                params![chain.number()],
                |row| row.get(0),
            )?;
            let wanted = last_used.map_or(0, |i| i + 1) + LOOKAHEAD;
            for index in count..wanted {
                let key = self.root.derive(chain, index)?;
                let lock = SpendCondition::single(key.public_key()).lock_hash();
                self.db.execute(
                    "INSERT OR IGNORE INTO addresses (chain, idx, lock) VALUES (?1, ?2, ?3)",
                    params![chain.number(), index, lock.0.to_vec()],
                )?;
            }
        }
        Ok(())
    }

    /// The first address of `chain` not used yet. Derived again from the
    /// keys and checked against the stored one: `wallet.db` is not
    /// encrypted, and an address edited there must never receive this
    /// wallet's money (a payment's change, a combine, or someone paying us).
    fn first_unused(&self, chain: KeyChain) -> Result<LockHash, WalletError> {
        let (index, lock): (u32, Vec<u8>) = self.db.query_row(
            "SELECT idx, lock FROM addresses WHERE chain = ?1 AND used = 0 ORDER BY idx LIMIT 1",
            params![chain.number()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        self.checked_lock(chain, index, lock)
    }

    /// A stored address (`lock`, at `index` of `chain`), derived again from
    /// the keys and checked: `wallet.db` is not encrypted.
    fn checked_lock(
        &self,
        chain: KeyChain,
        index: u32,
        lock: Vec<u8>,
    ) -> Result<LockHash, WalletError> {
        let stored = lock_from(lock)?;
        let derived =
            SpendCondition::single(self.root.derive(chain, index)?.public_key()).lock_hash();
        if stored != derived {
            return Err(WalletError::Corrupt(
                "a stored address does not match this wallet's keys".into(),
            ));
        }
        Ok(stored)
    }

    /// The address to give someone who wants to pay this wallet. It stays
    /// the same until it has been paid, then moves to a fresh one.
    pub fn receive_address(&self) -> Result<String, WalletError> {
        if !self.backup_confirmed()? {
            return Err(WalletError::BackupNotConfirmed);
        }
        let lock = self.receive_lock()?;
        Ok(address::encode(self.params.hrp, &lock.0)?)
    }

    /// An address for one request for money (a chat payment request): a
    /// receive address never handed out before, marked used now, so the
    /// next request gets another and people who compare requests can't
    /// link them, or watch each other's payments (pentest F-27). While an
    /// inheritance plan is on, every payment goes to the plan's one address
    /// (ADR 0051), so requests share it: [`RequestAddress::shared`] says so,
    /// for the app to tell the user plainly.
    ///
    /// At most [`MAX_OPEN_REQUESTS`] unpaid request addresses are open past
    /// the last paid receive address; beyond that they are given again in
    /// turn (review of F-27). Otherwise unpaid requests could open a
    /// gap of more than [`LOOKAHEAD`] unused addresses, and a payment to a
    /// later one would be invisible to a restore from the words.
    pub fn request_address(&mut self) -> Result<RequestAddress, WalletError> {
        if !self.backup_confirmed()? {
            return Err(WalletError::BackupNotConfirmed);
        }
        if let Some(note) = self.active_plan()? {
            let lock = plan_lock(&self.root, &note)?;
            return Ok(RequestAddress {
                address: address::encode(self.params.hrp, &lock.0)?,
                shared: true,
            });
        }
        let open = self.open_request_addresses()?;
        if open.len() >= MAX_OPEN_REQUESTS {
            // A labelled address was made for someone in particular ("Manage
            // my addresses"): never given to anyone else (review of ADR
            // 0095). It still counts toward the cap.
            let labelled: Vec<Vec<u8>> = self
                .db
                .prepare("SELECT lock FROM address_labels")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let open: Vec<(u32, Vec<u8>)> = open
                .into_iter()
                .filter(|(_, lock)| !labelled.contains(lock))
                .collect();
            if open.is_empty() {
                return Err(WalletError::TooManyOpenAddresses);
            }
            // Round the open ones in turn, so the people asked past the cap
            // don't all share one address (review of F-27).
            let turn = self
                .meta(REQUEST_TURN_KEY)?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map_or(0, u64::from_le_bytes);
            self.set_meta(REQUEST_TURN_KEY, &turn.wrapping_add(1).to_le_bytes())?;
            let pick = usize::try_from(turn % open.len() as u64).unwrap_or(0);
            if let Some((index, lock)) = open.into_iter().nth(pick) {
                let lock = self.checked_lock(KeyChain::Receive, index, lock)?;
                return Ok(RequestAddress {
                    address: address::encode(self.params.hrp, &lock.0)?,
                    shared: false,
                });
            }
        }
        let lock = self.first_unused(KeyChain::Receive)?;
        let address = address::encode(self.params.hrp, &lock.0)?;
        // Used from now on, paid or not; the lookahead moves past it, so
        // the wallet keeps watching addresses beyond it.
        self.db.execute(
            "UPDATE addresses SET used = 1 WHERE lock = ?1",
            params![lock.0.to_vec()],
        )?;
        self.ensure_lookahead()?;
        Ok(RequestAddress {
            address,
            shared: false,
        })
    }

    /// Receive addresses marked used but holding no coin, past the last one
    /// that did: handed out (a request, or a labelled address) and unpaid.
    fn open_request_addresses(&self) -> Result<Vec<(u32, Vec<u8>)>, WalletError> {
        Ok(self
            .db
            .prepare(
                "SELECT a.idx, a.lock FROM addresses a
                 WHERE a.chain = ?1 AND a.used = 1
                   AND NOT EXISTS (SELECT 1 FROM coins c WHERE c.lock = a.lock)
                   AND a.idx > COALESCE((
                       SELECT MAX(b.idx) FROM addresses b
                       WHERE b.chain = ?1
                         AND EXISTS (SELECT 1 FROM coins c WHERE c.lock = b.lock)), -1)
                 ORDER BY a.idx",
            )?
            .query_map(params![KeyChain::Receive.number()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Where money paid to this wallet goes: the inheritance plan's address
    /// while one is on (ADR 0051), so everything that arrives is covered;
    /// otherwise the first unused receive address.
    fn receive_lock(&self) -> Result<LockHash, WalletError> {
        match self.active_plan()? {
            Some(note) => plan_lock(&self.root, &note),
            None => self.first_unused(KeyChain::Receive),
        }
    }

    /// Where this wallet's change goes: as [`Self::receive_lock`], with the
    /// first unused change address when no plan is on.
    fn change_lock(&self) -> Result<LockHash, WalletError> {
        match self.active_plan()? {
            Some(note) => plan_lock(&self.root, &note),
            None => self.first_unused(KeyChain::Change),
        }
    }

    /// Height the wallet has scanned to.
    pub fn synced_height(&self) -> Result<u64, WalletError> {
        Ok(self.scan_tip()?.0)
    }

    /// The last block checked: its height and hash.
    pub fn synced_block(&self) -> Result<(u64, Hash256), WalletError> {
        let (height, hash, _) = self.scan_tip()?;
        Ok((height, hash))
    }

    fn scan_tip(&self) -> Result<(u64, Hash256, Hash256), WalletError> {
        let (height, hash, root): (u64, Vec<u8>, Vec<u8>) = self.db.query_row(
            "SELECT height, hash, filter_root FROM blocks ORDER BY height DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok((height, hash_from(hash)?, hash_from(root)?))
    }

    /// Everything a block's filter is tested against: all our address
    /// locks, and every coin we hold (to notice it being spent).
    fn watch_items(&self) -> Result<Vec<Vec<u8>>, WalletError> {
        let mut items: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT lock FROM addresses")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut coins = self
            .db
            .prepare("SELECT txid, vout FROM coins WHERE spent_height IS NULL")?;
        let rows = coins.query_map([], |row| {
            let txid: Vec<u8> = row.get(0)?;
            let vout: u32 = row.get(1)?;
            Ok((txid, vout))
        })?;
        for row in rows {
            let (mut item, vout) = row?;
            item.extend_from_slice(&vout.to_le_bytes());
            items.push(item);
        }
        items.extend(self.swap_watch_items()?);
        Ok(items)
    }

    /// The swap part of the watch list (ADR 0090): every watched swap lock,
    /// to see it paid, and every unspent coin at one, to see it spent.
    fn swap_watch_items(&self) -> Result<Vec<Vec<u8>>, WalletError> {
        let mut items: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT lock FROM swap_watch")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let coins: Vec<(Vec<u8>, u32)> = self
            .db
            .prepare("SELECT txid, vout FROM swap_coins WHERE spent_height IS NULL")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (mut item, vout) in coins {
            item.extend_from_slice(&vout.to_le_bytes());
            items.push(item);
        }
        Ok(items)
    }

    /// Brings the wallet up to date with the chain.
    pub fn sync(&mut self, source: &dyn ChainSource) -> Result<SyncReport, WalletError> {
        self.sync_until(source, None)
    }

    /// [`Wallet::sync`] in slices: scans until `budget` has passed (at least
    /// one block per pass, so it always moves on), then stops, so whoever
    /// holds the wallet lets go of it between slices (owner report on
    /// 0.2.2: a long catch-up held the app's wallet lock for 30 s and more,
    /// and every screen waited behind it). A pass that stops short of the
    /// tip returns at once, `complete` false: the closing steps (swap
    /// catch-up, burns at the scan point, incoming and withdrawable, the
    /// safety file's chain clock) run on the pass that reaches the tip, as
    /// they did when one pass always went all the way.
    pub fn sync_for(
        &mut self,
        source: &dyn ChainSource,
        budget: Duration,
    ) -> Result<SyncReport, WalletError> {
        self.sync_until(source, Some(Instant::now() + budget))
    }

    fn sync_until(
        &mut self,
        source: &dyn ChainSource,
        deadline: Option<Instant>,
    ) -> Result<SyncReport, WalletError> {
        let mut report = SyncReport::default();
        let started = now();
        let live = self
            .at_tip_at
            .get()
            .is_some_and(|t| started.saturating_sub(t) <= LIVE_SYNC_SECS);
        let missing = |what| SourceError(format!("the network did not return {what}"));

        // If the block we last scanned is no longer on the best chain, the
        // chain reorganised: step back to the last block both agree on.
        loop {
            let (height, hash, _) = self.scan_tip()?;
            if source.block_hash(height)? == Some(hash) {
                break;
            }
            if height == 0 {
                return Err(WalletError::SourceMismatch("different genesis block"));
            }
            self.rollback_from(height)?;
            report.blocks_rolled_back += 1;
        }
        if report.blocks_rolled_back > 0 {
            // Kept in the database until the safety clock has seen it: a
            // pass that reaches the tip later (after a slice that ran out of
            // time, an error, the wallet being locked, or a restart) still
            // lets the clock go down (pentest F-21; review of the 0.2.2
            // Settings fix, L1). Left over by a crash, it only lets the
            // clock go down once more, which makes waits longer, never
            // shorter.
            self.set_meta(REORG_UNCLOCKED, &[1])?;
            // Only the last REORG_MEMORY blocks' hashes are kept, so the
            // block both agree on may be far below where the rollback
            // stepped from: on a test network reset from the same genesis it
            // is genesis itself. Everything recorded above it belongs to the
            // abandoned chain, remembered hash or not.
            let (agreed, _, _) = self.scan_tip()?;
            self.rollback_from(agreed + 1)?;
            // The block now at the scan tip may have had its transactions
            // cancelled by the votes in a block that is gone. Whether it
            // stands depends on its new successor, so scan it afresh too.
            if agreed > 0 {
                self.rollback_from(agreed)?;
            }
        }

        let (tip_height, _) = source.tip()?;
        let mut watch = self.watch_items()?;
        loop {
            let (height, hash, filter_root) = self.scan_tip()?;
            report.height = height;
            if height >= tip_height {
                self.at_tip_at.set(Some(started));
                break;
            }
            if report.blocks_scanned > 0 && deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(report);
            }
            let next = height + 1;
            let Some(next_hash) = source.block_hash(next)? else {
                break;
            };
            let header = source
                .header(&next_hash)?
                .ok_or_else(|| missing("a block header"))?;
            let (header_id, header) = (header.id(), header.header);
            if header_id != next_hash {
                return Err(WalletError::SourceMismatch(
                    "header does not match its hash",
                ));
            }
            if header.prev_hash != hash {
                // The chain moved under us mid-sync: start over.
                return self.sync_until(source, deadline).map(|later| SyncReport {
                    blocks_scanned: report.blocks_scanned + later.blocks_scanned,
                    blocks_fetched: report.blocks_fetched + later.blocks_fetched,
                    blocks_rolled_back: report.blocks_rolled_back + later.blocks_rolled_back,
                    height: later.height,
                    complete: later.complete,
                });
            }
            // The next block carries the votes on the one just scanned. If
            // they cancelled it, undo what was taken from it *before*
            // testing the next block's filter: the coins it had spent are
            // ours again, and the next block may spend them afresh.
            if height > 0 && source.body_voided(&hash)? {
                self.void_body(height)?;
                watch = self.watch_items()?;
            }
            let filter = source
                .filter(&next_hash)?
                .ok_or_else(|| missing("a block filter"))?;
            // The filter must be the one the header commits to. This is what
            // stops a server from hiding a payment.
            if chain_filter_hash(&filter.hash(), &filter_root) != header.filter_root {
                return Err(WalletError::SourceMismatch(
                    "block filter does not match the header",
                ));
            }
            report.blocks_scanned += 1;

            if filter.matches_any(&header.prev_hash, watch.iter().map(Vec::as_slice)) {
                let block = source
                    .block(&next_hash)?
                    .ok_or_else(|| missing("a block"))?;
                if block.header != header || block.compute_merkle_root() != header.merkle_root {
                    return Err(WalletError::SourceMismatch(
                        "block does not match its header",
                    ));
                }
                report.blocks_fetched += 1;
                let seen = history_time(live, started, block.header.time);
                self.apply_block(&block, next, seen)?;
                self.note_own_stakes(&block)?;
                self.ensure_lookahead()?;
                watch = self.watch_items()?;
            } else {
                // Burns spend nothing, so no filter shows them (§8).
                let evidence = source.evidence(&next_hash)?;
                record_burned_keys(&self.db, &evidence, next)?;
            }
            self.db.execute(
                "INSERT INTO blocks (height, hash, filter_root) VALUES (?1, ?2, ?3)",
                params![next, next_hash.0.to_vec(), header.filter_root.0.to_vec()],
            )?;

            if next > REORG_MEMORY {
                self.db.execute(
                    "DELETE FROM blocks WHERE height < ?1 AND height > 0",
                    params![next - REORG_MEMORY],
                )?;
            }
        }
        // Swap locks registered after the scan had passed where they could
        // have been paid are read up to the scan point now.
        self.catch_up_swaps(source)?;
        // Burns the source's checked state shows up to the scan point,
        // recorded at it (f7): burns in blocks whose evidence the scan
        // couldn't see. A reorg below the scan point removes them, and the
        // next sync asks again (f7 review H1).
        let (height, hash, _) = self.scan_tip()?;
        if let Some(keys) = source.burned_keys(&hash)? {
            for key in keys {
                record_burned_key(&self.db, &key, height)?;
            }
        }
        self.refresh_incoming(source)?;
        self.refresh_withdrawable(source)?;
        // The chain's clock, set at every sync (a fresh safety file needs it
        // before anything can be sent). Kept in the encrypted safety file,
        // so it cannot be edited to end a wait early. A problem with that
        // file must never stop the wallet from syncing; sending is where it
        // matters, and fails closed there.
        if let Ok(Some(time)) = self.chain_clock(source) {
            if let Ok(mut safety) = self.load_safety() {
                let reorganised = report.blocks_rolled_back > 0
                    || self.meta(REORG_UNCLOCKED).ok().flatten().is_some();
                if reorganised {
                    safety.observe_reorganised_chain(time);
                } else {
                    safety.observe_chain(time);
                }
                if self.save_safety(&safety).is_ok() && reorganised {
                    let _ = self
                        .db
                        .execute("DELETE FROM meta WHERE key = ?1", params![REORG_UNCLOCKED]);
                }
            }
        }
        report.complete = true;
        Ok(report)
    }

    /// The chain's clock for spending safety (pentest F-21): the median
    /// time of the last [`MEDIAN_TIME_SPAN`] blocks scanned (genesis left
    /// out), as consensus measures the past, rather than the tip's own
    /// time, which one block stamped far ahead could set. `None` before
    /// any block past genesis.
    fn chain_clock(&self, source: &dyn ChainSource) -> Result<Option<u64>, WalletError> {
        let hashes: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT hash FROM blocks WHERE height > 0 ORDER BY height DESC LIMIT ?1")?
            .query_map(params![MEDIAN_TIME_SPAN as i64], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut times = Vec::with_capacity(hashes.len());
        for hash in hashes {
            if let Some(header) = source.header(&hash_from(hash)?)? {
                times.push(header.header.time);
            }
        }
        times.sort_unstable();
        // The upper middle for an even count, as consensus takes it.
        Ok(times.get(times.len() / 2).copied())
    }

    fn advance_vote_index(&mut self, at_least: u32) -> Result<(), WalletError> {
        if at_least > self.next_vote_index()? {
            self.set_meta("next_vote_index", &at_least.to_le_bytes())?;
        }
        Ok(())
    }

    /// For each of this wallet's stakes in `block`: marks its reward
    /// address as used (so it is not also handed out to payers), and makes
    /// sure the voting key it uses is never given to another stake. The
    /// second matters after a restore, when the wallet rediscovers stakes it
    /// has no memory of making.
    fn note_own_stakes(&mut self, block: &Block) -> Result<(), WalletError> {
        for output in block.txs.iter().flat_map(|tx| &tx.outputs) {
            let OutputKind::Stake {
                vote_key,
                reward_lock,
                ..
            } = output.kind
            else {
                continue;
            };
            let ours: Option<i64> = self
                .db
                .query_row(
                    "SELECT 1 FROM addresses WHERE lock = ?1",
                    params![output.lock.0.to_vec()],
                    |row| row.get(0),
                )
                .optional()?;
            if ours.is_none() {
                continue;
            }
            self.db.execute(
                "UPDATE addresses SET used = 1 WHERE lock = ?1",
                params![reward_lock.0.to_vec()],
            )?;
            let known = self.next_vote_index()?;
            for index in 0..known.saturating_add(VOTE_KEY_LOOKAHEAD) {
                if self.root.derive(KeyChain::Vote, index)?.public_key() == vote_key {
                    self.advance_vote_index(index.saturating_add(1))?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Brings this wallet's own unconfirmed transactions into line with
    /// what is actually waiting for a block.
    ///
    /// - One that is no longer waiting and was never confirmed has been
    ///   dropped (the node restarted, its queue was full, or a reorg made
    ///   it invalid). Its coins are released so they are not stuck as
    ///   "pending" forever, but remembered: the next transaction spends one
    ///   of them again ([`Self::must_respend`]), so it can never confirm
    ///   alongside a replacement. If it confirms after all, block scanning
    ///   records it again.
    /// - One that is still waiting has its coins marked spent again, in case
    ///   a reorg re-created one of them without the mark.
    fn reconcile_own_pending(&mut self, pending: &[Tx]) -> Result<(), WalletError> {
        // A dropped transaction is settled for good once one of its coins
        // is spent in a block deeper than any reorganisation this wallet
        // follows: by itself after all, or by a later transaction. Not
        // sooner: a reorg or a rejecting vote can undo a spend, and then the
        // record is needed again (ADR 0031). Until then `must_respend`
        // already treats a spent coin as covering it.
        let synced = self.synced_height()?;
        self.db.execute(
            "DELETE FROM dropped WHERE dropped_txid IN (
                 SELECT d.dropped_txid FROM dropped d
                 JOIN coins c ON c.txid = d.txid AND c.vout = d.vout
                 WHERE c.spent_height IS NOT NULL AND c.spent_height + ?1 <= ?2)",
            params![REORG_MEMORY, synced],
        )?;
        let ours: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT txid FROM history WHERE height IS NULL")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        if ours.is_empty() {
            return Ok(());
        }
        let waiting: std::collections::BTreeMap<Vec<u8>, &Tx> = pending
            .iter()
            .map(|tx| (tx.txid().0.to_vec(), tx))
            .collect();
        let db = self.db.transaction()?;
        for txid in &ours {
            match waiting.get(txid) {
                Some(tx) => {
                    for input in &tx.inputs {
                        db.execute(
                            "UPDATE coins SET spent_txid = ?1
                             WHERE txid = ?2 AND vout = ?3 AND spent_txid IS NULL",
                            params![txid, input.prevout.txid.0.to_vec(), input.prevout.vout],
                        )?;
                    }
                }
                None => {
                    // Gone from the queue is not gone from the network: a
                    // peer may still hold it and relay it later. Remember
                    // its coins so the next transaction spends one of them
                    // again, and the two can never both confirm.
                    db.execute(
                        "INSERT OR IGNORE INTO dropped (dropped_txid, txid, vout)
                         SELECT ?1, txid, vout FROM coins
                         WHERE spent_txid = ?1 AND spent_height IS NULL",
                        params![txid],
                    )?;
                    db.execute(
                        "UPDATE coins SET spent_txid = NULL
                         WHERE spent_txid = ?1 AND spent_height IS NULL",
                        params![txid],
                    )?;
                    db.execute(
                        "DELETE FROM history WHERE txid = ?1 AND height IS NULL",
                        params![txid],
                    )?;
                    // A plan note that never reached a block starts (or
                    // ends) nothing. If it confirms after all, the scan
                    // finds it again.
                    db.execute(
                        "DELETE FROM plan_notes WHERE txid = ?1 AND height IS NULL",
                        params![txid],
                    )?;
                }
            }
        }
        db.commit()?;
        self.forget_plans_cache();
        Ok(())
    }

    /// Rebuilds the list of unconfirmed payments from other people, from
    /// what the source says is waiting for a block. Anything that has since
    /// confirmed or been dropped disappears from the list.
    fn refresh_incoming(&mut self, source: &dyn ChainSource) -> Result<(), WalletError> {
        let pending = source.pending_transactions()?;
        self.reconcile_own_pending(&pending)?;
        let seen_at = now();
        let db = self.db.transaction()?;
        // A claim of a watched swap coin still waiting for a block already
        // reveals its secret (ADR 0088): keep it. Checked against the
        // lock's hash, so a source can't plant one.
        for tx in &pending {
            learn_swap_secrets(&db, tx)?;
        }
        let mut current: Vec<(Vec<u8>, i64)> = Vec::new();
        for tx in &pending {
            // Our own payments are tracked when sent (their change shows as
            // "pending change"); listing them here would count it twice.
            let mut ours = false;
            for input in &tx.inputs {
                let found: Option<i64> = db
                    .query_row(
                        // An inheritance's coins are the owner's to move.
                        "SELECT 1 FROM coins WHERE txid = ?1 AND vout = ?2
                         AND lock NOT IN (SELECT lock FROM addresses WHERE chain = ?3)",
                        params![
                            input.prevout.txid.0.to_vec(),
                            input.prevout.vout,
                            CLAIM_ROWS
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                if found.is_some() {
                    ours = true;
                    break;
                }
            }
            if ours {
                continue;
            }
            // Already in a block: received, not "on its way", whatever the
            // source's list of waiting payments says (a lagging or lying
            // server may still list it; ADR 0034). Or one this wallet sent
            // that spends no coin of its list (a swap claim or refund,
            // recorded with its amount as on its way back).
            let confirmed: Option<i64> = db
                .query_row(
                    "SELECT 1 FROM history WHERE txid = ?1",
                    params![tx.txid().0.to_vec()],
                    |row| row.get(0),
                )
                .optional()?;
            if confirmed.is_some() {
                continue;
            }
            let mut received = Amount::ZERO;
            for output in &tx.outputs {
                // Money on its way to an inheritance's address is on its
                // way to the owner, not to this wallet.
                let to_us: Option<i64> = db
                    .query_row(
                        "SELECT 1 FROM addresses WHERE lock = ?1 AND chain != ?2",
                        params![output.lock.0.to_vec(), CLAIM_ROWS],
                        |row| row.get(0),
                    )
                    .optional()?;
                if to_us.is_some() {
                    received = received.checked_add(output.amount).unwrap_or(received);
                }
            }
            if !received.is_zero() {
                current.push((tx.txid().0.to_vec(), units(received)));
            }
        }
        // Keep each payment's original first-seen time across refreshes.
        db.execute(
            "CREATE TEMP TABLE IF NOT EXISTS incoming_now (txid BLOB PRIMARY KEY)",
            [],
        )?;
        db.execute("DELETE FROM incoming_now", [])?;
        for (txid, amount) in &current {
            db.execute(
                "INSERT OR IGNORE INTO incoming_now (txid) VALUES (?1)",
                params![txid],
            )?;
            db.execute(
                "INSERT INTO incoming (txid, amount, first_seen) VALUES (?1, ?2, ?3)
                 ON CONFLICT(txid) DO UPDATE SET amount = excluded.amount",
                params![txid, amount, seen_at],
            )?;
        }
        db.execute(
            "DELETE FROM incoming WHERE txid NOT IN (SELECT txid FROM incoming_now)",
            [],
        )?;
        db.commit()?;
        Ok(())
    }

    /// Records what a block did to this wallet, atomically. `seen` dates
    /// its history entries when the block arrived while the wallet was
    /// following the chain; otherwise they take the block's stamp.
    fn apply_block(
        &mut self,
        block: &Block,
        height: u64,
        seen: Option<u64>,
    ) -> Result<(), WalletError> {
        let time = seen.unwrap_or(block.header.time);
        let note_key = self.root.plan_note_key();
        let claim_locks: Vec<LockHash> = self.claims.borrow().iter().map(|(_, l)| *l).collect();
        let db = self.db.transaction()?;
        for tx in &block.txs {
            let txid = tx.txid();
            let txid_bytes = txid.0.to_vec();

            let mut sent = Amount::ZERO;
            let mut ours_in = 0usize;
            let mut unstaked = Amount::ZERO;
            // Coins at an inheritance's address are tracked (to know when
            // they are spent) but are the owner's until claimed: they are no
            // part of what this wallet sent or received (ADR 0051).
            let mut claim_touched = false;
            for input in &tx.inputs {
                let spent: Option<(i64, u32, Vec<u8>)> = db
                    .query_row(
                        "SELECT amount, kind, lock FROM coins WHERE txid = ?1 AND vout = ?2",
                        params![input.prevout.txid.0.to_vec(), input.prevout.vout],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                if let Some((amount, kind, lock)) = spent {
                    if claim_locks
                        .iter()
                        .any(|l| l.0.as_slice() == lock.as_slice())
                    {
                        db.execute(
                            "UPDATE coins SET spent_txid = ?1, spent_height = ?2
                             WHERE txid = ?3 AND vout = ?4",
                            params![
                                txid_bytes,
                                height,
                                input.prevout.txid.0.to_vec(),
                                input.prevout.vout
                            ],
                        )?;
                        claim_touched = true;
                        continue;
                    }
                    if kind == 1 {
                        unstaked = unstaked
                            .checked_add(amount_from(amount))
                            .unwrap_or(unstaked);
                    }
                    db.execute(
                        "UPDATE coins SET spent_txid = ?1, spent_height = ?2
                         WHERE txid = ?3 AND vout = ?4",
                        params![
                            txid_bytes,
                            height,
                            input.prevout.txid.0.to_vec(),
                            input.prevout.vout
                        ],
                    )?;
                    sent = sent.checked_add(amount_from(amount)).unwrap_or(sent);
                    ours_in += 1;
                }
            }

            // A transaction of ours may carry a plan note (ADR 0051): how a
            // wallet restored from its recovery phrase finds its plan. It
            // goes in before the outputs, which may pay the plan.
            if ours_in > 0 {
                for output in &tx.outputs {
                    let OutputKind::Data(data) = &output.kind else {
                        continue;
                    };
                    let Some(note) = PlanNote::open(&note_key, data.as_slice()) else {
                        continue;
                    };
                    db.execute(
                        "INSERT INTO plan_notes (note, txid, height) VALUES (?1, ?2, ?3)
                         ON CONFLICT(note) DO UPDATE SET
                             txid = excluded.txid, height = excluded.height",
                        params![data.as_slice(), txid_bytes, height],
                    )?;
                    db.execute(
                        // Replaces any row a dropped note left for this plan
                        // number; `ensure_plan_rows` settles which note wins.
                        "INSERT OR REPLACE INTO addresses (chain, idx, lock) VALUES (?1, ?2, ?3)",
                        params![
                            KeyChain::Plan.number(),
                            note.plan,
                            plan_lock(&self.root, &note)?.0.to_vec()
                        ],
                    )?;
                }
                // And a swap recovery note (ADR 0090 #4): how a wallet
                // restored from its phrase finds its open swaps. Before the
                // swap events below, which then see the lock it pays.
                record_swap_notes(&db, &self.root, tx, &txid, height)?;
            }
            // Coins paid to or spent from watched swap locks.
            let swap_in = apply_swap_events(&db, tx, &txid, height)?;

            let mut received = Amount::ZERO;
            let mut staked = Amount::ZERO;
            // In a coinbase, the voters' rewards follow the two fund outputs,
            // one per carried committee vote, but only when there was
            // anything to pay. Committee votes come first (votes are in rank
            // order), so reward `i` is vote `i`'s. An output counts as our
            // reward only if it sits in the slot of a vote by one of our
            // stakes, pays that stake's reward address, and every output
            // before it from the first reward pays the same amount (all
            // rewards in a block are equal). A backup vote earns nothing,
            // and its slot then holds a finder output.
            let mut reward_slots = Vec::new();
            if tx.is_coinbase() {
                for (i, vote) in block.votes.iter().enumerate() {
                    let stake: Option<Vec<u8>> = db
                        .query_row(
                            "SELECT output FROM coins WHERE txid = ?1 AND vout = ?2",
                            params![vote.stake.txid.0.to_vec(), vote.stake.vout],
                            |row| row.get(0),
                        )
                        .optional()?;
                    let reward_lock = stake
                        .and_then(|bytes| TxOut::from_bytes(&bytes).ok())
                        .and_then(|out| match out.kind {
                            OutputKind::Stake { reward_lock, .. } => Some(reward_lock),
                            _ => None,
                        });
                    if let Some(lock) = reward_lock {
                        reward_slots.push((2 + i, lock));
                    }
                }
            }
            let is_reward = |vout: usize, out: &TxOut| {
                reward_slots.contains(&(vout, out.lock))
                    && tx
                        .outputs
                        .get(2..vout)
                        .is_some_and(|before| before.iter().all(|o| o.amount == out.amount))
            };
            let mut only_rewards = tx.is_coinbase();
            for (vout, output) in tx.outputs.iter().enumerate() {
                // A data output is no coin; an extension output is anyone's
                // until an upgrade gives it rules (ADR 0047): neither is
                // ours to count.
                if output.amount.is_zero() || output.is_extension() {
                    continue;
                }
                let ours = db.execute(
                    "UPDATE addresses SET used = 1 WHERE lock = ?1",
                    params![output.lock.0.to_vec()],
                )?;
                if ours == 0 {
                    continue;
                }
                db.execute(
                    "INSERT OR REPLACE INTO coins
                     (txid, vout, amount, lock, height, coinbase, kind, output,
                      spent_txid, spent_height, reward)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, ?9)",
                    params![
                        txid_bytes,
                        vout as u32,
                        units(output.amount),
                        output.lock.0.to_vec(),
                        height,
                        tx.is_coinbase(),
                        kind_code(&output.kind),
                        output.to_bytes(),
                        is_reward(vout, output)
                    ],
                )?;
                if claim_locks.contains(&output.lock) {
                    claim_touched = true;
                    continue;
                }
                received = received.checked_add(output.amount).unwrap_or(received);
                only_rewards &= is_reward(vout, output);
                if output.is_stake() {
                    staked = staked.checked_add(output.amount).unwrap_or(staked);
                }
            }

            let only_claims = sent.is_zero() && received.is_zero();
            if only_claims && !claim_touched {
                continue;
            }
            // The fee is only knowable when every input was ours.
            let fee = if ours_in == tx.inputs.len() && ours_in > 0 {
                Amount::checked_sum(tx.outputs.iter().map(|o| o.amount))
                    .and_then(|out| sent.checked_sub(out))
                    .map(units)
            } else {
                None
            };
            // Moving our own coins into or out of staking is not a payment.
            let (label, moved) = if only_claims {
                (Some("inheritance"), None)
            } else if !staked.is_zero() {
                (Some("stake"), Some(units(staked)))
            } else if !unstaked.is_zero() {
                (Some("unstake"), Some(units(received)))
            } else if only_rewards {
                (Some("reward"), None)
            } else if swap_in && ours_in == 0 {
                // A claim or refund of a swap coin, to this wallet.
                (Some("swap"), None)
            } else {
                (None, None)
            };
            // Keeps `recipient` if we recorded this payment when sending it.
            db.execute(
                "INSERT INTO history
                     (txid, height, time, received, sent, fee, change, label, moved)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8)
                 ON CONFLICT(txid) DO UPDATE SET
                     height = excluded.height, time = excluded.time,
                     received = excluded.received, sent = excluded.sent,
                     fee = excluded.fee, change = 0,
                     label = excluded.label, moved = excluded.moved",
                params![
                    txid_bytes,
                    height,
                    time,
                    units(received),
                    units(sent),
                    fee,
                    label,
                    moved
                ],
            )?;
        }
        record_burned_keys(&db, &block.evidence, height)?;
        db.commit()?;
        self.forget_plans_cache();
        // Best effort: a problem with the safety file must never stop the
        // wallet from syncing (sending is where it matters).
        let _ = self.remember_ended_plans();
        let _ = self.ensure_plan_rows();
        Ok(())
    }

    /// Forgets what the block at `height` did to this wallet, because its
    /// transactions were cancelled by a vote. The block itself stays in the
    /// chain, so the scan position does not move. Payments this wallet made
    /// in it go back to "waiting"; they return to the network's queue.
    fn void_body(&mut self, height: u64) -> Result<(), WalletError> {
        self.forget_plans_cache();
        let db = self.db.transaction()?;
        db.execute(
            "UPDATE plan_notes SET height = NULL WHERE height = ?1",
            params![height],
        )?;
        forget_swap_height(&db, height)?;
        db.execute("DELETE FROM coins WHERE height = ?1", params![height])?;
        db.execute(
            "UPDATE coins SET spent_height = NULL WHERE spent_height = ?1",
            params![height],
        )?;
        db.execute(
            "DELETE FROM history WHERE height = ?1 AND sent = 0",
            params![height],
        )?;
        db.execute(
            "UPDATE history SET height = NULL, change = received WHERE height = ?1",
            params![height],
        )?;
        db.commit()?;
        Ok(())
    }

    /// Undoes the wallet's record of the blocks at `height` and above (the
    /// chain the wallet saw there is gone). Its own finality signatures
    /// (`ffg_signed`) are kept: they guard against signing twice, whatever
    /// chain they were made on.
    fn rollback_from(&mut self, height: u64) -> Result<(), WalletError> {
        self.forget_plans_cache();
        let db = self.db.transaction()?;
        db.execute(
            "UPDATE plan_notes SET height = NULL WHERE height >= ?1",
            params![height],
        )?;
        forget_swap_height(&db, height)?;
        // Coins created in those blocks no longer exist.
        db.execute("DELETE FROM coins WHERE height >= ?1", params![height])?;
        // Coins spent in them are spent by a payment that is unconfirmed
        // again; it may well confirm in the new chain.
        db.execute(
            "UPDATE coins SET spent_height = NULL WHERE spent_height >= ?1",
            params![height],
        )?;
        // Incoming payments vanish with the blocks; our own go back to
        // pending.
        db.execute(
            "DELETE FROM history WHERE height >= ?1 AND sent = 0",
            params![height],
        )?;
        // (For our own payments `received` is the change, which is expected
        // back once the payment confirms again.)
        db.execute(
            "UPDATE history SET height = NULL, change = received WHERE height >= ?1",
            params![height],
        )?;
        db.execute(
            "DELETE FROM burned_keys WHERE height >= ?1",
            params![height],
        )?;
        // Genesis (height 0) is never undone.
        db.execute(
            "DELETE FROM blocks WHERE height >= ?1",
            params![height.max(1)],
        )?;
        db.commit()?;
        Ok(())
    }

    fn unspent_coins(&self) -> Result<Vec<Coin>, WalletError> {
        let mut statement = self.db.prepare(
            "SELECT txid, vout, output, height, coinbase FROM coins
             WHERE spent_txid IS NULL ORDER BY amount DESC, txid, vout",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, Vec<u8>>(2)?,
                row.get::<_, u64>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })?;
        let mut coins = Vec::new();
        for row in rows {
            let (txid, vout, output, height, coinbase) = row?;
            coins.push(Coin {
                outpoint: OutPoint {
                    txid: hash_from(txid)?,
                    vout,
                },
                output: TxOut::from_bytes(&output)
                    .map_err(|e| WalletError::Corrupt(e.to_string()))?,
                height,
                coinbase,
            });
        }
        Ok(coins)
    }

    /// What can be done with a coin in the block after `synced_height`.
    fn state(&self, coin: &Coin, synced_height: u64) -> CoinState {
        let age = (synced_height + 1).saturating_sub(coin.height);
        // At a plan address whose note is gone: watched, not signable.
        if self.orphan_plan_locks.borrow().contains(&coin.output.lock) {
            return CoinState::Unusable;
        }
        if let Some(after) = self.claim_wait(&coin.output.lock) {
            if age < u64::from(after) {
                return CoinState::Waiting;
            }
            return match self.own_state(coin, age) {
                CoinState::Spendable => CoinState::Claimable,
                other => other,
            };
        }
        self.own_state(coin, age)
    }

    /// Asks the source when each unspent Unbonding coin may be spent under
    /// finality's rule, and keeps the answers (a coin's state is worked out
    /// offline).
    fn refresh_withdrawable(&self, source: &dyn ChainSource) -> Result<(), WalletError> {
        use crate::source::Withdrawable;
        let coins: Vec<OutPoint> = self
            .unspent_coins()?
            .into_iter()
            .filter(|c| c.output.kind == OutputKind::Unbonding)
            .map(|c| c.outpoint)
            .collect();
        self.db.execute("DELETE FROM withdrawable", [])?;
        for outpoint in coins {
            let epoch: Option<i64> = match source.withdrawable(&outpoint)? {
                Withdrawable::Free => Some(0),
                Withdrawable::At(e) => Some(i64::try_from(e).unwrap_or(i64::MAX)),
                Withdrawable::Pending => Some(-1),
                Withdrawable::Gone => Some(GONE),
                Withdrawable::Unknown => None,
            };
            if let Some(epoch) = epoch {
                self.db.execute(
                    "INSERT INTO withdrawable (txid, vout, epoch) VALUES (?1, ?2, ?3)",
                    params![outpoint.txid.0.to_vec(), outpoint.vout, epoch],
                )?;
            }
        }
        Ok(())
    }

    /// The first block at which an Unbonding coin may be spent: the height
    /// rule and finality's (`finality.md` §2, D2). Where finality's epoch
    /// isn't known, the earliest its rule could allow, never earlier: while
    /// it waits in the exit queue, an exit at the next epoch; where the
    /// source can't tell, its unstake fixed after `bootstrap_depth` and an
    /// exit at the epoch after; then `withdrawal_delay` epochs.
    fn unbonding_from(&self, coin: &Coin) -> u64 {
        let by_height = coin.height.saturating_add(self.params.unbonding_delay);
        let l = self.params.ffg.checkpoint_interval;
        let epoch: Option<i64> = self
            .db
            .query_row(
                "SELECT epoch FROM withdrawable WHERE txid = ?1 AND vout = ?2",
                params![coin.outpoint.txid.0.to_vec(), coin.outpoint.vout],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let after =
            |height: u64| (height / l + 2 + self.params.ffg.withdrawal_delay).saturating_mul(l);
        let by_finality = match epoch {
            Some(e) if e < 0 => after(self.synced_height().unwrap_or(coin.height)),
            Some(e) => (e as u64).saturating_mul(l),
            None => after(coin.height.saturating_add(self.params.ffg.bootstrap_depth)),
        };
        by_height.max(by_finality)
    }

    /// Whether evidence in a block burned `key` (§8).
    fn key_burned(&self, key: &[u8; 48]) -> bool {
        self.db
            .query_row(
                "SELECT 1 FROM burned_keys WHERE key = ?1",
                params![key.to_vec()],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Whether an Unbonding coin was burned (§8): the source no longer has
    /// it, and the stakes its unstake spent carry a burned key.
    fn unbonding_burned(&self, coin: &Coin) -> bool {
        let gone = self
            .db
            .query_row(
                "SELECT 1 FROM withdrawable WHERE txid = ?1 AND vout = ?2 AND epoch = ?3",
                params![coin.outpoint.txid.0.to_vec(), coin.outpoint.vout, GONE],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some();
        if !gone {
            return false;
        }
        let Ok(mut statement) = self
            .db
            .prepare("SELECT output FROM coins WHERE spent_txid = ?1 AND kind = 1")
        else {
            return false;
        };
        let outputs: Vec<Vec<u8>> =
            match statement.query_map(params![coin.outpoint.txid.0.to_vec()], |row| row.get(0)) {
                Ok(rows) => rows.flatten().collect(),
                Err(_) => return false,
            };
        outputs
            .iter()
            .filter_map(|bytes| TxOut::from_bytes(bytes).ok())
            .any(|output| match output.kind {
                OutputKind::Stake { ffg_key, .. } => self.key_burned(&ffg_key),
                _ => false,
            })
    }

    /// [`Self::state`] for a coin that is no inheritance.
    fn own_state(&self, coin: &Coin, age: u64) -> CoinState {
        match coin.output.kind {
            OutputKind::Stake { ffg_key, .. } if self.key_burned(&ffg_key) => CoinState::Burned,
            OutputKind::Stake { .. } => CoinState::Staked,
            OutputKind::Unbonding if self.unbonding_burned(coin) => CoinState::Burned,
            OutputKind::Unbonding
                if coin.height.saturating_add(age) < self.unbonding_from(coin) =>
            {
                CoinState::Unlocking
            }
            OutputKind::Pay if coin.coinbase && age < self.params.coinbase_maturity => {
                CoinState::Maturing
            }
            OutputKind::Pay | OutputKind::Unbonding => CoinState::Spendable,
            // Never recorded (the scan skips them); never spent if one were.
            OutputKind::Data(_) | OutputKind::Extension(_) => CoinState::Unusable,
        }
    }

    pub fn balance(&self) -> Result<Balance, WalletError> {
        let synced = self.synced_height()?;
        let mut balance = Balance::default();
        for coin in self.unspent_coins()? {
            let state_now = self.state(&coin, synced);
            let bucket = match state_now {
                CoinState::Spendable => &mut balance.spendable,
                CoinState::Maturing => &mut balance.immature,
                CoinState::Staked => &mut balance.staked,
                CoinState::Unlocking => &mut balance.unlocking,
                // No part of any total.
                CoinState::Unusable => continue,
                CoinState::Waiting => &mut balance.waiting,
                CoinState::Claimable => &mut balance.claimable,
                CoinState::Burned => &mut balance.burned,
            };
            // An inheritance's stakes and unlocking coins aren't this
            // wallet's yet either.
            let bucket = if self.claim_wait(&coin.output.lock).is_some()
                && !matches!(state_now, CoinState::Claimable | CoinState::Burned)
            {
                &mut balance.waiting
            } else {
                bucket
            };
            *bucket = bucket.checked_add(coin.output.amount).unwrap_or(*bucket);
        }
        let pending_change: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(change), 0) FROM history WHERE height IS NULL",
            [],
            |row| row.get(0),
        )?;
        balance.pending_change = amount_from(pending_change);
        let incoming: i64 =
            self.db
                .query_row("SELECT COALESCE(SUM(amount), 0) FROM incoming", [], |row| {
                    row.get(0)
                })?;
        balance.incoming = amount_from(incoming);
        balance.total = Amount::checked_sum([
            balance.spendable,
            balance.immature,
            balance.staked,
            balance.unlocking,
            balance.pending_change,
        ])
        .unwrap_or(balance.spendable);
        Ok(balance)
    }

    /// Picks spendable coins to cover `amount` plus the fee, for a
    /// transaction whose outputs (other than change) take `output_bytes`.
    /// Returns the coins, the fee, and the change (zero if too small to be
    /// worth an output, in which case it has been added to the fee).
    fn plan_spend(
        &self,
        amount: Amount,
        output_bytes: u64,
        options: &SendOptions,
    ) -> Result<(Vec<Coin>, Amount, Amount), WalletError> {
        let rate = options.fee_rate()?;
        let synced = self.synced_height()?;
        let unspent: Vec<(Coin, CoinState)> = self
            .unspent_coins()?
            .into_iter()
            .map(|c| {
                let state = self.state(&c, synced);
                (c, state)
            })
            .collect();
        // Coins of dropped transactions that must be spent again (ADR 0031).
        let required = pick_respend(
            &self.must_respend()?,
            &unspent
                .iter()
                .map(|(c, state)| (c.outpoint, c.output.amount, *state))
                .collect::<Vec<_>>(),
        )?;
        let spendable: Vec<Coin> = unspent
            .into_iter()
            .filter(|(_, state)| *state == CoinState::Spendable)
            .map(|(c, _)| c)
            .collect();
        let policy = self.policy_locks()?;
        if !options.coins.is_empty() {
            return Self::plan_chosen(
                amount,
                output_bytes,
                rate,
                &options.coins,
                spendable,
                &required,
                &policy,
            );
        }
        let available =
            Amount::checked_sum(spendable.iter().map(|c| c.output.amount)).unwrap_or(Amount::ZERO);
        let all_inputs = Inputs::of(&spendable, &policy);

        // Every coin that must be spent again goes in first; then the
        // largest coins: fewest inputs, so the smallest fee. At most
        // MAX_CHOSEN_COINS in all, so the transaction stays inside the
        // network's size and input limits.
        let (mut chosen, rest): (Vec<Coin>, Vec<Coin>) = spendable
            .into_iter()
            .partition(|c| required.contains(&c.outpoint));
        // Over 500 dropped payments still unsettled: no transaction can
        // hold their coins (practically unreachable, but never oversize).
        if chosen.len() > MAX_CHOSEN_COINS {
            return Err(WalletError::TooManyCoins);
        }
        let mut total = Amount::checked_sum(chosen.iter().map(|c| c.output.amount))
            .ok_or_else(|| WalletError::Corrupt("coin amounts overflow".into()))?;
        if !chosen.is_empty() {
            if let Some((fee, change)) = settle(
                total,
                amount,
                Inputs::of(&chosen, &policy),
                output_bytes,
                rate,
            ) {
                return Ok((chosen, fee, change));
            }
        }
        for coin in rest {
            if chosen.len() >= MAX_CHOSEN_COINS {
                break;
            }
            total = total.checked_add(coin.output.amount).unwrap_or(total);
            chosen.push(coin);
            if let Some((fee, change)) = settle(
                total,
                amount,
                Inputs::of(&chosen, &policy),
                output_bytes,
                rate,
            ) {
                return Ok((chosen, fee, change));
            }
        }
        let all = if all_inputs.count() == 0 {
            Inputs::direct(1)
        } else {
            all_inputs
        };
        let fee = fee_for(all, output_bytes + PAY_OUTPUT_SIZE, rate);
        let needed = amount.checked_add(fee).unwrap_or(amount);
        if chosen.len() >= MAX_CHOSEN_COINS && available >= needed {
            // Enough money, in too many pieces: say how much fits now.
            let fee = fee_for(
                Inputs::of(&chosen, &policy),
                output_bytes + PAY_OUTPUT_SIZE,
                rate,
            );
            return Err(WalletError::TooManySmallCoins {
                can_send: total.checked_sub(fee).unwrap_or(Amount::ZERO),
            });
        }
        Err(WalletError::InsufficientFunds { available, needed })
    }

    /// How many spendable coins are worth combining, and whether combining
    /// would help: true once there are more than one transaction holds.
    /// Dust (see [`worth_combining`]) is left out, so coins someone sends
    /// just to crowd the wallet never keep the offer showing.
    pub fn coin_spread(&self) -> Result<(usize, bool), WalletError> {
        let synced = self.synced_height()?;
        let count = self
            .unspent_coins()?
            .iter()
            .filter(|c| {
                self.state(c, synced) == CoinState::Spendable
                    && worth_combining(c.output.amount, FEE_PER_BYTE)
            })
            .count();
        Ok((count, count > MAX_CHOSEN_COINS))
    }

    /// Builds and signs (without sending) a transaction that combines up
    /// to [`MAX_CHOSEN_COINS`] of the smallest spendable coins into one,
    /// paid to a fresh change address of this wallet. The money stays in
    /// the wallet; only the fee leaves it, so only the fee counts against
    /// the sending limit, and no 24-hour wait applies (the address is our
    /// own). Sending stays refused while the safety record says so.
    pub fn prepare_combine(&self) -> Result<PreparedSend, WalletError> {
        let rate = SendOptions::default().fee_rate()?;
        let synced = self.synced_height()?;
        let unspent: Vec<(Coin, CoinState)> = self
            .unspent_coins()?
            .into_iter()
            .map(|c| {
                let state = self.state(&c, synced);
                (c, state)
            })
            .collect();
        // Coins of dropped transactions go in too (ADR 0031): combining is
        // spending, and must never let a dropped payment confirm alongside.
        let required = pick_respend(
            &self.must_respend()?,
            &unspent
                .iter()
                .map(|(c, state)| (c.outpoint, c.output.amount, *state))
                .collect::<Vec<_>>(),
        )?;
        let mut spendable: Vec<Coin> = unspent
            .into_iter()
            .filter(|(_, state)| *state == CoinState::Spendable)
            .map(|(c, _)| c)
            .collect();
        // Smallest first: those are the ones that crowd a payment.
        spendable.sort_by(|a, b| {
            a.output
                .amount
                .cmp(&b.output.amount)
                .then(a.outpoint.cmp(&b.outpoint))
        });
        let (mut coins, rest): (Vec<Coin>, Vec<Coin>) = spendable
            .into_iter()
            .partition(|c| required.contains(&c.outpoint));
        if coins.len() > MAX_CHOSEN_COINS {
            return Err(WalletError::TooManyCoins);
        }
        let room = MAX_CHOSEN_COINS - coins.len();
        // Dust costs more to spend than it holds: never picked here.
        coins.extend(
            rest.into_iter()
                .filter(|c| worth_combining(c.output.amount, rate))
                .take(room),
        );
        if coins.len() < 2 {
            return Err(WalletError::NothingToCombine);
        }
        let total = Amount::checked_sum(coins.iter().map(|c| c.output.amount))
            .ok_or_else(|| WalletError::Corrupt("coin amounts overflow".into()))?;
        let fee = fee_for(
            Inputs::of(&coins, &self.policy_locks()?),
            PAY_OUTPUT_SIZE,
            rate,
        );
        let amount = total
            .checked_sub(fee)
            .filter(|a| a.units() >= DUST)
            .ok_or(WalletError::NothingToCombine)?;
        let own = self.change_lock()?;
        let mut safety = self.load_safety()?;
        let floor = self.history_floor(&safety)?;
        // Only the fee leaves the wallet.
        let spend_id = safety.sign_off(fee, &own.0, true, now(), floor)?;
        self.save_safety(&safety)?;
        self.sign_payment(own, amount, coins, fee, Amount::ZERO, spend_id, None)
            .inspect_err(|_| {
                let _ = self.give_back(spend_id, None);
            })
    }

    /// Coin control: spends exactly the coins asked for, each of which must
    /// be one of `spendable` (this wallet's, unspent, not already used by a
    /// waiting payment, not staked, unlocking or maturing). A coin from
    /// anywhere else is refused, never looked up.
    fn plan_chosen(
        amount: Amount,
        output_bytes: u64,
        rate: u64,
        wanted: &[OutPoint],
        spendable: Vec<Coin>,
        required: &[OutPoint],
        policy: &[LockHash],
    ) -> Result<(Vec<Coin>, Amount, Amount), WalletError> {
        if wanted.len() > MAX_CHOSEN_COINS {
            return Err(WalletError::TooManyCoins);
        }
        let mut seen = std::collections::BTreeSet::new();
        if !wanted.iter().all(|outpoint| seen.insert(*outpoint)) {
            return Err(WalletError::CoinChosenTwice);
        }
        let mut by_outpoint: std::collections::BTreeMap<OutPoint, Coin> =
            spendable.into_iter().map(|c| (c.outpoint, c)).collect();
        let mut chosen = wanted
            .iter()
            .map(|outpoint| {
                by_outpoint
                    .remove(outpoint)
                    .ok_or(WalletError::CoinNotAvailable)
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Coins of dropped transactions are added even to a hand-picked
        // set: paying twice is worse than one more input (ADR 0031). The
        // review says so.
        chosen.extend(
            required
                .iter()
                .filter_map(|outpoint| by_outpoint.remove(outpoint)),
        );
        // The cap is on what the user chose; the few coins added here stay
        // well inside the size limit.
        if chosen.len() > MAX_CHOSEN_COINS + required.len() {
            return Err(WalletError::TooManyCoins);
        }
        let total = Amount::checked_sum(chosen.iter().map(|c| c.output.amount))
            .ok_or_else(|| WalletError::Corrupt("coin amounts overflow".into()))?;
        let inputs = Inputs::of(&chosen, policy);
        match settle(total, amount, inputs, output_bytes, rate) {
            Some((fee, change)) => Ok((chosen, fee, change)),
            None => {
                let fee = fee_for(inputs, output_bytes + PAY_OUTPUT_SIZE, rate);
                Err(WalletError::InsufficientFunds {
                    available: total,
                    needed: amount.checked_add(fee).unwrap_or(amount),
                })
            }
        }
    }

    /// For each dropped transaction not yet settled (ADR 0031), its coins,
    /// largest first. It is unsettled while none of its coins is spent,
    /// either in a block or by a transaction still waiting (which already
    /// conflicts with it). Spending any one of them makes the dropped
    /// transaction invalid for good.
    fn must_respend(&self) -> Result<Vec<Vec<OutPoint>>, WalletError> {
        let mut statement = self.db.prepare(
            "SELECT d.dropped_txid, d.txid, d.vout FROM dropped d
             JOIN coins c ON c.txid = d.txid AND c.vout = d.vout
             WHERE c.spent_txid IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM dropped d2
                   JOIN coins c2 ON c2.txid = d2.txid AND c2.vout = d2.vout
                   WHERE d2.dropped_txid = d.dropped_txid
                     AND c2.spent_txid IS NOT NULL)
             ORDER BY d.dropped_txid, c.amount DESC, d.txid, d.vout",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Vec<u8>>(1)?,
                row.get::<_, u32>(2)?,
            ))
        })?;
        let mut groups: Vec<Vec<OutPoint>> = Vec::new();
        let mut last: Option<Vec<u8>> = None;
        for row in rows {
            let (dropped, txid, vout) = row?;
            let outpoint = OutPoint {
                txid: hash_from(txid)?,
                vout,
            };
            match groups.last_mut() {
                Some(group) if last.as_ref() == Some(&dropped) => group.push(outpoint),
                _ => groups.push(vec![outpoint]),
            }
            last = Some(dropped);
        }
        Ok(groups)
    }

    // ---- Inheritance plans (ADR 0051) ----

    /// Every plan this wallet has made, from its sealed notes, by plan
    /// number. Cached; dropped whenever a note is added, confirmed, undone
    /// or forgotten.
    fn plans(&self) -> Result<Vec<PlanInfo>, WalletError> {
        if let Some(plans) = self.plans_cache.borrow().as_ref() {
            return Ok(plans.clone());
        }
        let key = self.root.plan_note_key();
        // Confirmed notes first, oldest first: if two notes ever give one
        // plan number different details (one seed on two devices), the one
        // that reached the chain first is the plan.
        let rows: Vec<(Vec<u8>, Option<u64>)> = self
            .db
            .prepare(
                "SELECT note, height FROM plan_notes
                 ORDER BY height IS NULL, height, note",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        // If the safety record can't be read, every plan counts as ended
        // (fail safe: no money goes to a plan), and nothing is cached.
        let (ended_here, trusted) = match self.load_safety() {
            Ok(safety) => (safety.ended_plans, true),
            Err(_) => (
                rows.iter()
                    .filter_map(|(n, _)| PlanNote::open(&key, n))
                    .map(|n| n.plan)
                    .collect(),
                false,
            ),
        };
        let mut plans: std::collections::BTreeMap<u32, PlanInfo> =
            std::collections::BTreeMap::new();
        for (bytes, height) in rows {
            let Some(note) = PlanNote::open(&key, &bytes) else {
                continue;
            };
            let info = plans.entry(note.plan).or_insert(PlanInfo {
                note: PlanNote {
                    active: true,
                    ..note
                },
                started: false,
                ending: false,
                ended: ended_here.contains(&note.plan),
            });
            let same = PlanNote {
                active: true,
                ..note
            } == info.note;
            if !same {
                continue;
            }
            match (note.active, height.is_some()) {
                (true, true) => info.started = true,
                (true, false) => {}
                (false, confirmed) => {
                    info.ending = true;
                    info.ended |= confirmed;
                }
            }
        }
        let plans: Vec<PlanInfo> = plans.into_values().collect();
        if trusted {
            *self.plans_cache.borrow_mut() = Some(plans.clone());
        }
        Ok(plans)
    }

    fn forget_plans_cache(&self) {
        *self.plans_cache.borrow_mut() = None;
    }

    /// Every lock whose coins spend through a policy: this wallet's plans
    /// and the inheritances it is heir to.
    fn policy_locks(&self) -> Result<Vec<LockHash>, WalletError> {
        let mut locks = self
            .plans()?
            .iter()
            .map(|p| plan_lock(&self.root, &p.note))
            .collect::<Result<Vec<_>, _>>()?;
        locks.extend(self.claims.borrow().iter().map(|(_, lock)| *lock));
        Ok(locks)
    }

    /// The plan this wallet's money goes to: the newest one whose start is
    /// in a block and that isn't being ended. A plan whose start hasn't
    /// confirmed yet takes nothing (its start may still be dropped, and a
    /// restore would never know of it).
    fn active_plan(&self) -> Result<Option<PlanNote>, WalletError> {
        Ok(self
            .plans()?
            .into_iter()
            .rev()
            .find(|p| p.started && !p.ending && !p.ended)
            .map(|p| p.note))
    }

    /// Reads the claim codes from the safety record.
    fn load_claims(&self) -> Result<(), WalletError> {
        let safety = self.load_safety()?;
        let mut claims = Vec::new();
        for code in &safety.claims {
            // Every stored code was checked when it was added.
            if let Ok(claim) = ClaimCode::decode(self.params, code) {
                claims.push((claim, claim_policy(&self.root, &claim)?.lock_hash()));
            }
        }
        *self.claims.borrow_mut() = claims;
        Ok(())
    }

    /// The heir's wait on `lock`, if it is an inheritance this wallet is
    /// heir to.
    fn claim_wait(&self, lock: &LockHash) -> Option<u32> {
        self.claims
            .borrow()
            .iter()
            .find(|(_, l)| l == lock)
            .map(|(claim, _)| claim.after)
    }

    /// Puts every plan's and claim's lock among the addresses the scan
    /// watches. A claim row no longer in the safety record (the record was
    /// reset) goes, with its unspent coins, and the wallet remembers to ask
    /// for the claim codes again.
    fn ensure_plan_rows(&mut self) -> Result<(), WalletError> {
        // Each plan number's row is its plan's lock, as the notes say: a
        // row a dropped note left behind (the same number, retried with
        // another heir) is replaced, and one with no plan goes.
        let plans = self.plans()?;
        let numbers: Vec<u32> = self
            .db
            .prepare("SELECT idx FROM addresses WHERE chain = ?1")?
            .query_map(params![KeyChain::Plan.number()], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        // A row with no plan behind it goes, unless it was ever paid or
        // handed out: a start undone by a reorganisation and then dropped
        // may still receive payments, which stay watched (shown, though
        // the wallet can't sign for them without the plan's note).
        let mut orphans = Vec::new();
        for number in numbers {
            if !plans.iter().any(|p| p.note.plan == number) {
                let (lock, used): (Vec<u8>, bool) = self.db.query_row(
                    "SELECT lock, used FROM addresses WHERE chain = ?1 AND idx = ?2",
                    params![KeyChain::Plan.number(), number],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if used {
                    orphans.push(lock_from(lock)?);
                } else {
                    self.db.execute(
                        "DELETE FROM addresses WHERE chain = ?1 AND idx = ?2",
                        params![KeyChain::Plan.number(), number],
                    )?;
                }
            }
        }
        *self.orphan_plan_locks.borrow_mut() = orphans;
        for plan in plans {
            self.db.execute(
                "INSERT OR REPLACE INTO addresses (chain, idx, lock, used)
                 VALUES (?1, ?2, ?3, COALESCE(
                     (SELECT used FROM addresses WHERE lock = ?3), 0))",
                params![
                    KeyChain::Plan.number(),
                    plan.note.plan,
                    plan_lock(&self.root, &plan.note)?.0.to_vec()
                ],
            )?;
        }
        let claims = self.claims.borrow().clone();
        let stale: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT lock FROM addresses WHERE chain = ?1")?
            .query_map(params![CLAIM_ROWS], |row| row.get(0))?
            .collect::<Result<Vec<Vec<u8>>, _>>()?
            .into_iter()
            .filter(|lock| {
                !claims
                    .iter()
                    .any(|(_, l)| l.0.as_slice() == lock.as_slice())
            })
            .collect();
        if !stale.is_empty() {
            self.set_meta("claims_lost", &[1])?;
        }
        for lock in stale {
            self.db.execute(
                "DELETE FROM coins WHERE lock = ?1 AND spent_txid IS NULL",
                params![lock],
            )?;
            self.db
                .execute("DELETE FROM addresses WHERE lock = ?1", params![lock])?;
        }
        for (i, (_, lock)) in claims.iter().enumerate() {
            self.db.execute(
                "INSERT OR REPLACE INTO addresses (chain, idx, lock, used)
                 VALUES (?1, ?2, ?3, COALESCE(
                     (SELECT used FROM addresses WHERE lock = ?3), 0))",
                params![CLAIM_ROWS, i as u32, lock.0.to_vec()],
            )?;
        }
        // A coin at no address of this wallet's (left by a claim scan that
        // didn't finish) is not this wallet's.
        self.db.execute(
            "DELETE FROM coins WHERE spent_txid IS NULL
             AND lock NOT IN (SELECT lock FROM addresses)",
            [],
        )?;
        Ok(())
    }

    /// True when inheritances this wallet was heir to were forgotten (its
    /// safety record was reset): the user should add their claim codes
    /// again, from the letters.
    pub fn claims_lost(&self) -> Result<bool, WalletError> {
        Ok(self.meta("claims_lost")?.is_some())
    }

    /// Keeps the plan notes `tx` carries (one this wallet just sent), as
    /// waiting for a block.
    fn record_notes(&mut self, tx: &Tx) -> Result<(), WalletError> {
        let key = self.root.plan_note_key();
        let txid = tx.txid().0.to_vec();
        for output in &tx.outputs {
            if let OutputKind::Data(data) = &output.kind {
                if PlanNote::open(&key, data.as_slice()).is_some() {
                    self.db.execute(
                        "INSERT OR IGNORE INTO plan_notes (note, txid, height)
                         VALUES (?1, ?2, NULL)",
                        params![data.as_slice(), txid],
                    )?;
                }
            }
        }
        self.forget_plans_cache();
        self.ensure_plan_rows()
    }

    /// Notes the end of plans whose end note just confirmed, in the safety
    /// record too, so deleting the note from the database can't bring an
    /// ended plan back.
    fn remember_ended_plans(&mut self) -> Result<(), WalletError> {
        let ended: Vec<u32> = self
            .plans()?
            .iter()
            .filter(|p| p.ended)
            .map(|p| p.note.plan)
            .collect();
        let mut safety = self.load_safety()?;
        let before = safety.ended_plans.len();
        for plan in ended {
            if !safety.ended_plans.contains(&plan) {
                safety.ended_plans.push(plan);
            }
        }
        if safety.ended_plans.len() != before {
            self.save_safety(&safety)?;
            self.forget_plans_cache();
        }
        Ok(())
    }

    /// A code to give someone who wants to name this wallet as their heir:
    /// a public key of this wallet's own, at a random place on the heir
    /// chain, so no counter is needed and two owners never share a key.
    pub fn heir_code(&self) -> Result<String, WalletError> {
        let mut bytes = [0u8; 4];
        getrandom::getrandom(&mut bytes).map_err(|_| KeyError::Rng)?;
        // Below 2^31: an ordinary (non-hardened) BIP-32 index.
        let index = u32::from_le_bytes(bytes) & 0x7fff_ffff;
        let key = self.root.derive(KeyChain::Heir, index)?.public_key();
        Ok(HeirCode { key, index }.encode(self.params)?)
    }

    /// Moves coins that `pick` accepts (given their state), and every coin
    /// a dropped payment left to spend again (ADR 0031), to `to`, with
    /// `note` sealed in a data output. The money stays in the wallet: only
    /// the fee counts against the sending limit, and no wait applies. At
    /// most [`MAX_CHOSEN_COINS`] coins move at once; what is left shows in
    /// the status and moves with the next one.
    fn prepare_move(
        &self,
        pick: impl Fn(&Coin, CoinState) -> bool,
        to: LockHash,
        note: Option<PlanNote>,
    ) -> Result<PreparedSend, WalletError> {
        let rate = FEE_PER_BYTE;
        let synced = self.synced_height()?;
        let unspent: Vec<(Coin, CoinState)> = self
            .unspent_coins()?
            .into_iter()
            .map(|c| {
                let state = self.state(&c, synced);
                (c, state)
            })
            .collect();
        let required = pick_respend(
            &self.must_respend()?,
            &unspent
                .iter()
                .map(|(c, state)| (c.outpoint, c.output.amount, *state))
                .collect::<Vec<_>>(),
        )?;
        if required.len() > MAX_CHOSEN_COINS {
            return Err(WalletError::TooManyCoins);
        }
        type Rated = Vec<(Coin, CoinState)>;
        let (mut coins, rest): (Rated, Rated) = unspent
            .into_iter()
            .partition(|(c, _)| required.contains(&c.outpoint));
        coins.extend(rest.into_iter().filter(|(c, state)| pick(c, *state)));
        let mut coins: Vec<Coin> = coins.into_iter().map(|(c, _)| c).collect();
        coins.truncate(MAX_CHOSEN_COINS);
        if coins.is_empty() {
            return Err(WalletError::Inheritance(
                "there is no spendable money to move yet".into(),
            ));
        }
        let mut extra = Vec::new();
        let mut extra_bytes = 0;
        if let Some(note) = note {
            let sealed = note.seal(&self.root.plan_note_key())?;
            extra.push(
                TxOut::data(&sealed)
                    .ok_or_else(|| WalletError::Inheritance("plan note too long".into()))?,
            );
            extra_bytes = NOTE_OUTPUT_SIZE;
        }
        let total = Amount::checked_sum(coins.iter().map(|c| c.output.amount))
            .ok_or_else(|| WalletError::Corrupt("coin amounts overflow".into()))?;
        let fee = fee_for(
            Inputs::of(&coins, &self.policy_locks()?),
            PAY_OUTPUT_SIZE + extra_bytes,
            rate,
        );
        let amount = total
            .checked_sub(fee)
            .filter(|a| a.units() >= DUST)
            .ok_or_else(|| {
                WalletError::Inheritance("there is too little money to cover the fee".into())
            })?;
        let mut safety = self.load_safety()?;
        let floor = self.history_floor(&safety)?;
        let spend_id = safety.sign_off(fee, &to.0, true, now(), floor)?;
        self.save_safety(&safety)?;
        self.sign_payment_with(to, amount, coins, fee, Amount::ZERO, extra, spend_id, None)
            // To this wallet's own address: nobody new is being paid.
            .map(|prepared| PreparedSend {
                new_recipient: false,
                ..prepared
            })
            .inspect_err(|_| {
                let _ = self.give_back(spend_id, None);
            })
    }

    /// Starts an inheritance plan: `heir_code` is the heir's (from their
    /// own wallet), `after` the wait in blocks. Every spendable coin moves
    /// to the plan's address, with a sealed note of the plan. Once that is
    /// in a block, everything this wallet receives goes there. Send it with
    /// [`Self::send`].
    pub fn prepare_plan(&self, heir_code: &str, after: u32) -> Result<PreparedSend, WalletError> {
        if !self.backup_confirmed()? {
            return Err(WalletError::BackupNotConfirmed);
        }
        if self.plans()?.iter().any(|p| !p.ended) {
            return Err(WalletError::Inheritance(
                "a plan is already on, or still being set up or ended".into(),
            ));
        }
        if after < inheritance::min_wait(self.params) {
            return Err(WalletError::Inheritance(format!(
                "the wait must be at least {} blocks",
                inheritance::min_wait(self.params)
            )));
        }
        let heir = HeirCode::decode(self.params, heir_code)?;
        if self.root.derive(KeyChain::Heir, heir.index)?.public_key() == heir.key {
            return Err(WalletError::Inheritance(
                "that is this wallet's own heir code; ask your heir for theirs".into(),
            ));
        }
        let plan = self
            .plans()?
            .iter()
            .map(|p| p.note.plan)
            .chain(self.load_safety()?.ended_plans)
            .max()
            .map_or(Ok(0), |n| n.checked_add(1).ok_or(()))
            .map_err(|()| WalletError::Inheritance("no plan numbers left".into()))?;
        let note = PlanNote {
            plan,
            active: true,
            heir: heir.key,
            heir_index: heir.index,
            after,
            from_height: u32::try_from(self.synced_height()?).unwrap_or(u32::MAX),
        };
        let lock = plan_lock(&self.root, &note)?;
        self.prepare_move(|_, state| state == CoinState::Spendable, lock, Some(note))
    }

    /// "I'm still here": moves every spendable coin to the plan's address
    /// again, so the heir's wait starts over (and coins outside the plan
    /// join it). Stakes restart only when unstaked and staked again.
    pub fn prepare_plan_refresh(&self) -> Result<PreparedSend, WalletError> {
        let note = self
            .active_plan()?
            .ok_or_else(|| WalletError::Inheritance("no plan is on".into()))?;
        self.prepare_move(
            |_, state| state == CoinState::Spendable,
            plan_lock(&self.root, &note)?,
            None,
        )
    }

    /// Ends the plan: every spendable coin moves to an ordinary address,
    /// with a note saying the plan ended; money stops going to the plan at
    /// once. A plan holding stakes can't end until they are unstaked: their
    /// rewards would keep arriving at an address the heir can claim from.
    /// Anything left at an ended plan's address shows in
    /// [`Self::plan_leftovers`].
    pub fn prepare_end_plan(&self) -> Result<PreparedSend, WalletError> {
        let note = self
            .active_plan()?
            .ok_or_else(|| WalletError::Inheritance("no plan is on".into()))?;
        let lock = plan_lock(&self.root, &note)?;
        // A stake still waiting for a block isn't among the coins yet.
        let pending: u32 = self.db.query_row(
            "SELECT COUNT(*) FROM history WHERE height IS NULL",
            [],
            |row| row.get(0),
        )?;
        if pending > 0 {
            return Err(WalletError::Inheritance(
                "wait until your pending transactions are in a block".into(),
            ));
        }
        if self
            .unspent_coins()?
            .iter()
            .any(|c| c.output.lock == lock && c.output.is_stake())
        {
            return Err(WalletError::Inheritance(
                "unstake the plan's stakes first: their rewards would keep going to the plan"
                    .into(),
            ));
        }
        let ended = PlanNote {
            active: false,
            ..note
        };
        self.prepare_move(
            |_, state| state == CoinState::Spendable,
            self.first_unused(KeyChain::Change)?,
            Some(ended),
        )
    }

    /// Coins still at the address of a plan that has ended (or is being
    /// ended): ones that were unlocking or maturing, or more than one move
    /// could hold. The heir could still claim them after the wait.
    pub fn plan_leftovers(&self) -> Result<Amount, WalletError> {
        let locks = self.ended_plan_locks()?;
        let synced = self.synced_height()?;
        Ok(Amount::checked_sum(
            self.unspent_coins()?
                .iter()
                .filter(|c| locks.contains(&c.output.lock))
                .filter(|c| self.state(c, synced) != CoinState::Unusable)
                .map(|c| c.output.amount),
        )
        .unwrap_or(Amount::ZERO))
    }

    /// Moves what [`Self::plan_leftovers`] counts, as far as it can be
    /// spent now, to an ordinary address.
    pub fn prepare_move_leftovers(&self) -> Result<PreparedSend, WalletError> {
        let locks = self.ended_plan_locks()?;
        if locks.is_empty() {
            return Err(WalletError::Inheritance("no plan has ended".into()));
        }
        self.prepare_move(
            |c, state| state == CoinState::Spendable && locks.contains(&c.output.lock),
            self.change_lock()?,
            None,
        )
    }

    fn ended_plan_locks(&self) -> Result<Vec<LockHash>, WalletError> {
        self.plans()?
            .iter()
            .filter(|p| p.ending || p.ended)
            .map(|p| plan_lock(&self.root, &p.note))
            .collect()
    }

    /// The plan that is on (or whose start is waiting for a block), and
    /// what it covers.
    pub fn plan_status(&self) -> Result<Option<PlanStatus>, WalletError> {
        let Some(plan) = self
            .plans()?
            .into_iter()
            .rev()
            .find(|p| !p.ending && !p.ended)
        else {
            return Ok(None);
        };
        let note = plan.note;
        let lock = plan_lock(&self.root, &note)?;
        let synced = self.synced_height()?;
        let mut status = PlanStatus {
            plan: note.plan,
            confirmed: plan.started,
            address: address::encode(self.params.hrp, &lock.0)?,
            heir: note.heir,
            after: note.after,
            covered: Amount::ZERO,
            staked: Amount::ZERO,
            uncovered: Amount::ZERO,
            uncovered_later: Amount::ZERO,
            staked_outside: Amount::ZERO,
            claimable_from: None,
            stakes_claimable_from: None,
            remind_from: None,
            refresh_due: false,
            claim_code: ClaimCode {
                owner: self.root.derive(KeyChain::Plan, note.plan)?.public_key(),
                heir_index: note.heir_index,
                after: note.after,
                from_height: note.from_height,
            }
            .encode(self.params)?,
        };
        let add = |sum: &mut Amount, amount: Amount| {
            *sum = sum.checked_add(amount).unwrap_or(*sum);
        };
        let earliest = |at: &mut Option<u64>, height: u64| {
            let from = height.saturating_add(u64::from(note.after));
            *at = Some(at.map_or(from, |f| f.min(from)));
        };
        // Coins at an ended plan's address are its leftovers
        // (`plan_leftovers`), said apart rather than counted twice.
        let ended = self.ended_plan_locks()?;
        for coin in self.unspent_coins()? {
            let state = self.state(&coin, synced);
            if matches!(
                state,
                CoinState::Unusable | CoinState::Waiting | CoinState::Claimable
            ) || ended.contains(&coin.output.lock)
            {
                continue;
            }
            if coin.output.lock != lock {
                let sum = match state {
                    CoinState::Spendable => &mut status.uncovered,
                    CoinState::Staked => &mut status.staked_outside,
                    _ => &mut status.uncovered_later,
                };
                add(sum, coin.output.amount);
            } else if coin.output.is_stake() {
                // "I'm still here" can't restart a stake's wait, so stakes
                // are reported apart and never keep the reminder on.
                add(&mut status.staked, coin.output.amount);
                earliest(&mut status.stakes_claimable_from, coin.height);
            } else {
                add(&mut status.covered, coin.output.amount);
                earliest(&mut status.claimable_from, coin.height);
            }
        }
        if let Some(from) = status.claimable_from {
            let window = u64::from(inheritance::reminder_window(self.params, note.after));
            let remind = from.saturating_sub(window);
            status.remind_from = Some(remind);
            // Coins a pending refresh spends are already left out above,
            // so it isn't asked for again; coins it couldn't move (over
            // the 500-coin limit) keep the reminder on, as they should.
            status.refresh_due = synced + 1 >= remind;
        }
        Ok(Some(status))
    }

    /// Adds an inheritance this wallet is heir to, from the claim code in
    /// the owner's letter, and looks for its coins from where the plan
    /// began. Only the plan's own address is looked for, so nothing else
    /// the wallet knows is touched; the blocks are checked against their
    /// headers and filter commitments, as a sync checks them.
    pub fn add_claim(&mut self, code: &str, source: &dyn ChainSource) -> Result<(), WalletError> {
        let mut search = self.start_claim(code)?;
        search.search(source)?;
        self.finish_claim(search, source)
    }

    /// The first of [`Self::add_claim`]'s three steps, for an app that
    /// must not hold the wallet while the chain is read: checks the code
    /// and says where to look. [`ClaimSearch::search`] then reads the
    /// chain without the wallet, and [`Self::finish_claim`] keeps what it
    /// found.
    pub fn start_claim(&self, code: &str) -> Result<ClaimSearch, WalletError> {
        let claim = ClaimCode::decode(self.params, code)?;
        let lock = self.new_claim_lock(&claim)?;
        let (until, _, _) = self.scan_tip()?;
        Ok(ClaimSearch {
            claim,
            lock,
            // A little before the plan's start, in case a reorganisation
            // moved its first block lower.
            height: u64::from(claim.from_height).saturating_sub(REORG_MEMORY),
            prev: None,
            until,
            judged: None,
            found: BTreeSet::new(),
            watch: vec![lock.0.to_vec()],
            txs: Vec::new(),
        })
    }

    /// The lock of an inheritance about to be added, if it may be.
    fn new_claim_lock(&self, claim: &ClaimCode) -> Result<LockHash, WalletError> {
        let lock = claim_policy(&self.root, claim)?.lock_hash();
        if self.claims.borrow().iter().any(|(_, l)| *l == lock) {
            return Err(WalletError::Inheritance(
                "that inheritance is already added".into(),
            ));
        }
        if self
            .plans()?
            .iter()
            .any(|p| plan_lock(&self.root, &p.note).is_ok_and(|own| own == lock))
        {
            return Err(WalletError::Inheritance(
                "that is this wallet's own plan".into(),
            ));
        }
        Ok(lock)
    }

    /// Reads the blocks the wallet scanned since `search` began, then keeps
    /// what it found, only if the blocks read are the chain this wallet
    /// has scanned: a failed search leaves nothing behind, and the code can
    /// be added again.
    pub fn finish_claim(
        &mut self,
        mut search: ClaimSearch,
        source: &dyn ChainSource,
    ) -> Result<(), WalletError> {
        // Checked again: the wallet was free while the chain was read, and
        // may have added it meanwhile, or be another wallet.
        if self.new_claim_lock(&search.claim)? != search.lock {
            return Err(WalletError::Inheritance(
                "the wallet changed while looking; add the code again".into(),
            ));
        }
        let (tip, tip_hash, _) = self.scan_tip()?;
        if search.prev.is_some() && search.height > tip {
            return Err(WalletError::SourceMismatch(
                "the network's chain changed; sync and try again",
            ));
        }
        // The search's last matching block was judged by the block on top
        // of it then; that block may since have been replaced.
        let judged = search
            .judged
            .filter(|(height, _, _)| *height == search.height);
        search.read_to(tip, tip, source)?;
        // The blocks read must be the chain this wallet has scanned.
        if search.prev.is_some_and(|(hash, _)| hash != tip_hash) {
            return Err(WalletError::SourceMismatch(
                "the network's chain changed; sync and try again",
            ));
        }
        if let Some((height, hash, voided)) = judged {
            // At the tip nothing is cancelled yet (a sync voids it later).
            let now = height < tip && source.body_voided(&hash)?;
            if now != voided {
                return Err(WalletError::SourceMismatch(
                    "the network's chain changed; sync and try again",
                ));
            }
        }
        let lock = search.lock;
        let kept = self.record_claim(&search).and_then(|()| {
            let mut safety = self.load_safety()?;
            safety.claims.push(search.claim.encode(self.params)?);
            self.save_safety(&safety)?;
            Ok(())
        });
        if let Err(e) = kept {
            // Only what this search wrote: a lost claim's spent coins stay
            // (`ensure_plan_rows`).
            for tx in &search.txs {
                let txid = tx.txid.0.to_vec();
                self.db.execute(
                    "DELETE FROM history WHERE txid = ?1 AND label = 'inheritance'
                     AND sent = 0 AND received = 0",
                    params![txid],
                )?;
                self.db.execute(
                    "DELETE FROM coins WHERE txid = ?1 AND lock = ?2",
                    params![txid, lock.0.to_vec()],
                )?;
            }
            return Err(e);
        }
        self.load_claims()?;
        self.ensure_plan_rows()?;
        self.db
            .execute("DELETE FROM meta WHERE key = 'claims_lost'", [])?;
        Ok(())
    }

    /// Records, in one transaction, the coins at a found inheritance's lock
    /// that its blocks made and spent. Nothing else in those blocks is
    /// touched (it was recorded when they were first scanned).
    fn record_claim(&mut self, search: &ClaimSearch) -> Result<(), WalletError> {
        let db = self.db.transaction()?;
        for tx in &search.txs {
            let txid = tx.txid.0.to_vec();
            for spent in &tx.spends {
                db.execute(
                    "UPDATE coins SET spent_txid = ?1, spent_height = ?2
                     WHERE txid = ?3 AND vout = ?4",
                    params![txid, tx.height, spent.txid.0.to_vec(), spent.vout],
                )?;
            }
            for (vout, output) in &tx.outputs {
                db.execute(
                    "INSERT OR IGNORE INTO coins
                     (txid, vout, amount, lock, height, coinbase, kind, output,
                      spent_txid, spent_height, reward)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, 0)",
                    params![
                        txid,
                        vout,
                        units(output.amount),
                        output.lock.0.to_vec(),
                        tx.height,
                        tx.coinbase,
                        kind_code(&output.kind),
                        output.to_bytes()
                    ],
                )?;
            }
            db.execute(
                "INSERT OR IGNORE INTO history
                     (txid, height, time, received, sent, fee, change, label, moved)
                 VALUES (?1, ?2, ?3, 0, 0, NULL, 0, 'inheritance', NULL)",
                params![txid, tx.height, tx.time],
            )?;
        }
        db.execute(
            "UPDATE addresses SET used = 1 WHERE lock = ?1",
            params![search.lock.0.to_vec()],
        )?;
        db.commit()?;
        Ok(())
    }

    /// Each inheritance this wallet is heir to.
    pub fn claims(&self) -> Result<Vec<ClaimStatus>, WalletError> {
        let synced = self.synced_height()?;
        let coins = self.unspent_coins()?;
        let claims = self.claims.borrow().clone();
        let mut out = Vec::new();
        for (index, (claim, lock)) in claims.iter().enumerate() {
            let mut status = ClaimStatus {
                index,
                after: claim.after,
                waiting: Amount::ZERO,
                claimable: Amount::ZERO,
                staked: Amount::ZERO,
                unstakable: Vec::new(),
                claimable_from: None,
            };
            for coin in coins.iter().filter(|c| c.output.lock == *lock) {
                let amount = coin.output.amount;
                let state = self.state(coin, synced);
                let bucket = if coin.output.is_stake() {
                    if state == CoinState::Staked {
                        status.unstakable.push(coin.outpoint);
                    }
                    &mut status.staked
                } else {
                    match state {
                        CoinState::Claimable => &mut status.claimable,
                        CoinState::Unusable => continue,
                        // Waiting out the heir's wait, or an unlocking or
                        // maturing coin: not claimable yet.
                        _ => {
                            let wait = match state {
                                CoinState::Unlocking => {
                                    u64::from(claim.after).max(self.params.unbonding_delay)
                                }
                                CoinState::Maturing => {
                                    u64::from(claim.after).max(self.params.coinbase_maturity)
                                }
                                _ => u64::from(claim.after),
                            };
                            let from = coin.height.saturating_add(wait);
                            status.claimable_from =
                                Some(status.claimable_from.map_or(from, |f| f.min(from)));
                            &mut status.waiting
                        }
                    }
                };
                *bucket = bucket.checked_add(amount).unwrap_or(*bucket);
            }
            out.push(status);
        }
        Ok(out)
    }

    /// Claims inheritance `index`: moves its coins whose wait is over to
    /// this wallet's own address. Until claimed they are in no total: the
    /// owner can still take them back. Its stakes are unstaked one by one
    /// with [`Self::prepare_unstake`], which keeps them at the plan's
    /// address (consensus requires it), so their wait starts over.
    pub fn prepare_claim(&self, index: usize) -> Result<PreparedSend, WalletError> {
        let lock = self
            .claims
            .borrow()
            .get(index)
            .map(|(_, lock)| *lock)
            .ok_or_else(|| WalletError::Inheritance("no such inheritance".into()))?;
        let to = self.change_lock()?;
        self.prepare_move(
            |c, state| state == CoinState::Claimable && c.output.lock == lock,
            to,
            None,
        )
        .map_err(|e| match e {
            WalletError::Inheritance(_) => {
                WalletError::Inheritance("nothing can be claimed yet".into())
            }
            other => other,
        })
    }

    /// Whether `lock` is one of this wallet's addresses (any key chain).
    /// For marking "yours" in the raw transaction view (ADR 0033).
    pub fn is_own_lock(&self, lock: &LockHash) -> Result<bool, WalletError> {
        Ok(self
            .db
            .query_row(
                // An inheritance's address is its owner's, not this wallet's.
                "SELECT 1 FROM addresses WHERE lock = ?1 AND chain != ?2",
                params![lock.0.to_vec(), CLAIM_ROWS],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// What one of this wallet's coins held, spent or not; `None` for a
    /// coin that was never this wallet's (its amount is not stored here).
    pub fn own_coin_amount(&self, outpoint: &OutPoint) -> Result<Option<Amount>, WalletError> {
        Ok(self
            .db
            .query_row(
                "SELECT amount FROM coins WHERE txid = ?1 AND vout = ?2",
                params![outpoint.txid.0.to_vec(), outpoint.vout],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(amount_from))
    }

    /// This wallet's coins that a payment could spend now or later (not
    /// stakes, and not coins already used by a waiting payment), largest
    /// first, for choosing coins by hand.
    pub fn coins(&self) -> Result<Vec<WalletCoin>, WalletError> {
        let synced = self.synced_height()?;
        Ok(self
            .unspent_coins()?
            .into_iter()
            .filter_map(|coin| {
                let state = self.state(&coin, synced);
                (!matches!(
                    state,
                    CoinState::Staked
                        | CoinState::Unusable
                        | CoinState::Waiting
                        | CoinState::Claimable
                ))
                .then(|| WalletCoin {
                    outpoint: coin.outpoint,
                    amount: coin.output.amount,
                    lock: coin.output.lock,
                    height: coin.height,
                    state,
                    unlocks_at: (state == CoinState::Unlocking).then(|| self.unbonding_from(&coin)),
                })
            })
            .collect())
    }

    /// Builds a transaction spending `coins` into `outputs` and signs every
    /// input with the key behind its address.
    fn build_signed(&self, coins: &[Coin], outputs: Vec<TxOut>) -> Result<Tx, WalletError> {
        self.build_signed_with(coins, outputs, Vec::new())
    }

    /// As [`Self::build_signed`], carrying `extensions` (a version 3
    /// transaction; every input's signature covers them).
    fn build_signed_with(
        &self,
        coins: &[Coin],
        outputs: Vec<TxOut>,
        extensions: Vec<keystead_consensus::TxExtension>,
    ) -> Result<Tx, WalletError> {
        // Where each coin's key comes from. A coin at a plan or claim lock
        // spends through a policy branch, which needs version 3; the
        // version is part of what every signature signs, so it is settled
        // first.
        let rows = coins
            .iter()
            .map(|coin| {
                self.db
                    .query_row(
                        "SELECT chain, idx FROM addresses WHERE lock = ?1",
                        params![coin.output.lock.0.to_vec()],
                        |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)),
                    )
                    .map_err(WalletError::from)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let any_policy = rows
            .iter()
            .any(|(chain, _)| *chain == KeyChain::Plan.number() || *chain == CLAIM_ROWS);
        let mut tx = Tx {
            version: if any_policy || !extensions.is_empty() {
                keystead_consensus::TX_VERSION_EXTENSIONS
            } else {
                keystead_consensus::tx::TX_VERSION
            },
            inputs: coins
                .iter()
                .map(|coin| TxIn {
                    prevout: coin.outpoint,
                    witness: Witness {
                        // Placeholder until signed below.
                        condition: SpendCondition {
                            threshold: 1,
                            pubkeys: Vec::new(),
                        },
                        sigs: Vec::new(),
                        path: keystead_consensus::SpendPath::Direct,
                    },
                })
                .collect(),
            outputs,
            lock_time: 0,
            extensions,
        };
        for (index, (coin, &(chain, idx))) in coins.iter().zip(&rows).enumerate() {
            // Policies are worked out again from what only this wallet can
            // vouch for (sealed notes, the safety record), and
            // `sign_policy_input` checks the coin's lock against them, so an
            // edited database row can't make the wallet sign for another
            // lock.
            if chain == KeyChain::Plan.number() {
                let note = self
                    .plans()?
                    .into_iter()
                    .find(|p| p.note.plan == idx)
                    .ok_or_else(|| WalletError::Corrupt("unknown inheritance plan".into()))?
                    .note;
                let key = self.root.derive(KeyChain::Plan, note.plan)?;
                let policy = plan_policy(&self.root, &note)?;
                sign_policy_input(
                    &mut tx,
                    index,
                    &coin.output,
                    &policy,
                    0,
                    &[&key],
                    self.params,
                )?;
                continue;
            }
            if chain == CLAIM_ROWS {
                let claim = self
                    .claims
                    .borrow()
                    .get(idx as usize)
                    .map(|(claim, _)| *claim)
                    .ok_or_else(|| WalletError::Corrupt("unknown inheritance".into()))?;
                let key = self.root.derive(KeyChain::Heir, claim.heir_index)?;
                let policy = claim_policy(&self.root, &claim)?;
                sign_policy_input(
                    &mut tx,
                    index,
                    &coin.output,
                    &policy,
                    1,
                    &[&key],
                    self.params,
                )?;
                continue;
            }
            let chain = KeyChain::from_number(chain)
                .ok_or_else(|| WalletError::Corrupt("unknown key chain".into()))?;
            let key = self.root.derive(chain, idx)?;
            let condition = SpendCondition::single(key.public_key());
            sign_input(
                &mut tx,
                index,
                &coin.output,
                &condition,
                &[&key],
                self.params,
            )?;
        }
        Ok(tx)
    }

    /// Checks a payment against the spending-safety rules and, only if they
    /// allow it, builds and signs it without sending, so the user can see
    /// the exact fee before confirming. It is counted against the sending
    /// limit from now; [`Self::cancel_prepared`] gives it back if it is not
    /// sent. A large payment to a new address is refused with
    /// [`SafetyError::NeedsWait`]: schedule it with [`Self::schedule_send`].
    pub fn prepare_send(
        &self,
        to_address: &str,
        amount: Amount,
    ) -> Result<PreparedSend, WalletError> {
        self.prepare_send_with(to_address, amount, &SendOptions::default())
    }

    /// [`Self::prepare_send`] with a chosen fee rate and/or chosen coins
    /// (ADR 0030). The same safety checks run, on the total including the
    /// chosen fee.
    pub fn prepare_send_with(
        &self,
        to_address: &str,
        amount: Amount,
        options: &SendOptions,
    ) -> Result<PreparedSend, WalletError> {
        let recipient = LockHash(address::decode(self.params.hrp, to_address)?);
        if amount.is_zero() {
            return Err(WalletError::ZeroAmount);
        }
        let (coins, fee, change) = self.plan_spend(amount, PAY_OUTPUT_SIZE, options)?;
        let total = amount.checked_add(fee).unwrap_or(amount);
        let mut safety = self.load_safety()?;
        let known = self.recipient_known(recipient, &safety)?;
        let floor = self.history_floor(&safety)?;
        let spend_id = safety.sign_off(total, &recipient.0, known, now(), floor)?;
        self.save_safety(&safety)?;
        self.sign_payment(recipient, amount, coins, fee, change, spend_id, None)
            .map(|prepared| PreparedSend {
                chosen_coins: options.coins.len(),
                ..prepared
            })
            .inspect_err(|_| {
                let _ = self.give_back(spend_id, None);
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn sign_payment(
        &self,
        recipient: LockHash,
        amount: Amount,
        coins: Vec<Coin>,
        fee: Amount,
        change: Amount,
        spend_id: u64,
        scheduled: Option<ScheduledSend>,
    ) -> Result<PreparedSend, WalletError> {
        self.sign_payment_with(
            recipient,
            amount,
            coins,
            fee,
            change,
            Vec::new(),
            spend_id,
            scheduled,
        )
    }

    /// [`Self::sign_payment`] with `extra` outputs after the payment (a
    /// plan note).
    #[allow(clippy::too_many_arguments)]
    fn sign_payment_with(
        &self,
        recipient: LockHash,
        amount: Amount,
        coins: Vec<Coin>,
        fee: Amount,
        change: Amount,
        extra: Vec<TxOut>,
        spend_id: u64,
        scheduled: Option<ScheduledSend>,
    ) -> Result<PreparedSend, WalletError> {
        let mut outputs = vec![TxOut::pay(amount, recipient)];
        if !change.is_zero() {
            outputs.push(TxOut::pay(change, self.change_lock()?));
        }
        outputs.extend(extra);
        let tx = self.build_signed(&coins, outputs)?;
        // Policy inputs are larger: many chosen coins could pass the size
        // limit, and the network would refuse the transaction.
        if tx.encoded_len() > keystead_consensus::tx::MAX_TX_SIZE {
            return Err(WalletError::TooManyCoins);
        }
        let paid_before: u32 = self.db.query_row(
            "SELECT COUNT(*) FROM history WHERE recipient = ?1",
            params![recipient.0.to_vec()],
            |row| row.get(0),
        )?;
        let cancels_dropped = self
            .must_respend()?
            .iter()
            .filter(|group| tx.inputs.iter().any(|input| group.contains(&input.prevout)))
            .count();
        Ok(PreparedSend {
            tx,
            recipient,
            amount,
            fee,
            change,
            new_recipient: paid_before == 0,
            lookalike_of: self.lookalike_of(recipient)?,
            spend_id,
            scheduled,
            chosen_coins: 0,
            cancels_dropped,
        })
    }

    /// Gives back a counted payment that was never sent, and puts a
    /// scheduled one back on the schedule.
    fn give_back(
        &self,
        spend_id: u64,
        scheduled: Option<ScheduledSend>,
    ) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        match scheduled {
            Some(s) => safety.restore_scheduled(s, spend_id),
            None => safety.release(spend_id),
        }
        self.save_safety(&safety)
    }

    /// The user did not confirm: the payment no longer counts against the
    /// limit, and a scheduled one goes back on the schedule.
    pub fn cancel_prepared(&self, prepared: PreparedSend) -> Result<(), WalletError> {
        self.give_back(prepared.spend_id, prepared.scheduled)
    }

    /// Whether an address counts as known for the 24-hour wait: this wallet
    /// paid it at least a day ago by the chain's clock (from the encrypted
    /// safety record) and a payment to it has confirmed (from the wallet
    /// database). A small "test payment" a scammer asks for does not make
    /// the next large one skip the wait (owner-confirmed; ADR 0019), and
    /// editing the database alone cannot make an address known.
    fn recipient_known(
        &self,
        recipient: LockHash,
        safety: &SafetyState,
    ) -> Result<bool, WalletError> {
        if !safety.paid_before(&recipient.0, now()) {
            return Ok(false);
        }
        let before = safety.chain_time().saturating_sub(SAFETY_WAIT_SECS);
        let confirmed: u32 = self.db.query_row(
            "SELECT COUNT(*) FROM history
             WHERE recipient = ?1 AND height IS NOT NULL AND time <= ?2",
            params![recipient.0.to_vec(), before],
            |row| row.get(0),
        )?;
        Ok(confirmed > 0)
    }

    /// What the wallet's own payment history shows leaving it in the last
    /// 24 hours (fees included). A floor for the sending limit that does not
    /// depend on `safety.json`, and that a rescan rebuilds from the chain.
    fn history_floor(&self, safety: &SafetyState) -> Result<Amount, WalletError> {
        // The same chain-anchored window the limit uses, and every row where
        // more left than came back (rows rebuilt from the chain carry no
        // recipient). Staking moves count only their fee.
        let since = safety.window_start(now());
        let total: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(MAX(sent - received, 0)), 0) FROM history
             WHERE time > ?1 AND COALESCE(label, '') != 'inheritance'",
            params![since],
            |row| row.get(0),
        )?;
        Ok(amount_from(total))
    }

    /// The state for a reset safety file. Every inheritance plan this
    /// wallet knows of counts as ended: the record of which had ended is
    /// gone, and a plan wrongly thought on would send money where an heir
    /// could claim it (ADR 0051). Its coins stay this wallet's, as
    /// leftovers; a new plan can be set up.
    fn reset_state(&self) -> Result<SafetyState, WalletError> {
        let key = self.root.plan_note_key();
        let notes: Vec<Vec<u8>> = self
            .db
            .prepare("SELECT note FROM plan_notes")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut state = SafetyState::after_reset();
        state.ended_plans = notes
            .iter()
            .filter_map(|n| PlanNote::open(&key, n))
            .map(|n| n.plan)
            .collect();
        state.ended_plans.sort_unstable();
        state.ended_plans.dedup();
        self.forget_plans_cache();
        Ok(state)
    }

    /// The generation pinned for the safety file (pentest F-18); `None`
    /// when there is none, or what is there isn't a pin this wallet made.
    fn safety_pin(&self) -> Result<Option<u64>, WalletError> {
        Ok(self
            .meta(SAFETY_PIN)?
            .and_then(|pin| self.safety.read_pin(&pin)))
    }

    fn write_safety_pin(&self, generation: u64) -> Result<(), WalletError> {
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SAFETY_PIN, self.safety.pin(generation)],
        )?;
        Ok(())
    }

    /// Saves the safety state as the next generation, past both the
    /// state's own and the pin, then pins it. The file goes first: a crash
    /// between the two leaves the file ahead of its pin, which is taken as
    /// it is; the other order would read as an older copy put back.
    ///
    /// The finality mark only rises: the one in the file on disk is kept if
    /// it is higher than `state`'s (review L1), so a state loaded before a
    /// vote was recorded and saved after it can't lower the mark.
    fn save_safety(&self, state: &SafetyState) -> Result<(), WalletError> {
        // An unreadable file has no mark to keep; it is being replaced.
        let on_disk = self.safety.load().ok().flatten();
        let mut sealed = state.clone();
        // This folder's ID in the pin (ADR 0086 #17): the database's, always
        // (a reset keeps it, whatever file came in, re-review N1); the first
        // time, the state's or the file's, else a new one, recorded there.
        if self.pins.is_some() {
            let folder = match self.db_folder()? {
                Some(folder) => Some(folder),
                None => {
                    // The folder pinned at this path comes first: a folder
                    // that lost its database and its safety file together
                    // keeps its ID (third review N-a), whatever file came in.
                    let tagged = self.pins.as_ref().and_then(|pins| {
                        let tag = pins.path_tag(&self.folder_path());
                        self.pin_floor
                            .borrow()
                            .as_ref()
                            .and_then(|pin| pin.folder_tagged(&tag).map(str::to_string))
                    });
                    let first = tagged
                        .or_else(|| sealed.folder().map(str::to_string))
                        .or_else(|| {
                            on_disk
                                .as_ref()
                                .and_then(|d| d.folder().map(str::to_string))
                        })
                        .or_else(|| crate::rollback::new_id().ok());
                    if let Some(id) = &first {
                        self.db.execute(
                            "INSERT INTO meta (key, value) VALUES (?1, ?2)
                             ON CONFLICT(key) DO NOTHING",
                            params![ROLLBACK_FOLDER, id.as_bytes()],
                        )?;
                    }
                    first
                }
            };
            if let Some(folder) = folder {
                sealed.set_folder(&folder);
            }
        }
        // Past the pin outside the folder too, even while it isn't a floor
        // yet: a restore's first save must land above it.
        let outside = self.outside_generation(sealed.folder()).unwrap_or(0);
        let next = self
            .safety_pin()?
            .unwrap_or(0)
            .max(outside)
            .max(state.generation())
            .saturating_add(1);
        self.apply_pin_floors(&mut sealed);
        if let Some(pins) = &self.pins {
            if self.outside_generation(sealed.folder()).is_some() {
                sealed.set_pinned_on(pins.install());
            }
        }
        if let Some(mark) = on_disk.as_ref().and_then(SafetyState::finality_mark) {
            sealed.raise_finality_mark(mark.target, mark.source);
        }
        sealed.set_generation(next);
        self.safety.save(&sealed)?;
        self.write_safety_pin(next)?;
        // The pin outside the folder last: a crash before it leaves the
        // file ahead of the pin, which is taken as it is.
        self.raise_rollback_pin(&sealed);
        Ok(())
    }

    /// Takes a safety file only if it is not older than the last one this
    /// wallet saved (pentest F-18). An older copy put back would bring back
    /// looser settings at once, a cancelled scheduled payment or a pending
    /// loosening; it is treated as a reset instead (default settings,
    /// sending paused for 24 hours), keeping only what can't loosen
    /// anything ([`SafetyState::keep_from_rolled_back`]). A counted file
    /// with no pin beside it counts as older too: the pin went with the
    /// database it was in, so any copy could have been put back with it.
    ///
    /// Not detected (review of F-18; see the `safety` module): an earlier
    /// file put back together with its own earlier pin, which is still a
    /// valid pin, so the state can be returned to any earlier pinned one;
    /// and a generation-0 file (from before the counter) with the pin row
    /// deleted, which reads as a wallet that never pinned.
    fn check_generation(&self, state: SafetyState) -> Result<SafetyState, WalletError> {
        let pin = self.generation_floor(state.folder())?;
        let older = match pin {
            Some(pin) => state.generation() < pin,
            None => state.generation() > 0,
        };
        // The folder went back as a whole (ADR 0086 #17): its own pin went
        // back with it, so only the one outside it, or the install recorded
        // in the sealed file, shows it.
        let forced = self.force_reset.replace(false);
        if older || forced {
            let mut reset = self.reset_state()?;
            reset.keep_from_rolled_back(state);
            self.save_safety(&reset)?;
            return Ok(reset);
        }
        // Ahead of its pin (a crash between the two writes), or a file from
        // before the counter being pinned for the first time.
        if self.safety_pin()? != Some(state.generation()) {
            self.write_safety_pin(state.generation())?;
        }
        // Floors from the pin outside the folder (ADR 0086 #17): kept in
        // the file at once, so the next load has them too.
        let mut state = state;
        if self.apply_pin_floors(&mut state) {
            self.save_safety(&state)?;
        }
        Ok(state)
    }

    /// The safety state. If `safety.json` is missing from a wallet that had
    /// one, sending pauses for 24 hours rather than starting afresh, so
    /// deleting it never loosens anything at once; an older copy of it put
    /// back is treated the same way ([`Self::check_generation`]).
    fn load_safety(&self) -> Result<SafetyState, WalletError> {
        let mut state = self.load_safety_unfloored()?;
        // Every path saves through `save_safety`, which keeps the floors in
        // the file; the copy returned has them too.
        self.apply_pin_floors(&mut state);
        Ok(state)
    }

    fn load_safety_unfloored(&self) -> Result<SafetyState, WalletError> {
        match self.safety.load() {
            Ok(Some(state)) => return self.check_generation(state),
            Ok(None) => {}
            // A damaged or altered file is treated like a deleted one.
            Err(SafetyError::Tampered) => {
                let state = self.reset_state()?;
                self.save_safety(&state)?;
                return Ok(state);
            }
            Err(e) => return Err(e.into()),
        }
        // A wallet file of format 2 promises one (ADR 0052); for format 1,
        // the database remembers whether there was one.
        let state = if self.safety_marked || self.meta("safety_file")?.is_some() {
            self.reset_state()?
        } else {
            SafetyState::default()
        };
        self.save_safety(&state)?;
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES ('safety_file', x'01')
             ON CONFLICT(key) DO NOTHING",
            [],
        )?;
        Ok(state)
    }

    /// Address poisoning (wallet-safety.md Part 2): a known address (one of
    /// ours, one we have paid, or one in the address book) whose ends (after the network prefix and
    /// the fixed version character) mostly match the recipient's, place by
    /// place ([`looks_alike`]), although it is a different address. Scammers send
    /// dust from such look-alikes hoping the user copies the wrong one from
    /// their history.
    fn lookalike_of(&self, recipient: LockHash) -> Result<Option<String>, WalletError> {
        let hrp = self.params.hrp;
        let target = address::encode(hrp, &recipient.0)?;
        for lock in self.known_locks()? {
            let Ok(lock) = <[u8; 32]>::try_from(lock) else {
                continue;
            };
            if lock == recipient.0 {
                continue;
            }
            let other = address::encode(hrp, &lock)?;
            if looks_alike(&target, &other) {
                return Ok(Some(other));
            }
        }
        Ok(None)
    }

    /// The addresses a look-alike is checked against: ours, those we have
    /// paid, and the address book's (ADR 0095).
    fn known_locks(&self) -> Result<Vec<Vec<u8>>, WalletError> {
        let mut known: Vec<Vec<u8>> = Vec::new();
        for sql in [
            "SELECT lock FROM addresses",
            "SELECT DISTINCT recipient FROM history WHERE recipient IS NOT NULL",
        ] {
            let mut stmt = self.db.prepare(sql)?;
            for row in stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))? {
                known.push(row?);
            }
        }
        known.extend(self.contact_locks()?);
        Ok(known)
    }

    /// Records a transaction this wallet just broadcast: its coins are
    /// marked spent at once, so they are not used twice while it waits for
    /// a block, and it appears in history as unconfirmed.
    #[allow(clippy::too_many_arguments)]
    fn record_pending(
        &mut self,
        txid: Hash256,
        tx: &Tx,
        sent: Amount,
        coming_back: Amount,
        fee: Option<Amount>,
        recipient: Option<LockHash>,
        label: Option<&str>,
        moved: Option<Amount>,
    ) -> Result<(), WalletError> {
        let db = self.db.transaction()?;
        // Reserve our own addresses this transaction uses (change, the
        // stake's lock, its reward address), so the next transaction built
        // before this one confirms does not reuse them and link the two.
        for output in &tx.outputs {
            db.execute(
                "UPDATE addresses SET used = 1 WHERE lock = ?1",
                params![output.lock.0.to_vec()],
            )?;
            if let OutputKind::Stake { reward_lock, .. } = output.kind {
                db.execute(
                    "UPDATE addresses SET used = 1 WHERE lock = ?1",
                    params![reward_lock.0.to_vec()],
                )?;
            }
        }
        for input in &tx.inputs {
            db.execute(
                "UPDATE coins SET spent_txid = ?1 WHERE txid = ?2 AND vout = ?3",
                params![
                    txid.0.to_vec(),
                    input.prevout.txid.0.to_vec(),
                    input.prevout.vout
                ],
            )?;
        }
        db.execute(
            "INSERT OR REPLACE INTO history
             (txid, height, time, received, sent, fee, change, recipient, label, moved)
             VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                txid.0.to_vec(),
                now(),
                units(coming_back),
                units(sent),
                fee.map(units),
                units(coming_back),
                recipient.map(|r| r.0.to_vec()),
                label,
                moved.map(units)
            ],
        )?;
        db.commit()?;
        // Addresses were just reserved: keep the spare ones topped up.
        self.ensure_lookahead()?;
        Ok(())
    }

    /// Broadcasts a prepared payment and records it as pending. The
    /// spending-safety checks ran, and counted it, when it was prepared; if
    /// the broadcast fails, it is given back.
    pub fn send(
        &mut self,
        prepared: PreparedSend,
        source: &dyn ChainSource,
    ) -> Result<Hash256, WalletError> {
        let txid = match source.broadcast(&prepared.tx) {
            Ok(txid) => txid,
            Err(e) => {
                // The broadcast error is what the user needs to see; if
                // giving back fails too, the amount stays counted, which
                // errs on the safe side.
                let _ = self.give_back(prepared.spend_id, prepared.scheduled);
                return Err(e.into());
            }
        };
        // A plan note goes in before anything checks whose the recipient is:
        // the plan's address is this wallet's from now on (ADR 0051). Best
        // effort: the payment is already out, and the scan finds the note
        // in its block if this fails.
        let _ = self.record_notes(&prepared.tx);
        // Only a broadcast payment starts its address on the way to being
        // "known". Best effort: if this fails the address stays unknown.
        if let Ok(mut safety) = self.load_safety() {
            safety.mark_paid(prepared.spend_id);
            let _ = self.save_safety(&safety);
        }
        let sent = prepared
            .total()
            .checked_add(prepared.change)
            .unwrap_or(prepared.total());
        // Paid to our own address (a combine, or a payment to ourselves):
        // the amount comes back too, as staking moves do. Recorded as such
        // while it waits for a block, the balance and the sending limit
        // count only the fee, not the whole amount as if it had left.
        let own = self.is_own_lock(&prepared.recipient)?;
        let coming_back = if own {
            prepared
                .change
                .checked_add(prepared.amount)
                .unwrap_or(prepared.change)
        } else {
            prepared.change
        };
        self.record_pending(
            txid,
            &prepared.tx,
            sent,
            coming_back,
            Some(prepared.fee),
            Some(prepared.recipient),
            None,
            own.then_some(prepared.amount),
        )?;
        Ok(txid)
    }

    /// Rewrites the safety file as 0.2.0 left it (see
    /// [`crate::safety::SafetyStore::save_as_0_2_0`]), for upgrade tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn rewrite_safety_as_0_2_0(&self) {
        let state = self.safety.load().unwrap().unwrap();
        self.safety.save_as_0_2_0(&state);
    }

    /// Spending-safety settings, scheduled payments and any pending
    /// loosening, with any finished wait applied.
    pub fn safety_state(&self) -> Result<SafetyState, WalletError> {
        Ok(self.load_safety()?.settled(now()))
    }

    /// The chat store's open count this wallet last saw (ADR 0039).
    pub fn chat_generation(&self) -> Result<Option<u64>, WalletError> {
        Ok(self.load_safety()?.chat_generation)
    }

    /// Records the chat store's open count.
    pub fn set_chat_generation(&mut self, generation: u64) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.chat_generation = Some(generation);
        self.save_safety(&safety)
    }

    /// What can still be sent in the next 24 hours (`None`: no limit).
    pub fn left_today(&self) -> Result<Option<Amount>, WalletError> {
        let safety = self.load_safety()?.settled(now());
        Ok(safety.left(now(), self.history_floor(&safety)?))
    }

    /// Changes the safety settings. Stricter parts apply at once. Anything
    /// looser needs the wallet password and takes effect after 24 hours;
    /// the returned time says when.
    pub fn change_safety(
        &mut self,
        new: SafetySettings,
        password: Option<&str>,
    ) -> Result<Option<u64>, WalletError> {
        let mut safety = self.load_safety()?;
        if safety.is_loosening(&new) {
            let password = password.ok_or(KeystoreError::WrongPasswordOrCorrupt)?;
            keystore::unlock(&self.keystore_path, password, self.params.network)?;
        }
        let pending = safety.change_settings(new, now());
        self.save_safety(&safety)?;
        Ok(pending.map(|p| p.effective_at))
    }

    /// Drops a pending loosening (nothing becomes looser).
    pub fn cancel_safety_change(&mut self) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.cancel_pending();
        self.save_safety(&safety)
    }

    /// Schedules a payment to wait out 24 hours. Nothing is signed now:
    /// the intent is stored, encrypted, and held against the sending limit;
    /// it is signed only when the wait is over and the user confirms again.
    pub fn schedule_send(
        &mut self,
        to_address: &str,
        amount: Amount,
    ) -> Result<ScheduledSend, WalletError> {
        address::decode(self.params.hrp, to_address)?;
        if amount.is_zero() {
            return Err(WalletError::ZeroAmount);
        }
        let mut safety = self.load_safety()?;
        let floor = self.history_floor(&safety)?;
        let scheduled = safety.schedule(to_address, amount, now(), floor)?;
        self.save_safety(&safety)?;
        Ok(scheduled)
    }

    /// Cancels a scheduled payment, releasing what it held.
    pub fn cancel_scheduled(&mut self, id: u64) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.cancel(id)?;
        self.save_safety(&safety)
    }

    /// Builds and signs a scheduled payment whose wait is over, for the
    /// user's final confirmation, and takes it off the schedule. Send it
    /// with [`Self::send`]; [`Self::cancel_prepared`] puts it back.
    pub fn prepare_scheduled(&self, id: u64) -> Result<PreparedSend, WalletError> {
        let mut safety = self.load_safety()?;
        let ready = safety.ready(id, now())?;
        let recipient = LockHash(address::decode(self.params.hrp, &ready.address)?);
        // Chosen when it is finally made: a fee rate or coins picked a day
        // earlier may no longer make sense (ADR 0030).
        let (coins, fee, change) =
            self.plan_spend(ready.amount, PAY_OUTPUT_SIZE, &SendOptions::default())?;
        let total = ready.amount.checked_add(fee).unwrap_or(ready.amount);
        let floor = self.history_floor(&safety)?;
        let (held, spend_id) = safety.sign_off_scheduled(id, total, &recipient.0, now(), floor)?;
        self.save_safety(&safety)?;
        let amount = held.amount;
        self.sign_payment(
            recipient,
            amount,
            coins,
            fee,
            change,
            spend_id,
            Some(held.clone()),
        )
        .inspect_err(|_| {
            let _ = self.give_back(spend_id, Some(held));
        })
    }

    /// The voting key for the next stake this wallet makes. Voting keys come
    /// from their own branch of the recovery phrase and cannot spend.
    fn next_vote_index(&self) -> Result<u32, WalletError> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM meta WHERE key = 'next_vote_index'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value
            .and_then(|v| <[u8; 4]>::try_from(v).ok())
            .map_or(0, u32::from_le_bytes))
    }

    /// Smallest amount that can be staked.
    pub fn min_stake(&self) -> Amount {
        self.params.min_stake
    }

    /// Blocks before unstaked coins can be spent.
    pub fn unlock_delay(&self) -> u64 {
        self.params.unbonding_delay
    }

    /// Blocks before a new stake starts to count.
    pub fn stake_age(&self) -> u64 {
        self.params.stake_age
    }

    /// Builds and signs a transaction locking `amount` into a stake.
    pub fn prepare_stake(&self, amount: Amount) -> Result<PreparedStaking, WalletError> {
        self.prepare_stake_voted_by(amount, None)
    }

    /// [`Self::prepare_stake`], with the block votes signed by `helper`
    /// (this wallet's helper node's key) instead of a voting key of this
    /// wallet's own: a helper's self-stake (`wallet/helper.rs`).
    fn prepare_stake_voted_by(
        &self,
        amount: Amount,
        helper: Option<keystead_consensus::delegation::NodeKey>,
    ) -> Result<PreparedStaking, WalletError> {
        if amount < self.params.min_stake {
            return Err(WalletError::StakeTooSmall {
                minimum: self.params.min_stake,
            });
        }
        let (coins, fee, change) =
            self.plan_spend(amount, STAKE_OUTPUT_SIZE, &SendOptions::default())?;
        let (vote_index, vote_key) = match helper {
            Some(node_key) => (None, node_key),
            None => {
                let index = self.next_vote_index()?;
                (
                    Some(index),
                    self.root.derive(KeyChain::Vote, index)?.public_key(),
                )
            }
        };
        // Owned by an ordinary address of this wallet: unstaking needs the
        // same key as spending. While a plan is on, the stake and its
        // rewards are the plan's too (ADR 0051).
        let lock = self.change_lock()?;
        let reward_lock = self.receive_lock()?;
        // The account's finality key, and its deposit signature binding it
        // to this stake (finality.md §2): one key per wallet account.
        let finality = self.root.finality_key(0);
        let ffg_key = finality.public_key();
        let deposit = keystead_consensus::tx::deposit_data(&ffg_key, &lock, &reward_lock, amount);
        let deposit_sig = finality.sign(&self.network().params().ffg_root("deposit", &deposit));
        let mut outputs = vec![TxOut {
            amount,
            lock,
            kind: OutputKind::Stake {
                vote_key,
                reward_lock,
                ffg_key,
                deposit_sig,
            },
        }];
        if let (false, Some(note)) = (change.is_zero(), self.active_plan()?) {
            outputs.push(TxOut::pay(change, plan_lock(&self.root, &note)?));
        } else if !change.is_zero() {
            // A different address from the stake's, so the two outputs are
            // not linked by sharing one.
            let change_lock: Vec<u8> = self.db.query_row(
                "SELECT lock FROM addresses WHERE chain = ?1 AND used = 0
                 ORDER BY idx LIMIT 1 OFFSET 1",
                params![KeyChain::Change.number()],
                |row| row.get(0),
            )?;
            outputs.push(TxOut::pay(change, lock_from(change_lock)?));
        }
        Ok(PreparedStaking {
            tx: self.build_signed(&coins, outputs)?,
            action: StakingMove::Staked(amount),
            fee,
            change,
            vote_index,
        })
    }

    /// Builds and signs a transaction that starts unlocking one stake. The
    /// fee comes out of the stake itself.
    pub fn prepare_unstake(&self, stake: &OutPoint) -> Result<PreparedStaking, WalletError> {
        let coin = self
            .unspent_coins()?
            .into_iter()
            .find(|c| c.outpoint == *stake && c.output.is_stake())
            .ok_or(WalletError::NoSuchStake)?;
        if self.state(&coin, self.synced_height()?) == CoinState::Waiting {
            return Err(WalletError::Inheritance(
                "this inheritance's wait isn't over yet".into(),
            ));
        }
        let fee = fee_for(
            Inputs::of(std::slice::from_ref(&coin), &self.policy_locks()?),
            PAY_OUTPUT_SIZE,
            FEE_PER_BYTE,
        );
        let amount = coin
            .output
            .amount
            .checked_sub(fee)
            .ok_or(WalletError::NoSuchStake)?;
        // An inheritance stake unstakes back to its own lock: consensus
        // allows nothing else through the heir's branch (ADR 0050).
        let lock = if self.claim_wait(&coin.output.lock).is_some() {
            coin.output.lock
        } else {
            self.change_lock()?
        };
        let outputs = vec![TxOut {
            amount,
            lock,
            kind: OutputKind::Unbonding,
        }];
        Ok(PreparedStaking {
            tx: self.build_signed(&[coin], outputs)?,
            action: StakingMove::Unstaked(amount),
            fee,
            change: Amount::ZERO,
            vote_index: None,
        })
    }

    /// Broadcasts a prepared stake or unstake and records it as pending.
    pub fn send_staking(
        &mut self,
        prepared: &PreparedStaking,
        source: &dyn ChainSource,
    ) -> Result<Hash256, WalletError> {
        let txid = source.broadcast(&prepared.tx)?;
        // An heir's unstake of the owner's stake moves the owner's coins
        // within the plan: none of it was this wallet's, so it is recorded
        // as the scan records it once in a block (ADR 0051).
        if prepared
            .tx
            .outputs
            .iter()
            .all(|o| self.claim_wait(&o.lock).is_some())
        {
            self.record_pending(
                txid,
                &prepared.tx,
                Amount::ZERO,
                Amount::ZERO,
                None,
                None,
                Some("inheritance"),
                None,
            )?;
            return Ok(txid);
        }
        let (label, moved) = match prepared.action {
            StakingMove::Staked(amount) => ("stake", amount),
            StakingMove::Unstaked(amount) => ("unstake", amount),
        };
        // Everything except the fee comes back to this wallet.
        let coming_back = moved.checked_add(prepared.change).unwrap_or(moved);
        let sent = coming_back.checked_add(prepared.fee).unwrap_or(coming_back);
        self.record_pending(
            txid,
            &prepared.tx,
            sent,
            coming_back,
            Some(prepared.fee),
            None,
            Some(label),
            Some(moved),
        )?;
        if let Some(used) = prepared.vote_index {
            // Each stake gets its own voting key: move past the one this
            // stake used, whatever was prepared or sent in the meantime.
            self.advance_vote_index(used.saturating_add(1))?;
        }
        Ok(txid)
    }

    /// This account's finality public key (`finality.md` §1).
    pub fn finality_public_key(&self) -> FfgKey {
        self.root.finality_key(0).public_key()
    }

    /// Whether this wallet was restored from its recovery phrase (ADR
    /// 0079): it signs no finality vote until the user chooses this
    /// computer, and then only once peers in enough network groups confirm
    /// the chain.
    pub fn is_restored(&self) -> Result<bool, WalletError> {
        Ok(self.meta("restored")?.is_some_and(|v| v == [1]))
    }

    /// Whether a restored wallet's chain has been confirmed by enough
    /// network groups once (ADR 0079); set by the caller when it has.
    pub fn restore_confirmed(&self) -> Result<bool, WalletError> {
        Ok(self.meta("restore_confirmed")?.is_some_and(|v| v == [1]))
    }

    pub fn mark_restore_confirmed(&mut self) -> Result<(), WalletError> {
        self.set_meta("restore_confirmed", &[1])
    }

    /// The finality signing record in the EIP-3076 interchange format
    /// (version 5), so another signer can take it over safely (ADR 0079):
    /// each vote's source and target epochs and, where known, its signing
    /// root. `genesis_validators_root` is this network's genesis hash.
    pub fn export_signing_history(&self) -> Result<String, WalletError> {
        let mut statement = self.db.prepare(
            "SELECT source_epoch, target_epoch, data FROM ffg_signed ORDER BY target_epoch",
        )?;
        let rows: Vec<(i64, i64, Vec<u8>)> = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        // The mark in the authenticated safety file (pentest F-19) goes in
        // as a floor entry when the database falls short of it (review
        // L2): a database put back from a backup has forgotten later votes,
        // and a history moved to another computer must not forget them too.
        let (max_target, max_source) = rows.iter().fold((None, None), |(t, s), row| {
            (
                Some(t.map_or(row.1, |t: i64| t.max(row.1))),
                Some(s.map_or(row.0, |s: i64| s.max(row.0))),
            )
        });
        let floor = self.load_safety()?.finality_mark().and_then(|mark| {
            let (db_target, db_source) = (
                max_target.map_or(0, |t| u64::try_from(t).unwrap_or(0)),
                max_source.map_or(0, |s| u64::try_from(s).unwrap_or(0)),
            );
            let short = max_target.is_none() || mark.target > db_target || mark.source > db_source;
            short.then(|| (mark.source.max(db_source), mark.target.max(db_target)))
        });
        let targets: BTreeSet<i64> = rows.iter().map(|row| row.1).collect();
        let mut attestations: Vec<serde_json::Value> = rows
            .into_iter()
            .map(|(source, target, data)| {
                let mut entry = serde_json::json!({
                    "source_epoch": source.max(0).to_string(),
                    "target_epoch": target.max(0).to_string(),
                });
                // A real vote's signing root, or an imported one's as it came;
                // the floor has none.
                if VoteData::from_bytes(&data).is_ok() {
                    let root = self.params.ffg_root("vote", &data);
                    entry["signing_root"] = serde_json::json!(format!("0x{}", hex::encode(root.0)));
                } else if let Some(root) = data
                    .strip_prefix(b"imported:")
                    .filter(|r| r.starts_with(b"0x"))
                {
                    entry["signing_root"] = serde_json::json!(String::from_utf8_lossy(root));
                }
                entry
            })
            .collect();
        if let Some((source, target)) = floor {
            // One entry per target (ADR 0086 item 16): EIP-3076 importers
            // expect each target once. The floor's target is the highest
            // the database holds, or above it, so it can share a target
            // only with the database's last row, and only when its source
            // is higher than that row's. Neither may go: the row is a real
            // vote, which an importer checks surrounds against (dropping
            // it would let the importer sign a vote it surrounds, which
            // this wallet refuses), and the floor carries the higher
            // source. So the floor moves one target up, past every row.
            // That is at least as protective: every vote the floor at its
            // own target would refuse, at that target or by surround
            // either way, the moved floor refuses too. It is deliberately
            // conservative: the importing software loses at most one
            // epoch of signing.
            let target = if i64::try_from(target).is_ok_and(|t| targets.contains(&t)) {
                target.saturating_add(1)
            } else {
                target
            };
            attestations.push(serde_json::json!({
                "source_epoch": source.to_string(),
                "target_epoch": target.to_string(),
            }));
        }
        let history = serde_json::json!({
            "metadata": {
                "interchange_format_version": "5",
                "genesis_validators_root":
                    format!("0x{}", hex::encode(self.params.genesis_block().id().0)),
            },
            "data": [{
                "pubkey": format!("0x{}", hex::encode(self.finality_public_key())),
                "signed_blocks": [],
                "signed_attestations": attestations,
            }],
        });
        serde_json::to_string_pretty(&history)
            .map_err(|e| WalletError::SigningHistory(format!("signing history: {e}")))
    }

    /// Takes a signing record in the EIP-3076 interchange format (from
    /// another wallet with this key, or this one's export): its votes for
    /// this wallet's key join the signing protection, so no new vote can
    /// contradict them. All or nothing. Refused for another network, with
    /// no vote for this wallet's key, with a source above its target, or
    /// with an epoch past `current_epoch` (so a crafted file can't stop
    /// this wallet signing for good; review H2). Returns how many votes it
    /// took and the highest target among them.
    pub fn import_signing_history(
        &self,
        json: &str,
        current_epoch: u64,
    ) -> Result<(usize, u64), WalletError> {
        let bad = |what: &str| WalletError::SigningHistory(format!("signing history: {what}"));
        let history: serde_json::Value =
            serde_json::from_str(json).map_err(|_| bad("not valid JSON"))?;
        if history["metadata"]["interchange_format_version"] != "5" {
            return Err(bad("not interchange format version 5"));
        }
        let genesis = format!("0x{}", hex::encode(self.params.genesis_block().id().0));
        if history["metadata"]["genesis_validators_root"].as_str() != Some(genesis.as_str()) {
            return Err(bad("from another network"));
        }
        let ours = format!("0x{}", hex::encode(self.finality_public_key()));
        let epoch = |v: &serde_json::Value| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| bad("an epoch isn't a number"))
        };
        // Checked in full before anything is written.
        let mut votes = Vec::new();
        let mut matched = false;
        for entry in history["data"].as_array().ok_or_else(|| bad("no data"))? {
            if entry["pubkey"].as_str() != Some(ours.as_str()) {
                continue;
            }
            matched = true;
            for vote in entry["signed_attestations"]
                .as_array()
                .ok_or_else(|| bad("no signed_attestations"))?
            {
                let source = epoch(&vote["source_epoch"])?;
                let target = epoch(&vote["target_epoch"])?;
                if source > target {
                    return Err(bad("a vote's source is after its target"));
                }
                if target > current_epoch.saturating_add(1) {
                    return Err(bad("a vote is for an epoch the chain hasn't reached"));
                }
                let root = vote["signing_root"].as_str().unwrap_or("").to_string();
                votes.push((source, target, root));
            }
        }
        if !matched {
            return Err(bad("it has nothing for this wallet's staking key"));
        }
        let highest = votes.iter().map(|v| v.1).max().unwrap_or(0);
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let mut added = 0;
        for (source, target, root) in votes {
            // Marked imported: never the same bytes as a vote this wallet
            // could sign, so it is never "the same vote again".
            let marker = format!("imported:{root}");
            // At a target already held, the higher source is kept: the
            // protection's source rule then covers both.
            added += tx.execute(
                "INSERT INTO ffg_signed (target_epoch, source_epoch, data)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(target_epoch) DO UPDATE SET
                     source_epoch = MAX(source_epoch, excluded.source_epoch)",
                params![epoch_i64(target), epoch_i64(source), marker.as_bytes()],
            )?;
        }
        tx.commit()?;
        Ok((added, highest))
    }

    /// (enabled, watch_from, stopped); signing is on by default.
    fn signer_row(&self) -> Result<(bool, Option<u64>, bool), WalletError> {
        let row: Option<(i64, Option<i64>, i64)> = self
            .db
            .query_row(
                "SELECT enabled, watch_from, stopped FROM ffg_signer WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(match row {
            Some((enabled, from, stopped)) => {
                (enabled != 0, from.map(|f| f.max(0) as u64), stopped != 0)
            }
            None => (true, None, false),
        })
    }

    fn set_signer_row(
        &self,
        enabled: bool,
        watch_from: Option<u64>,
        stopped: bool,
    ) -> Result<(), WalletError> {
        let from = watch_from.map(|f| i64::try_from(f).unwrap_or(i64::MAX));
        self.db.execute(
            "INSERT INTO ffg_signer (id, enabled, watch_from, stopped) VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
                 enabled = excluded.enabled, watch_from = excluded.watch_from,
                 stopped = excluded.stopped",
            params![enabled, from, stopped],
        )?;
        Ok(())
    }

    /// Whether this wallet signs finality votes in finality epoch `epoch`.
    pub fn finality_signing(&self, epoch: u64) -> Result<FinalitySigning, WalletError> {
        let (enabled, from, stopped) = self.signer_row()?;
        Ok(if !enabled {
            FinalitySigning::Off
        } else if stopped {
            FinalitySigning::Stopped
        } else {
            let len = self.finality_watch_epochs()?;
            // A restored wallet's chain must first be confirmed by peers in
            // enough network groups (ADR 0079 #3), here too and not only in
            // the app: no caller can sign before it (ADR 0112, review M2).
            // Regtest has no peers, as in the app.
            // The long watch is the other way to confirm it (ADR 0120): the
            // seeds' word, then that watch in full.
            let unconfirmed = self.params.network != Network::Regtest
                && self.is_restored()?
                && !self.restore_confirmed()?
                && !self.finality_watch_is_long()?;
            match from {
                Some(from) if !unconfirmed => {
                    let (duties, _) = self.finality_duties()?;
                    if epoch >= from.saturating_add(len) && duties >= len {
                        FinalitySigning::On
                    } else {
                        // At the soonest: one vote due in every epoch ahead.
                        let until = from
                            .saturating_add(len)
                            .max(epoch.saturating_add(len.saturating_sub(duties)));
                        FinalitySigning::Watching(until)
                    }
                }
                _ => FinalitySigning::Watching(from.unwrap_or(epoch).saturating_add(len)),
            }
        })
    }

    /// The current watch's epochs with a vote due: how many, and the latest.
    fn finality_duties(&self) -> Result<(u64, u64), WalletError> {
        Ok(match self.meta(FFG_DUTIES)? {
            Some(v) if v.len() == 16 => {
                let mut count = [0u8; 8];
                let mut last = [0u8; 8];
                count.copy_from_slice(&v[..8]);
                last.copy_from_slice(&v[8..]);
                (u64::from_le_bytes(count), u64::from_le_bytes(last))
            }
            _ => (0, 0),
        })
    }

    /// Notes that this key has a finality vote due for `target_epoch`
    /// (ADR 0112): call it for every duty the node reports, before
    /// [`Self::sign_finality_vote`]. Each target epoch from the watch's
    /// start counts once; the watch ends only after
    /// [`Self::finality_watch_epochs`] of them, so two computers whose key
    /// had nothing to sign yet don't both finish their watches unseen and
    /// sign together at its first vote.
    pub fn note_finality_duty(&self, target_epoch: u64) -> Result<(), WalletError> {
        let (_, from, _) = self.signer_row()?;
        let Some(from) = from else {
            return Ok(());
        };
        let (count, last) = self.finality_duties()?;
        if target_epoch < from || (count > 0 && target_epoch <= last) {
            return Ok(());
        }
        let mut value = Vec::with_capacity(16);
        value.extend_from_slice(&count.saturating_add(1).to_le_bytes());
        value.extend_from_slice(&target_epoch.to_le_bytes());
        self.db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![FFG_DUTIES, value],
        )?;
        Ok(())
    }

    /// Starts the watch for the key signing elsewhere (§12): at every start
    /// of the wallet and after a restore, before any vote is signed, with
    /// `epoch` the live chain's epoch and `justified` its realised
    /// justified epoch. A floor goes in first, every time: new votes need a
    /// later target than `epoch` and a source no lower than `justified`, so
    /// none can contradict a vote this key signed before, elsewhere or
    /// before a restore, that the record doesn't hold (f6 review M1). Not
    /// only when the record is empty (pentest F-19): a `wallet.db` put back
    /// from a backup keeps its older rows but has forgotten later votes.
    /// The floor also raises the mark kept in the authenticated safety
    /// file, which the signing check applies as well.
    pub fn begin_finality_watch(&self, epoch: u64, justified: u64) -> Result<(), WalletError> {
        self.begin_watch_of(epoch, justified, false)
    }

    /// [`Self::begin_finality_watch`], with the long watch (ADR 0120):
    /// [`LONG_WATCH_EPOCHS`] plus the random extra. For a key's first watch
    /// on this computer when the release-pinned seeds, not peers in enough
    /// network groups, confirmed the chain. The caller stops it (begins
    /// again later) if a dialled peer shows a conflicting branch before it
    /// ends, and marks the computer once it has ended.
    pub fn begin_long_finality_watch(&self, epoch: u64, justified: u64) -> Result<(), WalletError> {
        self.begin_watch_of(epoch, justified, true)
    }

    /// Whether the current watch is the long one (ADR 0120).
    pub fn finality_watch_is_long(&self) -> Result<bool, WalletError> {
        Ok(self.meta(FFG_LONG)?.is_some_and(|v| v == [1]))
    }

    /// Ends a long watch that was stopped before it ran in full (a dialled
    /// peer showed a conflicting branch, ADR 0120): its epochs no longer
    /// count, and a restored wallet's chain is unconfirmed again here too,
    /// so nothing can sign until a new watch begins and runs in full. The
    /// floor stays.
    pub fn stop_long_finality_watch(&self) -> Result<(), WalletError> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        tx.execute("DELETE FROM meta WHERE key = ?1", params![FFG_DUTIES])?;
        tx.execute("DELETE FROM meta WHERE key = ?1", params![FFG_LONG])?;
        // No watch at all until one begins again: left in place, the
        // start would pair with the usual watch's length and end it in a
        // couple of epochs (review).
        tx.execute("UPDATE ffg_signer SET watch_from = NULL WHERE id = 1", [])?;
        tx.commit()?;
        Ok(())
    }

    fn begin_watch_of(&self, epoch: u64, justified: u64, long: bool) -> Result<(), WalletError> {
        let (enabled, _, stopped) = self.signer_row()?;
        // A fresh random length for every watch (ADR 0112), drawn before
        // anything is written. At most 2, so the cast below is exact.
        let mut byte = [0u8; 1];
        getrandom::getrandom(&mut byte).map_err(|_| KeyError::Rng)?;
        let extra = u64::from(byte[0]) % (DOPPELGANGER_EXTRA_MAX + 1);
        // The mark first: if it can't be saved, nothing changes and the
        // error is reported (signing then waits for the next start). It
        // only ever rises, so a failure after it is harmless.
        let mut safety = self.load_safety()?;
        if safety.raise_finality_mark(epoch, justified) {
            self.save_safety(&safety)?;
        }
        // The watch's length, its duty count, the floor and its start in
        // one transaction (ADR 0112, review L3): a new length never pairs
        // with an old start.
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![FFG_EXTRA, [extra as u8].as_slice()],
        )?;
        tx.execute("DELETE FROM meta WHERE key = ?1", params![FFG_DUTIES])?;
        if long {
            tx.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![FFG_LONG, [1u8].as_slice()],
            )?;
        } else {
            tx.execute("DELETE FROM meta WHERE key = ?1", params![FFG_LONG])?;
        }
        // A row already at this target (a vote, or an earlier floor) keeps
        // the target floor; the mark above keeps the source floor.
        tx.execute(
            "INSERT OR IGNORE INTO ffg_signed (target_epoch, source_epoch, data)
             VALUES (?1, ?2, ?3)",
            params![epoch_i64(epoch), epoch_i64(justified), FLOOR_ROW],
        )?;
        self.set_signer_row(enabled, Some(epoch), stopped)?;
        tx.commit()?;
        Ok(())
    }

    /// Epochs the current watch lasts: [`DOPPELGANGER_EPOCHS`] (or
    /// [`LONG_WATCH_EPOCHS`] for the long watch, ADR 0120) plus its random
    /// extra (ADR 0112). Only epochs with a vote due count
    /// ([`Self::note_finality_duty`]).
    pub fn finality_watch_epochs(&self) -> Result<u64, WalletError> {
        let extra = self
            .meta(FFG_EXTRA)?
            .and_then(|v| v.first().copied())
            .map_or(0, |b| u64::from(b).min(DOPPELGANGER_EXTRA_MAX));
        let base = if self.finality_watch_is_long()? {
            LONG_WATCH_EPOCHS
        } else {
            DOPPELGANGER_EPOCHS
        };
        Ok(base + extra)
    }

    /// Turns finality signing on this computer on or off (§12: the user
    /// chooses which computer signs). Turning it on clears a stop; the
    /// watch starts again with the next [`Self::begin_finality_watch`], on
    /// a live chain (f6 review N1).
    pub fn set_finality_signing(&self, on: bool) -> Result<(), WalletError> {
        let (_, from, stopped) = self.signer_row()?;
        if on {
            self.set_signer_row(true, None, false)
        } else {
            self.set_signer_row(false, from, stopped)
        }
    }

    /// Takes what the node saw this wallet's finality key vote (in blocks
    /// and relayed). A vote it didn't sign, for a target from the current
    /// watch on, means the key signs on another computer: signing stops for
    /// good (§12), and `true` is returned the first time. Older votes it
    /// didn't sign (its own from before a restore, say) join the signing
    /// protection instead, so it never contradicts them.
    pub fn observe_finality_votes(&self, seen: &[VoteData]) -> Result<bool, WalletError> {
        let (enabled, from, stopped) = self.signer_row()?;
        let Some(from) = from else {
            return Ok(false);
        };
        let mut newly_stopped = false;
        for vote in seen {
            let bytes = vote.to_bytes();
            let ours: Option<Vec<u8>> = self
                .db
                .query_row(
                    "SELECT data FROM ffg_signed WHERE target_epoch = ?1",
                    params![epoch_i64(vote.target_epoch)],
                    |r| r.get(0),
                )
                .optional()?;
            match ours {
                Some(data) if data == bytes => {}
                _ if vote.target_epoch >= from => {
                    if !stopped && !newly_stopped {
                        self.set_signer_row(enabled, Some(from), true)?;
                        newly_stopped = true;
                    }
                }
                Some(_) => {}
                None => {
                    self.db.execute(
                        "INSERT OR IGNORE INTO ffg_signed (target_epoch, source_epoch, data)
                         VALUES (?1, ?2, ?3)",
                        params![
                            epoch_i64(vote.target_epoch),
                            epoch_i64(vote.source_epoch),
                            bytes
                        ],
                    )?;
                }
            }
        }
        Ok(newly_stopped)
    }

    /// Signs the finality vote `data` in epoch `epoch` (§4, §12), if
    /// signing is on and the signing protection allows it: never two votes
    /// for one target, never a target at or below one already signed
    /// (unless it is the same vote again), never a source below one
    /// already used. So it can never double or surround vote (§8). The
    /// vote is recorded before it is signed.
    pub fn sign_finality_vote(
        &self,
        data: &VoteData,
        epoch: u64,
    ) -> Result<Option<FfgSig>, WalletError> {
        if self.finality_signing(epoch)? != FinalitySigning::On {
            return Ok(None);
        }
        let bytes = data.to_bytes();
        let finality = self.root.finality_key(0);
        let root = self.params.ffg_root("vote", &bytes);
        // The check and the record in one write transaction, taken at once
        // (f6 review L1): two processes on one wallet can't both pass the
        // check with votes that contradict each other.
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let same: Option<Vec<u8>> = tx
            .query_row(
                "SELECT data FROM ffg_signed WHERE target_epoch = ?1",
                params![epoch_i64(data.target_epoch)],
                |r| r.get(0),
            )
            .optional()?;
        match same {
            // The same vote again (deterministic): safe to give out.
            Some(signed) if signed == bytes => return Ok(Some(finality.sign(&root))),
            Some(_) => return Ok(None),
            None => {}
        }
        let (max_target, max_source): (Option<i64>, Option<i64>) = tx.query_row(
            "SELECT MAX(target_epoch), MAX(source_epoch) FROM ffg_signed",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if max_target.is_some_and(|t| epoch_i64(data.target_epoch) <= t)
            || max_source.is_some_and(|s| epoch_i64(data.source_epoch) < s)
        {
            return Ok(None);
        }
        // The same rule against the mark in the authenticated safety file
        // (pentest F-19): `max(database, mark)`, since a database put back
        // from a backup has forgotten the votes signed after it. The mark
        // is raised and saved before the vote is recorded and signed; if
        // that fails, nothing is signed.
        let mut safety = self.load_safety()?;
        if let Some(mark) = safety.finality_mark() {
            if data.target_epoch <= mark.target || data.source_epoch < mark.source {
                return Ok(None);
            }
        }
        safety.raise_finality_mark(data.target_epoch, data.source_epoch);
        self.save_safety(&safety)?;
        tx.execute(
            "INSERT INTO ffg_signed (target_epoch, source_epoch, data) VALUES (?1, ?2, ?3)",
            params![
                epoch_i64(data.target_epoch),
                epoch_i64(data.source_epoch),
                bytes
            ],
        )?;
        tx.commit()?;
        Ok(Some(finality.sign(&root)))
    }

    /// Signs a vote on `block` for `stake`, if this wallet holds that
    /// stake's voting key. `None` if it does not.
    pub fn sign_vote(
        &self,
        stake: &Stake,
        block: &Hash256,
        approve: bool,
    ) -> Result<Option<Vote>, WalletError> {
        // Looked up in a table of this wallet's voting keys rather than by
        // deriving each one afresh: this runs for every stake due to vote,
        // every couple of seconds.
        let known = self.next_vote_index()?.saturating_add(VOTE_KEY_LOOKAHEAD);
        {
            let mut table = self.vote_keys.borrow_mut();
            while (table.len() as u32) < known {
                let index = table.len() as u32;
                table.push(self.root.derive(KeyChain::Vote, index)?.public_key());
            }
        }
        let position = self
            .vote_keys
            .borrow()
            .iter()
            .take(known as usize)
            .position(|key| *key == stake.vote_key);
        if let Some(index) = position {
            let key = self.root.derive(KeyChain::Vote, index as u32)?;
            {
                // No deployment asks stakers to signal yet (ADR 0053); the
                // first one that does sets these bits from its state.
                let signals = 0;
                let digest =
                    Vote::digest(self.params.magic, &stake.outpoint, block, approve, signals);
                return Ok(Some(Vote {
                    stake: stake.outpoint,
                    block: *block,
                    approve,
                    signals,
                    sig: key.sign(&digest),
                }));
            }
        }
        Ok(None)
    }

    /// This wallet's confirmed stakes that are not being unlocked.
    pub fn stakes(&self) -> Result<Vec<WalletStake>, WalletError> {
        let synced = self.synced_height()?;
        Ok(self
            .unspent_coins()?
            .into_iter()
            // An inheritance's stakes are the owner's (ADR 0051); a burned
            // one is gone (`finality.md` §8).
            .filter(|c| {
                c.output.is_stake()
                    && self.claim_wait(&c.output.lock).is_none()
                    && self.state(c, synced) != CoinState::Burned
            })
            .map(|c| WalletStake {
                outpoint: c.outpoint,
                amount: c.output.amount,
                height: c.height,
                eligible_from: c.height.saturating_add(self.params.stake_age),
            })
            .collect())
    }

    /// Unstaked coins still inside the unlock delay.
    pub fn unlocking(&self) -> Result<Vec<UnlockingCoin>, WalletError> {
        let synced = self.synced_height()?;
        Ok(self
            .unspent_coins()?
            .into_iter()
            .filter(|c| {
                self.state(c, synced) == CoinState::Unlocking
                    && self.claim_wait(&c.output.lock).is_none()
            })
            .map(|c| UnlockingCoin {
                txid: c.outpoint.txid,
                amount: c.output.amount,
                spendable_from: self.unbonding_from(&c),
            })
            .collect())
    }
    /// Everything this wallet's stakes have been paid for voting, in
    /// blocks that stand (a cancelled block's rewards are forgotten with it).
    pub fn staking_rewards_earned(&self) -> Result<Amount, WalletError> {
        // Counted per coin: a block this wallet both found and voted on
        // pays it once as finder and once per vote, in one transaction.
        let total: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(amount), 0) FROM coins WHERE reward = 1
             AND lock IN (SELECT lock FROM addresses WHERE chain != ?1)",
            params![CLAIM_ROWS],
            |row| row.get(0),
        )?;
        Ok(amount_from(total))
    }

    /// Mining and staking rewards received at or after `since` (Unix
    /// seconds, as [`HistoryEntry::time`]): Home's "earned today" and
    /// "earned this week". Summed over the whole history, never a page of
    /// it. Only rewards in blocks: a block taken back by a reorg or
    /// cancelled by stakers loses its reward rows. Rewards still maturing
    /// count. The same rows [`Wallet::history`] marks `mined` or
    /// `staking_reward`.
    pub fn rewards_received_since(&self, since: u64) -> Result<Amount, WalletError> {
        let since = i64::try_from(since).unwrap_or(i64::MAX);
        let total: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(received), 0) FROM history
             WHERE height IS NOT NULL AND sent = 0 AND time >= ?1
               AND (label = 'reward'
                    OR EXISTS (SELECT 1 FROM coins
                               WHERE coins.txid = history.txid AND coins.coinbase = 1))",
            params![since],
            |row| row.get(0),
        )?;
        Ok(amount_from(total))
    }

    /// Most recent activity first; unconfirmed payments at the top.
    pub fn history(&self, limit: u32) -> Result<Vec<HistoryEntry>, WalletError> {
        let mut statement = self.db.prepare(
            "SELECT txid, height, time, received, sent, fee,
                    EXISTS (SELECT 1 FROM coins
                            WHERE coins.txid = history.txid AND coins.coinbase = 1),
                    label, moved
             FROM history
             ORDER BY height IS NULL DESC, height DESC, time DESC, txid LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, Option<u64>>(1)?,
                row.get::<_, u64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, bool>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<i64>>(8)?,
            ))
        })?;
        // Unconfirmed payments from others come first: they are the newest
        // thing that has happened.
        let mut entries = Vec::new();
        let mut incoming = self.db.prepare(
            "SELECT txid, amount, first_seen FROM incoming ORDER BY first_seen DESC, txid",
        )?;
        let incoming_rows = incoming.query_map([], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, u64>(2)?,
            ))
        })?;
        for row in incoming_rows {
            let (txid, amount, first_seen) = row?;
            entries.push(HistoryEntry {
                txid: hash_from(txid)?,
                height: None,
                time: first_seen,
                received: amount_from(amount),
                sent: Amount::ZERO,
                fee: None,
                mined: false,
                staking_reward: false,
                inheritance: false,
                staking: None,
            });
        }
        for row in rows {
            entries.push(history_entry_from(row?)?);
        }
        entries.truncate(limit as usize);
        Ok(entries)
    }

    /// One transaction from the history, with what its Details view shows
    /// beyond the list. `None` when the wallet has no such transaction (or
    /// a payment that was on its way has been dropped). Reads only the
    /// wallet's own records.
    pub fn history_detail(&self, txid: &Hash256) -> Result<Option<HistoryDetail>, WalletError> {
        let id = txid.0.to_vec();
        let row = self
            .db
            .query_row(
                "SELECT txid, height, time, received, sent, fee,
                        EXISTS (SELECT 1 FROM coins
                                WHERE coins.txid = history.txid AND coins.coinbase = 1),
                        label, moved, recipient
                 FROM history WHERE txid = ?1",
                params![id],
                |row| {
                    Ok((
                        (
                            row.get::<_, Vec<u8>>(0)?,
                            row.get::<_, Option<u64>>(1)?,
                            row.get::<_, u64>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, Option<i64>>(5)?,
                            row.get::<_, bool>(6)?,
                            row.get::<_, Option<String>>(7)?,
                            row.get::<_, Option<i64>>(8)?,
                        ),
                        row.get::<_, Option<Vec<u8>>>(9)?,
                    ))
                },
            )
            .optional()?;
        let Some((row, recipient)) = row else {
            // Not in a block yet: maybe a payment on its way to us.
            let incoming = self
                .db
                .query_row(
                    "SELECT amount, first_seen FROM incoming WHERE txid = ?1",
                    params![id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, u64>(1)?)),
                )
                .optional()?;
            return Ok(incoming.map(|(amount, first_seen)| {
                let received = amount_from(amount);
                HistoryDetail {
                    entry: HistoryEntry {
                        txid: *txid,
                        height: None,
                        time: first_seen,
                        received,
                        sent: Amount::ZERO,
                        fee: None,
                        mined: false,
                        staking_reward: false,
                        inheritance: false,
                        staking: None,
                    },
                    recipient: None,
                    to_self: false,
                    amount: Some(received),
                    paid_to: Vec::new(),
                }
            }));
        };
        let entry = history_entry_from(row)?;
        let recipient = recipient
            .map(|bytes| {
                <[u8; 32]>::try_from(bytes.as_slice())
                    .map(LockHash)
                    .map_err(|_| WalletError::Corrupt("bad recipient in history".into()))
            })
            .transpose()?;
        let ours = |lock: LockHash| -> Result<bool, WalletError> {
            Ok(self
                .db
                .query_row(
                    "SELECT 1 FROM addresses WHERE lock = ?1",
                    params![lock.0.to_vec()],
                    |_| Ok(()),
                )
                .optional()?
                .is_some())
        };
        let recipient_ours = match recipient {
            Some(lock) => ours(lock)?,
            None => false,
        };
        let payment = is_payment(&entry);
        // A payment whose whole value came back to this wallet paid only
        // ourselves. This also catches one found by a restored wallet, which
        // never recorded the recipient.
        let to_self = payment && (recipient_ours || entry.amount().is_zero());
        let amount = if to_self {
            // Once in a block, the coins that landed at the recipient (or, not
            // knowing it, at our receiving addresses; change goes to change
            // addresses) are what moved: the net amount counts them as
            // received, so it is zero. Before that, a payment sent from here
            // counts only its change as coming back, and the net amount is
            // right. After a reorg or a rejected block took it out of its
            // block, neither is known: `None` rather than a wrong figure.
            let landed: i64 = match recipient.filter(|_| recipient_ours) {
                Some(lock) => self.db.query_row(
                    "SELECT COALESCE(SUM(amount), 0) FROM coins WHERE txid = ?1 AND lock = ?2",
                    params![id, lock.0.to_vec()],
                    |row| row.get(0),
                )?,
                None => self.db.query_row(
                    "SELECT COALESCE(SUM(coins.amount), 0) FROM coins
                     JOIN addresses ON addresses.lock = coins.lock
                     WHERE coins.txid = ?1 AND addresses.chain = ?2",
                    params![id, KeyChain::Receive.number()],
                    |row| row.get(0),
                )?,
            };
            // Waiting for a block, sent from here: what was paid to
            // ourselves is recorded as it was sent.
            let recorded: Option<i64> = self.db.query_row(
                "SELECT moved FROM history WHERE txid = ?1",
                params![id],
                |row| row.get(0),
            )?;
            if landed > 0 {
                Some(amount_from(landed))
            } else if let Some(moved) = recorded.filter(|m| *m > 0) {
                Some(amount_from(moved))
            } else if entry.height.is_some() && recipient.is_none() && !entry.received.is_zero() {
                // In a block, found by a restored wallet, and nothing landed
                // at a receiving address: everything it paid us went to our
                // other addresses (a combine pays a change address).
                Some(entry.received)
            } else {
                Some(entry.amount()).filter(|a| !a.is_zero())
            }
        } else {
            Some(match entry.staking {
                Some(StakingMove::Staked(a) | StakingMove::Unstaked(a)) => a,
                None => entry.amount(),
            })
        };
        // Our receiving addresses this transaction paid (not change, not a
        // stake's lock), for "Paid to your address".
        let mut statement = self.db.prepare_cached(
            "SELECT DISTINCT coins.lock FROM coins
             JOIN addresses ON addresses.lock = coins.lock
             WHERE coins.txid = ?1 AND addresses.chain = ?2
             ORDER BY coins.vout",
        )?;
        let paid_to = statement
            .query_map(params![id, KeyChain::Receive.number()], |row| {
                row.get::<_, Vec<u8>>(0)
            })?
            .map(|bytes| {
                <[u8; 32]>::try_from(bytes?.as_slice())
                    .map(LockHash)
                    .map_err(|_| WalletError::Corrupt("bad coin lock".into()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(HistoryDetail {
            entry,
            recipient,
            to_self,
            amount,
            paid_to,
        }))
    }
}

/// One `history` row as read by [`Wallet::history`] and
/// [`Wallet::history_detail`].
type HistoryRow = (
    Vec<u8>,
    Option<u64>,
    u64,
    i64,
    i64,
    Option<i64>,
    bool,
    Option<String>,
    Option<i64>,
);

/// A payment this wallet made, as opposed to a staking move or something
/// received.
fn is_payment(entry: &HistoryEntry) -> bool {
    entry.is_outgoing() && entry.staking.is_none()
}

fn history_entry_from(row: HistoryRow) -> Result<HistoryEntry, WalletError> {
    let (txid, height, time, received, sent, fee, mined, label, moved) = row;
    let moved = amount_from(moved.unwrap_or(0));
    Ok(HistoryEntry {
        txid: hash_from(txid)?,
        height,
        time,
        received: amount_from(received),
        sent: amount_from(sent),
        fee: fee.map(amount_from),
        mined,
        staking_reward: label.as_deref() == Some("reward"),
        inheritance: label.as_deref() == Some("inheritance"),
        staking: match label.as_deref() {
            Some("stake") => Some(StakingMove::Staked(moved)),
            Some("unstake") => Some(StakingMove::Unstaked(moved)),
            _ => None,
        },
    })
}

fn lock_from(bytes: Vec<u8>) -> Result<LockHash, WalletError> {
    <[u8; 32]>::try_from(bytes)
        .map(LockHash)
        .map_err(|_| WalletError::Corrupt("address lock has the wrong length".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A block's history time: the clock only while following and only for
    /// a stamp at most LIVE_STAMP_LAG_SECS behind it; a stamp ahead of the
    /// clock (allowed by a little) counts as recent.
    #[test]
    fn history_time_uses_the_clock_only_for_recent_blocks_while_following() {
        let now = 1_800_000_000;
        assert_eq!(history_time(true, now, now - 1_800), Some(now));
        assert_eq!(
            history_time(true, now, now - LIVE_STAMP_LAG_SECS),
            Some(now)
        );
        assert_eq!(history_time(true, now, now - LIVE_STAMP_LAG_SECS - 1), None);
        assert_eq!(history_time(true, now, now - 86_400 * 3), None);
        assert_eq!(history_time(true, now, now + 60), Some(now));
        assert_eq!(history_time(false, now, now - 60), None);
    }

    /// Address poisoning (ADR 0019): the same first and last 4 characters
    /// of the data part, a different address; never the address itself or
    /// another network's.
    #[test]
    fn look_alike_addresses() {
        let a = "rkstd1qabcdxxxxxxxxxxxxxxxxxxxxxxxxxxwxyz";
        let b = "rkstd1qabcdyyyyyyyyyyyyyyyyyyyyyyyyyywxyz";
        let c = "rkstd1qzzzzyyyyyyyyyyyyyyyyyyyyyyyyyywxyz";
        let other_network = "kstd1qabcdyyyyyyyyyyyyyyyyyyyyyyyyyywxyz";
        assert!(looks_alike(a, b));
        assert!(!looks_alike(a, a), "itself");
        assert!(!looks_alike(a, c), "another start");
        // Pentest F-21: 3 + 4 and 4 + 3 matching characters used to pass.
        assert!(
            looks_alike(a, "rkstd1qabceyyyyyyyyyyyyyyyyyyyyyyyyyywxyz"),
            "3 + 4"
        );
        assert!(
            looks_alike(a, "rkstd1qabcdyyyyyyyyyyyyyyyyyyyyyyyyyywxyy"),
            "4 + 3"
        );
        // Places count, not only unbroken runs from the ends.
        assert!(
            looks_alike(a, "rkstd1qazcdxyyyyyyyyyyyyyyyyyyyyyyyyyyyyz"),
            "spread out"
        );
        // Five of the twelve places is not enough.
        assert!(
            !looks_alike(a, "rkstd1qabzzyyyyyyyyyyyyyyyyyyyyyyyyyyzxyz"),
            "2 + 3"
        );
        assert!(!looks_alike(a, other_network), "another network");
        assert!(
            !looks_alike("rkstd1short", "rkstd1short2"),
            "too short to judge"
        );
        // Someone else's text (a chat request's address) is never cut
        // inside a character, and never matches.
        assert!(!looks_alike(a, "rkstd1xabcé_yyyyyyyyyyyyyyyyyyyyyyyywxyz"));
        assert!(!looks_alike("rkstd1xabcé_yyyyyyyyyyyyyyyyyyyyyyyywxyz", a));
    }

    fn coin(n: u8) -> OutPoint {
        OutPoint {
            txid: Hash256([n; 32]),
            vout: 0,
        }
    }

    #[test]
    fn respending_covers_every_dropped_transaction_with_little() {
        let units = Amount::from_units;
        let coins = [
            (coin(1), units(500), CoinState::Spendable),
            (coin(2), units(100), CoinState::Spendable),
            (coin(3), units(900), CoinState::Spendable),
            (coin(4), units(50), CoinState::Maturing),
            (coin(5), units(2_000), CoinState::Staked),
        ];
        // Nothing dropped: nothing added.
        assert_eq!(pick_respend(&[], &coins).unwrap(), vec![]);
        // One group: its smallest spendable coin.
        assert_eq!(
            pick_respend(&[vec![coin(1), coin(2)]], &coins).unwrap(),
            vec![coin(2)]
        );
        // A coin shared by two groups (a replacement that was dropped too)
        // covers both, even though it is not the smallest.
        assert_eq!(
            pick_respend(&[vec![coin(1), coin(2)], vec![coin(1), coin(3)]], &coins).unwrap(),
            vec![coin(1)]
        );
        // Two unrelated groups: one coin each.
        let mut both = pick_respend(&[vec![coin(2)], vec![coin(3)]], &coins).unwrap();
        both.sort();
        assert_eq!(both, vec![coin(2), coin(3)]);
        // A maturing coin is passed over for one that can be spent.
        assert_eq!(
            pick_respend(&[vec![coin(4), coin(3)]], &coins).unwrap(),
            vec![coin(3)]
        );
        // A dropped unstake (its coin is the stake) needs nothing.
        assert_eq!(pick_respend(&[vec![coin(5)]], &coins).unwrap(), vec![]);
        // A group with nothing spendable yet: refused, never skipped.
        assert!(matches!(
            pick_respend(&[vec![coin(4)]], &coins),
            Err(WalletError::DroppedNotCancellable)
        ));
    }

    proptest! {
        /// Coin choice never creates or loses money: what the coins hold is
        /// exactly the amount plus the fee plus the change, the fee is at
        /// least the rate times the size, and change is never dust.
        #[test]
        fn settling_accounts_for_every_base_unit(
            total in 0u64..2_100_000_000_000_000,
            amount in 1u64..2_100_000_000_000_000,
            direct in 0usize..=MAX_CHOSEN_COINS,
            policy in 0usize..=MAX_CHOSEN_COINS,
            rate in MIN_FEE_PER_BYTE..=MAX_FEE_PER_BYTE,
        ) {
            prop_assume!(direct + policy >= 1);
            let inputs = Inputs {
                direct: direct as u64,
                policy: policy as u64,
            };
            let output_bytes = PAY_OUTPUT_SIZE;
            let settled = settle(
                Amount::from_units(total),
                Amount::from_units(amount),
                inputs,
                output_bytes,
                rate,
            );
            let floor = fee_for(inputs, output_bytes, rate).units();
            match settled {
                Some((fee, change)) => {
                    prop_assert_eq!(amount + fee.units() + change.units(), total);
                    prop_assert!(fee.units() >= floor);
                    prop_assert!(change.is_zero() || change.units() >= DUST);
                    if !change.is_zero() {
                        // With change, the fee is exactly the rate times the
                        // size including the change output.
                        prop_assert_eq!(
                            fee,
                            fee_for(inputs, output_bytes + PAY_OUTPUT_SIZE, rate)
                        );
                    }
                }
                None => prop_assert!(total < amount + floor),
            }
        }
    }

    /// `wallet.db` is not encrypted. An address edited there (to someone
    /// else's) must never be handed out: not to a payer, not as change, not
    /// as a combine's destination.
    #[test]
    fn an_address_edited_in_the_database_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        let (mut wallet, _) =
            Wallet::create(dir.path(), Network::Regtest, "a password", fast).unwrap();
        wallet.mark_backup_confirmed().unwrap();
        assert!(wallet.receive_address().is_ok());
        assert!(wallet.first_unused(KeyChain::Change).is_ok());
        for (chain, fake) in [(KeyChain::Receive, 7u8), (KeyChain::Change, 8u8)] {
            wallet
                .db
                .execute(
                    "UPDATE addresses SET lock = ?1
                     WHERE chain = ?2 AND idx = (SELECT MIN(idx) FROM addresses
                                                 WHERE chain = ?2 AND used = 0)",
                    params![vec![fake; 32], chain.number()],
                )
                .unwrap();
        }
        assert!(matches!(
            wallet.receive_address(),
            Err(WalletError::Corrupt(_))
        ));
        assert!(matches!(
            wallet.first_unused(KeyChain::Change),
            Err(WalletError::Corrupt(_))
        ));
    }

    /// Plan notes in the database, sealed as this wallet seals them, at
    /// the given heights (`None`: not in a block).
    fn plan_wallet(notes: &[(PlanNote, Option<u64>)]) -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        let (mut wallet, _) =
            Wallet::create(dir.path(), Network::Regtest, "a password", fast).unwrap();
        wallet.mark_backup_confirmed().unwrap();
        let key = wallet.root.plan_note_key();
        for (note, height) in notes {
            wallet
                .db
                .execute(
                    "INSERT INTO plan_notes (note, txid, height) VALUES (?1, x'00', ?2)",
                    params![note.seal(&key).unwrap(), height],
                )
                .unwrap();
        }
        wallet.forget_plans_cache();
        wallet.remember_ended_plans().unwrap();
        wallet.ensure_plan_rows().unwrap();
        (dir, wallet)
    }

    fn start_note(plan: u32) -> PlanNote {
        PlanNote {
            plan,
            active: true,
            heir: crate::keys::SecretKey::from_bytes(&[7; 32])
                .unwrap()
                .public_key(),
            heir_index: 3,
            after: 100,
            from_height: 0,
        }
    }

    #[test]
    fn only_a_confirmed_start_turns_a_plan_on() {
        let (_dir, wallet) = plan_wallet(&[(start_note(0), None)]);
        assert!(wallet.active_plan().unwrap().is_none());
        assert!(!wallet.plan_status().unwrap().unwrap().confirmed);
        assert!(
            wallet.receive_address().unwrap() != wallet.plan_status().unwrap().unwrap().address
        );
        let (_dir, wallet) = plan_wallet(&[(start_note(0), Some(5))]);
        let status = wallet.plan_status().unwrap().unwrap();
        assert!(status.confirmed);
        assert_eq!(wallet.receive_address().unwrap(), status.address);
        // A plan being ended takes nothing more, even before the end is in
        // a block.
        let end = PlanNote {
            active: false,
            ..start_note(0)
        };
        let (_dir, wallet) = plan_wallet(&[(start_note(0), Some(5)), (end, None)]);
        assert!(wallet.active_plan().unwrap().is_none());
        assert!(wallet.plan_status().unwrap().is_none());
    }

    /// Pentest F-27: every request for money carried the same receive
    /// address until it was paid, so contacts comparing requests could
    /// link them. Now each gets one never handed out before; with a plan
    /// on, they share the plan's address, and say so.
    #[test]
    fn each_request_for_money_gets_an_address_of_its_own() {
        let (_dir, mut wallet) = plan_wallet(&[]);
        let first = wallet.request_address().unwrap();
        let second = wallet.request_address().unwrap();
        assert!(!first.shared && !second.shared);
        assert_ne!(first.address, second.address);
        // Neither is shown for receiving again, and the wallet keeps
        // watching past them.
        let shown = wallet.receive_address().unwrap();
        assert!(shown != first.address && shown != second.address);
        let unused: u32 = wallet
            .db
            .query_row(
                "SELECT COUNT(*) FROM addresses WHERE chain = ?1 AND used = 0",
                params![KeyChain::Receive.number()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unused, LOOKAHEAD);
        // With a plan on: the plan's address, shared, said so.
        let (_dir, mut wallet) = plan_wallet(&[(start_note(0), Some(5))]);
        let plan = wallet.plan_status().unwrap().unwrap().address;
        for _ in 0..2 {
            assert_eq!(
                wallet.request_address().unwrap(),
                RequestAddress {
                    address: plan.clone(),
                    shared: true
                }
            );
        }
    }

    #[test]
    fn deleting_an_end_note_does_not_bring_a_plan_back() {
        let end = PlanNote {
            active: false,
            ..start_note(0)
        };
        let (_dir, wallet) = plan_wallet(&[(start_note(0), Some(5)), (end, Some(9))]);
        assert!(wallet.active_plan().unwrap().is_none());
        wallet
            .db
            .execute("DELETE FROM plan_notes WHERE height = 9", [])
            .unwrap();
        wallet.forget_plans_cache();
        assert!(wallet.active_plan().unwrap().is_none());
        assert!(wallet.plan_status().unwrap().is_none());
    }

    #[test]
    fn a_new_wallet_writes_its_safety_file_and_a_restore_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let fast = keystore::fast_params();
        let (mut wallet, phrase) =
            Wallet::create(dir.path(), Network::Regtest, "a password", fast).unwrap();
        assert!(wallet.safety_marked);
        assert!(dir.path().join("safety.json").exists());
        let tight = SafetySettings {
            daily_limit: Some(Amount::from_units(5)),
            large_send: Some(Amount::from_units(2)),
        };
        wallet.change_safety(tight, None).unwrap();
        drop(wallet);
        // Restored over the same folder: the same wallet's safety file is
        // kept, settings included.
        std::fs::remove_file(dir.path().join("wallet.json")).unwrap();
        let restored =
            Wallet::restore(dir.path(), Network::Regtest, &phrase, "a password", fast).unwrap();
        assert!(restored.safety_marked);
        assert_eq!(restored.safety_state().unwrap().settings, tight);
        assert_eq!(restored.safety_state().unwrap().paused_until, None);
    }

    #[test]
    fn a_format_1_wallet_relies_on_its_database_flag() {
        let dir = tempfile::tempdir().unwrap();
        let phrase = RecoveryPhrase::generate().unwrap();
        keystore::write_format_1(
            &dir.path().join(KEYSTORE_FILE),
            &phrase,
            "a password",
            Network::Regtest,
        );
        let wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        assert!(!wallet.safety_marked);
        // Nothing says there was one: the first safety file starts at the
        // defaults, and the database remembers it from then on.
        assert_eq!(wallet.safety_state().unwrap().paused_until, None);
        std::fs::remove_file(dir.path().join("safety.json")).unwrap();
        assert!(wallet.safety_state().unwrap().paused_until.is_some());
        drop(wallet);
        // Both gone: a format-1 file can't tell (ADR 0052's known limit).
        std::fs::remove_file(dir.path().join("safety.json")).unwrap();
        std::fs::remove_file(dir.path().join(DB_FILE)).unwrap();
        for file in ["wallet.db-wal", "wallet.db-shm"] {
            let _ = std::fs::remove_file(dir.path().join(file));
        }
        let wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        assert_eq!(wallet.safety_state().unwrap().paused_until, None);
    }

    #[test]
    fn a_damaged_safety_file_ends_every_plan_rather_than_trust_one() {
        let (dir, wallet) = plan_wallet(&[(start_note(0), Some(5))]);
        assert!(wallet.active_plan().unwrap().is_some());
        std::fs::write(dir.path().join("safety.json"), b"not what was written").unwrap();
        wallet.forget_plans_cache();
        assert!(wallet.active_plan().unwrap().is_none());
        assert!(wallet.plan_status().unwrap().is_none());
        // A new plan gets a number of its own.
        assert_eq!(
            wallet
                .plans()
                .unwrap()
                .iter()
                .map(|p| p.note.plan)
                .collect::<Vec<_>>(),
            vec![0]
        );
    }
    #[test]
    fn database_edits_cannot_redirect_or_add_a_plan() {
        let (_dir, wallet) = plan_wallet(&[(start_note(0), Some(5))]);
        let address = wallet.plan_status().unwrap().unwrap().address;
        // The plan's row pointed elsewhere: the address still comes from
        // the sealed note.
        wallet
            .db
            .execute(
                "UPDATE addresses SET lock = ?1 WHERE chain = ?2",
                params![vec![9u8; 32], KeyChain::Plan.number()],
            )
            .unwrap();
        assert_eq!(wallet.receive_address().unwrap(), address);
        // A note sealed under another key is no note at all.
        wallet
            .db
            .execute(
                "INSERT INTO plan_notes (note, txid, height) VALUES (?1, x'00', 7)",
                params![start_note(1).seal(&[1u8; 32]).unwrap()],
            )
            .unwrap();
        wallet.forget_plans_cache();
        assert_eq!(wallet.plan_status().unwrap().unwrap().plan, 0);
        // Two notes giving one plan number different details: the first in
        // a block is the plan.
        let other = PlanNote {
            after: 200,
            ..start_note(0)
        };
        let (_dir, wallet) = plan_wallet(&[(other, Some(8)), (start_note(0), Some(5))]);
        assert_eq!(wallet.plan_status().unwrap().unwrap().after, 100);
    }
    #[test]
    fn dust_is_not_worth_combining() {
        // At 2 units a byte an input costs 286: a coin must hold ten times that.
        assert!(!worth_combining(Amount::from_units(1), FEE_PER_BYTE));
        assert!(!worth_combining(Amount::from_units(2_859), FEE_PER_BYTE));
        assert!(worth_combining(Amount::from_units(2_860), FEE_PER_BYTE));
        // Never below DUST, whatever the rate.
        assert!(!worth_combining(Amount::from_units(DUST - 1), 0));
        // A reward is far above it.
        assert!(worth_combining(
            Amount::from_units(346_104_452),
            MAX_FEE_PER_BYTE
        ));
    }

    fn fast_wallet() -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let fast = KdfParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        };
        let (wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", fast).unwrap();
        (dir, wallet)
    }

    /// Pentest F-18: an older `safety.json` put back used to be taken as
    /// it was, so a limit tightened since came back loose at once. Now it
    /// counts as a reset: sending pauses for 24 hours, and what can't
    /// loosen anything (here the chat store's count) is kept.
    #[test]
    fn an_older_safety_file_put_back_is_a_reset_not_a_loosening() {
        let (dir, mut wallet) = fast_wallet();
        let path = dir.path().join("safety.json");
        wallet.set_chat_generation(3).unwrap();
        let older = std::fs::read(&path).unwrap();
        let tight = SafetySettings {
            daily_limit: Some(Amount::from_units(5)),
            large_send: Some(Amount::from_units(2)),
        };
        wallet.change_safety(tight, None).unwrap();
        assert_eq!(wallet.safety_state().unwrap().settings, tight);
        assert_eq!(wallet.safety_state().unwrap().paused_until, None);

        std::fs::write(&path, &older).unwrap();
        let state = wallet.safety_state().unwrap();
        assert!(state.paused_until.is_some(), "taken as it was");
        assert_eq!(wallet.chat_generation().unwrap(), Some(3));
        // The reset is saved past the pin: it stands from then on.
        let saved = wallet.safety.load().unwrap().unwrap().generation();
        assert_eq!(wallet.safety_pin().unwrap(), Some(saved));
        assert!(wallet.safety_state().unwrap().paused_until.is_some());
        // The same older copy again is refused again.
        std::fs::write(&path, &older).unwrap();
        assert!(wallet.safety_state().unwrap().paused_until.is_some());
    }

    /// ADR 0086: the reset after an older copy is put back keeps the
    /// copy's settings where they are stricter than the defaults, so the
    /// rollback can't hand back the looser defaults either.
    #[test]
    fn an_older_tighter_copy_put_back_keeps_its_tighter_settings() {
        let (dir, mut wallet) = fast_wallet();
        let path = dir.path().join("safety.json");
        let tight = SafetySettings {
            daily_limit: Some(Amount::from_units(5)),
            large_send: Some(Amount::from_units(2)),
        };
        wallet.change_safety(tight, None).unwrap();
        let older = std::fs::read(&path).unwrap();
        // Later, a loosening past the defaults took effect.
        let mut state = wallet.safety_state().unwrap();
        state.settings = SafetySettings {
            daily_limit: None,
            large_send: None,
        };
        wallet.save_safety(&state).unwrap();

        std::fs::write(&path, &older).unwrap();
        let state = wallet.safety_state().unwrap();
        assert!(state.paused_until.is_some());
        assert_eq!(state.settings, tight);
    }

    /// A counted safety file whose pin is gone (the database replaced or
    /// edited) could be any older copy: a reset too. A file from before
    /// the counter, with no pin yet, is taken as it is and pinned from
    /// then on (the migration).
    #[test]
    fn a_missing_pin_is_a_reset_except_for_a_file_from_before_the_counter() {
        let (dir, mut wallet) = fast_wallet();
        let tight = SafetySettings {
            daily_limit: Some(Amount::from_units(5)),
            large_send: Some(Amount::from_units(2)),
        };
        wallet.change_safety(tight, None).unwrap();
        let forget_pin = |wallet: &Wallet| {
            wallet
                .db
                .execute("DELETE FROM meta WHERE key = ?1", params![SAFETY_PIN])
                .unwrap();
        };

        // A file from before the counter: generation 0, no pin.
        let mut legacy = wallet.safety.load().unwrap().unwrap();
        legacy.set_generation(0);
        wallet.safety.save(&legacy).unwrap();
        forget_pin(&wallet);
        let state = wallet.safety_state().unwrap();
        assert_eq!((state.settings, state.paused_until), (tight, None));
        assert_eq!(wallet.safety_pin().unwrap(), Some(0));
        // The next save counts and pins it.
        wallet.set_chat_generation(1).unwrap();
        assert_eq!(wallet.safety_pin().unwrap(), Some(1));
        assert_eq!(wallet.safety.load().unwrap().unwrap().generation(), 1);

        // A counted file with its pin gone.
        forget_pin(&wallet);
        assert!(wallet.safety_state().unwrap().paused_until.is_some());
        // A pin edited by hand reads as no pin at all.
        let (_dir2, mut other) = fast_wallet();
        other.set_chat_generation(1).unwrap();
        other
            .db
            .execute(
                "UPDATE meta SET value = ?1 WHERE key = ?2",
                params![vec![0u8; 40], SAFETY_PIN],
            )
            .unwrap();
        assert!(other.safety_state().unwrap().paused_until.is_some());
        drop(dir);
    }

    fn finality_vote(target: u64, source: u64, tag: u8) -> VoteData {
        VoteData {
            slot_height: target * 20,
            source_epoch: source,
            source_hash: Hash256([tag; 32]),
            target_epoch: target,
            target_hash: Hash256([tag; 32]),
        }
    }

    /// A vote due in each epoch of the watch begun at `from` (ADR 0112);
    /// the first epoch it signs in.
    fn watch_through(wallet: &Wallet, from: u64) -> u64 {
        let len = wallet.finality_watch_epochs().unwrap();
        for epoch in from..from + len {
            wallet.note_finality_duty(epoch).unwrap();
        }
        from + len
    }

    /// ADR 0120: the long watch lasts LONG_WATCH_EPOCHS plus the draw's
    /// extra, epochs with a vote due only, and the next usual watch is
    /// usual again.
    #[test]
    fn the_long_watch_is_longer_and_only_for_its_own_start() {
        let (_dir, wallet) = fast_wallet();
        wallet.begin_long_finality_watch(10, 8).unwrap();
        assert!(wallet.finality_watch_is_long().unwrap());
        let len = wallet.finality_watch_epochs().unwrap();
        assert!((LONG_WATCH_EPOCHS..=LONG_WATCH_EPOCHS + DOPPELGANGER_EXTRA_MAX).contains(&len));
        // Past the usual watch's length: still watching.
        let usual_end = 10 + DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX;
        for epoch in 10..usual_end {
            wallet.note_finality_duty(epoch).unwrap();
        }
        assert!(matches!(
            wallet.finality_signing(usual_end).unwrap(),
            FinalitySigning::Watching(_)
        ));
        let on = watch_through(&wallet, 10);
        assert_eq!(on, 10 + len);
        assert_eq!(wallet.finality_signing(on).unwrap(), FinalitySigning::On);
        // The next start's watch is the usual one.
        wallet.begin_finality_watch(on + 1, on).unwrap();
        assert!(!wallet.finality_watch_is_long().unwrap());
        assert!(
            wallet.finality_watch_epochs().unwrap() <= DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX
        );
    }

    /// ADR 0120, review: a long watch stopped by a conflicting branch
    /// leaves nothing that counts toward signing.
    #[test]
    fn a_stopped_long_watch_counts_for_nothing() {
        let (_dir, wallet) = fast_wallet();
        wallet.begin_long_finality_watch(10, 8).unwrap();
        for epoch in 10..10 + LONG_WATCH_EPOCHS + DOPPELGANGER_EXTRA_MAX {
            wallet.note_finality_duty(epoch).unwrap();
        }
        let end = 10 + LONG_WATCH_EPOCHS + DOPPELGANGER_EXTRA_MAX;
        assert_eq!(wallet.finality_signing(end).unwrap(), FinalitySigning::On);
        wallet.stop_long_finality_watch().unwrap();
        assert!(!wallet.finality_watch_is_long().unwrap());
        assert!(matches!(
            wallet.finality_signing(end).unwrap(),
            FinalitySigning::Watching(_)
        ));
        // Duties noted without a new watch begun don't end one either.
        for epoch in end..end + DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX + 2 {
            wallet.note_finality_duty(epoch).unwrap();
        }
        let later = end + DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX + 2;
        assert!(matches!(
            wallet.finality_signing(later).unwrap(),
            FinalitySigning::Watching(_)
        ));
        // A new watch begins afresh.
        wallet.begin_finality_watch(later, later - 1).unwrap();
        let len = wallet.finality_watch_epochs().unwrap();
        assert!(len <= DOPPELGANGER_EPOCHS + DOPPELGANGER_EXTRA_MAX);
    }

    /// Pentest F-19: a `wallet.db` put back from a backup has forgotten
    /// the votes signed after it. The mark in the safety file still knows
    /// them, so a different vote for one of those targets is refused, and
    /// the floor goes in at every start, not only into an empty record.
    #[test]
    fn a_database_put_back_cannot_sign_against_votes_it_forgot() {
        let (_dir, wallet) = fast_wallet();
        wallet.begin_finality_watch(10, 8).unwrap();
        let on = watch_through(&wallet, 10);
        assert!(wallet
            .sign_finality_vote(&finality_vote(on, 9, 1), on)
            .unwrap()
            .is_some());
        // The database as it was before that vote.
        wallet
            .db
            .execute(
                "DELETE FROM ffg_signed WHERE target_epoch = ?1",
                params![epoch_i64(on)],
            )
            .unwrap();
        // A second, different vote for the same target: a double vote.
        assert!(wallet
            .sign_finality_vote(&finality_vote(on, 9, 2), on)
            .unwrap()
            .is_none());
        // Nor a vote whose source goes back below one already used.
        assert!(wallet
            .sign_finality_vote(&finality_vote(on + 1, 8, 3), on + 1)
            .unwrap()
            .is_none());
        // A later vote that contradicts nothing is still signed.
        assert!(wallet
            .sign_finality_vote(&finality_vote(on + 1, 9, 4), on + 1)
            .unwrap()
            .is_some());

        // The next start puts a floor in, though the record isn't empty.
        let next = on + 5;
        wallet.begin_finality_watch(next, on).unwrap();
        let floor: Vec<u8> = wallet
            .db
            .query_row(
                "SELECT data FROM ffg_signed WHERE target_epoch = ?1",
                params![epoch_i64(next)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(floor, FLOOR_ROW);
        let mark = wallet.safety_state().unwrap().finality_mark().unwrap();
        assert_eq!((mark.target, mark.source), (next, on));
    }

    /// Review L1: a safety state loaded before the mark rose, and saved
    /// after, used to write the lower mark back. Saving keeps the higher
    /// mark already on disk.
    #[test]
    fn saving_an_older_safety_state_never_lowers_the_finality_mark() {
        let (_dir, wallet) = fast_wallet();
        let stale = wallet.load_safety().unwrap();
        assert_eq!(stale.finality_mark(), None);
        wallet.begin_finality_watch(10, 8).unwrap();
        wallet.save_safety(&stale).unwrap();
        let mark = wallet.safety_state().unwrap().finality_mark().unwrap();
        assert_eq!((mark.target, mark.source), (10, 8));
    }

    /// Review L2: the export held only the database's votes, so with a
    /// database put back from a backup it left out the votes only the mark
    /// still knows. Now the mark goes in as a floor entry, and taking the
    /// export back in restores the protection.
    #[test]
    fn the_signing_history_export_carries_the_mark_as_a_floor() {
        let (_dir, wallet) = fast_wallet();
        wallet.begin_finality_watch(10, 8).unwrap();
        let on = watch_through(&wallet, 10);
        assert!(wallet
            .sign_finality_vote(&finality_vote(on, 9, 1), on)
            .unwrap()
            .is_some());
        // Nothing to add while the database holds everything.
        let full: serde_json::Value =
            serde_json::from_str(&wallet.export_signing_history().unwrap()).unwrap();
        let votes = full["data"][0]["signed_attestations"].as_array().unwrap();
        assert_eq!(votes.len(), 2);
        // The database put back from before the vote and the floor.
        wallet.db.execute("DELETE FROM ffg_signed", []).unwrap();
        let json = wallet.export_signing_history().unwrap();
        let exported: serde_json::Value = serde_json::from_str(&json).unwrap();
        let votes = exported["data"][0]["signed_attestations"]
            .as_array()
            .unwrap();
        assert_eq!(votes.len(), 1);
        assert_eq!(votes[0]["target_epoch"], on.to_string());
        assert_eq!(votes[0]["source_epoch"], "9");
        assert!(votes[0].get("signing_root").is_none());
        // Taken back in, the vote it stands for can't be contradicted.
        assert_eq!(wallet.import_signing_history(&json, on).unwrap(), (1, on));
        assert!(wallet
            .sign_finality_vote(&finality_vote(on, 9, 2), on)
            .unwrap()
            .is_none());
    }

    /// ADR 0086 item 16: the floor entry could share its target with a
    /// database row, giving two rows for one target. The export holds each
    /// target once, keeps the real vote, and moves the floor one target up,
    /// so a strict EIP-3076 importer refuses everything this wallet would.
    #[test]
    fn the_signing_history_export_holds_each_target_once() {
        let (_dir, wallet) = fast_wallet();
        wallet.begin_finality_watch(10, 8).unwrap();
        let on = watch_through(&wallet, 10);
        assert!(wallet
            .sign_finality_vote(&finality_vote(on, 9, 1), on)
            .unwrap()
            .is_some());
        // A real vote (source 7) at the target where the mark (source 9)
        // also stands, as a database put back from a backup can leave it.
        wallet
            .db
            .execute(
                "UPDATE ffg_signed SET source_epoch = 7 WHERE target_epoch = ?1",
                params![epoch_i64(on)],
            )
            .unwrap();
        let exported: serde_json::Value =
            serde_json::from_str(&wallet.export_signing_history().unwrap()).unwrap();
        let votes: Vec<(u64, u64, bool)> = exported["data"][0]["signed_attestations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                let epoch = |k: &str| v[k].as_str().unwrap().parse::<u64>().unwrap();
                (
                    epoch("source_epoch"),
                    epoch("target_epoch"),
                    v.get("signing_root").is_some(),
                )
            })
            .collect();
        // Each target once.
        let targets: BTreeSet<u64> = votes.iter().map(|v| v.1).collect();
        assert_eq!(targets.len(), votes.len());
        // The real vote stays, with its signing root; the floor moved up.
        assert!(votes.contains(&(7, on, true)));
        assert!(votes.contains(&(9, on + 1, false)));

        // An importer applying EIP-3076's conditions to the list: refuse
        // a source below the lowest source, a target at or below the lowest
        // target, a second vote for a target, and a surround either way.
        let importer_refuses = |source: u64, target: u64| {
            let min_source = votes.iter().map(|v| v.0).min().unwrap();
            let min_target = votes.iter().map(|v| v.1).min().unwrap();
            source < min_source
                || target <= min_target
                || votes.iter().any(|&(s, t, _)| {
                    t == target || (source < s && t < target) || (s < source && target < t)
                })
        };
        // The real (7, on) surrounds (8, on - 1): this wallet refuses it,
        // and so must an importer of its export.
        assert!(importer_refuses(8, on - 1));
        assert!(wallet
            .sign_finality_vote(&finality_vote(on - 1, 8, 5), on)
            .unwrap()
            .is_none());
        // The floor at its own target would refuse (8, on + 2) by surround;
        // moved up, it still does.
        assert!(importer_refuses(8, on + 2));
        // A vote that contradicts nothing is still allowed.
        assert!(!importer_refuses(9, on + 2));
    }

    /// Review of F-27: every chat payment request marked a fresh address
    /// used, paid or not, so past [`LOOKAHEAD`] unpaid requests a payment
    /// to a later one was out of a restore's sight. Now at most
    /// [`MAX_OPEN_REQUESTS`] are open past the last paid address; after
    /// that they come round again in turn.
    #[test]
    fn unpaid_requests_never_open_a_gap_a_restore_cannot_cross() {
        let (_dir, mut wallet) = plan_wallet(&[]);
        let given: Vec<String> = (0..MAX_OPEN_REQUESTS + 5)
            .map(|_| wallet.request_address().unwrap().address)
            .collect();
        let fresh: std::collections::BTreeSet<&String> =
            given[..MAX_OPEN_REQUESTS].iter().collect();
        assert_eq!(fresh.len(), MAX_OPEN_REQUESTS);
        // Past the cap the open ones come round in turn, not one for all.
        let reused: std::collections::BTreeSet<&String> =
            given[MAX_OPEN_REQUESTS..].iter().collect();
        assert_eq!(reused.len(), 5);
        assert!(reused.iter().all(|a| fresh.contains(a)));
        let used: u32 = wallet
            .db
            .query_row(
                "SELECT COUNT(*) FROM addresses WHERE chain = ?1 AND used = 1",
                params![KeyChain::Receive.number()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(used as usize, MAX_OPEN_REQUESTS);
        // The Receive screen's address comes after them, still in reach.
        assert!(!given.contains(&wallet.receive_address().unwrap()));
        const { assert!(MAX_OPEN_REQUESTS < LOOKAHEAD as usize) };
    }

    /// Home's "earned today" and "earned this week": every reward row in
    /// the window, however many there are (Home used to add up its listed
    /// page, which stops at 100 rows), and nothing else.
    #[test]
    fn rewards_received_since_sums_every_reward_in_the_window() {
        let (_dir, mut wallet) = fast_wallet();
        let now: u64 = 1_900_000_000;
        let hour = 3_600;
        let day = 24 * hour;
        let mut tag = 0u32;
        let mut height = 1u64;
        // One history row (and its coin when `coinbase`); `None` height is
        // a transaction not in a block.
        let mut put = |time: u64,
                       received: i64,
                       sent: i64,
                       label: Option<&str>,
                       coinbase: bool,
                       in_block: bool| {
            tag += 1;
            let mut txid = [0u8; 32];
            txid[..4].copy_from_slice(&tag.to_le_bytes());
            let h = in_block.then_some(height);
            height += 1;
            wallet
                .db
                .execute(
                    "INSERT INTO history (txid, height, time, received, sent, label)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![txid.to_vec(), h, time as i64, received, sent, label],
                )
                .unwrap();
            if coinbase {
                wallet
                    .db
                    .execute(
                        "INSERT INTO coins (txid, vout, amount, lock, height, coinbase, kind, output)
                         VALUES (?1, 0, ?2, ?3, ?4, 1, 0, X'')",
                        params![txid.to_vec(), received, vec![7u8; 32], h.unwrap_or(0)],
                    )
                    .unwrap();
            }
            h
        };

        // 130 mining rewards an hour apart (more than Home's page of 100),
        // each a different amount, the newest at `now`.
        let mined = |i: u64| 250_000_000 + i as i64 * 1_000;
        for i in 0..130u64 {
            put(now - i * hour, mined(i), 0, None, true, true);
        }
        // 20 staking rewards two hours apart (label "reward", no coinbase).
        let staked = |i: u64| 1_000_000 + i as i64 * 7;
        for i in 0..20u64 {
            put(
                now - 30 * 60 - i * 2 * hour,
                staked(i),
                0,
                Some("reward"),
                false,
                true,
            );
        }
        // Never counted: a reward eight days old, a payment from someone, a
        // payment out, and a "reward" row not in any block.
        put(now - 8 * day, 999_999_999, 0, None, true, true);
        put(now - hour, 777_777_777, 0, None, false, true);
        put(now - hour, 5_000, 888_888_888, None, false, true);
        put(now - hour, 666_666_666, 0, Some("reward"), false, false);

        // Hand sums: mining rewards i with i * hour <= window, staking
        // rewards with 30 min + i * 2 h <= window.
        let hand = |window: u64| -> u64 {
            let m: i64 = (0..130u64).filter(|i| i * hour <= window).map(mined).sum();
            let s: i64 = (0..20u64)
                .filter(|i| 30 * 60 + i * 2 * hour <= window)
                .map(staked)
                .sum();
            (m + s) as u64
        };
        let day_total = wallet.rewards_received_since(now - day).unwrap();
        let week_total = wallet.rewards_received_since(now - 7 * day).unwrap();
        assert_eq!(day_total.units(), hand(day));
        assert_eq!(week_total.units(), hand(7 * day));
        // The window's start is in it: the reward exactly 24 h old counts.
        assert_eq!(
            hand(day) - hand(day - 1),
            mined(24) as u64,
            "the hand sum takes the 24-hour-old reward in"
        );

        // The same figure as reading every row of the history the way Home
        // read its list (in a block: a reward row is deleted with its block,
        // never left without one, so Home never had to check); and Home's
        // old reading, of the newest 100 only, came up short.
        let home_sum = |entries: &[HistoryEntry], since: u64| -> u64 {
            entries
                .iter()
                .filter(|e| e.height.is_some())
                .filter(|e| !e.is_outgoing() && (e.mined || e.staking_reward) && e.time >= since)
                .map(|e| e.amount().units())
                .sum()
        };
        let all = wallet.history(u32::MAX).unwrap();
        assert!(all.iter().filter(|e| e.mined || e.staking_reward).count() > 100);
        assert_eq!(home_sum(&all, now - 7 * day), week_total.units());
        assert_eq!(home_sum(&all, now - day), day_total.units());
        let page = wallet.history(100).unwrap();
        assert!(home_sum(&page, now - 7 * day) < week_total.units());

        // A new reward block lands: both figures go up by exactly it.
        let newest = put(now + 60, 260_000_000, 0, None, true, true).unwrap();
        assert_eq!(
            wallet.rewards_received_since(now - day).unwrap().units(),
            hand(day) + 260_000_000
        );
        assert_eq!(
            wallet
                .rewards_received_since(now - 7 * day)
                .unwrap()
                .units(),
            hand(7 * day) + 260_000_000
        );
        // The window moves on an hour: the oldest reward in it drops out.
        assert_eq!(
            wallet
                .rewards_received_since(now + hour - day)
                .unwrap()
                .units(),
            hand(day) + 260_000_000 - mined(24) as u64
        );

        // That block taken back (a reorg, or cancelled by stakers): its
        // reward is no longer counted, and nothing else changes.
        wallet.rollback_from(newest).unwrap();
        assert_eq!(
            wallet.rewards_received_since(now - day).unwrap().units(),
            hand(day)
        );
        assert_eq!(
            wallet
                .rewards_received_since(now - 7 * day)
                .unwrap()
                .units(),
            hand(7 * day)
        );
    }

    /// History at rest (ADR 0122): a wallet folder as 0.1.8 left it (plain
    /// `wallet.db`, wallet file format 2) opens with its database encrypted
    /// in place and nothing lost; once marked (format 3), a plain database put in its
    /// place stops the unlock and is left untouched (it would be someone
    /// else's history, and the real one holds the finality signing record).
    #[cfg(feature = "at-rest")]
    #[test]
    fn a_wallet_from_before_at_rest_encryption_is_migrated_then_refuses_plain() {
        let (dir, mut wallet) = fast_wallet();
        let password = "a password";
        assert!(
            wallet.history_sealed(),
            "a new wallet is encrypted from the start"
        );
        let db_path = dir.path().join(DB_FILE);
        assert!(!crate::at_rest::is_plain_sqlite(&db_path).unwrap());
        // Something of the wallet's own to find again.
        wallet.set_meta("probe", b"kept").unwrap();
        let at_rest = wallet.at_rest().clone();
        drop(wallet);

        // The folder as an older build left it.
        let plain = dir.path().join("plain.db");
        crate::at_rest::decrypt_for_tests(&at_rest, &db_path, &plain);
        std::fs::rename(&plain, &db_path).unwrap();
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.path().join(format!("{DB_FILE}{suffix}")));
        }
        assert!(crate::at_rest::is_plain_sqlite(&db_path).unwrap());
        let keystore_path = dir.path().join(KEYSTORE_FILE);
        keystore::rewrite_as_format(&keystore_path, password, Network::Regtest, 2);

        // Opened: encrypted where it lay, the same wallet.
        let mut wallet = Wallet::open(dir.path(), Network::Regtest, password).unwrap();
        assert!(
            !wallet.history_sealed(),
            "not marked until the caller says so"
        );
        assert!(!crate::at_rest::is_plain_sqlite(&db_path).unwrap());
        assert_eq!(wallet.meta("probe").unwrap().as_deref(), Some(&b"kept"[..]));
        // Marking needs the right password, and then sticks.
        assert!(wallet.mark_history_sealed("not the password").is_err());
        assert!(!wallet.history_sealed());
        wallet.mark_history_sealed(password).unwrap();
        assert!(wallet.history_sealed());
        drop(wallet);
        let wallet = Wallet::open(dir.path(), Network::Regtest, password).unwrap();
        assert!(wallet.history_sealed());
        assert_eq!(wallet.meta("probe").unwrap().as_deref(), Some(&b"kept"[..]));
        let at_rest = wallet.at_rest().clone();
        drop(wallet);

        // A plain database put in its place now stops the unlock, untouched.
        let real = std::fs::read(&db_path).unwrap();
        crate::at_rest::decrypt_for_tests(&at_rest, &db_path, &plain);
        std::fs::rename(&plain, &db_path).unwrap();
        let planted = std::fs::read(&db_path).unwrap();
        assert!(matches!(
            Wallet::open(dir.path(), Network::Regtest, password),
            Err(WalletError::Corrupt(_))
        ));
        assert_eq!(std::fs::read(&db_path).unwrap(), planted);
        // The real one put back opens again.
        std::fs::write(&db_path, &real).unwrap();
        assert!(Wallet::open(dir.path(), Network::Regtest, password).is_ok());
    }
}
