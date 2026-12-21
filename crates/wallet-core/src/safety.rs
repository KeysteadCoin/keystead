//! Spending safety (docs/design/wallet-safety.md Part 2; ADRs 0013, 0016,
//! 0019).
//!
//! Protects people who are being rushed or scammed:
//! - a **sending limit**: at most `daily_limit` leaves the wallet in any 24
//!   hours;
//! - a **24-hour wait** on large payments to addresses this wallet has not
//!   paid before (and seen confirmed at least a day ago), kept as an
//!   unsigned intent and signed only when the wait ends;
//! - settings that make things **stricter apply at once**, and settings that
//!   make things **looser wait 24 hours** and need the password.
//!
//! None of this stops someone who has the recovery words, or the password
//! and the wallet files (which together give the words): they can use any
//! other wallet. It guards against pressure, mistakes, and being talked
//! through the app by a scammer.
//!
//! **Time.** The wallet keeps the chain's time (inside this encrypted file,
//! so it cannot be edited): the median time of the last 11 blocks synced,
//! so one block stamped far ahead can't move it, and it goes down again if
//! a reorganisation undoes blocks (pentest F-21).
//! - The 24-hour window is measured on `min(computer clock, chain time +
//!   2 hours)`, and payments are recorded at the later of that and the
//!   chain time, so moving the computer's clock either way cannot age
//!   payments out early. (A clock running ahead can shorten the window by
//!   at most the 2-hour slack: the limit then covers any 22 hours.)
//! - A wait ends only when both the computer's clock and the chain time
//!   have reached it. Waits are started from the later of the two, so
//!   setting the clock back cannot shorten them either.
//!
//! **Storage.** `safety.json`, separate from `wallet.db` (which holds no
//! secrets and can be rebuilt). It is encrypted and authenticated with
//! XChaCha20-Poly1305 under a key derived from the recovery phrase's seed
//! with HKDF-SHA-256, so it cannot be read or quietly edited without the
//! phrase. If it disappears from a wallet that had one, sending pauses for
//! 24 hours ([`SafetyState::after_reset`]), so deleting it never loosens
//! anything at once. "Had one" is promised by the wallet file itself
//! (format 2, ADR 0052), so deleting the database too doesn't help.
//!
//! **Older copies (pentest F-18).** Each save bumps a counter inside the
//! file, and the wallet pins the latest value in its database, under an
//! HMAC keyed from the seed (so a pin can be removed, but not forged or
//! edited to a lower number). A copy whose counter is below the pin, or a
//! counted file whose pin is gone, is treated as a reset (the 24-hour
//! pause), never taken as it is.
//!
//! Known limits (review of F-18): this catches a file put back on its own,
//! not a rollback of the pin as well. Both live in the same folder, and
//! every pin ever written stays valid, so someone who kept an earlier
//! (file, pin) pair can put both back, returning the safety settings to
//! **any earlier pinned state**; a copy of the whole wallet folder put
//! back works the same way. And with the pin row deleted, a file from
//! before the counter existed (generation 0) is taken as it is: nothing
//! that survives deleting the row records that a counted file was ever
//! written. Nothing outside the folder remembers, so neither can be
//! detected here; the history floor still limits what a rollback gains.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use keystead_common::Amount;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

const FORMAT_VERSION: u32 = 2;
const HKDF_INFO: &[u8] = b"keystead/wallet-safety/v1";
/// The key for the generation pinned outside the file (pentest F-18): a
/// key of its own, not the file's.
const HKDF_PIN_INFO: &[u8] = b"keystead/wallet-safety-pin/v1";
const DAY: u64 = 24 * 60 * 60;
/// How long loosening a setting, or a large send to a new address, waits.
pub const SAFETY_WAIT_SECS: u64 = DAY;
/// How far the computer's clock may run ahead of the chain before the
/// window stops following it (block timestamps drift, and the wallet may be
/// a little behind).
const CHAIN_SLACK_SECS: u64 = 2 * 60 * 60;
const KSTD: u64 = 100_000_000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SafetyError {
    #[error(
        "this would go over your sending limit; you can still send {left} in the next 24 hours"
    )]
    OverLimit { left: Amount },
    #[error("large payments to a new address wait 24 hours; schedule this payment instead")]
    NeedsWait,
    #[error("sending is paused for 24 hours because the safety settings were reset")]
    Paused { until: u64 },
    #[error("that scheduled payment was not found")]
    NoSuchScheduled,
    #[error(
        "that scheduled payment's 24-hour wait has not ended yet (the wallet must also be synced)"
    )]
    NotReady,
    #[error("the wallet has not synced yet; try again once it has")]
    NotSynced,
    #[error("the safety settings file is damaged or was changed outside this wallet")]
    Tampered,
    /// The dollar bucket (ADR 0090 #11): `left` in millionths of a dollar.
    #[error(
        "this would go over your daily sending limit for other coins; about ${} can still \
         be sent in the next 24 hours",
        left.0 / 1_000_000
    )]
    OverUsdLimit { left: MicroUsd },
    /// No price of this coin was ever seen: the send can't be valued
    /// against the dollar limit (ADR 0090 #12), so it isn't made.
    #[error("no price for this coin has loaded yet, so the sending limit can't be checked; check that price updates are on, then try again once prices load")]
    NoPrice,
    /// A scheduled send made for more than was scheduled (review M4): the
    /// wait covered the scheduled amount only.
    #[error("that is more than the scheduled payment; schedule the larger amount instead")]
    MoreThanScheduled,
    /// More than [`MAX_NEW_SWAP_COUNTERS`] swaps set up in 24 hours
    /// (ADR 0093, pentest P-3).
    #[error("too many swaps were set up today; try again tomorrow")]
    TooManySwapNumbers,
    /// [`MAX_UNLOCKED_SWAP_COUNTERS`] swaps set up since the last one that
    /// locked anything, each kept by its record (review of ADR 0093).
    #[error(
        "too many swaps were set up that never went ahead, so a new one can't be set up \
         safely; finish or end the open ones first"
    )]
    TooManyFailedSwaps,
    #[error("could not read or write the safety settings: {0}")]
    Io(String),
}

/// What the user chose. `None` means "off": no limit, or no wait.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SafetySettings {
    #[serde(with = "opt_units")]
    pub daily_limit: Option<Amount>,
    #[serde(with = "opt_units")]
    pub large_send: Option<Amount>,
}

impl Default for SafetySettings {
    /// ADR 0016, counted in KSTD until the market gives a price: 1,000 KSTD
    /// a day, and 100 KSTD or more counts as large (ADR 0086: lowered from
    /// 500, so a bypassed or talked-through approval loses less). Saved
    /// settings are kept; only new wallets start here.
    fn default() -> Self {
        SafetySettings {
            daily_limit: Some(Amount::from_units(1_000 * KSTD)),
            large_send: Some(Amount::from_units(100 * KSTD)),
        }
    }
}

/// `None` is infinitely loose.
fn looser(new: Option<Amount>, old: Option<Amount>) -> bool {
    match (new, old) {
        (None, None) => false,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(n), Some(o)) => n > o,
    }
}

fn stricter_of(a: Option<Amount>, b: Option<Amount>) -> Option<Amount> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => Some(x.min(y)),
    }
}

/// A large payment to a new address, waiting out its 24 hours. It is an
/// intent only: nothing is signed until the wait ends. Its amount is held
/// against the limit from when it is scheduled.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduledSend {
    pub id: u64,
    pub address: String,
    #[serde(with = "units")]
    pub amount: Amount,
    pub created_at: u64,
    pub ready_at: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingChange {
    pub settings: SafetySettings,
    pub effective_at: u64,
}

/// One amount counted against the limit: a payment signed at `time`, to
/// the lock `to`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Spend {
    id: u64,
    time: u64,
    #[serde(with = "units")]
    amount: Amount,
    to: [u8; 32],
    /// Signed off as to a known address (the dev fund, the wallet's own,
    /// an address paid before) or after its wait: not counted toward the
    /// total that makes a send to a new address large (Block 2 A2-b).
    /// False in files from before it, which only counts more.
    #[serde(default)]
    known: bool,
}

/// A payment this wallet signed to `to` at `time`. Kept (encrypted) so
/// that whether an address was really paid before does not depend on the
/// editable wallet database alone.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Paid {
    to: [u8; 32],
    time: u64,
}

/// Payments remembered for `Paid`; the oldest are dropped beyond this.
const MAX_PAID: usize = 4_096;

/// Everything kept in `safety.json`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SafetyState {
    pub settings: SafetySettings,
    pub pending: Option<PendingChange>,
    spends: Vec<Spend>,
    paid: Vec<Paid>,
    pub scheduled: Vec<ScheduledSend>,
    next_id: u64,
    /// Latest block time this wallet has synced.
    chain_time: u64,
    /// Sending is paused until then (after the file was reset).
    pub paused_until: Option<u64>,
    /// The pause's 24 hours start from the first block synced after the
    /// reset, not from the computer's clock, which could have been set
    /// back first.
    #[serde(default)]
    pause_from_sync: bool,
    /// The family-recovery split, if any (ADR 0025). Names and ticks only.
    #[serde(default)]
    pub family: Option<crate::family::FamilyRecord>,
    /// How many times this wallet's chat store has been opened (ADR 0039):
    /// kept here, outside the chat file, so an older copy of it put back
    /// is refused.
    #[serde(default)]
    pub chat_generation: Option<u64>,
    /// Inheritance plans of this wallet's whose end is in a block (ADR
    /// 0051): kept here too, so deleting the end note from the wallet
    /// database can't bring a plan back.
    #[serde(default)]
    pub ended_plans: Vec<u32>,
    /// Claim codes of inheritances this wallet is heir to (ADR 0051). Kept
    /// here, authenticated, because a code edited into the wallet database
    /// could show someone else's coins as money coming to this wallet.
    #[serde(default)]
    pub claims: Vec<String>,
    /// Bumped by every save (pentest F-18). The wallet pins the latest one
    /// outside this file ([`SafetyStore::pin`]), so an older copy put back
    /// is recognised, and treated as a reset, rather than loosening the
    /// settings at once. 0 in files from before the counter.
    #[serde(default)]
    generation: u64,
    /// The highest finality target and source epochs this wallet has
    /// signed, or set as a floor (pentest F-19): authenticated here, so a
    /// `wallet.db` put back from a backup, which has forgotten later votes,
    /// can't let it sign a vote that contradicts one of them.
    #[serde(default)]
    finality_mark: Option<FinalityMark>,
    /// The dollar bucket for coins other than KSTD (ADR 0090 #11, #12).
    /// Files from before it load with its defaults.
    #[serde(default)]
    pub usd: UsdBucket,
    /// One past the highest swap counter this wallet has handed out or
    /// found (ADR 0090, review H1). Kept here, sealed, as well as in
    /// `wallet.db`: a counter used twice would reuse a maker's secret.
    #[serde(default)]
    swap_next: u32,
    /// Counters a swap lock was made under: never a second lock under one
    /// (review H1). A few per swap at most, so small.
    #[serde(default)]
    swap_locked: Vec<u32>,
    /// When each recent new swap counter was handed out (by the safety
    /// clock): at most [`MAX_NEW_SWAP_COUNTERS`] a day, so counters burned
    /// without a swap can't push a real one past a restore's scan (ADR
    /// 0093, pentest P-3).
    #[serde(default)]
    swap_handed_out: Vec<u64>,
    /// Counters handed out above the highest one locked: at most
    /// [`MAX_UNLOCKED_SWAP_COUNTERS`], however many days pass (review of
    /// ADR 0093's fixes).
    #[serde(default)]
    swap_unlocked: Vec<u32>,
    /// The keychain install this file was last pinned on (ADR 0086 #17,
    /// [`crate::rollback`]): a pin missing from that very keychain was
    /// deleted, not never made. Sealed, so it can't be edited to look like
    /// another computer's.
    #[serde(default)]
    pinned_on: Option<String>,
    /// This folder's ID in the rollback pin (ADR 0086 #17): each folder of
    /// one wallet has its own generation there, and a copy of a folder put
    /// back keeps its ID. Made at the first pinned save.
    #[serde(default)]
    folder: Option<String>,
    /// The user's own Monero node, when one is in use (Advanced mode;
    /// how XMR reaches nodes on mainnet is still open): believed alone, so
    /// kept here, sealed, where it can't be edited unnoticed (XMR review
    /// #3). `None`: the pinned
    /// public nodes.
    #[serde(default)]
    xmr_own_node: Option<String>,
    /// A change to another own node waiting out its 24 hours: a loosening.
    #[serde(default)]
    xmr_own_node_pending: Option<PendingXmrNode>,
}

/// An own Monero node chosen, in use from `effective_at` (XMR review #3).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingXmrNode {
    pub url: String,
    pub effective_at: u64,
}

/// New swap counters a day (ADR 0093): well past any person's need.
pub const MAX_NEW_SWAP_COUNTERS: usize = 10;

/// Counters handed out and not locked, above the highest lock (review of
/// ADR 0093). Unused ones are given again first, so only swaps that were set up
/// and failed (each with its record) add up here. With a restored wallet's
/// one jump of [`crate::wallet::SWAP_COUNTER_LOOKAHEAD`] (100), the next
/// real lock is at most 600 past the last: inside the scan's reach
/// (`swap_scan_bound`, 601).
pub const MAX_UNLOCKED_SWAP_COUNTERS: usize = 500;

/// A dollar amount in millionths of a US dollar.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct MicroUsd(pub u64);

impl MicroUsd {
    pub const ZERO: MicroUsd = MicroUsd(0);

    /// Whole dollars.
    pub const fn dollars(n: u64) -> Self {
        MicroUsd(n.saturating_mul(USD))
    }

    fn saturating_add(self, other: MicroUsd) -> MicroUsd {
        MicroUsd(self.0.saturating_add(other.0))
    }

    fn saturating_sub(self, other: MicroUsd) -> MicroUsd {
        MicroUsd(self.0.saturating_sub(other.0))
    }

    /// From a caller's `u128`, capped (no real send comes near 2^64
    /// millionths of a dollar).
    fn capped(value: u128) -> MicroUsd {
        MicroUsd(u64::try_from(value).unwrap_or(u64::MAX))
    }
}

const USD: u64 = 1_000_000;

/// A price older than this still values a send, but the app says the send
/// was counted at the last known price (ADR 0090 #12).
pub const FRESH_PRICE_SECS: u64 = 60 * 60;

/// A price older than this is out of date: sends count at twice it (ADR
/// 0090 #12). An hour since Block 2 A1-b (owner, 2026-12-05; it was a
/// day): between an hour and a day, a real rise in price went uncounted.
pub const OUT_OF_DATE_SECS: u64 = FRESH_PRICE_SECS;

/// While a coin has less price history than this in the wallet (a new
/// wallet, a restore, a reset safety file), sends of it count at twice the
/// price (Block 2 A1-a, owner 2026-12-05; N still a proposal): the first
/// price seen has nothing to be checked against.
pub const SHORT_PRICE_HISTORY_SECS: u64 = 3 * DAY;

/// [`PriceMark::first_seen`] for a coin first priced before the chain clock
/// was set: its history counts as short until a later price dates it.
const UNDATED: u64 = 1;

/// The least each coin is counted at, in millionths of a dollar per whole
/// coin, shipped with each release (Block 2 A1-a): a spoofed low first
/// price, or one kept up long enough to age out the real highs, can't
/// count below it. About half the price when the release is cut; refreshed
/// by the release checklist (set 2026-12-05 from rough quotes: BTC ~$44k,
/// ETH ~$1.4k, SOL ~$57, LTC ~$46, DOGE ~$0.05, XMR $370-$590 by
/// sources that disagree, so its floor is half the lower).
const PRICE_FLOORS: &[(&str, u64)] = &[
    ("BTC", 20_000 * USD),
    ("LTC", 20 * USD),
    ("XMR", 180 * USD),
    ("ETH", 600 * USD),
    ("SOL", 25 * USD),
    ("DOGE", 20_000),
    (USDC_ASSET, USDC_FLOOR_MICRO),
];

/// Tests price a coin and send at once, as most were written before
/// Block 2 A1-a: in them (this crate's, and others' through the
/// `test-util` feature, which no shipped build enables) a coin's first
/// price counts as long established,
/// unless a test asks for a fresh history ([`test_seam::with_fresh_history`]).
/// Outside tests a first price always starts a fresh history.
pub(crate) mod test_seam {
    #[cfg(any(test, feature = "test-util"))]
    thread_local! {
        static FRESH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    #[cfg(not(any(test, feature = "test-util")))]
    pub(crate) fn fresh_history() -> bool {
        true
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn fresh_history() -> bool {
        FRESH.with(|f| f.get())
    }

    /// Runs `f` with first prices starting a fresh history, as outside
    /// tests.
    #[cfg(test)]
    pub(crate) fn with_fresh_history<T>(f: impl FnOnce() -> T) -> T {
        FRESH.with(|c| c.set(true));
        let out = f();
        FRESH.with(|c| c.set(false));
        out
    }
}

/// [`PRICE_FLOORS`] for `asset`, or 0 for a coin without one.
pub fn price_floor(asset: &str) -> u64 {
    PRICE_FLOORS
        .iter()
        .find(|(a, _)| *a == asset)
        .map_or(0, |(_, floor)| *floor)
}

/// The wallet-wide settings (ADR 0090 #11): one daily limit and one
/// large-send threshold, in dollars, summed across every coin with a price.
/// KSTD keeps its own KSTD-amount settings until it has a market price.
/// `None` means off. The same rules as the KSTD settings: stricter applies
/// at once, looser waits 24 hours and needs the password.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsdSettings {
    pub daily_limit: Option<MicroUsd>,
    pub large_send: Option<MicroUsd>,
}

/// $1,000 in any 24 hours (ADR 0090 #11, owner 2026-10-27).
pub const DEFAULT_USD_DAILY_LIMIT: MicroUsd = MicroUsd::dollars(1_000);
/// $200 or more counts as large (ADR 0090 #11, owner 2026-10-27).
pub const DEFAULT_USD_LARGE_SEND: MicroUsd = MicroUsd::dollars(200);

impl Default for UsdSettings {
    fn default() -> Self {
        UsdSettings {
            daily_limit: Some(DEFAULT_USD_DAILY_LIMIT),
            large_send: Some(DEFAULT_USD_LARGE_SEND),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsdPendingChange {
    pub settings: UsdSettings,
    pub effective_at: u64,
}

/// One dollar amount counted against the dollar limit.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct UsdSpend {
    id: u64,
    time: u64,
    value: MicroUsd,
    /// [`usd_destination`] of the asset and address.
    to: [u8; 32],
    /// As [`Spend::known`]: to a known address, or after its wait.
    #[serde(default)]
    known: bool,
}

/// The latest price an asset was seen at, and when.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PriceMark {
    asset: String,
    /// Millionths of a dollar per whole coin.
    per_coin: u64,
    /// By the safety clock.
    time: u64,
    /// By the computer's clock, for the age the app shows only (0 in files
    /// from before it: unknown).
    #[serde(default)]
    seen_wall: u64,
    /// The highest price seen on each of the last [`HIGH_DAYS`] days (by
    /// the safety clock): sends count at the highest, so a fall in price,
    /// real or lied about, never loosens the dollar limit (ADR 0093,
    /// pentest P-1). Empty in files from before it.
    #[serde(default)]
    highs: Vec<DayHigh>,
    /// The sources disagreed after this price: sends count at twice the
    /// highest price until they agree again (ADR 0093).
    #[serde(default)]
    disputed: bool,
    /// When this coin was first priced here, by the safety clock (Block 2
    /// A1-a). 0 in files from before it: those wallets have had prices for
    /// a while, so their history counts as long enough.
    #[serde(default)]
    first_seen: u64,
}

/// The highest price seen on one day, `day` being the safety clock over
/// [`DAY`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct DayHigh {
    day: u64,
    per_coin: u64,
}

/// Sends count at the highest price of this many days back (owner,
/// ADR 0093). Kept by whole days of the safety clock, so today and the 7
/// before: up to a day more than 7, and less only by the slack that clock
/// may run ahead of the chain (2 hours).
const HIGH_DAYS: u64 = 7;

/// Raises `day`'s high to `per_coin` and forgets days over [`HIGH_DAYS`]
/// before `today`, leaving at most `HIGH_DAYS + 1` entries.
fn add_high(highs: &mut Vec<DayHigh>, day: u64, per_coin: u64, today: u64) {
    match highs.iter_mut().find(|h| h.day == day) {
        Some(h) => h.per_coin = h.per_coin.max(per_coin),
        None => highs.push(DayHigh { day, per_coin }),
    }
    highs.retain(|h| h.day.saturating_add(HIGH_DAYS) >= today);
    highs.sort_unstable_by_key(|h| h.day);
    // Days stamped ahead of `today` (a reorganised chain clock) can't grow
    // the list past its bound: the oldest go first.
    let excess = highs.len().saturating_sub(HIGH_DAYS as usize + 1);
    highs.drain(..excess);
}

/// A large send of another coin to a new address, waiting out its 24
/// hours: an intent only, nothing signed. Its dollar value at scheduling is
/// held against the dollar limit until it is sent or cancelled.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsdScheduledSend {
    pub id: u64,
    pub asset: String,
    pub address: String,
    /// In the coin's own base units (satoshis for BTC).
    pub amount_units: u64,
    pub value: MicroUsd,
    pub created_at: u64,
    pub ready_at: u64,
}

/// Everything the dollar bucket keeps (inside the encrypted safety file).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UsdBucket {
    #[serde(default)]
    pub settings: UsdSettings,
    #[serde(default)]
    pub pending: Option<UsdPendingChange>,
    #[serde(default)]
    spends: Vec<UsdSpend>,
    #[serde(default)]
    paid: Vec<Paid>,
    #[serde(default)]
    pub scheduled: Vec<UsdScheduledSend>,
    /// The latest price seen per asset, and when (by the safety clock):
    /// sends are valued at it however old (ADR 0090 #12). Files from
    /// before this rule also hold a `prices` list, ignored on load.
    #[serde(default)]
    latest: Vec<PriceMark>,
    /// The price feed is off: no new prices come in (ADR 0090 #12). Off is
    /// a loosening, so it takes effect only at `feed_off_at`.
    #[serde(default)]
    feed_off: bool,
    /// When a requested switch-off takes effect (24 hours, by both clocks).
    #[serde(default)]
    pub feed_off_at: Option<u64>,
    /// Payments of other coins this wallet signed off and sent, newest
    /// last: only these can be replaced (RBF), so a payment planted in an
    /// unsealed wallet file can't be re-signed past its wait (ADR 0093,
    /// pentest W-1).
    #[serde(default)]
    signed: Vec<SignedTx>,
    /// ETH and USDC payments signed here and not final yet.
    #[serde(default)]
    eth_pending: Vec<EthPending>,
    /// ETH and USDC payments signed here, kept after they are final too,
    /// for the Ethereum page's history (oldest first, at most
    /// [`MAX_ETH_SENT`]). Display only: nothing here feeds a balance, a
    /// nonce or a limit.
    #[serde(default)]
    eth_sent: Vec<EthSent>,
}

/// An ETH or USDC payment this wallet signed, for its history: what it was,
/// every version signed at its nonce (a speed-up or cancel is one more), and
/// once its nonce is final, which version was mined and what it cost.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EthSent {
    pub nonce: u64,
    /// "ETH" or "USDC".
    pub asset: String,
    /// The person paid (not the USDC contract).
    pub recipient: [u8; 20],
    /// In that asset's base units (wei, or USDC units).
    pub amount: u128,
    /// When it was signed (the computer's clock).
    pub signed_at: u64,
    /// Oldest first: the payment, then each speed-up or cancel.
    pub versions: Vec<EthSentVersion>,
    /// The version mined, once its nonce is final.
    #[serde(default)]
    pub mined: Option<EthMined>,
    /// No server had any version long after it was signed: dropped.
    #[serde(default)]
    pub dropped: bool,
    /// Its nonce is final, but none of its versions was mined: another
    /// payment from this account (another wallet with the same recovery
    /// phrase) took its place.
    #[serde(default)]
    pub taken_over: bool,
}

/// One transaction signed at a payment's nonce.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EthSentVersion {
    pub hash: [u8; 32],
    /// 0 ETH to this wallet in the payment's place.
    pub cancel: bool,
    /// The most its fee could be, in wei.
    pub max_fee: u128,
}

/// Which version of a payment was mined, and what it cost.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EthMined {
    pub hash: [u8; 32],
    pub block: u64,
    /// The fee paid, in wei: gas used × effective gas price.
    pub fee: u128,
    /// The network ran it; a failed one only cost its fee.
    pub success: bool,
}

impl EthSent {
    pub fn has(&self, hash: &[u8; 32]) -> bool {
        self.versions.iter().any(|v| &v.hash == hash)
    }

    /// Nothing more will be learnt about it.
    pub fn settled(&self) -> bool {
        self.mined.is_some() || self.taken_over || self.dropped
    }

    /// The version mined, if known.
    pub fn mined_version(&self) -> Option<&EthSentVersion> {
        let mined = self.mined.as_ref()?;
        self.versions.iter().find(|v| v.hash == mined.hash)
    }
}

/// Payments remembered for the history: a bound on the file's size (each is
/// at most [`MAX_ETH_REPLACEMENTS`] + 1 versions).
pub const MAX_ETH_SENT: usize = 500;

/// The dollar bucket's name for USDC, and the least it is counted at, in
/// millionths of a dollar (ADR 0098 #7).
pub const USDC_ASSET: &str = "USDC";
pub const USDC_FLOOR_MICRO: u64 = 1_000_000;

/// An ETH or USDC payment this wallet signed, kept until the finalized
/// block counts its nonce (ADR 0098; review of stage 3, M2): its nonce and
/// what it takes off the spendable amounts, and its signed bytes, so it can
/// be handed out again and a restart never reuses its nonce.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EthPending {
    pub nonce: u64,
    pub hash: [u8; 32],
    /// Wei: its amount (for ETH) plus its most possible fee.
    pub eth_out: u128,
    pub usdc_out: u64,
    pub raw: Vec<u8>,
    /// When it was signed (the computer's clock): a payment no server has
    /// seen for long is dropped only after a check, and its age is said.
    #[serde(default)]
    pub signed_at: u64,
    /// The payment's terms, so it can be shown, sped up or cancelled at
    /// the same nonce (stage 4b): "ETH" or "USDC", the person paid (not
    /// the USDC contract), the amount in that asset's base units, and the
    /// gas and fees offered. A gas limit of 0: from before these were kept,
    /// so it can't be replaced.
    #[serde(default)]
    pub asset: String,
    #[serde(default)]
    pub recipient: [u8; 20],
    #[serde(default)]
    pub amount: u128,
    #[serde(default)]
    pub gas_limit: u64,
    #[serde(default)]
    pub max_fee_per_gas: u128,
    #[serde(default)]
    pub tip: u128,
    /// Replaced by a cancel (0 ETH to this wallet at the same nonce): the
    /// original may still be the one mined.
    #[serde(default)]
    pub cancelled: bool,
    /// The hashes of the versions it replaced, oldest first: any of them
    /// may still be in the pools and be the one mined, so the payment is
    /// dropped only when no server has any (review of 4b, M1).
    #[serde(default)]
    pub replaced: Vec<[u8; 32]>,
}

impl EthPending {
    /// Every version of this payment: those it replaced, then the newest.
    pub fn versions(&self) -> impl Iterator<Item = &[u8; 32]> {
        self.replaced.iter().chain(std::iter::once(&self.hash))
    }
}

/// How many times one payment may be replaced: a bound on the record, and
/// far more than a fee spike needs.
pub const MAX_ETH_REPLACEMENTS: usize = 8;

/// The most ETH payments waiting to be final at once: past it, a new one
/// waits for the earlier ones (a bound on the file's size, and far more
/// than a person sends in 13 minutes).
pub const MAX_ETH_PENDING: usize = 16;

/// One payment signed off here, by its asset and transaction id.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct SignedTx {
    asset: String,
    txid: [u8; 32],
}

/// Payments remembered for replacing: far more than can be unconfirmed at
/// once. The oldest go first, and a forgotten one only can't be sped up.
const MAX_SIGNED_TXS: usize = 1_024;

/// The price a send of a coin is counted at (ADR 0090 #11, #12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsdPrice {
    /// The latest price: millionths of a dollar per whole coin.
    pub per_coin: u64,
    /// How long ago it was seen, by the safety clock.
    pub age_secs: u64,
    /// The highest price of the last 7 days, at least `per_coin`: what
    /// sends count at (ADR 0093).
    pub highest: u64,
    /// The sources disagree now: sends count at twice `highest`.
    pub disputed: bool,
    /// This release's least price for the coin ([`price_floor`]): sends
    /// never count below it (Block 2 A1-a).
    pub floor: u64,
    /// The coin has less than [`SHORT_PRICE_HISTORY_SECS`] of price history
    /// here: sends count at twice the price (Block 2 A1-a).
    pub short_history: bool,
}

impl UsdPrice {
    /// At most an hour old.
    pub fn is_fresh(&self) -> bool {
        self.age_secs <= FRESH_PRICE_SECS
    }

    /// More than an hour old, whatever the reason (offline, sources down,
    /// the feed off): sends count at twice this price (ADR 0090 #12; an
    /// hour since Block 2 A1-b).
    pub fn is_out_of_date(&self) -> bool {
        self.age_secs > OUT_OF_DATE_SECS
    }

    /// Counted at twice the price: out of date, the sources disagree, or
    /// too little price history yet.
    pub fn is_counted_double(&self) -> bool {
        self.disputed || self.is_out_of_date() || self.short_history
    }

    /// What a send counts at per whole coin: the highest of the last 7
    /// days' prices and the release's floor, or twice it once out of date,
    /// while the sources disagree (owner, ADR 0093) or while the coin's
    /// price history is short (Block 2 A1-a).
    pub fn counted_per_coin(&self) -> u64 {
        let highest = self.highest.max(self.per_coin).max(self.floor);
        if self.is_counted_double() {
            highest.saturating_mul(2)
        } else {
            highest
        }
    }
}

/// A send of a coin other than KSTD, as the dollar bucket judges it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsdSend<'a> {
    /// The coin's ticker ("BTC"); each coin's prices are kept apart.
    pub asset: &'a str,
    /// The destination as written on its chain.
    pub address: &'a str,
    /// What the recipient gets, in the coin's base units (without the
    /// fee). A scheduled send may later be made for at most this.
    pub amount_units: u64,
    /// The network fee, in the same units. The send is valued at
    /// `amount_units + fee_units`: everything that leaves the wallet.
    pub fee_units: u64,
    /// The coin's decimals (8 for BTC).
    pub decimals: u32,
    /// Its dollar value, or `None` to value it here at the latest price
    /// seen (ADR 0090 #12). Wallet code always passes `None` (review M3).
    pub usd_value: Option<u128>,
    /// The coin's own wallet shows a payment to this address confirmed at
    /// least a day ago. With this bucket's own record of having paid it a
    /// day ago, the address counts as known (as KSTD's rule, ADR 0019).
    pub confirmed_before: bool,
    /// What the coin's own history shows leaving in the last 24 hours, in
    /// dollars (a floor for the total, as KSTD's history floor), or zero.
    pub history_floor: MicroUsd,
}

/// The key a dollar-bucket destination is remembered by: SHA-256 of the
/// asset, a zero byte, and the address, so one coin's address never counts
/// as another's.
pub fn usd_destination(asset: &str, address: &str) -> [u8; 32] {
    use sha2::Digest;
    // One Ethereum address takes both ETH and USDC: it is one destination,
    // so a large payment can't be split between them to skip the wait
    // (review of ETH stage 3, L4).
    let asset = if asset == USDC_ASSET { "ETH" } else { asset };
    let mut h = Sha256::new();
    h.update(asset.as_bytes());
    h.update([0u8]);
    h.update(address.as_bytes());
    h.finalize().into()
}

fn looser_usd(new: Option<MicroUsd>, old: Option<MicroUsd>) -> bool {
    match (new, old) {
        (None, None) => false,
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (Some(n), Some(o)) => n > o,
    }
}

fn stricter_usd(a: Option<MicroUsd>, b: Option<MicroUsd>) -> Option<MicroUsd> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(x), Some(y)) => Some(x.min(y)),
    }
}

/// See [`SafetyState::finality_mark`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinalityMark {
    pub target: u64,
    pub source: u64,
}

impl Default for SafetyState {
    fn default() -> Self {
        SafetyState {
            settings: SafetySettings::default(),
            pending: None,
            spends: Vec::new(),
            paid: Vec::new(),
            scheduled: Vec::new(),
            next_id: 1,
            chain_time: 0,
            paused_until: None,
            pause_from_sync: false,
            family: None,
            chat_generation: None,
            ended_plans: Vec::new(),
            claims: Vec::new(),
            generation: 0,
            finality_mark: None,
            usd: UsdBucket::default(),
            swap_next: 0,
            swap_locked: Vec::new(),
            swap_handed_out: Vec::new(),
            swap_unlocked: Vec::new(),
            pinned_on: None,
            folder: None,
            xmr_own_node: None,
            xmr_own_node_pending: None,
        }
    }
}

/// What [`SafetyState::check_send`] decides about a payment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendRule {
    Allowed,
    /// Large and to a new address: must be scheduled.
    MustWait,
}

/// Amounts are stored as whole base units.
mod units {
    use keystead_common::Amount;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(a: &Amount, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(a.units())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Amount, D::Error> {
        u64::deserialize(d).map(Amount::from_units)
    }
}

mod opt_units {
    use keystead_common::Amount;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(a: &Option<Amount>, s: S) -> Result<S::Ok, S::Error> {
        a.map(|a| a.units()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Amount>, D::Error> {
        Option::<u64>::deserialize(d).map(|o| o.map(Amount::from_units))
    }
}

fn sum(amounts: impl Iterator<Item = Amount>) -> Amount {
    Amount::checked_sum(amounts).unwrap_or(Amount::from_units(u64::MAX))
}

impl SafetyState {
    /// The state for a wallet whose safety file disappeared or was damaged:
    /// default settings, and sending paused until 24 hours after the next
    /// block synced (by both clocks), so neither can loosen anything at
    /// once, even with the computer's clock set back beforehand.
    pub fn after_reset() -> Self {
        SafetyState {
            paused_until: Some(u64::MAX),
            pause_from_sync: true,
            ..Self::default()
        }
    }

    /// The time of the latest block synced.
    pub fn chain_time(&self) -> u64 {
        self.chain_time
    }

    /// Records the chain's time after a sync: it only rises.
    pub fn observe_chain(&mut self, block_time: u64) {
        self.chain_time = self.chain_time.max(block_time);
        self.start_pause_on_sync();
    }

    /// Records the chain's time after a sync that undid blocks: it may go
    /// down (pentest F-21), so a branch stamped far ahead that lost to the
    /// real chain doesn't leave the clock ahead, ending waits early. A
    /// lower chain time only ever makes waits longer.
    pub fn observe_reorganised_chain(&mut self, chain_time: u64) {
        if chain_time > 0 {
            self.chain_time = chain_time;
        }
        self.start_pause_on_sync();
    }

    fn start_pause_on_sync(&mut self) {
        if self.pause_from_sync && self.chain_time > 0 {
            self.pause_from_sync = false;
            self.paused_until = Some(self.chain_time.saturating_add(SAFETY_WAIT_SECS));
        }
    }

    /// Which save of the file this is (pentest F-18).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn set_generation(&mut self, generation: u64) {
        self.generation = generation;
    }

    /// The highest finality target and source epochs signed or set as a
    /// floor (pentest F-19).
    pub fn finality_mark(&self) -> Option<FinalityMark> {
        self.finality_mark
    }

    /// Raises the mark to cover `target` and `source`, each on its own (the
    /// signing check compares each with its own maximum). Whether it rose.
    pub(crate) fn raise_finality_mark(&mut self, target: u64, source: u64) -> bool {
        let raised = match self.finality_mark {
            None => FinalityMark { target, source },
            Some(mark) => FinalityMark {
                target: mark.target.max(target),
                source: mark.source.max(source),
            },
        };
        let changed = self.finality_mark != Some(raised);
        self.finality_mark = Some(raised);
        changed
    }

    /// Takes from an older copy of this file that was put back (pentest
    /// F-18) what can't loosen anything and would otherwise be lost: the
    /// family-recovery record (names and ticks), the claim codes, the chat
    /// store's count and the finality mark. Each setting is the stricter of
    /// the copy's and the default (ADR 0086), so a user who had tightened
    /// a limit doesn't get the looser default back. Totals, scheduled
    /// payments and any pending change are not taken: `self` is the reset
    /// state, which pauses sending for 24 hours.
    pub(crate) fn keep_from_rolled_back(&mut self, copy: SafetyState) {
        self.settings = SafetySettings {
            daily_limit: stricter_of(self.settings.daily_limit, copy.settings.daily_limit),
            large_send: stricter_of(self.settings.large_send, copy.settings.large_send),
        };
        self.family = copy.family;
        self.claims = copy.claims;
        self.chat_generation = copy.chat_generation;
        if let Some(mark) = copy.finality_mark {
            self.raise_finality_mark(mark.target, mark.source);
        }
        // The dollar bucket likewise: each setting the stricter of the two,
        // and per asset the newer of the two latest prices.
        let usd = &mut self.usd;
        usd.settings = UsdSettings {
            daily_limit: stricter_usd(usd.settings.daily_limit, copy.usd.settings.daily_limit),
            large_send: stricter_usd(usd.settings.large_send, copy.usd.settings.large_send),
        };
        for mark in copy.usd.latest {
            usd.keep_latest(mark);
        }
        // Payments signed off stay replaceable (they were sent).
        for signed in copy.usd.signed {
            usd.keep_signed(signed);
        }
        // The price feed is not taken: the reset state has it on, the
        // stricter of the two.
        // Swap counters only ever rise, and a used one stays used.
        self.swap_next = self.swap_next.max(copy.swap_next);
        for n in copy.swap_locked {
            self.mark_swap_locked(n);
        }
        // Counters handed out recently still count toward the limits.
        self.swap_handed_out.extend(copy.swap_handed_out);
        for n in copy.swap_unlocked {
            if !self.swap_unlocked.contains(&n) && !self.is_swap_locked(n) {
                self.swap_unlocked.push(n);
            }
        }
    }

    /// Counts new swap counter `n`, handed out now, or refuses it: at most
    /// [`MAX_NEW_SWAP_COUNTERS`] in any 24 hours, and at most
    /// [`MAX_UNLOCKED_SWAP_COUNTERS`] handed out above the highest lock
    /// (ADR 0093, pentest P-3 and its review). By the window clock, so
    /// moving the computer's clock forward ages nothing out.
    pub fn count_new_swap_counter(&mut self, n: u32, wall: u64) -> Result<(), SafetyError> {
        let now = self.window_now(wall);
        let since = now.saturating_sub(DAY);
        self.swap_handed_out.retain(|&t| t > since);
        if self.swap_unlocked.len() >= MAX_UNLOCKED_SWAP_COUNTERS {
            return Err(SafetyError::TooManyFailedSwaps);
        }
        if self.swap_handed_out.len() >= MAX_NEW_SWAP_COUNTERS {
            return Err(SafetyError::TooManySwapNumbers);
        }
        self.swap_handed_out.push(self.stamp(wall));
        self.swap_unlocked.push(n);
        Ok(())
    }

    /// Counters handed out above the highest lock, lowest first: the ones
    /// a new swap may take again (review of ADR 0093).
    pub fn unlocked_swap_counters(&self) -> Vec<u32> {
        let mut unlocked = self.swap_unlocked.clone();
        unlocked.sort_unstable();
        unlocked
    }

    /// One past the highest swap counter known to be used (review H1).
    pub fn swap_next(&self) -> u32 {
        self.swap_next
    }

    /// Raises the next swap counter to at least `next` (a floor from the
    /// rollback pin, ADR 0086 #17).
    pub(crate) fn raise_swap_floor(&mut self, next: u32) {
        self.swap_next = self.swap_next.max(next);
    }

    /// The keychain install this file was last pinned on.
    pub(crate) fn pinned_on(&self) -> Option<&str> {
        self.pinned_on.as_deref()
    }

    pub(crate) fn set_pinned_on(&mut self, install: &str) {
        self.pinned_on = Some(install.to_string());
    }

    /// This folder's ID in the rollback pin, if it has been pinned.
    pub(crate) fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }

    pub(crate) fn set_folder(&mut self, folder: &str) {
        self.folder = Some(folder.to_string());
    }

    /// Records that swap counter `n` is used.
    pub fn raise_swap_next(&mut self, n: u32) {
        self.swap_next = self.swap_next.max(n.saturating_add(1));
    }

    /// Whether a swap lock was already made under counter `n`.
    pub fn is_swap_locked(&self, n: u32) -> bool {
        self.swap_locked.contains(&n)
    }

    /// Records that a swap lock is made under counter `n`.
    pub fn mark_swap_locked(&mut self, n: u32) {
        self.raise_swap_next(n);
        if !self.swap_locked.contains(&n) {
            self.swap_locked.push(n);
        }
        // A restore's scan finds this lock, and looks on from it: counters
        // handed out up to it no longer widen any gap.
        self.swap_unlocked.retain(|&m| m > n);
    }

    /// The clock the 24-hour window runs on: the computer's, held back to
    /// the chain's (plus slack) so jumping it forward ages nothing out.
    fn window_now(&self, wall: u64) -> u64 {
        wall.min(self.chain_time.saturating_add(CHAIN_SLACK_SECS))
    }

    /// When a payment counted now is recorded: never earlier than the
    /// chain's time, so setting the clock back cannot age it out early.
    fn stamp(&self, wall: u64) -> u64 {
        self.window_now(wall).max(self.chain_time)
    }

    /// When a wait started now ends: from the later clock, so setting the
    /// computer's clock back cannot shorten it.
    fn deadline(&self, wall: u64) -> u64 {
        wall.max(self.chain_time).saturating_add(SAFETY_WAIT_SECS)
    }

    /// A wait ending at `at` is over only once both clocks have reached it.
    fn passed(&self, at: u64, wall: u64) -> bool {
        wall >= at && self.chain_time >= at
    }

    /// Applies a pending loosening whose wait is over, lifts an expired
    /// pause, and forgets spends that can no longer count.
    fn settle(&mut self, wall: u64) {
        if let Some(pending) = self.pending {
            if self.passed(pending.effective_at, wall) {
                self.settings = pending.settings;
                self.pending = None;
            }
        }
        if self
            .paused_until
            .is_some_and(|until| self.passed(until, wall))
        {
            self.paused_until = None;
        }
        let horizon = self.window_now(wall).saturating_sub(2 * DAY);
        self.spends.retain(|s| s.time >= horizon);
        if let Some(pending) = self.usd.pending {
            if self.passed(pending.effective_at, wall) {
                self.usd.settings = pending.settings;
                self.usd.pending = None;
            }
        }
        if let Some(at) = self.usd.feed_off_at {
            if self.passed(at, wall) {
                self.usd.feed_off = true;
                self.usd.feed_off_at = None;
            }
        }
        if let Some(pending) = &self.xmr_own_node_pending {
            if self.passed(pending.effective_at, wall) {
                self.xmr_own_node = Some(pending.url.clone());
                self.xmr_own_node_pending = None;
            }
        }
        self.usd.spends.retain(|s| s.time >= horizon);
    }

    /// Everything counted in the last 24 hours: spends, and scheduled
    /// payments still held. `history_floor` is the total the wallet's own
    /// payment history shows for the same window; the larger of the two
    /// counts, so losing this file never resets the total.
    fn used(&self, wall: u64, history_floor: Amount) -> Amount {
        let since = self.window_now(wall).saturating_sub(DAY);
        let own = sum(self
            .spends
            .iter()
            .filter(|s| s.time > since)
            .map(|s| s.amount)
            .chain(
                self.scheduled
                    .iter()
                    .filter(|s| s.created_at > since)
                    .map(|s| s.amount),
            ));
        own.max(history_floor)
    }

    /// What can still be sent in the next 24 hours (`None`: no limit).
    pub fn left(&self, wall: u64, history_floor: Amount) -> Option<Amount> {
        self.settings.daily_limit.map(|limit| {
            limit
                .checked_sub(self.used(wall, history_floor))
                .unwrap_or(Amount::ZERO)
        })
    }

    fn check_room(&self, amount: Amount, wall: u64, floor: Amount) -> Result<(), SafetyError> {
        if let Some(until) = self.paused_until {
            return Err(SafetyError::Paused { until });
        }
        // Without the chain's clock nothing can be timed safely.
        if self.chain_time == 0 {
            return Err(SafetyError::NotSynced);
        }
        if let Some(limit) = self.settings.daily_limit {
            let used = self.used(wall, floor);
            if used.checked_add(amount).is_none_or(|t| t > limit) {
                return Err(SafetyError::OverLimit {
                    left: limit.checked_sub(used).unwrap_or(Amount::ZERO),
                });
            }
        }
        Ok(())
    }

    /// Start of the 24-hour window, on the chain-anchored clock. The wallet
    /// uses it for its history floor too.
    pub fn window_start(&self, wall: u64) -> u64 {
        self.window_now(wall).saturating_sub(DAY)
    }

    /// Whether this wallet broadcast a payment to `to` at least a day ago
    /// by both clocks. The wallet also requires that a payment to it has
    /// confirmed, so neither the editable database nor this record alone
    /// makes an address "known".
    pub fn paid_before(&self, to: &[u8; 32], wall: u64) -> bool {
        self.paid
            .iter()
            .any(|p| &p.to == to && self.passed(p.time.saturating_add(DAY), wall))
    }

    /// Large means: this payment plus everything else sent in the last 24
    /// hours to addresses not yet known reaches the threshold, so splitting
    /// a payment, to one address or across several new ones, does not avoid
    /// the wait (Block 2 A2-b, ADR 0019 addendum; it was per address).
    /// Payments to known addresses don't count toward it; scheduled ones
    /// already wait.
    fn rule(&self, total: Amount, to: &[u8; 32], known: bool, wall: u64) -> SendRule {
        if known {
            return SendRule::Allowed;
        }
        let since = self.window_start(wall);
        let new_recent = sum(self
            .spends
            .iter()
            .filter(|s| s.time > since && (&s.to == to || !s.known))
            .map(|s| s.amount));
        // Overflow counts as large, never as small.
        let large = self.settings.large_send.is_some_and(|t| {
            new_recent
                .checked_add(total)
                .is_none_or(|combined| combined >= t)
        });
        if large {
            SendRule::MustWait
        } else {
            SendRule::Allowed
        }
    }

    /// Whether a payment of `total` (fee included) to `to` would be refused
    /// or need scheduling, without counting it.
    pub fn check_send(
        &mut self,
        total: Amount,
        to: &[u8; 32],
        known: bool,
        wall: u64,
        history_floor: Amount,
    ) -> Result<SendRule, SafetyError> {
        self.settle(wall);
        self.check_room(total, wall, history_floor)?;
        Ok(self.rule(total, to, known, wall))
    }

    /// Checks a payment of `total` (fee included) to `to` **before it is
    /// signed**. On success it is counted at once and its id returned: a
    /// signed payment counts whether or not it is ever broadcast, until
    /// released.
    pub fn sign_off(
        &mut self,
        total: Amount,
        to: &[u8; 32],
        known: bool,
        wall: u64,
        history_floor: Amount,
    ) -> Result<u64, SafetyError> {
        if self.check_send(total, to, known, wall, history_floor)? == SendRule::MustWait {
            return Err(SafetyError::NeedsWait);
        }
        Ok(self.count(total, to, known, wall))
    }

    fn count(&mut self, amount: Amount, to: &[u8; 32], known: bool, wall: u64) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let time = self.stamp(wall);
        self.spends.push(Spend {
            id,
            time,
            amount,
            to: *to,
            known,
        });
        id
    }

    /// Records that a counted payment was broadcast (only then does its
    /// address start on the way to being "known").
    pub fn mark_paid(&mut self, spend_id: u64) {
        let Some(spend) = self.spends.iter().find(|s| s.id == spend_id) else {
            return;
        };
        self.paid.push(Paid {
            to: spend.to,
            time: spend.time,
        });
        if self.paid.len() > MAX_PAID {
            let excess = self.paid.len() - MAX_PAID;
            self.paid.drain(..excess);
        }
    }

    /// Gives back a counted payment that was never sent.
    pub fn release(&mut self, spend_id: u64) {
        self.spends.retain(|s| s.id != spend_id);
    }

    /// Schedules a payment to wait out 24 hours. Its amount is held against
    /// the limit now (cancelling gives it back).
    pub fn schedule(
        &mut self,
        address: &str,
        amount: Amount,
        wall: u64,
        history_floor: Amount,
    ) -> Result<ScheduledSend, SafetyError> {
        self.settle(wall);
        self.check_room(amount, wall, history_floor)?;
        let scheduled = ScheduledSend {
            id: self.next_id,
            address: address.to_string(),
            amount,
            created_at: self.stamp(wall),
            ready_at: self.deadline(wall),
        };
        self.next_id += 1;
        self.scheduled.push(scheduled.clone());
        Ok(scheduled)
    }

    /// Cancels a scheduled payment, releasing what it held.
    pub fn cancel(&mut self, id: u64) -> Result<ScheduledSend, SafetyError> {
        let index = self
            .scheduled
            .iter()
            .position(|s| s.id == id)
            .ok_or(SafetyError::NoSuchScheduled)?;
        Ok(self.scheduled.remove(index))
    }

    /// The scheduled payment `id`, if its wait is over.
    pub fn ready(&mut self, id: u64, wall: u64) -> Result<ScheduledSend, SafetyError> {
        self.settle(wall);
        let scheduled = self
            .scheduled
            .iter()
            .find(|s| s.id == id)
            .ok_or(SafetyError::NoSuchScheduled)?;
        if !self.passed(scheduled.ready_at, wall) {
            return Err(SafetyError::NotReady);
        }
        Ok(scheduled.clone())
    }

    /// Signs off a ready scheduled payment of `total` (fee included) and
    /// takes it off the schedule. It must fit the limit now, like any
    /// payment leaving the wallet, apart from its own hold, which it
    /// replaces. Returns the intent (to put back if sending fails) and the
    /// spend id.
    pub fn sign_off_scheduled(
        &mut self,
        id: u64,
        total: Amount,
        to: &[u8; 32],
        wall: u64,
        history_floor: Amount,
    ) -> Result<(ScheduledSend, u64), SafetyError> {
        self.ready(id, wall)?;
        let held = self.cancel(id)?;
        if let Err(e) = self.check_room(total, wall, history_floor) {
            self.scheduled.push(held);
            return Err(e);
        }
        // It waited out its 24 hours: not counted toward the next new
        // address's total.
        let spend = self.count(total, to, true, wall);
        Ok((held, spend))
    }

    /// Puts a scheduled payment back after its send failed.
    pub fn restore_scheduled(&mut self, scheduled: ScheduledSend, spend_id: u64) {
        self.release(spend_id);
        if !self.scheduled.iter().any(|s| s.id == scheduled.id) {
            self.scheduled.push(scheduled);
        }
    }

    /// Changes the settings: every stricter part applies at once; if any
    /// part is looser, the whole new setting takes effect after the wait.
    /// The caller has checked the password when anything is looser.
    pub fn change_settings(&mut self, new: SafetySettings, wall: u64) -> Option<PendingChange> {
        self.settle(wall);
        let old = self.settings;
        self.settings = SafetySettings {
            daily_limit: stricter_of(old.daily_limit, new.daily_limit),
            large_send: stricter_of(old.large_send, new.large_send),
        };
        let loosening =
            looser(new.daily_limit, old.daily_limit) || looser(new.large_send, old.large_send);
        // A new request replaces any earlier pending one.
        self.pending = loosening.then_some(PendingChange {
            settings: new,
            effective_at: self.deadline(wall),
        });
        self.pending
    }

    /// Whether `new` loosens anything compared with the current settings.
    pub fn is_loosening(&self, new: &SafetySettings) -> bool {
        looser(new.daily_limit, self.settings.daily_limit)
            || looser(new.large_send, self.settings.large_send)
    }

    pub fn cancel_pending(&mut self) {
        self.pending = None;
    }

    /// The state with any finished wait applied, for display.
    pub fn settled(mut self, wall: u64) -> Self {
        self.settle(wall);
        self
    }

    // --- The dollar bucket (ADR 0090 #11, #12) ---------------------------
    //
    // One wallet-wide limit in dollars (ADR 0090 #11): every coin with a
    // price counts against the same daily limit and large-send threshold,
    // with the same rules as KSTD's: a daily limit over any 24 hours, the
    // 24-hour wait for large sends to new addresses, stricter settings at
    // once and looser ones after 24 hours, counting before signing, and
    // scheduled sends held against the limit. KSTD keeps its own
    // KSTD-amount bucket until it has a market price, then counts here.
    // Claims and refunds of this wallet's own swap coins are never counted:
    // they return coins to this wallet (ADR 0090 #13).

    /// Records a median price of `asset`, in millionths of a dollar per
    /// whole coin. Sends are valued at the latest one, however old (ADR
    /// 0090 #12).
    pub fn observe_usd_price(&mut self, asset: &str, per_coin: u64, wall: u64) {
        // A zero price would value every send at nothing: never kept.
        if per_coin == 0 {
            return;
        }
        let time = self.stamp(wall);
        let today = time / DAY;
        if let Some(held) = self.usd.latest.iter_mut().find(|m| m.asset == asset) {
            // The price replaced stays a high of its own day (files from
            // before the highs hold it nowhere else; review of ADR 0093).
            add_high(&mut held.highs, held.time / DAY, held.per_coin, today);
            add_high(&mut held.highs, today, per_coin, today);
            held.per_coin = per_coin;
            held.time = time;
            held.seen_wall = wall;
            held.disputed = false;
            // A first price taken before the chain clock was set is dated
            // now, at the first price after it (review M1: dated at the
            // unsynced stamp, its 3 days would already be over).
            if held.first_seen == UNDATED && self.chain_time > 0 {
                held.first_seen = time.max(UNDATED + 1);
            }
        } else if self.usd.latest.len() < MAX_PRICE_MARKS {
            self.usd.latest.push(PriceMark {
                asset: asset.to_string(),
                per_coin,
                time,
                seen_wall: wall,
                highs: vec![DayHigh {
                    day: today,
                    per_coin,
                }],
                disputed: false,
                // Never 0 (that means "before the field"). Before the chain
                // clock is set, the stamp isn't a real date: UNDATED counts
                // as a short history until a later price dates it.
                first_seen: if !test_seam::fresh_history() {
                    0
                } else if self.chain_time == 0 {
                    UNDATED
                } else {
                    time.max(UNDATED + 1)
                },
            });
        }
    }

    /// Records that `asset`'s price sources answered but disagreed: sends
    /// count at twice its highest recent price until they agree (owner,
    /// ADR 0093; the stale rule, not two out-voting one). A coin never
    /// priced stays unpriced.
    pub fn observe_usd_disagreement(&mut self, asset: &str) {
        if let Some(held) = self.usd.latest.iter_mut().find(|m| m.asset == asset) {
            held.disputed = true;
        }
    }

    /// The latest price of `asset` and its age, if one was ever seen.
    /// Wallet code values a send with this itself, so a caller can't pass a
    /// made-up value (review M3). The age only decides whether the app says
    /// the price is stale, so it is the larger of its age by each clock: a
    /// stalled chain (the safety clock stops at its last block plus the
    /// slack) can't make an old price look fresh, and a chain whose blocks
    /// lag the computer's clock doesn't make a new one look old.
    pub fn usd_price(&self, asset: &str, wall: u64) -> Option<UsdPrice> {
        let now = self.stamp(wall);
        self.usd.latest.iter().find(|m| m.asset == asset).map(|m| {
            let by_chain = now.saturating_sub(m.time);
            let by_wall = match m.seen_wall {
                0 => 0,
                // The computer's clock went back past when the price was
                // seen: its age can't be known, so it is out of date until
                // the next price (setting the clock back never makes an
                // old price look fresh).
                seen if wall.saturating_add(CHAIN_SLACK_SECS) < seen => u64::MAX,
                seen => wall.saturating_sub(seen),
            };
            let today = now / DAY;
            let highest = m
                .highs
                .iter()
                .filter(|h| h.day.saturating_add(HIGH_DAYS) >= today)
                .map(|h| h.per_coin)
                .fold(m.per_coin, u64::max);
            UsdPrice {
                per_coin: m.per_coin,
                age_secs: by_chain.max(by_wall),
                highest,
                disputed: m.disputed,
                floor: price_floor(asset),
                short_history: m.first_seen == UNDATED
                    || (m.first_seen != 0
                        && now.saturating_sub(m.first_seen) < SHORT_PRICE_HISTORY_SECS),
            }
        })
    }

    /// What `send` counts as, in dollars: the value given, or else its
    /// amount at [`UsdPrice::counted_per_coin`] (rounded up). [`SafetyError::NoPrice`] when no price was ever seen.
    pub fn usd_value(&self, send: &UsdSend<'_>, wall: u64) -> Result<MicroUsd, SafetyError> {
        if let Some(value) = send.usd_value {
            return Ok(MicroUsd::capped(value));
        }
        let price = self
            .usd_price(send.asset, wall)
            .ok_or(SafetyError::NoPrice)?
            .counted_per_coin();
        // USDC never counts below $1, whatever price was kept (ADR 0098
        // #7): a depeg never loosens the limit (review of ETH stage 3, M3).
        let price = if send.asset == USDC_ASSET {
            price.max(USDC_FLOOR_MICRO)
        } else {
            price
        };
        let scale = 10u128
            .checked_pow(send.decimals)
            .ok_or(SafetyError::NoPrice)?;
        // Two u64s summed, times a u64, can pass 2^128: counted as the most
        // there is rather than wrapping to a small value.
        let value = (u128::from(send.amount_units) + u128::from(send.fee_units))
            .checked_mul(u128::from(price))
            .map_or(u128::MAX, |product| product.div_ceil(scale));
        Ok(MicroUsd::capped(value))
    }

    /// Everything counted in the dollar bucket in the last 24 hours.
    fn usd_used(&self, wall: u64, floor: MicroUsd) -> MicroUsd {
        let since = self.window_now(wall).saturating_sub(DAY);
        let own = self
            .usd
            .spends
            .iter()
            .filter(|s| s.time > since)
            .map(|s| s.value)
            .chain(
                self.usd
                    .scheduled
                    .iter()
                    .filter(|s| s.created_at > since)
                    .map(|s| s.value),
            )
            .fold(MicroUsd::ZERO, MicroUsd::saturating_add);
        own.max(floor)
    }

    /// What can still be sent of other coins in the next 24 hours, in
    /// dollars (`None`: no limit).
    pub fn usd_left(&self, wall: u64, floor: MicroUsd) -> Option<MicroUsd> {
        self.usd
            .settings
            .daily_limit
            .map(|limit| limit.saturating_sub(self.usd_used(wall, floor)))
    }

    fn check_usd_room(
        &self,
        value: MicroUsd,
        wall: u64,
        floor: MicroUsd,
    ) -> Result<(), SafetyError> {
        if let Some(until) = self.paused_until {
            return Err(SafetyError::Paused { until });
        }
        if self.chain_time == 0 {
            return Err(SafetyError::NotSynced);
        }
        if let Some(limit) = self.usd.settings.daily_limit {
            let used = self.usd_used(wall, floor);
            if used.0.checked_add(value.0).is_none_or(|t| t > limit.0) {
                return Err(SafetyError::OverUsdLimit {
                    left: limit.saturating_sub(used),
                });
            }
        }
        Ok(())
    }

    /// Whether this bucket recorded a broadcast payment to `to` at least a
    /// day ago by both clocks.
    fn usd_paid_before(&self, to: &[u8; 32], wall: u64) -> bool {
        self.usd
            .paid
            .iter()
            .any(|p| &p.to == to && self.passed(p.time.saturating_add(DAY), wall))
    }

    /// The wait rule: to an address not known, and large together with
    /// everything sent in the last 24 hours to addresses not yet known, of
    /// any coin in this bucket (Block 2 A2-b, ADR 0019 addendum; it was per
    /// address).
    fn usd_rule(&self, send: &UsdSend<'_>, value: MicroUsd, wall: u64) -> SendRule {
        let to = usd_destination(send.asset, send.address);
        let known = send.confirmed_before && self.usd_paid_before(&to, wall);
        if known {
            return SendRule::Allowed;
        }
        let since = self.window_start(wall);
        let combined = self
            .usd
            .spends
            .iter()
            .filter(|s| s.time > since && (s.to == to || !s.known))
            .map(|s| s.value)
            .fold(value, MicroUsd::saturating_add);
        if self.usd.settings.large_send.is_some_and(|t| combined >= t) {
            SendRule::MustWait
        } else {
            SendRule::Allowed
        }
    }

    /// Whether `send` would be refused or need scheduling, without counting
    /// it.
    pub fn check_usd_send(
        &mut self,
        send: &UsdSend<'_>,
        wall: u64,
    ) -> Result<SendRule, SafetyError> {
        self.settle(wall);
        let value = self.usd_value(send, wall)?;
        self.check_usd_room(value, wall, send.history_floor)?;
        Ok(self.usd_rule(send, value, wall))
    }

    /// Checks `send` **before it is signed** and, if allowed, counts it at
    /// once: its id is returned, for [`Self::usd_mark_paid`] once broadcast
    /// or [`Self::usd_release`] if it never is.
    pub fn usd_sign_off(&mut self, send: &UsdSend<'_>, wall: u64) -> Result<u64, SafetyError> {
        if self.check_usd_send(send, wall)? == SendRule::MustWait {
            return Err(SafetyError::NeedsWait);
        }
        let value = self.usd_value(send, wall)?;
        let to = usd_destination(send.asset, send.address);
        let known = send.confirmed_before && self.usd_paid_before(&to, wall);
        Ok(self.usd_count(value, to, known, wall))
    }

    /// Counts the extra fee of a replacement (review M5): its destination
    /// was approved and paid with the original, so no new-address wait
    /// applies, but it must fit the limit like any send.
    pub fn usd_sign_off_extra(
        &mut self,
        send: &UsdSend<'_>,
        wall: u64,
    ) -> Result<u64, SafetyError> {
        self.settle(wall);
        let value = self.usd_value(send, wall)?;
        self.check_usd_room(value, wall, send.history_floor)?;
        Ok(self.usd_count(
            value,
            usd_destination(send.asset, send.address),
            false,
            wall,
        ))
    }

    fn usd_count(&mut self, value: MicroUsd, to: [u8; 32], known: bool, wall: u64) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let time = self.stamp(wall);
        self.usd.spends.push(UsdSpend {
            id,
            time,
            value,
            to,
            known,
        });
        id
    }

    /// Records that a counted send was broadcast.
    pub fn usd_mark_paid(&mut self, spend_id: u64) {
        let Some(spend) = self.usd.spends.iter().find(|s| s.id == spend_id) else {
            return;
        };
        self.usd.paid.push(Paid {
            to: spend.to,
            time: spend.time,
        });
        if self.usd.paid.len() > MAX_PAID {
            let excess = self.usd.paid.len() - MAX_PAID;
            self.usd.paid.drain(..excess);
        }
    }

    /// Gives back a counted send that was never broadcast.
    pub fn usd_release(&mut self, spend_id: u64) {
        self.usd.spends.retain(|s| s.id != spend_id);
    }

    /// Schedules `send` to wait out 24 hours: nothing signed, its value
    /// held against the dollar limit now.
    pub fn usd_schedule(
        &mut self,
        send: &UsdSend<'_>,
        wall: u64,
    ) -> Result<UsdScheduledSend, SafetyError> {
        self.settle(wall);
        let value = self.usd_value(send, wall)?;
        self.check_usd_room(value, wall, send.history_floor)?;
        let scheduled = UsdScheduledSend {
            id: self.next_id,
            asset: send.asset.to_string(),
            address: send.address.to_string(),
            amount_units: send.amount_units,
            value,
            created_at: self.stamp(wall),
            ready_at: self.deadline(wall),
        };
        self.next_id += 1;
        self.usd.scheduled.push(scheduled.clone());
        Ok(scheduled)
    }

    /// Cancels a scheduled send, releasing its hold.
    pub fn usd_cancel(&mut self, id: u64) -> Result<UsdScheduledSend, SafetyError> {
        let index = self
            .usd
            .scheduled
            .iter()
            .position(|s| s.id == id)
            .ok_or(SafetyError::NoSuchScheduled)?;
        Ok(self.usd.scheduled.remove(index))
    }

    /// The scheduled send `id`, if its wait is over (by both clocks).
    pub fn usd_ready(&mut self, id: u64, wall: u64) -> Result<UsdScheduledSend, SafetyError> {
        self.settle(wall);
        let scheduled = self
            .usd
            .scheduled
            .iter()
            .find(|s| s.id == id)
            .ok_or(SafetyError::NoSuchScheduled)?;
        if !self.passed(scheduled.ready_at, wall) {
            return Err(SafetyError::NotReady);
        }
        Ok(scheduled.clone())
    }

    /// Signs off a ready scheduled send as it is finally made (`send`: the
    /// same asset and address, its amount and value now) and takes it off
    /// the schedule. It must fit the limit now, apart from its own hold,
    /// which it replaces. Its wait is over, so no new wait applies. Returns
    /// the intent (to put back with [`Self::usd_restore_scheduled`] if
    /// sending fails) and the spend id.
    pub fn usd_sign_off_scheduled(
        &mut self,
        id: u64,
        send: &UsdSend<'_>,
        wall: u64,
    ) -> Result<(UsdScheduledSend, u64), SafetyError> {
        let ready = self.usd_ready(id, wall)?;
        if ready.asset != send.asset || ready.address != send.address {
            return Err(SafetyError::NoSuchScheduled);
        }
        // The wait covered this amount and no more (review M4).
        if send.amount_units > ready.amount_units {
            return Err(SafetyError::MoreThanScheduled);
        }
        let value = self.usd_value(send, wall)?;
        let held = self.usd_cancel(id)?;
        if let Err(e) = self.check_usd_room(value, wall, send.history_floor) {
            self.usd.scheduled.push(held);
            return Err(e);
        }
        // It waited out its 24 hours: not counted toward the next new
        // address's total.
        let spend = self.usd_count(value, usd_destination(send.asset, send.address), true, wall);
        Ok((held, spend))
    }

    /// Puts a scheduled send back after it failed to go out.
    pub fn usd_restore_scheduled(&mut self, scheduled: UsdScheduledSend, spend_id: u64) {
        self.usd_release(spend_id);
        if !self.usd.scheduled.iter().any(|s| s.id == scheduled.id) {
            self.usd.scheduled.push(scheduled);
        }
    }

    /// Whether `new` loosens anything in the dollar bucket.
    pub fn is_usd_loosening(&self, new: &UsdSettings) -> bool {
        looser_usd(new.daily_limit, self.usd.settings.daily_limit)
            || looser_usd(new.large_send, self.usd.settings.large_send)
    }

    /// Changes the dollar settings: stricter parts at once; if any part is
    /// looser, the whole new setting after the wait. The caller has checked
    /// the password when anything is looser.
    pub fn change_usd_settings(&mut self, new: UsdSettings, wall: u64) -> Option<UsdPendingChange> {
        self.settle(wall);
        let old = self.usd.settings;
        self.usd.settings = UsdSettings {
            daily_limit: stricter_usd(old.daily_limit, new.daily_limit),
            large_send: stricter_usd(old.large_send, new.large_send),
        };
        let loosening = looser_usd(new.daily_limit, old.daily_limit)
            || looser_usd(new.large_send, old.large_send);
        self.usd.pending = loosening.then_some(UsdPendingChange {
            settings: new,
            effective_at: self.deadline(wall),
        });
        self.usd.pending
    }

    pub fn cancel_usd_pending(&mut self) {
        self.usd.pending = None;
    }

    /// Records that `txid`, a payment of `asset`, was signed off here and
    /// sent: it may be replaced later (pentest W-1).
    pub fn record_signed_tx(&mut self, asset: &str, txid: [u8; 32]) {
        self.usd.keep_signed(SignedTx {
            asset: asset.to_string(),
            txid,
        });
    }

    /// Whether `txid` is a payment of `asset` this wallet signed off.
    pub fn is_signed_tx(&self, asset: &str, txid: &[u8; 32]) -> bool {
        self.usd
            .signed
            .iter()
            .any(|s| s.asset == asset && s.txid == *txid)
    }

    /// Whether the price feed is on, after any switch-off whose wait is
    /// over (ADR 0090 #12).
    pub fn price_feed_on(&mut self, wall: u64) -> bool {
        self.settle(wall);
        !self.usd.feed_off
    }

    /// Switches the price feed. On applies at once and drops a pending
    /// switch-off; off is a loosening (it freezes the price sends count
    /// at), so it takes effect after 24 hours by both clocks, at the time
    /// returned. The caller checks the password for off.
    pub fn set_price_feed(&mut self, on: bool, wall: u64) -> Option<u64> {
        self.settle(wall);
        if on {
            self.usd.feed_off = false;
            self.usd.feed_off_at = None;
            return None;
        }
        if self.usd.feed_off {
            return None;
        }
        let at = *self.usd.feed_off_at.get_or_insert(self.deadline(wall));
        Some(at)
    }

    /// The user's own Monero node in use now (any change whose wait is over
    /// applied), and a change still waiting.
    pub fn xmr_own_node(&mut self, wall: u64) -> (Option<String>, Option<PendingXmrNode>) {
        self.settle(wall);
        (self.xmr_own_node.clone(), self.xmr_own_node_pending.clone())
    }

    /// Whether setting the own node to `url` loosens anything: a node that
    /// isn't the one in use, which would be believed alone. Back to the
    /// public nodes (`None`) is stricter.
    pub fn xmr_own_node_loosens(&mut self, url: Option<&str>, wall: u64) -> bool {
        self.settle(wall);
        url.is_some() && url != self.xmr_own_node.as_deref()
    }

    /// Sets the user's own Monero node (XMR review #3). Back to the public
    /// nodes (`None`) is stricter: at once, dropping any change waiting.
    /// The node in use again: at once too, dropping a change waiting. Any
    /// other node is a loosening (it is believed alone): it takes effect
    /// after 24 hours by both clocks, at the time returned; a change waiting
    /// for the same node keeps its time. The caller checks the password for
    /// a loosening.
    pub fn set_xmr_own_node(&mut self, url: Option<String>, wall: u64) -> Option<u64> {
        self.settle(wall);
        let Some(url) = url else {
            self.xmr_own_node = None;
            self.xmr_own_node_pending = None;
            return None;
        };
        if self.xmr_own_node.as_deref() == Some(url.as_str()) {
            self.xmr_own_node_pending = None;
            return None;
        }
        if let Some(pending) = self.xmr_own_node_pending.as_ref().filter(|p| p.url == url) {
            return Some(pending.effective_at);
        }
        let at = self.deadline(wall);
        self.xmr_own_node_pending = Some(PendingXmrNode {
            url,
            effective_at: at,
        });
        Some(at)
    }
}

/// Assets with a remembered price: a bound on the file's size.
const MAX_PRICE_MARKS: usize = 256;

impl UsdBucket {
    /// ETH and USDC payments signed here and not yet known final.
    pub fn eth_pending(&self) -> &[EthPending] {
        &self.eth_pending
    }

    /// Forgets every payment the finalized block counts (its nonce below
    /// `final_nonce`).
    pub fn forget_final_eth(&mut self, final_nonce: u64) {
        self.eth_pending.retain(|p| p.nonce >= final_nonce);
    }

    /// The waiting payment `hash`, to replace.
    pub fn eth_pending_mut(&mut self, hash: &[u8; 32]) -> Option<&mut EthPending> {
        self.eth_pending.iter_mut().find(|p| &p.hash == hash)
    }

    /// Forgets the payment `hash`: one the servers agree they don't have,
    /// waiting or in a block, long after it was signed.
    pub fn forget_eth(&mut self, hash: &[u8; 32]) {
        self.eth_pending.retain(|p| &p.hash != hash);
    }

    /// Keeps a payment just signed; refused (false) when
    /// [`MAX_ETH_PENDING`] are already waiting.
    pub fn keep_eth_pending(&mut self, pending: EthPending) -> bool {
        if self.eth_pending.len() >= MAX_ETH_PENDING {
            return false;
        }
        self.eth_pending.push(pending);
        true
    }

    /// Every ETH and USDC payment signed here that is still remembered,
    /// oldest first.
    pub fn eth_sent(&self) -> &[EthSent] {
        &self.eth_sent
    }

    /// Remembers a payment just signed. Past [`MAX_ETH_SENT`], the oldest
    /// one already settled (mined, dropped or taken over) goes; if none
    /// is, the oldest.
    pub fn keep_eth_sent(&mut self, sent: EthSent) {
        if self
            .eth_sent
            .iter()
            .any(|s| s.versions.iter().any(|v| sent.has(&v.hash)))
        {
            return;
        }
        self.eth_sent.push(sent);
        while self.eth_sent.len() > MAX_ETH_SENT {
            let i = self.eth_sent.iter().position(EthSent::settled).unwrap_or(0);
            self.eth_sent.remove(i);
        }
    }

    /// The remembered payment one of whose versions is `hash`.
    pub fn eth_sent_mut(&mut self, hash: &[u8; 32]) -> Option<&mut EthSent> {
        self.eth_sent.iter_mut().find(|s| s.has(hash))
    }

    fn keep_signed(&mut self, signed: SignedTx) {
        if self.signed.contains(&signed) {
            return;
        }
        if self.signed.len() >= MAX_SIGNED_TXS {
            self.signed.remove(0);
        }
        self.signed.push(signed);
    }

    /// Keeps `mark` as its asset's latest price unless a newer one is held;
    /// either way the daily highs of both are kept.
    fn keep_latest(&mut self, mark: PriceMark) {
        if let Some(held) = self.latest.iter_mut().find(|m| m.asset == mark.asset) {
            let today = held.time.max(mark.time) / DAY;
            let mut highs = held.highs.clone();
            let own = [
                DayHigh {
                    day: held.time / DAY,
                    per_coin: held.per_coin,
                },
                DayHigh {
                    day: mark.time / DAY,
                    per_coin: mark.per_coin,
                },
            ];
            for h in mark.highs.iter().chain(&own) {
                add_high(&mut highs, h.day, h.per_coin, today);
            }
            if held.time < mark.time {
                *held = mark;
            }
            held.highs = highs;
        } else if self.latest.len() < MAX_PRICE_MARKS {
            self.latest.push(mark);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SafetyFile {
    version: u32,
    nonce: String,
    ciphertext: String,
}

/// The encrypted `safety.json` next to the wallet.
pub struct SafetyStore {
    path: PathBuf,
    key: Zeroizing<[u8; 32]>,
    /// Authenticates the generation pinned outside the file.
    pin_key: Zeroizing<[u8; 32]>,
    aad: Vec<u8>,
}

/// A pin: the generation (8 bytes, little-endian), then its HMAC-SHA-256.
const PIN_LEN: usize = 8 + 32;

impl SafetyStore {
    /// `seed` is the recovery phrase's BIP-39 seed; `network` binds the
    /// file to its network.
    pub(crate) fn new(dir: &Path, seed: &[u8], network: &str) -> Result<Self, SafetyError> {
        let mut key = Zeroizing::new([0u8; 32]);
        let mut pin_key = Zeroizing::new([0u8; 32]);
        let hkdf = Hkdf::<Sha256>::new(None, seed);
        hkdf.expand(HKDF_INFO, key.as_mut())
            .and_then(|()| hkdf.expand(HKDF_PIN_INFO, pin_key.as_mut()))
            .map_err(|_| SafetyError::Io("key derivation failed".into()))?;
        Ok(SafetyStore {
            path: dir.join("safety.json"),
            key,
            pin_key,
            aad: format!("keystead-safety-v{FORMAT_VERSION}|{network}").into_bytes(),
        })
    }

    fn pin_mac(&self, generation: u64) -> Hmac<Sha256> {
        // A 32-byte key always fits HMAC's key rules.
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(self.pin_key.as_ref())
            .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
        mac.update(&self.aad);
        mac.update(&generation.to_le_bytes());
        mac
    }

    /// The pin for `generation`, for the wallet to keep outside this file
    /// (pentest F-18). Only this wallet's seed can make one, so an edit of
    /// where it is kept can remove it but not lower it.
    pub(crate) fn pin(&self, generation: u64) -> Vec<u8> {
        let mut out = generation.to_le_bytes().to_vec();
        out.extend_from_slice(&self.pin_mac(generation).finalize().into_bytes());
        out
    }

    /// The generation a pin made by [`Self::pin`] holds; `None` if it isn't
    /// one (damaged, edited, or another wallet's).
    pub(crate) fn read_pin(&self, pin: &[u8]) -> Option<u64> {
        if pin.len() != PIN_LEN {
            return None;
        }
        let (number, tag) = pin.split_at(8);
        let generation = u64::from_le_bytes(number.try_into().ok()?);
        self.pin_mac(generation).verify_slice(tag).ok()?;
        Some(generation)
    }

    /// The stored state, or `None` if the file does not exist.
    pub fn load(&self) -> Result<Option<SafetyState>, SafetyError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(SafetyError::Io(e.to_string())),
        };
        let file: SafetyFile = serde_json::from_str(&text).map_err(|_| SafetyError::Tampered)?;
        if file.version != FORMAT_VERSION {
            return Err(SafetyError::Tampered);
        }
        let nonce = hex::decode(&file.nonce).map_err(|_| SafetyError::Tampered)?;
        let ciphertext = hex::decode(&file.ciphertext).map_err(|_| SafetyError::Tampered)?;
        if nonce.len() != 24 {
            return Err(SafetyError::Tampered);
        }
        let plain = Zeroizing::new(
            XChaCha20Poly1305::new((&*self.key).into())
                .decrypt(
                    XNonce::from_slice(&nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: &self.aad,
                    },
                )
                .map_err(|_| SafetyError::Tampered)?,
        );
        serde_json::from_slice(&plain)
            .map(Some)
            .map_err(|_| SafetyError::Tampered)
    }

    /// Writes the state atomically: a crash leaves the old or the new file,
    /// never a half-written one.
    /// Removes the file (used only when a new wallet replaces one it
    /// cannot belong to).
    pub(crate) fn remove(&self) -> Result<(), SafetyError> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(SafetyError::Io(e.to_string()))
            }
            _ => Ok(()),
        }
    }

    pub fn save(&self, state: &SafetyState) -> Result<(), SafetyError> {
        let plain =
            Zeroizing::new(serde_json::to_vec(state).map_err(|e| SafetyError::Io(e.to_string()))?);
        self.seal(&plain)
    }

    /// Saves `state` as 0.2.0 wrote it, without the fields 0.2.2 added
    /// (`known` on counted sends, `first_seen` on price marks, the Monero
    /// node): for tests that rebuild a wallet folder as 0.2.0 left it
    /// (owner report on 0.2.2's Settings). 0.2.0 had none of these names
    /// anywhere in the file.
    #[cfg(any(test, feature = "test-util"))]
    pub fn save_as_0_2_0(&self, state: &SafetyState) {
        fn strip(v: &mut serde_json::Value) {
            match v {
                serde_json::Value::Object(map) => {
                    for added in [
                        "known",
                        "first_seen",
                        "xmr_own_node",
                        "xmr_own_node_pending",
                    ] {
                        map.remove(added);
                    }
                    map.values_mut().for_each(strip);
                }
                serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let mut json = serde_json::to_value(state).unwrap();
        strip(&mut json);
        self.seal(&serde_json::to_vec(&json).unwrap()).unwrap();
    }

    fn seal(&self, plain: &[u8]) -> Result<(), SafetyError> {
        let io = |e: std::io::Error| SafetyError::Io(e.to_string());
        let mut nonce = [0u8; 24];
        getrandom::getrandom(&mut nonce).map_err(|_| SafetyError::Io("no randomness".into()))?;
        let ciphertext = XChaCha20Poly1305::new((&*self.key).into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain,
                    aad: &self.aad,
                },
            )
            .map_err(|_| SafetyError::Io("encryption failed".into()))?;
        let json = serde_json::to_string(&SafetyFile {
            version: FORMAT_VERSION,
            nonce: hex::encode(nonce),
            ciphertext: hex::encode(ciphertext),
        })
        .map_err(|e| SafetyError::Io(e.to_string()))?;
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut out = fs::File::create(&tmp).map_err(io)?;
            out.write_all(json.as_bytes()).map_err(io)?;
            out.sync_all().map_err(io)?;
        }
        fs::rename(&tmp, &self.path).map_err(io)?;
        // The rename made durable before anything (the rollback pin) is
        // written past it (ADR 0086 #17).
        match self.path.parent() {
            Some(dir) => crate::private_file::sync_dir(dir).map_err(io),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn kstd(n: u64) -> Amount {
        Amount::from_units(n * KSTD)
    }

    const T0: u64 = 1_800_000_000;
    const HOUR: u64 = 60 * 60;
    const TO: [u8; 32] = [7; 32];

    /// A state whose chain is in step with `wall`.
    fn synced(wall: u64) -> SafetyState {
        let mut s = SafetyState::default();
        s.observe_chain(wall);
        s
    }

    #[test]
    fn the_limit_covers_any_24_hours() {
        let mut s = synced(T0);
        s.sign_off(kstd(600), &TO, true, T0, Amount::ZERO).unwrap();
        assert_eq!(s.left(T0 + 1, Amount::ZERO), Some(kstd(400)));
        assert_eq!(
            s.sign_off(kstd(401), &TO, true, T0 + 2, Amount::ZERO),
            Err(SafetyError::OverLimit { left: kstd(400) })
        );
        // 24 hours later (on both clocks) it has aged out.
        s.observe_chain(T0 + DAY + 1);
        assert_eq!(s.left(T0 + DAY + 1, Amount::ZERO), Some(kstd(1_000)));
    }

    #[test]
    fn moving_the_clock_either_way_ages_nothing_out() {
        let mut s = synced(T0);
        s.sign_off(kstd(1_000), &TO, true, T0, Amount::ZERO)
            .unwrap();
        // The computer says two days later; the chain does not.
        assert_eq!(s.left(T0 + 2 * DAY, Amount::ZERO), Some(Amount::ZERO));
        // Set back a day, then sign: still recorded at the chain's time.
        let mut s = synced(T0);
        s.sign_off(kstd(1_000), &TO, true, T0 - DAY, Amount::ZERO)
            .unwrap();
        assert_eq!(s.left(T0, Amount::ZERO), Some(Amount::ZERO));
    }

    #[test]
    fn the_history_floor_counts_when_this_file_forgot() {
        let s = synced(T0);
        assert_eq!(s.left(T0, kstd(900)), Some(kstd(100)));
    }

    #[test]
    fn a_large_send_to_a_new_address_must_wait() {
        let mut s = synced(T0);
        assert_eq!(
            s.sign_off(kstd(100), &TO, false, T0, Amount::ZERO),
            Err(SafetyError::NeedsWait)
        );
        // Nothing was counted.
        assert_eq!(s.left(T0, Amount::ZERO), Some(kstd(1_000)));
        assert!(s.sign_off(kstd(100), &TO, true, T0, Amount::ZERO).is_ok());
        // Just under the line, to an address not yet paid today.
        assert!(s
            .sign_off(kstd(99), &[8; 32], false, T0, Amount::ZERO)
            .is_ok());
    }

    #[test]
    fn splitting_a_large_payment_does_not_avoid_the_wait() {
        let mut s = synced(T0);
        assert!(s.sign_off(kstd(99), &TO, false, T0, Amount::ZERO).is_ok());
        assert_eq!(
            s.sign_off(kstd(1), &TO, false, T0 + 1, Amount::ZERO),
            Err(SafetyError::NeedsWait)
        );
        // Nor does spreading it over other new addresses (Block 2 A2-b):
        // the 99 already sent to a new address counts toward it.
        assert_eq!(
            s.sign_off(kstd(1), &[8; 32], false, T0 + 2, Amount::ZERO),
            Err(SafetyError::NeedsWait)
        );
        // A payment to a known address is not held up by them...
        assert!(s
            .sign_off(kstd(50), &[9; 32], true, T0 + 3, Amount::ZERO)
            .is_ok());
        // ...and doesn't count toward the next new address's total.
        let mut s = synced(T0);
        s.sign_off(kstd(99), &[9; 32], true, T0, Amount::ZERO)
            .unwrap();
        assert!(s
            .sign_off(kstd(99), &[8; 32], false, T0 + 1, Amount::ZERO)
            .is_ok());
        // A day later, the new-address total has aged out.
        s.observe_chain(T0 + DAY + 2);
        assert!(s
            .sign_off(kstd(99), &[10; 32], false, T0 + DAY + 2, Amount::ZERO)
            .is_ok());
    }

    /// Block 2 A2-b: ten payments just under the threshold, each to its own
    /// new address, used to go out with no wait (1,000 KSTD a day).
    #[test]
    fn many_new_addresses_add_up_to_one_large_payment() {
        let mut s = synced(T0);
        let mut waited = 0;
        for i in 0..10u8 {
            let to = [100 + i; 32];
            match s.sign_off(kstd(99), &to, false, T0 + u64::from(i), Amount::ZERO) {
                Ok(id) => s.mark_paid(id),
                Err(SafetyError::NeedsWait) => waited += 1,
                Err(e) => panic!("{e}"),
            }
        }
        // Only the first goes out at once.
        assert_eq!(waited, 9);
        // One that waited out its 24 hours doesn't count toward the next.
        let mut s = synced(T0);
        let held = s.schedule("x", kstd(500), T0, Amount::ZERO).unwrap();
        s.observe_chain(T0 + DAY);
        s.sign_off_scheduled(held.id, kstd(500), &[11; 32], T0 + DAY, Amount::ZERO)
            .unwrap();
        assert!(s
            .sign_off(kstd(99), &[12; 32], false, T0 + DAY, Amount::ZERO)
            .is_ok());
    }

    /// Review L3 of Block 2: a spend counts toward the new-address total
    /// by how it was signed, not by the safety record alone (a payment
    /// recorded but never confirmed doesn't make its address known).
    #[test]
    fn a_spend_to_a_still_new_address_keeps_counting() {
        let mut s = synced(T0);
        // Paid in the record a day ago, but the caller still calls it new.
        let old = s.sign_off(kstd(1), &TO, false, T0, Amount::ZERO).unwrap();
        s.mark_paid(old);
        s.observe_chain(T0 + DAY);
        assert!(s.paid_before(&TO, T0 + DAY));
        let a = s
            .sign_off(kstd(99), &TO, false, T0 + DAY, Amount::ZERO)
            .unwrap();
        s.mark_paid(a);
        assert_eq!(
            s.sign_off(kstd(99), &[12; 32], false, T0 + DAY, Amount::ZERO),
            Err(SafetyError::NeedsWait)
        );
    }

    #[test]
    fn an_address_counts_as_paid_only_a_day_after_paying_it() {
        let mut s = synced(T0);
        // Signed and given back: never paid.
        let unsent = s
            .sign_off(kstd(1), &[8; 32], false, T0, Amount::ZERO)
            .unwrap();
        s.release(unsent);
        let sent = s.sign_off(kstd(1), &TO, false, T0, Amount::ZERO).unwrap();
        s.mark_paid(sent);
        assert!(!s.paid_before(&TO, T0 + DAY));
        s.observe_chain(T0 + DAY);
        // Both clocks must have moved on.
        assert!(!s.paid_before(&TO, T0 + 60));
        assert!(s.paid_before(&TO, T0 + DAY));
        assert!(!s.paid_before(&[8; 32], T0 + DAY));
    }

    #[test]
    fn nothing_is_signed_before_the_first_sync() {
        let mut s = SafetyState::default();
        assert_eq!(
            s.sign_off(kstd(1), &TO, true, T0, Amount::ZERO),
            Err(SafetyError::NotSynced)
        );
        assert!(matches!(
            s.schedule("x", kstd(1), T0, Amount::ZERO),
            Err(SafetyError::NotSynced)
        ));
    }

    #[test]
    fn a_scheduled_send_is_ready_only_when_both_clocks_have_passed() {
        let mut s = synced(T0);
        let sched = s.schedule("addr", kstd(500), T0, Amount::ZERO).unwrap();
        assert_eq!(s.left(T0 + 1, Amount::ZERO), Some(kstd(500)));
        assert_eq!(s.ready(sched.id, T0 + 60), Err(SafetyError::NotReady));
        // The computer's clock alone is not enough.
        assert_eq!(
            s.ready(sched.id, sched.ready_at + 10),
            Err(SafetyError::NotReady)
        );
        s.observe_chain(sched.ready_at);
        let (held, spend) = s
            .sign_off_scheduled(sched.id, kstd(500), &TO, sched.ready_at + 20, Amount::ZERO)
            .unwrap();
        assert!(s.scheduled.is_empty());
        // A failed send puts it back.
        s.restore_scheduled(held, spend);
        assert_eq!(s.scheduled, vec![sched]);
    }

    #[test]
    fn setting_the_clock_back_does_not_shorten_a_wait() {
        let mut s = synced(T0);
        let sched = s
            .schedule("addr", kstd(10), T0 - DAY, Amount::ZERO)
            .unwrap();
        assert_eq!(sched.ready_at, T0 + DAY);
    }

    #[test]
    fn cancelling_gives_back_the_hold() {
        let mut s = synced(T0);
        let sched = s.schedule("addr", kstd(700), T0, Amount::ZERO).unwrap();
        assert_eq!(s.left(T0 + 1, Amount::ZERO), Some(kstd(300)));
        s.cancel(sched.id).unwrap();
        assert_eq!(s.left(T0 + 2, Amount::ZERO), Some(kstd(1_000)));
        assert_eq!(s.cancel(sched.id), Err(SafetyError::NoSuchScheduled));
    }

    #[test]
    fn released_spends_are_given_back() {
        let mut s = synced(T0);
        let id = s.sign_off(kstd(300), &TO, true, T0, Amount::ZERO).unwrap();
        s.release(id);
        assert_eq!(s.left(T0, Amount::ZERO), Some(kstd(1_000)));
    }

    #[test]
    fn stricter_settings_apply_at_once_and_looser_ones_wait() {
        let mut s = synced(T0);
        let tighter = SafetySettings {
            daily_limit: Some(kstd(100)),
            large_send: Some(kstd(50)),
        };
        assert!(!s.is_loosening(&tighter));
        assert_eq!(s.change_settings(tighter, T0), None);
        assert_eq!(s.settings, tighter);
        let off = SafetySettings {
            daily_limit: None,
            large_send: None,
        };
        assert!(s.is_loosening(&off));
        let pending = s.change_settings(off, T0 + 10).unwrap();
        assert_eq!(s.settings, tighter);
        // Only the computer's clock has passed: still waiting.
        s.check_send(kstd(1), &TO, true, pending.effective_at, Amount::ZERO)
            .unwrap();
        assert_eq!(s.settings, tighter);
        s.observe_chain(pending.effective_at);
        s.check_send(kstd(1), &TO, true, pending.effective_at, Amount::ZERO)
            .unwrap();
        assert_eq!(s.settings, off);
    }

    #[test]
    fn a_mixed_change_applies_its_stricter_part_now() {
        let mut s = synced(T0);
        let mixed = SafetySettings {
            daily_limit: Some(kstd(5_000)),
            large_send: Some(kstd(50)),
        };
        s.change_settings(mixed, T0).unwrap();
        assert_eq!(s.settings.large_send, Some(kstd(50)));
        assert_eq!(s.settings.daily_limit, Some(kstd(1_000)));
    }

    #[test]
    fn a_reset_pauses_sending_for_a_day() {
        // The computer's clock was set back a year before the reset; that
        // must not shorten the pause.
        let mut s = SafetyState::after_reset();
        let early = T0 - 365 * DAY;
        s.observe_chain(T0);
        assert!(matches!(
            s.sign_off(kstd(1), &TO, true, early + DAY, Amount::ZERO),
            Err(SafetyError::Paused { .. })
        ));
        assert!(matches!(
            s.sign_off(kstd(1), &TO, true, T0 + 60, Amount::ZERO),
            Err(SafetyError::Paused { .. })
        ));
        s.observe_chain(T0 + DAY);
        assert!(s
            .sign_off(kstd(1), &TO, true, T0 + DAY, Amount::ZERO)
            .is_ok());
    }

    /// ADR 0086: a rolled-back copy keeps each setting it had tightened
    /// past the default, but never one it had loosened, nor one turned off.
    #[test]
    fn a_rollback_keeps_the_stricter_of_the_copy_and_the_defaults() {
        let defaults = SafetySettings::default();
        let rolled = |settings| {
            let mut reset = SafetyState::after_reset();
            reset.keep_from_rolled_back(SafetyState {
                settings,
                // A loosening the copy was waiting on is never taken.
                pending: Some(PendingChange {
                    settings: SafetySettings {
                        daily_limit: None,
                        large_send: None,
                    },
                    effective_at: T0,
                }),
                ..SafetyState::default()
            });
            assert_eq!(reset.pending, None);
            reset.settings
        };
        let tight = SafetySettings {
            daily_limit: Some(kstd(5)),
            large_send: Some(kstd(2)),
        };
        assert_eq!(rolled(tight), tight);
        let loose = SafetySettings {
            daily_limit: None,
            large_send: Some(kstd(10_000)),
        };
        assert_eq!(rolled(loose), defaults);
        let mixed = SafetySettings {
            daily_limit: Some(kstd(5)),
            large_send: None,
        };
        assert_eq!(
            rolled(mixed),
            SafetySettings {
                daily_limit: Some(kstd(5)),
                large_send: defaults.large_send,
            }
        );
    }

    #[test]
    fn the_file_round_trips_and_refuses_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let store = SafetyStore::new(dir.path(), &[7u8; 64], "regtest").unwrap();
        assert_eq!(store.load().unwrap(), None);
        let mut s = synced(T0);
        s.sign_off(kstd(3), &TO, true, T0, Amount::ZERO).unwrap();
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap(), Some(s));
        let other = SafetyStore::new(dir.path(), &[8u8; 64], "regtest").unwrap();
        assert_eq!(other.load(), Err(SafetyError::Tampered));
        let other = SafetyStore::new(dir.path(), &[7u8; 64], "mainnet").unwrap();
        assert_eq!(other.load(), Err(SafetyError::Tampered));
        let path = dir.path().join("safety.json");
        let mut text = fs::read_to_string(&path).unwrap();
        let i = text.rfind('"').unwrap() - 2;
        let flipped = if &text[i..=i] == "0" { "1" } else { "0" };
        text.replace_range(i..=i, flipped);
        fs::write(&path, text).unwrap();
        assert_eq!(store.load(), Err(SafetyError::Tampered));
    }

    /// A file as 0.2.0 wrote it, without the fields 0.2.2 added, reads into
    /// this build with its counted sends and price marks all there, not
    /// taken as tampered (owner report on 0.2.2's Settings; review L4). A
    /// send 0.2.0 counted reads as to an address not known then, which only
    /// ever counts it toward a wait, never away from one.
    #[test]
    fn a_file_written_by_0_2_0_reads_with_nothing_lost() {
        let dir = tempfile::tempdir().unwrap();
        let store = SafetyStore::new(dir.path(), &[7u8; 64], "regtest").unwrap();
        let mut s = synced(T0);
        s.sign_off(kstd(3), &TO, true, T0, Amount::ZERO).unwrap();
        s.observe_usd_price("BTC", 50_000 * USD, T0);
        // What the strip has to take out is there to take.
        let json = serde_json::to_string(&s).unwrap();
        for added in ["\"known\"", "\"first_seen\"", "\"xmr_own_node\""] {
            assert!(json.contains(added), "{added} not in the state");
        }
        store.save_as_0_2_0(&s);
        let back = store.load().unwrap().unwrap();
        assert_eq!(back.left(T0 + 1, Amount::ZERO), Some(kstd(997)));
        assert_eq!(
            back.left(T0 + 1, Amount::ZERO),
            s.left(T0 + 1, Amount::ZERO)
        );
        assert_eq!(
            back.usd_price("BTC", T0).map(|p| p.per_coin),
            Some(50_000 * USD)
        );
        assert_eq!(back.settings, s.settings);
    }

    /// Pentest F-18: the generation is kept inside the sealed file, and the
    /// pin kept outside it can be read back only by this wallet's seed and
    /// network, and can't be lowered by editing it.
    #[test]
    fn the_generation_is_sealed_and_its_pin_cannot_be_forged() {
        let dir = tempfile::tempdir().unwrap();
        let store = SafetyStore::new(dir.path(), &[7u8; 64], "regtest").unwrap();
        let mut s = synced(T0);
        s.set_generation(41);
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap().unwrap().generation(), 41);
        let pin = store.pin(41);
        assert_eq!(store.read_pin(&pin), Some(41));
        // Lowered by hand: refused.
        let mut lowered = pin.clone();
        lowered[0] = 40;
        assert_eq!(store.read_pin(&lowered), None);
        assert_eq!(store.read_pin(&pin[..PIN_LEN - 1]), None);
        // Another wallet's, or another network's.
        let other = SafetyStore::new(dir.path(), &[8u8; 64], "regtest").unwrap();
        assert_eq!(other.read_pin(&pin), None);
        let other = SafetyStore::new(dir.path(), &[7u8; 64], "mainnet").unwrap();
        assert_eq!(other.read_pin(&pin), None);
        // Files from before the counter read as generation 0.
        let old_json = serde_json::to_string(&SafetyState::default())
            .unwrap()
            .replace(",\"generation\":0", "")
            .replace(",\"finality_mark\":null", "");
        // The fields really are gone (review L5): a change to how they are
        // written can't leave this test reading them back as they were.
        assert!(!old_json.contains("\"generation\"") && !old_json.contains("finality_mark"));
        let old: SafetyState = serde_json::from_str(&old_json).unwrap();
        assert_eq!(old.generation(), 0);
        assert_eq!(old.finality_mark(), None);
    }

    /// Pentest F-21: a reorganisation may lower the chain's clock; an
    /// ordinary sync never does.
    #[test]
    fn only_a_reorganisation_lowers_the_chain_time() {
        let mut s = synced(T0 + DAY);
        s.observe_chain(T0);
        assert_eq!(s.chain_time(), T0 + DAY);
        s.observe_reorganised_chain(T0);
        assert_eq!(s.chain_time(), T0);
        // Never to "no time at all".
        s.observe_reorganised_chain(0);
        assert_eq!(s.chain_time(), T0);
    }

    #[test]
    fn the_finality_mark_only_rises_each_part_on_its_own() {
        let mut s = SafetyState::default();
        assert!(s.raise_finality_mark(10, 7));
        assert!(s.raise_finality_mark(9, 8));
        assert_eq!(
            s.finality_mark(),
            Some(FinalityMark {
                target: 10,
                source: 8
            })
        );
        assert!(!s.raise_finality_mark(10, 8));
    }

    fn btc(sats: u64, value_dollars: Option<u64>) -> UsdSend<'static> {
        UsdSend {
            asset: "BTC",
            address: "bcrt1qexample",
            amount_units: sats,
            fee_units: 0,
            decimals: 8,
            usd_value: value_dollars.map(|d| u128::from(d) * 1_000_000),
            confirmed_before: false,
            history_floor: MicroUsd::ZERO,
        }
    }

    /// USDC counts at $1 at least, whatever price was kept (one put there
    /// directly, or from before the floor); and an Ethereum address is one
    /// destination for ETH and USDC alike (review of ETH stage 3, M3, L4).
    #[test]
    fn usdc_counts_at_a_dollar_or_more_and_shares_its_address_with_eth() {
        let mut s = synced(T0);
        s.observe_usd_price(USDC_ASSET, 400_000, T0);
        let send = UsdSend {
            asset: USDC_ASSET,
            address: "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0",
            amount_units: 10_000_000,
            fee_units: 0,
            decimals: 6,
            usd_value: None,
            confirmed_before: false,
            history_floor: MicroUsd::ZERO,
        };
        assert_eq!(s.usd_value(&send, T0), Ok(MicroUsd::dollars(10)));
        s.observe_usd_price(USDC_ASSET, 1_002_000, T0);
        assert_eq!(s.usd_value(&send, T0), Ok(MicroUsd(10_020_000)));
        assert_eq!(
            usd_destination(USDC_ASSET, send.address),
            usd_destination("ETH", send.address)
        );
        assert_ne!(
            usd_destination("BTC", send.address),
            usd_destination("ETH", send.address)
        );
    }

    #[test]
    fn the_dollar_limit_and_the_large_send_wait_apply_to_other_coins() {
        let mut s = synced(T0);
        assert_eq!(
            s.usd.settings,
            UsdSettings {
                daily_limit: Some(MicroUsd::dollars(1_000)),
                large_send: Some(MicroUsd::dollars(200)),
            }
        );
        // Small, to a new address: fine, and counted at once.
        let id = s.usd_sign_off(&btc(1_000, Some(150)), T0).unwrap();
        assert_eq!(s.usd_left(T0, MicroUsd::ZERO), Some(MicroUsd::dollars(850)));
        // Another $60 to the same new address reaches $200: it must wait.
        assert_eq!(
            s.usd_sign_off(&btc(1_000, Some(60)), T0 + 1),
            Err(SafetyError::NeedsWait)
        );
        // Over the limit.
        let elsewhere = UsdSend {
            address: "bcrt1qother",
            confirmed_before: true,
            ..btc(1, Some(900))
        };
        assert_eq!(
            s.usd_sign_off(&elsewhere, T0 + 2),
            Err(SafetyError::OverUsdLimit {
                left: MicroUsd::dollars(850)
            })
        );
        // The KSTD bucket is untouched, and KSTD sends don't touch this one.
        assert_eq!(s.left(T0, Amount::ZERO), Some(kstd(1_000)));
        s.sign_off(kstd(10), &TO, true, T0, Amount::ZERO).unwrap();
        assert_eq!(s.usd_left(T0, MicroUsd::ZERO), Some(MicroUsd::dollars(850)));
        // Released: given back.
        s.usd_release(id);
        assert_eq!(
            s.usd_left(T0, MicroUsd::ZERO),
            Some(MicroUsd::dollars(1_000))
        );
        // The coin's own history is a floor.
        assert_eq!(
            s.usd_left(T0, MicroUsd::dollars(990)),
            Some(MicroUsd::dollars(10))
        );
    }

    #[test]
    fn an_address_is_known_only_when_both_records_say_so() {
        let mut s = synced(T0);
        let id = s.usd_sign_off(&btc(1, Some(10)), T0).unwrap();
        s.usd_mark_paid(id);
        s.observe_chain(T0 + DAY);
        let large = btc(1, Some(500));
        // Paid a day ago by this record, but the coin's wallet hasn't seen
        // it confirm: still new.
        assert_eq!(
            s.usd_sign_off(&large, T0 + DAY),
            Err(SafetyError::NeedsWait)
        );
        let known = UsdSend {
            confirmed_before: true,
            ..large
        };
        assert!(s.usd_sign_off(&known, T0 + DAY).is_ok());
        // The same address string of another coin is another destination.
        let other_coin = UsdSend {
            asset: "LTC",
            ..known
        };
        assert_eq!(
            s.usd_sign_off(&other_coin, T0 + DAY),
            Err(SafetyError::NeedsWait)
        );
    }

    /// Block 2 A2-b, for other coins: $150 each to two new addresses (of
    /// two coins) reaches the $200 threshold.
    #[test]
    fn other_coins_new_addresses_add_up_too() {
        let mut s = synced(T0);
        s.usd_sign_off(&btc(1, Some(150)), T0).unwrap();
        let ltc = UsdSend {
            asset: "LTC",
            address: "rltc1qother",
            ..btc(1, Some(150))
        };
        assert_eq!(s.usd_sign_off(&ltc, T0 + 1), Err(SafetyError::NeedsWait));
        // A payment to a known address adds nothing to the total.
        let mut s2 = synced(T0);
        let paid = s2.usd_sign_off(&btc(1, Some(10)), T0).unwrap();
        s2.usd_mark_paid(paid);
        s2.observe_chain(T0 + DAY);
        let known = UsdSend {
            confirmed_before: true,
            ..btc(1, Some(150))
        };
        s2.usd_sign_off(&known, T0 + DAY).unwrap();
        let new = UsdSend {
            address: "bcrt1qnew",
            ..btc(1, Some(150))
        };
        assert!(s2.usd_sign_off(&new, T0 + DAY + 1).is_ok());
    }

    /// Block 2 A1-a: a coin's first prices count double for 3 days, and
    /// never below the release's floor, however low the price seen.
    #[test]
    fn a_new_coin_price_counts_double_and_never_under_the_floor() {
        let mut s = synced(T0);
        // A spoofed first price of $1 a bitcoin.
        test_seam::with_fresh_history(|| s.observe_usd_price("BTC", USD, T0));
        let price = s.usd_price("BTC", T0).unwrap();
        assert!(price.short_history && price.is_counted_double());
        assert_eq!(price.counted_per_coin(), 2 * price_floor("BTC"));
        // 0.001 BTC counts at twice the floor: $40, not $0.002.
        assert_eq!(
            s.usd_value(&btc(100_000, None), T0),
            Ok(MicroUsd::dollars(40))
        );
        // 3 days on, with fresh prices: once, at the floor.
        let later = T0 + 3 * DAY;
        s.observe_chain(later);
        s.observe_usd_price("BTC", USD, later);
        let price = s.usd_price("BTC", later).unwrap();
        assert!(!price.short_history && !price.is_counted_double());
        assert_eq!(price.counted_per_coin(), price_floor("BTC"));
        // A coin with no floor counts at its own price.
        assert_eq!(price_floor("NOPE"), 0);
    }

    /// Review M1 of Block 2: a first price taken before the chain clock is
    /// set (a restore, the node still syncing) still gets its 3 days of
    /// double counting, from the first price after the clock is set.
    #[test]
    fn a_first_price_before_the_chain_syncs_still_counts_double() {
        let mut s = SafetyState::default();
        test_seam::with_fresh_history(|| s.observe_usd_price("BTC", 50_000 * USD, T0));
        s.observe_chain(T0);
        assert!(s.usd_price("BTC", T0).unwrap().short_history);
        // Dated at the next price, not at the unsynced stamp.
        s.observe_usd_price("BTC", 50_000 * USD, T0 + 60);
        let price = s.usd_price("BTC", T0 + 60).unwrap();
        assert!(price.short_history && price.is_counted_double());
        let later = T0 + 60 + 3 * DAY;
        s.observe_chain(later);
        s.observe_usd_price("BTC", 50_000 * USD, later);
        assert!(!s.usd_price("BTC", later).unwrap().short_history);
    }

    /// Block 2 A1-b: past an hour, a price counts double (it was a day).
    #[test]
    fn a_price_over_an_hour_old_counts_double() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 50_000 * USD, T0);
        let later = T0 + 3 * DAY;
        s.observe_chain(later);
        s.observe_usd_price("BTC", 50_000 * USD, later);
        assert!(!s
            .usd_price("BTC", later + HOUR)
            .unwrap()
            .is_counted_double());
        s.observe_chain(later + HOUR + 1);
        let old = s.usd_price("BTC", later + HOUR + 1).unwrap();
        assert!(old.is_out_of_date() && old.is_counted_double());
        assert_eq!(old.counted_per_coin(), 100_000 * USD);
    }

    /// ADR 0090 #12 (owner, 2026-10-27): a stale price still values a send,
    /// at the last price seen, under the usual rules; only a coin never
    /// priced is refused.
    #[test]
    fn a_stale_price_counts_at_the_last_known_price() {
        let mut s = synced(T0);
        // Never priced: refused outright.
        assert_eq!(
            s.usd_sign_off(&btc(1_000, None), T0),
            Err(SafetyError::NoPrice)
        );
        // $40,000 per coin, 20 hours old: still counted, at twice that
        // price (over an hour old since Block 2 A1-b).
        let (seen, now) = (T0 + 10 * HOUR, T0 + 30 * HOUR);
        s.observe_chain(seen);
        s.observe_usd_price("BTC", 40_000 * 1_000_000, seen);
        s.observe_chain(now);
        let price = s.usd_price("BTC", now).unwrap();
        assert_eq!(price.per_coin, 40_000 * 1_000_000);
        assert_eq!(price.age_secs, 20 * HOUR);
        assert!(!price.is_fresh() && price.is_out_of_date());
        // 1,000 sats at twice $40,000 is $0.80; rounded up to the millionth.
        assert_eq!(s.usd_value(&btc(1_000, None), now), Ok(MicroUsd(800_000)));
        assert_eq!(s.usd_value(&btc(1, None), now), Ok(MicroUsd(800)));
        // A small send to a new address goes without a wait, counted.
        s.usd_sign_off(&btc(1_000, None), now).unwrap();
        assert_eq!(
            s.usd_left(now, MicroUsd::ZERO),
            Some(MicroUsd(1_000_000_000 - 800_000))
        );
        // 0.01 BTC at twice $40,000 = $800: large, to a new address, so it
        // waits.
        assert_eq!(
            s.usd_sign_off(&btc(1_000_000, None), now),
            Err(SafetyError::NeedsWait)
        );
        // Prices of one coin never value another.
        assert_eq!(s.usd_price("LTC", now), None);
    }

    /// ADR 0090 #12: over an hour old (a day until Block 2 A1-b), for any
    /// reason, sends count at twice the last known price.
    #[test]
    fn an_out_of_date_price_counts_double() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 40_000 * 1_000_000, T0);
        // Exactly an hour: still the price itself.
        s.observe_chain(T0 + HOUR);
        let day = s.usd_price("BTC", T0 + HOUR).unwrap();
        assert!(!day.is_out_of_date());
        assert_eq!(day.counted_per_coin(), 40_000 * 1_000_000);
        assert_eq!(
            s.usd_value(&btc(1_000, None), T0 + HOUR),
            Ok(MicroUsd(400_000))
        );
        // A second more: twice it.
        s.observe_chain(T0 + HOUR + 1);
        let late = s.usd_price("BTC", T0 + HOUR + 1).unwrap();
        assert!(late.is_out_of_date());
        assert_eq!(late.counted_per_coin(), 80_000 * 1_000_000);
        assert_eq!(
            s.usd_value(&btc(1_000, None), T0 + DAY + 1),
            Ok(MicroUsd(800_000))
        );
        // 0.003 BTC is $120 at the price, $240 doubled: now large, so it
        // waits; and the daily limit fills twice as fast.
        assert_eq!(
            s.usd_sign_off(&btc(300_000, None), T0 + DAY + 1),
            Err(SafetyError::NeedsWait)
        );
        // Out of date by the computer's clock alone (a stalled chain)
        // counts double too.
        let mut stalled = synced(T0);
        stalled.observe_usd_price("BTC", 40_000 * 1_000_000, T0);
        assert!(stalled
            .usd_price("BTC", T0 + 2 * DAY)
            .unwrap()
            .is_out_of_date());
        // Setting the computer's clock back (past the slack) never makes an
        // old price look fresh: its age is unknown, so out of date.
        let mut back = synced(T0);
        back.observe_usd_price("BTC", 40_000 * 1_000_000, T0 + HOUR);
        assert!(back.usd_price("BTC", T0 + HOUR).unwrap().is_fresh());
        assert!(back
            .usd_price("BTC", T0 - 2 * DAY)
            .unwrap()
            .is_out_of_date());
        // A fresh price ends it.
        s.observe_usd_price("BTC", 40_000 * 1_000_000, T0 + DAY + 2);
        assert_eq!(
            s.usd_value(&btc(1_000, None), T0 + DAY + 2),
            Ok(MicroUsd(400_000))
        );
    }

    /// XMR review #3: an own Monero node is a loosening (24 hours, both
    /// clocks); back to the public nodes applies at once; a reset file
    /// forgets it.
    #[test]
    fn an_own_monero_node_waits_a_day_and_dropping_it_is_at_once() {
        let mut s = SafetyState {
            chain_time: T0,
            ..SafetyState::default()
        };
        let node = "https://node.example".to_string();
        assert!(s.xmr_own_node_loosens(Some(&node), T0));
        assert!(!s.xmr_own_node_loosens(None, T0));
        let at = s.set_xmr_own_node(Some(node.clone()), T0).unwrap();
        assert_eq!(at, T0 + DAY);
        assert_eq!(s.xmr_own_node(T0 + 10).0, None);
        // Asked again: the same time.
        assert_eq!(s.set_xmr_own_node(Some(node.clone()), T0 + 100), Some(at));
        // The wall clock alone isn't enough.
        assert_eq!(s.xmr_own_node(at).0, None);
        s.observe_chain(at);
        let (now, waiting) = s.xmr_own_node(at);
        assert_eq!(now.as_deref(), Some(node.as_str()));
        assert_eq!(waiting, None);
        assert!(!s.xmr_own_node_loosens(Some(&node), at));
        // Another node: waits again, the first stays in use meanwhile.
        let other = "https://other.example".to_string();
        let at2 = s.set_xmr_own_node(Some(other.clone()), at + 1).unwrap();
        assert!(at2 > at);
        assert_eq!(s.xmr_own_node(at + 2).0.as_deref(), Some(node.as_str()));
        // Back to the same node: the waiting change is dropped.
        assert_eq!(s.set_xmr_own_node(Some(node.clone()), at + 3), None);
        assert_eq!(s.xmr_own_node(at + 3).1, None);
        // Back to the public nodes: at once.
        s.set_xmr_own_node(Some(other), at + 4).unwrap();
        assert_eq!(s.set_xmr_own_node(None, at + 5), None);
        assert_eq!(s.xmr_own_node(at + 5), (None, None));
        // A reset file forgets it.
        s.set_xmr_own_node(Some(node), T0).unwrap();
        assert_eq!(
            SafetyState::after_reset().xmr_own_node(T0 + 9 * DAY),
            (None, None)
        );
    }

    /// ADR 0090 #12: switching the price feed off is a loosening (24 hours
    /// by both clocks); on applies at once and drops a pending switch-off.
    #[test]
    fn switching_the_price_feed_off_waits_a_day() {
        let mut s = synced(T0);
        assert!(s.price_feed_on(T0));
        let at = s.set_price_feed(false, T0).unwrap();
        assert_eq!(at, T0 + DAY);
        assert!(s.price_feed_on(T0 + 10));
        // Asking again keeps the first deadline.
        assert_eq!(s.set_price_feed(false, T0 + 100), Some(at));
        // Only the computer's clock has passed: still on.
        assert!(s.price_feed_on(at));
        s.observe_chain(at);
        assert!(!s.price_feed_on(at));
        assert_eq!(s.usd.feed_off_at, None);
        // On again at once.
        assert_eq!(s.set_price_feed(true, at + 1), None);
        assert!(s.price_feed_on(at + 1));
        // A switch-off cancelled by switching on before it lands.
        s.set_price_feed(false, at + 2).unwrap();
        s.set_price_feed(true, at + 3);
        s.observe_chain(at + 2 * DAY + 10);
        assert!(s.price_feed_on(at + 2 * DAY + 10));
        // A reset keeps the feed on, whatever the copy said.
        let mut copy = synced(T0);
        copy.set_price_feed(false, T0);
        copy.observe_chain(T0 + DAY);
        assert!(!copy.price_feed_on(T0 + DAY));
        let mut reset = SafetyState::after_reset();
        reset.keep_from_rolled_back(copy);
        assert!(reset.price_feed_on(T0 + DAY));
    }

    /// ADR 0093 (owner), pentest P-1: sends count at the highest price
    /// of the last 7 days, so a fall in price (or two sources lying it
    /// down) never loosens the dollar limit; a rise applies at once.
    #[test]
    fn a_fall_in_price_counts_at_the_highest_of_the_last_seven_days() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 60_000 * 1_000_000, T0);
        // The pentest's lie: a millionth of a dollar a coin.
        s.observe_usd_price("BTC", 1, T0 + 60);
        let price = s.usd_price("BTC", T0 + 60).unwrap();
        assert_eq!(price.per_coin, 1);
        assert_eq!(price.highest, 60_000 * 1_000_000);
        // 0.5 BTC still counts as $30,000: over the limit.
        assert_eq!(
            s.usd_value(&btc(50_000_000, None), T0 + 60),
            Ok(MicroUsd::dollars(30_000))
        );
        assert!(matches!(
            s.usd_sign_off(&btc(50_000_000, None), T0 + 60),
            Err(SafetyError::OverUsdLimit { .. })
        ));
        // A rise counts at once.
        s.observe_usd_price("BTC", 70_000 * 1_000_000, T0 + 120);
        assert_eq!(
            s.usd_price("BTC", T0 + 120).unwrap().counted_per_coin(),
            70_000 * 1_000_000
        );
        // Day by day the price falls to $40,000; the $70,000 high counts
        // for 7 whole days after its own, then goes.
        let mut wall = T0 + 120;
        for _ in 0..7 {
            wall += DAY;
            s.observe_chain(wall);
            s.observe_usd_price("BTC", 40_000 * 1_000_000, wall);
            assert_eq!(
                s.usd_price("BTC", wall).unwrap().counted_per_coin(),
                70_000 * 1_000_000
            );
        }
        wall += DAY;
        s.observe_chain(wall);
        s.observe_usd_price("BTC", 40_000 * 1_000_000, wall);
        assert_eq!(
            s.usd_price("BTC", wall).unwrap().counted_per_coin(),
            40_000 * 1_000_000
        );
        // At most 8 days are kept.
        assert!(s.usd.latest[0].highs.len() <= 8);
        // Moving the computer's clock forward can't age a high out: the
        // safety clock is held to the chain's.
        let mut f = synced(T0);
        f.observe_usd_price("BTC", 60_000 * 1_000_000, T0);
        f.observe_usd_price("BTC", 1, T0 + 30 * DAY);
        assert_eq!(
            f.usd_price("BTC", T0 + 30 * DAY).unwrap().highest,
            60_000 * 1_000_000
        );
    }

    /// ADR 0093 (owner): sources that disagree give no new price, and
    /// sends count at twice the highest price until they agree again.
    #[test]
    fn disagreeing_sources_count_at_twice_the_price() {
        let mut s = synced(T0);
        // A coin never priced stays unpriced.
        s.observe_usd_disagreement("BTC");
        assert_eq!(s.usd_price("BTC", T0), None);
        s.observe_usd_price("BTC", 40_000 * 1_000_000, T0);
        s.observe_usd_disagreement("BTC");
        let price = s.usd_price("BTC", T0).unwrap();
        assert!(price.disputed && price.is_fresh() && price.is_counted_double());
        assert_eq!(price.counted_per_coin(), 80_000 * 1_000_000);
        // 0.003 BTC: $120 at the price, $240 doubled: large, so it waits.
        assert_eq!(
            s.usd_sign_off(&btc(300_000, None), T0),
            Err(SafetyError::NeedsWait)
        );
        // Agreement ends it.
        s.observe_usd_price("BTC", 40_000 * 1_000_000, T0 + 1);
        assert_eq!(
            s.usd_price("BTC", T0 + 1).unwrap().counted_per_coin(),
            40_000 * 1_000_000
        );
    }

    /// A rollback keeps both copies' daily highs: restoring an old file
    /// can't drop a high price.
    #[test]
    fn a_rollback_keeps_both_copies_highs() {
        let mut copy = synced(T0);
        copy.observe_usd_price("BTC", 90_000 * 1_000_000, T0);
        let mut reset = SafetyState::after_reset();
        reset.observe_chain(T0 + 100);
        reset.observe_usd_price("BTC", 50_000 * 1_000_000, T0 + 100);
        reset.keep_from_rolled_back(copy.clone());
        let price = reset.usd_price("BTC", T0 + 100).unwrap();
        assert_eq!(price.per_coin, 50_000 * 1_000_000);
        assert_eq!(price.highest, 90_000 * 1_000_000);
        // The newer copy's own price and dispute come with it.
        copy.observe_chain(T0 + 200);
        copy.observe_usd_price("BTC", 10_000 * 1_000_000, T0 + 200);
        copy.observe_usd_disagreement("BTC");
        reset.keep_from_rolled_back(copy);
        let price = reset.usd_price("BTC", T0 + 200).unwrap();
        assert_eq!(price.per_coin, 10_000 * 1_000_000);
        assert_eq!(price.highest, 90_000 * 1_000_000);
        assert!(price.disputed);

        // A file from before the highs (none kept): its price stays a high
        // when a lower one comes in (review of ADR 0093).
        let mut old = synced(T0);
        old.observe_usd_price("BTC", 60_000 * 1_000_000, T0);
        old.usd.latest[0].highs.clear();
        old.observe_usd_price("BTC", 1, T0 + 60);
        assert_eq!(
            old.usd_price("BTC", T0 + 60).unwrap().highest,
            60_000 * 1_000_000
        );
        let mut copy = synced(T0);
        copy.observe_usd_price("BTC", 70_000 * 1_000_000, T0);
        copy.usd.latest[0].highs.clear();
        let mut reset = SafetyState::after_reset();
        reset.observe_chain(T0 + 100);
        reset.observe_usd_price("BTC", 1, T0 + 100);
        reset.keep_from_rolled_back(copy);
        assert_eq!(
            reset.usd_price("BTC", T0 + 100).unwrap().highest,
            70_000 * 1_000_000
        );
    }

    /// ADR 0093 (pentest P-3 and its review): at most 10 new swap
    /// counters in any 24 hours, and at most 500 handed out above the
    /// highest lock however many days pass; a lock frees those below it.
    #[test]
    fn new_swap_counters_are_limited() {
        let mut s = synced(T0);
        let mut n = 0u32;
        let mut wall = T0;
        let mut take = |s: &mut SafetyState, wall: u64| {
            let r = s.count_new_swap_counter(n, wall);
            if r.is_ok() {
                n += 1;
            }
            r
        };
        for _ in 0..10 {
            take(&mut s, wall).unwrap();
        }
        assert_eq!(take(&mut s, wall), Err(SafetyError::TooManySwapNumbers));
        // The computer's clock moved a day ahead alone: still refused.
        assert_eq!(
            take(&mut s, wall + 2 * DAY),
            Err(SafetyError::TooManySwapNumbers)
        );
        // Day by day, up to the cap in all with no lock.
        let cap = MAX_UNLOCKED_SWAP_COUNTERS;
        while s.swap_unlocked.len() < cap {
            wall += DAY + 1;
            s.observe_chain(wall);
            for _ in 0..10 {
                if s.swap_unlocked.len() < cap {
                    take(&mut s, wall).unwrap();
                }
            }
        }
        wall += DAY + 1;
        s.observe_chain(wall);
        assert_eq!(take(&mut s, wall), Err(SafetyError::TooManyFailedSwaps));
        assert_eq!(s.unlocked_swap_counters().first(), Some(&0));
        // A lock at counter 45 frees those up to it.
        s.mark_swap_locked(45);
        assert_eq!(s.swap_unlocked.len(), cap - 46);
        take(&mut s, wall).unwrap();
        // A rollback keeps the copy's unlocked counters.
        let mut reset = SafetyState::after_reset();
        reset.keep_from_rolled_back(s.clone());
        assert_eq!(reset.swap_unlocked.len(), cap - 45);
    }

    /// A price is fresh for an hour by the safety clock; the newest
    /// observation replaces it.
    #[test]
    fn a_price_is_fresh_for_an_hour_by_the_safety_clock() {
        let mut s = synced(T0);
        assert_eq!(s.usd_price("BTC", T0), None);
        s.observe_usd_price("BTC", 60_000 * 1_000_000, T0);
        assert!(s.usd_price("BTC", T0 + 3_600).unwrap().is_fresh());
        s.observe_chain(T0 + 3_601);
        assert!(!s.usd_price("BTC", T0 + 3_601).unwrap().is_fresh());
        s.observe_usd_price("BTC", 50_000 * 1_000_000, T0 + 3_601);
        let price = s.usd_price("BTC", T0 + 3_602).unwrap();
        assert_eq!(price.per_coin, 50_000 * 1_000_000);
        assert!(price.is_fresh());
    }

    /// The age only decides whether the app says the price is stale, so a
    /// stalled chain can't hide it: the later clock counts.
    #[test]
    fn a_stalled_chain_cannot_make_an_old_price_look_fresh() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 70_000 * 1_000_000, T0);
        // The chain stops at T0; a day passes on the computer's clock.
        let price = s.usd_price("BTC", T0 + DAY).unwrap();
        assert_eq!(price.per_coin, 70_000 * 1_000_000);
        assert_eq!(price.age_secs, DAY);
        assert!(!price.is_fresh());
        // The other way round: blocks lagging the computer's clock by two
        // weeks (a development chain) don't make a new price look old.
        let mut lagging = synced(T0);
        lagging.observe_usd_price("BTC", 1, T0 + 14 * DAY);
        assert_eq!(lagging.usd_price("BTC", T0 + 14 * DAY).unwrap().age_secs, 0);
        assert!(!lagging
            .usd_price("BTC", T0 + 14 * DAY + 3_601)
            .unwrap()
            .is_fresh());
    }

    /// A zero price would value every send at nothing.
    #[test]
    fn a_zero_price_is_never_kept() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 0, T0);
        assert_eq!(s.usd_price("BTC", T0), None);
        s.observe_usd_price("BTC", 5, T0);
        s.observe_usd_price("BTC", 0, T0 + 1);
        assert_eq!(s.usd_price("BTC", T0 + 1).unwrap().per_coin, 5);
    }

    /// A value past 2^128 counts as the most there is, never wraps small.
    #[test]
    fn a_huge_value_counts_as_the_most_there_is() {
        let mut s = synced(T0);
        s.observe_usd_price("BIG", u64::MAX, T0);
        let send = UsdSend {
            asset: "BIG",
            amount_units: u64::MAX,
            fee_units: u64::MAX,
            decimals: 0,
            ..btc(0, None)
        };
        assert_eq!(s.usd_value(&send, T0), Ok(MicroUsd(u64::MAX)));
    }

    /// Prices are kept for at most 256 coins; a coin already kept still
    /// updates.
    #[test]
    fn prices_are_kept_for_a_bounded_number_of_coins() {
        let mut s = synced(T0);
        for i in 0..MAX_PRICE_MARKS + 10 {
            s.observe_usd_price(&format!("C{i}"), 1, T0);
        }
        assert_eq!(s.usd.latest.len(), MAX_PRICE_MARKS);
        assert_eq!(s.usd_price(&format!("C{MAX_PRICE_MARKS}"), T0), None);
        s.observe_usd_price("C0", 9, T0);
        assert_eq!(s.usd_price("C0", T0).unwrap().per_coin, 9);
    }

    #[test]
    fn dollar_settings_tighten_at_once_and_loosen_after_a_day() {
        let mut s = synced(T0);
        let tighter = UsdSettings {
            daily_limit: Some(MicroUsd::dollars(100)),
            large_send: Some(MicroUsd::dollars(50)),
        };
        assert!(!s.is_usd_loosening(&tighter));
        assert_eq!(s.change_usd_settings(tighter, T0), None);
        assert_eq!(s.usd.settings, tighter);
        let off = UsdSettings {
            daily_limit: None,
            large_send: None,
        };
        assert!(s.is_usd_loosening(&off));
        let pending = s.change_usd_settings(off, T0 + 10).unwrap();
        assert_eq!(s.usd.settings, tighter);
        // Only the computer's clock has passed: still waiting.
        let _ = s.check_usd_send(&btc(1, Some(1)), pending.effective_at);
        assert_eq!(s.usd.settings, tighter);
        s.observe_chain(pending.effective_at);
        let _ = s.check_usd_send(&btc(1, Some(1)), pending.effective_at);
        assert_eq!(s.usd.settings, off);
        // The KSTD settings never moved.
        assert_eq!(s.settings, SafetySettings::default());
    }

    #[test]
    fn a_scheduled_dollar_send_holds_its_value_and_waits_both_clocks() {
        let mut s = synced(T0);
        let send = btc(500_000, Some(400));
        let sched = s.usd_schedule(&send, T0).unwrap();
        assert_eq!(
            s.usd_left(T0 + 1, MicroUsd::ZERO),
            Some(MicroUsd::dollars(600))
        );
        assert_eq!(s.usd_ready(sched.id, T0 + 60), Err(SafetyError::NotReady));
        assert_eq!(
            s.usd_ready(sched.id, sched.ready_at + 10),
            Err(SafetyError::NotReady)
        );
        s.observe_chain(sched.ready_at);
        // Another address can't use this schedule.
        let elsewhere = UsdSend {
            address: "bcrt1qother",
            ..send
        };
        assert_eq!(
            s.usd_sign_off_scheduled(sched.id, &elsewhere, sched.ready_at + 20),
            Err(SafetyError::NoSuchScheduled)
        );
        // More than was scheduled is refused after the wait (review M4);
        // the schedule stays.
        let more = UsdSend {
            amount_units: send.amount_units + 1,
            ..send
        };
        assert_eq!(
            s.usd_sign_off_scheduled(sched.id, &more, sched.ready_at + 20),
            Err(SafetyError::MoreThanScheduled)
        );
        assert_eq!(s.usd.scheduled, vec![sched.clone()]);
        let (held, spend) = s
            .usd_sign_off_scheduled(sched.id, &send, sched.ready_at + 20)
            .unwrap();
        assert!(s.usd.scheduled.is_empty());
        s.usd_restore_scheduled(held, spend);
        assert_eq!(s.usd.scheduled, vec![sched.clone()]);
        s.usd_cancel(sched.id).unwrap();
        assert_eq!(s.usd_cancel(sched.id), Err(SafetyError::NoSuchScheduled));
    }

    #[test]
    fn a_reset_pauses_the_dollar_bucket_too() {
        let mut s = SafetyState::after_reset();
        s.observe_chain(T0);
        assert!(matches!(
            s.usd_sign_off(&btc(1, Some(1)), T0 + 60),
            Err(SafetyError::Paused { .. })
        ));
        let mut fresh = SafetyState::default();
        assert_eq!(
            fresh.usd_sign_off(&btc(1, Some(1)), T0),
            Err(SafetyError::NotSynced)
        );
    }

    /// Safety files from before the dollar bucket load with its defaults
    /// (no version change: the version is part of the file's sealed
    /// associated data, so changing it would refuse every older file).
    #[test]
    fn files_from_before_the_dollar_bucket_load_with_its_defaults() {
        let mut s = synced(T0);
        s.sign_off(kstd(3), &TO, true, T0, Amount::ZERO).unwrap();
        let json = serde_json::to_value(&s).unwrap();
        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("usd").unwrap();
        let loaded: SafetyState = serde_json::from_value(old).unwrap();
        assert_eq!(loaded.usd, UsdBucket::default());
        assert_eq!(loaded.usd.settings, UsdSettings::default());
        assert_eq!(loaded.spends, s.spends);
        // And through the sealed file.
        let dir = tempfile::tempdir().unwrap();
        let store = SafetyStore::new(dir.path(), &[7u8; 64], "regtest").unwrap();
        s.observe_usd_price("BTC", 1, T0);
        s.change_usd_settings(
            UsdSettings {
                daily_limit: Some(MicroUsd::dollars(5)),
                large_send: None,
            },
            T0,
        );
        store.save(&s).unwrap();
        assert_eq!(store.load().unwrap(), Some(s));
    }

    /// Files from the highest-price rule hold a `prices` list: it loads,
    /// ignored, and their latest prices still count.
    #[test]
    fn files_with_the_old_price_list_still_load() {
        let mut s = synced(T0);
        s.observe_usd_price("BTC", 60_000 * 1_000_000, T0);
        let mut json = serde_json::to_value(&s).unwrap();
        json["usd"]["prices"] = serde_json::json!([
            { "asset": "BTC", "per_coin": 90_000_000_000u64, "time": T0 }
        ]);
        // Older files also lack the feed switch and the computer-clock
        // time: the feed loads on, the age by the chain clock alone.
        let usd = json["usd"].as_object_mut().unwrap();
        usd.remove("feed_off").unwrap();
        usd.remove("feed_off_at").unwrap();
        json["usd"]["latest"][0]
            .as_object_mut()
            .unwrap()
            .remove("seen_wall")
            .unwrap();
        let mut loaded: SafetyState = serde_json::from_value(json).unwrap();
        s.usd.latest[0].seen_wall = 0;
        assert_eq!(loaded, s);
        assert_eq!(
            loaded.usd_price("BTC", T0).unwrap().per_coin,
            60_000 * 1_000_000
        );
        assert!(loaded.price_feed_on(T0));
    }

    #[test]
    fn a_rollback_keeps_the_stricter_dollar_settings_and_newer_prices() {
        let mut copy = synced(T0);
        copy.change_usd_settings(
            UsdSettings {
                daily_limit: Some(MicroUsd::dollars(10)),
                large_send: Some(MicroUsd::dollars(1_000)),
            },
            T0,
        );
        copy.observe_usd_price("BTC", 99, T0);
        copy.observe_usd_price("LTC", 7, T0);
        copy.observe_usd_price("ETH", 3, T0 + 200);
        let mut reset = SafetyState::after_reset();
        reset.observe_chain(T0 + 100);
        reset.observe_usd_price("BTC", 50, T0 + 100);
        reset.observe_usd_price("ETH", 4, T0 + 100);
        reset.keep_from_rolled_back(copy);
        assert_eq!(
            reset.usd.settings,
            UsdSettings {
                daily_limit: Some(MicroUsd::dollars(10)),
                large_send: Some(DEFAULT_USD_LARGE_SEND),
            }
        );
        // Per coin the newer price wins, whichever side holds it; a coin
        // only the copy has is taken.
        assert_eq!(reset.usd_price("BTC", T0 + 100).unwrap().per_coin, 50);
        assert_eq!(reset.usd_price("ETH", T0 + 100).unwrap().per_coin, 3);
        assert_eq!(reset.usd_price("LTC", T0 + 100).unwrap().per_coin, 7);
    }

    proptest! {
        /// The dollar bucket, like KSTD's: whatever the order of sends,
        /// schedules, cancels and releases and clock moves, what is counted
        /// in any 24 hours never exceeds the limit.
        #[test]
        fn nothing_beyond_the_dollar_limit_leaves_in_any_24_hours(
            ops in proptest::collection::vec(
                (0u8..5, 1u64..400, 0u64..20_000, any::<bool>()), 1..80)
        ) {
            let mut s = synced(T0);
            let mut chain = T0;
            let mut counted: Vec<u64> = Vec::new();
            for (op, dollars, step, ahead) in ops {
                chain += step;
                s.observe_chain(chain);
                let wall = if ahead { chain + step * 5 } else { chain.saturating_sub(step * 5) };
                let send = UsdSend { confirmed_before: true, ..btc(1, Some(dollars)) };
                let added = match op {
                    0 => match s.usd_sign_off(&send, wall) {
                        Ok(id) => { counted.push(id); true }
                        Err(_) => false,
                    },
                    1 => s.usd_schedule(&send, wall).is_ok(),
                    2 => {
                        if let Some(id) = s.usd.scheduled.first().map(|x| x.id) {
                            let _ = s.usd_cancel(id);
                        }
                        false
                    }
                    3 => {
                        if let Some(id) = counted.pop() { s.usd_release(id); }
                        false
                    }
                    _ => false,
                };
                if added {
                    prop_assert!(s.usd_used(wall, MicroUsd::ZERO) <= MicroUsd::dollars(1_000));
                }
                prop_assert!(s.usd_used(chain, MicroUsd::ZERO) <= MicroUsd::dollars(2_000));
            }
        }
    }

    proptest! {
        /// Whatever the order of sends, schedules, cancels, releases and
        /// clock moves (forward or back), what is counted within any 24
        /// hours never exceeds the limit.
        #[test]
        fn nothing_beyond_the_limit_leaves_in_any_24_hours(
            ops in proptest::collection::vec(
                (0u8..5, 1u64..400, 0u64..20_000, any::<bool>()), 1..80)
        ) {
            let mut s = synced(T0);
            let mut chain = T0;
            let mut counted: Vec<u64> = Vec::new();
            for (op, amount, step, ahead) in ops {
                chain += step;
                s.observe_chain(chain);
                // The computer's clock may run well ahead of or behind the chain.
                let wall = if ahead { chain + step * 5 } else { chain.saturating_sub(step * 5) };
                // Whenever something is counted, everything counted in the
                // window (as the rule measures it at that moment) fits.
                let added = match op {
                    0 => match s.sign_off(kstd(amount), &TO, true, wall, Amount::ZERO) {
                        Ok(id) => { counted.push(id); true }
                        Err(_) => false,
                    },
                    1 => s.schedule("addr", kstd(amount), wall, Amount::ZERO).is_ok(),
                    2 => {
                        if let Some(id) = s.scheduled.first().map(|x| x.id) {
                            let _ = s.cancel(id);
                        }
                        false
                    }
                    3 => {
                        if let Some(id) = counted.pop() { s.release(id); }
                        false
                    }
                    _ => false,
                };
                if added {
                    prop_assert!(s.used(wall, Amount::ZERO) <= kstd(1_000));
                }
                // Measured on the chain's own clock, nothing beyond the limit
                // plus what the 2-hour clock slack can let through.
                prop_assert!(s.used(chain, Amount::ZERO) <= kstd(2_000));
            }
        }
    }
}
