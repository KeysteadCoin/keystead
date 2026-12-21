//! Everything the wallet app does, with no UI framework in sight, so it can
//! be tested directly. The Tauri shell in `../src-tauri` exposes these
//! methods to the interface. Keeping it a separate crate means these tests
//! build and run without compiling Tauri.
//!
//! What crosses to the interface is display data only: amounts, addresses,
//! history. Private keys never do. The one exception, by necessity, is the
//! recovery phrase: the user has to read it to write it down, and has to
//! type it to restore. It is sent only on those screens and never stored
//! outside the encrypted wallet file.

mod approval;
mod btc;
mod channels;
mod chat;
mod connection;
pub mod diag;
mod eth;
pub mod eth_history;
pub mod explorer;
#[cfg(test)]
mod hang_harness;
#[cfg(test)]
mod helper_flow_tests;
pub mod helper_run;
#[cfg(test)]
mod helper_run_tests;
mod helpers;
pub mod history_csv;
mod history_file;
mod inheritance;
pub mod keychain;
pub mod keypay;
mod ltc;
mod mempool_watch;
mod network;
pub mod network_choice;
pub mod network_page;
mod node_tab;
mod offers;
#[cfg(all(test, feature = "pentest"))]
mod pentest_wallets;
pub mod pool_mining;
pub mod price;
mod scan;
mod secret;
#[cfg(test)]
mod settings_tests;
mod sol;
pub mod sol_history;
#[cfg(test)]
mod swap_flow_tests;
mod swaps;
pub mod trade;
pub mod updates;
mod xmr;

use approval::ApprovalGate;
pub use approval::{
    careful_approval, ApprovalDialog, APPROVAL_AGAIN_DELAY, APPROVAL_MIN_DELAY, ASKED_AGAIN,
    KEY_RELEASE_WAIT,
};
pub use btc::{
    btc_allowed, BtcHistoryItem, BtcScheduledItem, BtcSendPreview, BtcSettings, BtcStatus,
    GettingReady,
};
use channels::Channels;
pub use channels::{Channel, ChannelMessage};
use chat::ChatSession;
pub use chat::{
    display_text, ChatAccepted, ChatContact, ChatGroup, ChatGroupMember, ChatGroupMessage,
    ChatInvite, ChatMessage, ChatRestored, ChatStatus,
};
pub use connection::{ConnectionSettings, Mode, MAX_NODES};
pub use eth::{
    eth_allowed, eth_text, parse_eth, parse_usdc, usdc_text, EthReplacePreview, EthSendPreview,
    EthSettings, EthStatus, EthWaitingItem,
};
pub use helpers::{DelegationPreview, HelperNodeItem, HelperView, StakeDelegationItem};
pub use inheritance::{InheritanceClaim, InheritanceInfo, InheritancePlan, WaitChoice};
use keystead_chat_sync::find_backup;
use keystead_chat_sync::tcp::TcpConnector;
use keystead_messaging::{BackupKeys, Chat};
use keystead_wallet_core::hd::ChatKeys;
/// The fee priority of an XMR payment (Advanced mode's choice).
pub use keystead_xmr::Priority as XmrPriority;
pub use ltc::{ltc_allowed, LtcSettings};
use node_tab::{run_console, ActivityLog};
pub use node_tab::{LogLine, NodeInfo, PeerItem, SyncSummary};
pub use offers::{MyOffer, OfferAcceptItem, OfferDraft, SwapBoardView, SwapOfferItem};
pub use secret::{Secret, SecretText, SecretWords};
pub use sol::{parse_sol, sol_allowed, SolSendPreview, SolSettings, SolStatus};
pub use swaps::{
    in_words, when_words, Asset, SwapHold, SwapItem, SwapKeys, SwapTerms, SwapsDue, MAX_OPEN_SWAPS,
    SWAPS_DUE_FILE,
};
pub use updates::{AvailableUpdate, ShownAnnouncement, UpdateStatus, UpdaterSetup};
pub use xmr::{
    parse_xmr, xmr_allowed, xmr_text, SavedXmrExport, XmrExportView, XmrHistoryItem,
    XmrSendPreview, XmrSettings, XmrStart, XmrStatus,
};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use keystead_common::address;
use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::pow::mine;
use keystead_consensus::{LockHash, Network, OutPoint, Params};
use keystead_light::branch::NeedsApproval;
use keystead_light::source::{BranchStatus, ChainLabel};
use keystead_light::LightSource;
use keystead_miner::engine::available_threads;
use keystead_miner::{Environment, Miner, MinerConfig, PauseReason, SystemEnvironment};
use keystead_node::chain::{Chain, ChainError};
use keystead_node::first_watch::{Step, Waiting};
use keystead_node::node::{lock, unix_now, Node};
use keystead_node::source::NodeSource;
use keystead_node::store::RocksStore;
use keystead_node::work::NodeWork;
use keystead_wallet_core::keystore::{KdfParams, KeystoreError};
use keystead_wallet_core::link;
use keystead_wallet_core::safety::{
    MicroUsd, SafetyError, SafetySettings, ScheduledSend, UsdSettings,
};
use keystead_wallet_core::{
    ChainSource, CoinState, FinalitySigning, PreparedSend, PreparedStaking, RecoveryPhrase,
    SendOptions, StakingMove, Wallet, WalletError, WalletStake, MAX_CHOSEN_COINS,
};
use keystead_wire::ChainStats;
use qrcode::{Color, QrCode};
use serde::{Deserialize, Serialize};

/// Words the user is asked to re-enter to prove the phrase was written down.
const BACKUP_QUIZ_WORDS: usize = 3;
const MAX_DEV_BLOCKS: u32 = 200;
/// The most block vote counts kept for History ([`AppCore::history`]):
/// one per mined block shown, far more than a page needs.
const VOTE_CACHE_MAX: usize = 4_096;
/// With no new block for this long (30 block intervals), the chain is
/// treated as stuck: the balance may be stale, so sending waits.
const STUCK_AFTER_SECS: u64 = 30 * 60;
/// How long the wallet waits for the built-in node to make progress
/// towards the block the wallet last checked, before following the node.
const NODE_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const LOOSER_NEEDS_PASSWORD: &str = "Making the limits looser needs your password.";
const LOOSER_WRONG_PASSWORD: &str =
    "Making the limits looser needs your password, and that password is not right.";
/// Display preferences, next to the wallet files. Not secret.
const PREFERENCES_FILE: &str = "preferences.json";

/// A message fit to show a person. Never contains secrets.
pub type UserError = String;

fn say(e: impl ToString) -> UserError {
    e.to_string()
}

/// Whether other nodes can reach this computer's node (owner, 2026-12-09):
/// for the calm note in Connection settings and the helper-node warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reachability {
    /// This wallet runs a full node set to accept connections.
    pub accepting: bool,
    /// What a seed found when it tried to connect back (`None`: not known
    /// yet, or not accepting).
    pub reachable: Option<bool>,
    /// The network's P2P port: what a router or firewall must let in.
    pub port: u16,
    /// Windows: whether Keystead's firewall rule exists (the shell looks;
    /// `None` elsewhere, or when it can't be told).
    pub firewall_rule: Option<bool>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub network: String,
    pub wallet_exists: bool,
    pub unlocked: bool,
    /// False until the user has proven they wrote the recovery phrase down.
    pub backup_confirmed: bool,
    pub preferences: Preferences,
    /// Family recovery is offered (test networks only until its external
    /// audit; ADR 0024).
    pub family_available: bool,
    /// "full" or "light": the mode running now (ADR 0034).
    pub mode: &'static str,
    /// Hash locks have an activation height on this network (ADR 0088):
    /// every test network; mainnet only once its genesis sets one. The
    /// Swap's self-custody method is live where this is true and "Coming
    /// soon" elsewhere.
    pub swaps_live: bool,
    /// The custodial Keystead market is open for trading (ADR 0103: it
    /// launches after the chain, once its server is live). Swap's market
    /// method and Trade are "Coming soon" until then; on test networks they
    /// show the test market's figures read-only (ADR 0123).
    pub market_open: bool,
    /// Mainnet with no wallet yet, and a testnet wallet in this computer's
    /// testnet folder: the first screen says it is still there and how to
    /// open it (owner, 2026-12-20; 1.0.0 starts on mainnet by default).
    pub testnet_wallet_here: bool,
}

/// Whether a testnet wallet sits beside the wallet folder `wallet_dir`
/// (`<app data>/<network>/wallet`): in `<app data>/testnet/wallet`.
pub fn testnet_wallet_beside(wallet_dir: &Path) -> bool {
    wallet_dir
        .parent()
        .and_then(Path::parent)
        .is_some_and(|base| Wallet::exists(&base.join(Network::Testnet.name()).join("wallet")))
}

/// The family split, for Settings. Holds no secret.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct FamilyInfo {
    pub threshold: u8,
    pub count: u8,
    pub created_at: u64,
    pub holders: Vec<HolderInfo>,
    /// Page files written and not yet deleted through the app.
    pub files: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HolderInfo {
    pub name: String,
    pub given: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TextSize {
    #[default]
    Normal,
    Large,
    Larger,
}

/// Light or dark (ux-guide §4, Settings), or as the computer is set.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// Display choices only. A mode changes what is shown, never what is
/// allowed, so nothing here is a security setting and the file is plain.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    pub advanced: bool,
    pub text_size: TextSize,
    /// Notify when money arrives.
    #[serde(default = "yes")]
    pub notify_received: bool,
    /// Notify for each mining or staking reward (off by default).
    #[serde(default)]
    pub notify_rewards: bool,
    /// Put amounts in notifications. Off by default: notifications can
    /// show on a locked screen or while sharing the screen.
    #[serde(default)]
    pub notify_amounts: bool,
    /// Notify when a chat message arrives (who wrote, never what).
    #[serde(default = "yes")]
    pub notify_chat: bool,
    /// Darker secondary text and stronger borders.
    #[serde(default)]
    pub high_contrast: bool,
    /// Light, dark, or as the computer is set (the default).
    #[serde(default)]
    pub theme: Theme,
    /// False until the user has been through the preferences step once.
    #[serde(default)]
    pub chosen: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Overview {
    /// Amounts are decimal KSTD strings, exact, e.g. "3.46104452".
    /// `spendable` + `not_spendable_yet`.
    pub balance: String,
    /// What can be sent right now. This is the number to show first.
    pub spendable: String,
    /// Not usable right now: `maturing` + `pending_change` + `incoming` +
    /// `staked` + `unlocking`.
    pub not_spendable_yet: String,
    /// Locked in staking by the user's own choice.
    pub staked: String,
    /// Unstaked, waiting out the unlock delay.
    pub unlocking: String,
    /// Payments from others on their way, not yet in a block.
    pub incoming: String,
    /// Mining rewards waiting out their 100 blocks.
    pub maturing: String,
    /// Change on its way back from a payment that has not confirmed.
    pub pending_change: String,
    pub wallet_height: u64,
    pub chain_height: u64,
    pub peers: usize,
    /// "ok", "syncing", "offline" or "stuck" (see [`Connection`]).
    pub connection: Connection,
    /// Time of the newest block the node has (Unix seconds).
    pub last_block_time: u64,
    /// The encrypted spending-safety record could not be read.
    pub safety_problem: bool,
    /// The user has proven they have the recovery phrase at least once.
    pub phrase_checked: bool,
    /// Total held at the public liquidity-pool address, read from the chain.
    /// `None` when unavailable (see `figures`).
    pub liquidity_pool_total: Option<String>,
    pub dev_fund_total: Option<String>,
    /// The yearly staking yield right now, e.g. "35.00" (percent).
    pub staking_apr: Option<String>,
    /// The spendable money is spread over more coins than one payment can
    /// hold: offer to combine them (ADR 0035).
    pub combine_suggested: bool,
    /// Where the three figures above come from (ADR 0034).
    pub figures: Figures,
    /// "full" or "light".
    pub mode: &'static str,
    /// Light mode: nodes not used because they showed another key than the
    /// one pinned (ADR 0043). Simple mode says so; the Node tab lists them.
    pub key_changed_nodes: usize,
    /// Light mode: what the client checked about stakes and votes itself
    /// (header-v4 §4), for the always-visible network status and the
    /// banners that need the user (a deep reorganisation to approve, an
    /// update). `None` in full mode, which checks everything.
    pub stake_check: Option<node_tab::StakeCheck>,
    /// Full mode: a branch has finalised history that conflicts with this
    /// node's own (`finality.md` §9 rule 6). The node stays on its own
    /// chain; the banner says never to switch on anyone's word.
    pub finality_conflict: bool,
    /// Full mode: minutes by which the chain's block times trail real time,
    /// when the node's clock-lag check warns (ADR 0070's addendum).
    pub clock_lag_minutes: Option<u64>,
    /// Full mode: this computer was offline longer than finality's
    /// weak-subjectivity period (`finality.md` §9, owner decision F3).
    pub offline_too_long: bool,
    /// How the balance above was checked, for Home's badge: `None` while
    /// the wallet isn't up to date (catching up, offline or stuck), when it
    /// can't say. Never a claim the wallet didn't earn: light mode's
    /// balance is checked here, against headers and filters, not "verified"
    /// (ADR 0034).
    pub balance_check: Option<BalanceCheck>,
    /// The network strip (ADR 0096): each mining lane's rate, and the
    /// staked and voting shares of coins issued so far. `None` while no
    /// header can be read.
    pub network: Option<network::NetworkStrip>,
    /// Mining and staking rewards received in the last 24 hours and the
    /// last 7 days (rolling, by this computer's clock), for Home's "earned
    /// today" and "earned this week" lines. Summed over the whole history
    /// in the wallet, never the page of it Home lists: rewards in blocks
    /// only, maturing ones included, cancelled or reorganised ones not.
    pub earned_24h: String,
    pub earned_7d: String,
}

/// Seconds in the "earned today" window.
const EARNED_DAY_SECS: u64 = 24 * 3_600;
/// Seconds in the "earned this week" window.
const EARNED_WEEK_SECS: u64 = 7 * 24 * 3_600;

/// How this computer checked the balance it shows.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BalanceCheck {
    /// Full mode: the built-in node checked every block itself.
    OwnNode,
    /// Light mode: checked here against block headers (proof of work, and
    /// every stake vote and stake root) and each block's filter against
    /// its header (ADR 0034, header-v4), with nothing taken on a node's
    /// word.
    LightChecked,
    /// Light mode, part of the chain followed after a long time away
    /// without enough nodes agreeing: checked against proof of work and
    /// filters, stake votes not (ADR 0034's "work only" label).
    LightWorkOnly,
}

/// Where chain-wide figures (pool and fund totals, the staking yield) come
/// from. A light wallet holds no coin set, so it can only repeat what
/// several nodes agree on; the UI says so.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Figures {
    /// Worked out by the built-in node from the chain.
    Verified,
    /// Reported identically by at least two nodes, unchecked.
    Nodes,
    /// Too few nodes agreed; nothing is shown.
    Unavailable,
}

/// The wallet's link to the network, in the terms the user sees.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Connection {
    Ok,
    /// Catching up with blocks the node already has.
    Syncing,
    /// No peers.
    Offline,
    /// Peers, but no new block for a long time.
    Stuck,
}

/// How many blocks behind the chain the wallet may be and still keep
/// Home's "checked" badge: new blocks every few seconds (an ASIC on a young
/// chain) would otherwise switch it off and on with each one.
const BADGE_LAG_BLOCKS: u64 = 2;

/// The wallet is behind the chain by at most [`BADGE_LAG_BLOCKS`], and has
/// scanned something (never ahead of the chain, which is not ready either).
fn just_behind(wallet_height: u64, chain_height: u64) -> bool {
    wallet_height > 0
        && wallet_height <= chain_height
        && chain_height - wallet_height <= BADGE_LAG_BLOCKS
}

/// Works out the connection state. Regtest has no peers and makes blocks
/// only on request, so it is never offline or stuck.
pub fn connection_state(
    network: Network,
    peers: usize,
    last_block_time: u64,
    now: u64,
    wallet_height: u64,
    chain_height: u64,
) -> Connection {
    if network != Network::Regtest {
        if peers == 0 {
            return Connection::Offline;
        }
        if now.saturating_sub(last_block_time) > STUCK_AFTER_SECS {
            return Connection::Stuck;
        }
    }
    // Not equal, rather than behind: a wallet ahead of the chain (the
    // built-in node catching up after light mode) is not ready either.
    if wallet_height != chain_height {
        Connection::Syncing
    } else {
        Connection::Ok
    }
}

/// Spending-safety settings and state, for the Settings screen. Amounts are
/// KSTD strings; `None` means "no limit" or "never wait".
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SafetyInfo {
    pub daily_limit: Option<String>,
    pub large_send: Option<String>,
    /// What can still be sent in the next 24 hours.
    pub left_today: Option<String>,
    /// A loosening waiting out its 24 hours.
    pub pending: Option<PendingSafety>,
    /// The wallet-wide limits in dollars, across every coin with a price
    /// (ADR 0090 #11). KSTD uses the KSTD settings above until it has one.
    pub usd: UsdSafetyInfo,
    /// Sending is paused (the safety record was reset).
    pub paused: bool,
    /// When the pause ends; `None` while it waits for the next sync.
    pub paused_until: Option<u64>,
    /// When the recovery phrase was last checked (Unix seconds).
    pub phrase_checked_at: Option<u64>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct PendingSafety {
    pub daily_limit: Option<String>,
    pub large_send: Option<String>,
    pub effective_at: u64,
}

/// The dollar settings, as dollar strings ("1000", "12.50").
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct UsdSafetyInfo {
    pub daily_limit: Option<String>,
    pub large_send: Option<String>,
    /// What can still be sent in the next 24 hours.
    pub left_today: Option<String>,
    /// `left_today` couldn't be counted just now: Bitcoin or Litecoin was
    /// busy syncing. Ask again shortly; it doesn't mean "no limit".
    pub left_today_busy: bool,
    pub pending: Option<PendingSafety>,
    /// Prices are fetched from exchanges (ADR 0090 #12).
    pub price_feed: bool,
    /// A switch-off of the price feed waiting out its 24 hours.
    pub price_feed_off_at: Option<u64>,
}

/// Picks which words (counting from 0, sorted) the user must type.
fn quiz_positions(count: usize) -> Result<Vec<usize>, UserError> {
    let mut positions = Vec::new();
    while positions.len() < BACKUP_QUIZ_WORDS.min(count) {
        let mut byte = [0u8; 1];
        getrandom::getrandom(&mut byte).map_err(say)?;
        // Tiny modulo bias is irrelevant for picking quiz questions.
        let position = usize::from(byte[0]) % count;
        if !positions.contains(&position) {
            positions.push(position);
        }
    }
    positions.sort_unstable();
    Ok(positions)
}

fn yes() -> bool {
    true
}

impl Default for Preferences {
    fn default() -> Self {
        Preferences {
            advanced: false,
            text_size: TextSize::Normal,
            notify_received: true,
            notify_rewards: false,
            notify_amounts: false,
            notify_chat: true,
            high_contrast: false,
            theme: Theme::System,
            chosen: false,
        }
    }
}

fn kstd_or_none(amount: Option<Amount>) -> Option<String> {
    amount.map(|a| a.to_kstd_string())
}

fn parse_setting(text: Option<&str>) -> Result<Option<Amount>, UserError> {
    text.map(|t| {
        Amount::parse_kstd(t)
            .filter(|a| !a.is_zero())
            .ok_or_else(|| "Enter the amount as a number above zero.".to_string())
    })
    .transpose()
}

/// A refused settings change in plain words: a loosening needs the right
/// password.
fn loosening_error(e: WalletError, password_given: bool) -> UserError {
    match e {
        WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) if !password_given => {
            LOOSER_NEEDS_PASSWORD.to_string()
        }
        WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) => {
            LOOSER_WRONG_PASSWORD.to_string()
        }
        other => say(other),
    }
}

/// Whole dollars, or dollars and cents when there are any.
fn dollars_text(m: MicroUsd) -> String {
    let (whole, cents) = (m.0 / 1_000_000, (m.0 % 1_000_000) / 10_000);
    if m.0.is_multiple_of(1_000_000) {
        whole.to_string()
    } else {
        format!("{whole}.{cents:02}")
    }
}

/// A dollar setting: whole dollars above zero, at most a billion.
fn parse_usd_setting(text: Option<&str>) -> Result<Option<MicroUsd>, UserError> {
    text.map(|t| {
        let t = t.trim();
        t.parse::<u64>()
            .ok()
            .filter(|d| (1..=1_000_000_000).contains(d) && t.bytes().all(|b| b.is_ascii_digit()))
            .map(MicroUsd::dollars)
            .ok_or_else(|| "Enter the amount as whole dollars above zero.".to_string())
    })
    .transpose()
}

/// What a notice is about. Security notices can never be switched off.
#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NoticeKind {
    Received,
    Reward,
    Security,
    /// A chat message or a new contact: who, never what they wrote.
    Chat,
    /// An atomic swap's progress: locked, claiming, refunding, done
    /// (ADR 0090 #7). Never amounts of the other side's, never keys.
    Swap,
    /// A new version, downloaded and its signature checked.
    Update,
}

/// A notification, raised by this wallet itself (there is no push server).
/// Never asks for anything, and never carries secrets.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    /// Unix seconds.
    pub time: u64,
    pub kind: NoticeKind,
    pub title: String,
    pub body: String,
    pub read: bool,
}

/// Notices kept for the in-app list; older ones are dropped.
const MAX_NOTICES: usize = 100;

/// What the notice watcher remembers between checks, for one unlocked
/// session, so each event is told once.
#[derive(Default)]
struct Watch {
    started: bool,
    seen: BTreeSet<String>,
    ready_told: BTreeSet<u64>,
    /// `effective_at` of the pending loosening already told about.
    pending_told: Option<u64>,
    paused_told: bool,
}

/// The wallet's state at one check.
struct Snapshot<'a> {
    history: &'a [HistoryItem],
    scheduled: &'a [ScheduledItem],
    /// `effective_at` of a pending loosening.
    pending: Option<u64>,
    paused: bool,
    now: u64,
    preferences: Preferences,
    /// Newest transaction time told about in an earlier session.
    seen_until: Option<u64>,
}

fn is_payment_in(item: &HistoryItem) -> bool {
    !item.outgoing && !item.mined && !item.staking_reward && item.staking.is_none()
}

fn is_reward(item: &HistoryItem) -> bool {
    !item.outgoing && (item.mined || item.staking_reward)
}

/// A yield in basis points as a percent with two decimals, e.g. "35.00".
/// "0.00" while voting is off, because nothing is paid then.
fn percent(basis_points: u64) -> String {
    format!("{}.{:02}", basis_points / 100, basis_points % 100)
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// An item's amount for a notice. Payments in and rewards always have one;
/// only a payment to ourselves can be unknown.
fn amount_text(item: &HistoryItem) -> &str {
    item.amount.as_deref().unwrap_or("an unknown amount of")
}

/// Works out the new notices since the last check. Pure, so it can be
/// tested on its own.
fn detect(watch: &mut Watch, s: &Snapshot<'_>) -> Vec<(NoticeKind, String, String)> {
    let mut out = Vec::new();
    let p = s.preferences;
    let money = |item: &HistoryItem, what: &str| {
        if p.notify_amounts {
            format!("{what} {} KSTD.", amount_text(item))
        } else {
            format!("{what} a payment. Open Keystead to see it.")
        }
    };
    if !watch.started {
        // First check after unlocking: what came in while the wallet was
        // closed is summed up once; everything already there is seen.
        watch.started = true;
        if let Some(until) = s.seen_until {
            let new = |item: &&HistoryItem| item.time > until;
            let received = s
                .history
                .iter()
                .filter(|i| is_payment_in(i))
                .filter(new)
                .count();
            let rewards = s
                .history
                .iter()
                .filter(|i| is_reward(i))
                .filter(new)
                .count();
            if received > 0 && p.notify_received {
                out.push((
                    NoticeKind::Received,
                    "Money received".to_string(),
                    format!(
                        "While the wallet was closed you received {}.",
                        plural(received, "payment", "payments")
                    ),
                ));
            }
            if rewards > 0 && p.notify_rewards {
                out.push((
                    NoticeKind::Reward,
                    "Rewards earned".to_string(),
                    format!(
                        "While the wallet was closed you earned {}.",
                        plural(rewards, "reward", "rewards")
                    ),
                ));
            }
        }
        watch.seen = s.history.iter().map(|i| i.txid.clone()).collect();
    } else {
        for item in s.history {
            if !watch.seen.insert(item.txid.clone()) {
                continue;
            }
            if is_payment_in(item) && p.notify_received {
                let (title, what) = if item.confirmations == 0 {
                    ("Payment on its way", "On its way to you:")
                } else {
                    ("Money received", "You received")
                };
                let body = if p.notify_amounts {
                    money(item, what)
                } else if item.confirmations == 0 {
                    "A payment is on its way to you. Open Keystead to see it.".to_string()
                } else {
                    money(item, "You received")
                };
                out.push((NoticeKind::Received, title.to_string(), body));
            } else if is_reward(item) && p.notify_rewards {
                let body = if p.notify_amounts {
                    format!("You earned {} KSTD.", amount_text(item))
                } else {
                    "You earned a reward. Open Keystead to see it.".to_string()
                };
                out.push((NoticeKind::Reward, "Reward earned".to_string(), body));
            }
        }
    }

    // Security notices: always on.
    for item in s.scheduled.iter().filter(|i| i.ready) {
        if watch.ready_told.insert(item.id) {
            out.push((
                NoticeKind::Security,
                "A scheduled payment is ready".to_string(),
                "Its 24-hour wait is over. Open Send money to check it once more and send it, or cancel it."
                    .to_string(),
            ));
        }
    }
    match (s.pending, watch.pending_told) {
        (Some(at), told) if told != Some(at) => {
            watch.pending_told = Some(at);
            out.push((
                NoticeKind::Security,
                "Safety settings are being made looser".to_string(),
                "This takes effect in 24 hours. If you did not ask for it, or someone told you to, open Settings and cancel it."
                    .to_string(),
            ));
        }
        (None, Some(at)) => {
            watch.pending_told = None;
            if s.now >= at {
                out.push((
                    NoticeKind::Security,
                    "Looser safety settings are now in effect".to_string(),
                    "The change you asked for a day ago now applies. You can make the settings stricter again at any time."
                        .to_string(),
                ));
            }
        }
        _ => {}
    }
    if s.paused && !watch.paused_told {
        out.push((
            NoticeKind::Security,
            "Sending is paused for a day".to_string(),
            "The wallet's safety record was reset, so sending waits 24 hours. Your money is safe."
                .to_string(),
        ));
    }
    watch.paused_told = s.paused;
    out
}

/// What a payment link asks for, ready for the Send form.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct LinkRequest {
    pub address: String,
    pub amount: Option<String>,
    /// Already safe to show as plain text.
    pub message: Option<String>,
    /// The note looks like a scam (`wallet-safety.md` Part 2): the warning
    /// in plain words.
    pub warning: Option<String>,
}

/// Bounds typed pieces from the UI before any work: at most 5 pieces (the
/// largest family split) of at most 1,000 bytes each.
fn check_typed_pieces<S: AsRef<str>>(pieces: &[S]) -> Result<(), UserError> {
    if pieces.is_empty() || pieces.len() > 5 || pieces.iter().any(|p| p.as_ref().len() > 1_000) {
        return Err("Type between 2 and 5 pieces, each the words from one page.".into());
    }
    Ok(())
}

/// A QR code as rows of modules; `true` is a dark square.
pub(crate) fn qr_modules(text: &str) -> Result<Vec<Vec<bool>>, UserError> {
    let code = QrCode::new(text.as_bytes()).map_err(say)?;
    let width = code.width();
    Ok(code
        .to_colors()
        .chunks(width)
        .map(|row| row.iter().map(|c| *c == Color::Dark).collect())
        .collect())
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ReceiveInfo {
    pub address: String,
    /// QR code as rows of modules; `true` is a dark square.
    pub qr: Vec<Vec<bool>>,
}

/// A mining address's signed link to the pool, ready to send.
#[derive(Debug)]
pub(crate) struct SignedPoolLink {
    address: String,
    btc: Option<String>,
    ltc: Option<String>,
    time: u64,
    signature: String,
}

/// Someone in the address book (ADR 0095): a name the user typed, local only.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ContactItem {
    pub address: String,
    pub name: String,
}

/// One of this wallet's receive addresses that has been handed out.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct OwnAddressItem {
    pub address: String,
    pub label: Option<String>,
    /// Money has arrived at it.
    pub paid: bool,
    /// The one Receive shows now.
    pub current: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AddressCheck {
    pub valid: bool,
    /// Why not, in plain words, when invalid.
    pub problem: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SendPreview {
    pub address: String,
    pub amount: String,
    pub fee: String,
    pub total: String,
    /// True the first time this wallet pays this address.
    pub new_recipient: bool,
    /// A known address that starts and ends like this one but is not it:
    /// the address-poisoning trick.
    pub lookalike_of: Option<String>,
    /// The name this address has in the address book, if it is there.
    pub to_name: Option<String>,
    /// Large and to a new address: nothing was signed; it can only be
    /// scheduled to wait 24 hours.
    pub needs_wait: bool,
    /// The fee rate actually paid, in base units per byte (0 when nothing
    /// was signed). Can be a little above the chosen rate when change too
    /// small to be worth an output joined the fee.
    pub fee_per_byte: u64,
    /// The fee is more than a tenth of the amount: warn in large type.
    pub high_fee: bool,
    /// How many coins were chosen by hand; 0 when chosen automatically.
    pub coins_chosen: u32,
    /// A fee or coins were chosen, but the payment must wait 24 hours: it
    /// will use the standard fee and choose coins when it is finally made.
    pub choices_dropped: bool,
    /// It also spends money from an earlier payment that the network
    /// dropped, so that one can never go through as well (ADR 0031).
    pub cancels_dropped: bool,
    /// Combining small coins (ADR 0035): how many coins become one. 0 for
    /// a payment. The money stays in the wallet; only the fee is spent.
    pub combines: u32,
    /// An inheritance-plan move within the wallet (ADR 0051): "start",
    /// "refresh", "end", "leftovers" or "claim". `None` for a payment.
    pub inheritance: Option<String>,
}

/// What the user is asked to approve outside the page, before a payment is
/// sent or a message signed (pentest F-17). Written here, from Rust's own
/// record of what will happen, never from anything the page sent back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub title: String,
    /// Exactly what happens, in plain words: amount and address, or the
    /// message's text.
    pub message: String,
    /// The approving button's label ("Send", "Sign").
    pub accept: String,
}

/// Asks the user to approve a payment or a signature somewhere the page
/// can't reach: the desktop app shows a native dialog from Rust. The page
/// can ask for a payment to be sent, but only the user, in that dialog,
/// can approve it, so a script running in the page (an injected one, or a
/// compromised package) can't send or sign on its own.
pub trait Approver {
    /// True only if the user approved; false if they cancelled. An error
    /// when the request was refused before it could be asked, with the
    /// plain reason (a key held down as it would open).
    fn approve(&self, approval: &Approval) -> Result<bool, UserError>;
}

/// About how long `blocks` take at `spacing` seconds each, in words.
fn about_blocks(blocks: u64, spacing: u64) -> String {
    let minutes = blocks.saturating_mul(spacing) / 60;
    let (count, unit) = if minutes < 120 {
        (minutes.max(1), "minute")
    } else if minutes < 48 * 60 {
        (minutes / 60, "hour")
    } else {
        (minutes / (24 * 60), "day")
    };
    format!("about {count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// Said when the user closes or cancels the approval dialog.
const NOT_APPROVED_SEND: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";
const NOT_SHOWN: &str = "This is not what was shown for confirming. Go back and start again.";

/// One of this wallet's transactions, decoded (Advanced mode's raw view,
/// ADR 0033). All of it is public on the chain.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RawTx {
    pub txid: String,
    /// Encoded size in bytes.
    pub size: usize,
    pub version: u32,
    pub lock_time: u32,
    /// A block's reward transaction: it spends nothing.
    pub coinbase: bool,
    pub inputs: Vec<RawInput>,
    pub outputs: Vec<RawOutput>,
    /// The whole transaction, hex-encoded.
    pub hex: String,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RawInput {
    /// The coin spent, as "txid:vout".
    pub spends: String,
    /// Whether it was this wallet's coin; only then is its amount known here.
    pub yours: bool,
    pub amount: Option<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct RawOutput {
    pub index: u32,
    pub amount: String,
    pub address: String,
    /// "pay", "stake" or "unbonding".
    pub kind: String,
    /// Whether the address is one of this wallet's.
    pub yours: bool,
    /// Where a stake's rewards go.
    pub reward_address: Option<String>,
    /// Whether that reward address is one of this wallet's.
    pub reward_yours: bool,
}

/// Newest blocks searched for one of the wallet's transactions that is not
/// where its record says (ADR 0033).
const RAW_LOOKBACK: u64 = 10;

/// One coin for choosing coins by hand (ADR 0030).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct CoinItem {
    /// "txid:vout", passed back to choose it.
    pub id: String,
    pub amount: String,
    pub address: String,
    pub confirmations: u64,
    /// "spendable", "maturing" (a reward) or "unlocking" (just unstaked).
    pub status: String,
    /// Blocks until a maturing or unlocking coin can be spent; else 0.
    pub blocks_until_spendable: u64,
}

/// A payment waiting out its 24 hours.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ScheduledItem {
    pub id: u64,
    pub address: String,
    pub amount: String,
    /// Unix seconds when the wait ends (the wallet must also be synced).
    pub ready_at: u64,
    pub ready: bool,
}

impl ScheduledItem {
    fn from(s: &ScheduledSend, ready: bool) -> Self {
        ScheduledItem {
            id: s.id,
            address: s.address.clone(),
            amount: s.amount.to_kstd_string(),
            ready_at: s.ready_at,
            ready,
        }
    }
}

/// What "Full history (CSV)" saved, for the screen to say.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HistoryExport {
    /// The file's name, without its folder.
    pub file: String,
    pub rows: usize,
    /// A coin's history passed the row bound: payments before this UTC date
    /// ("2026-10-01") aren't all in the file.
    pub complete_from: Option<String>,
    /// Coins (or payments) not in the file, and why, in plain words.
    pub left_out: Vec<String>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct HistoryItem {
    pub txid: String,
    pub outgoing: bool,
    /// What moved, without the fee (as [`TxDetails::amount`]). `None` only
    /// for a payment to ourselves taken back out of its block, until it is
    /// in a block again.
    pub amount: Option<String>,
    /// A payment whose whole value went to this wallet's own addresses.
    pub to_self: bool,
    pub fee: Option<String>,
    /// Unix seconds.
    pub time: u64,
    /// 0 while waiting for a block.
    pub confirmations: u64,
    /// True for a mining or staking reward.
    pub mined: bool,
    /// True when the reward was payment for this wallet's stakes voting.
    pub staking_reward: bool,
    /// A block this wallet mined: the approvals the next block carried on
    /// it (backups filling a missed seat included, as consensus counts
    /// them), out of the committee's seats (`of`, `vote::COMMITTEE_SIZE`).
    /// `None` for everything else, until the next block, before voting
    /// starts, and in light mode (which doesn't count votes).
    pub votes: Option<explorer::Votes>,
    /// Blocks until a mining reward can be spent; 0 for everything else
    /// and for rewards that have matured.
    pub blocks_until_spendable: u64,
    /// "staked" or "unstaked" when the user moved their own coins into or
    /// out of staking; `amount` is then how much was moved.
    pub staking: Option<String>,
    /// Light mode: in a block that stakers may have cancelled, by the
    /// nodes' word only (ADR 0034). Counted, but flagged.
    pub possibly_cancelled: bool,
    /// In a block a final checkpoint covers (`finality.md` §10).
    #[serde(rename = "final")]
    pub is_final: bool,
    /// The owner of an inheritance this wallet is heir to moved their own
    /// coins (ADR 0051): nothing of this wallet's moved.
    pub inheritance: bool,
}

/// One transaction's Details view (ADR 0029): facts only; the UI words them.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct TxDetails {
    pub txid: String,
    /// "sent", "sent_to_self", "received", "mined", "staking_reward",
    /// "staked" or "unstaked". A "received" with no confirmations is a
    /// payment on its way.
    pub kind: String,
    /// What moved, without the fee. `None` only for a payment to ourselves
    /// taken back out of its block by a reorg or a rejected block.
    pub amount: Option<String>,
    /// Network fee, for transactions this wallet paid for.
    pub fee: Option<String>,
    /// Amount plus fee, for payments to someone else.
    pub total: Option<String>,
    /// Unix seconds: block time once confirmed, time seen before that.
    pub time: u64,
    pub confirmations: u64,
    /// Block number, once confirmed.
    pub block: Option<u64>,
    /// Blocks until a reward can be spent; 0 otherwise.
    pub blocks_until_spendable: u64,
    /// Who was paid. Known only for payments made from this computer.
    pub recipient: Option<String>,
    /// This wallet's receiving addresses the transaction paid.
    pub paid_to: Vec<String>,
    /// As [`HistoryItem::possibly_cancelled`].
    pub possibly_cancelled: bool,
    /// In a block a final checkpoint covers (`finality.md` §10): it can
    /// never be reversed short of a third of the stake being burned.
    #[serde(rename = "final")]
    pub is_final: bool,
    /// Confirmed but not final yet, while finality runs: about how many
    /// blocks (a minute each) until a final checkpoint covers it. `None`
    /// when final, unconfirmed, or finality hasn't finalised anything yet.
    pub blocks_until_final: Option<u64>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StakeItem {
    /// Identifies the stake when unstaking it.
    pub id: String,
    /// The name the user gave it (ADR 0095), local only.
    pub name: Option<String>,
    pub amount: String,
    /// Blocks until this stake starts to count; 0 once it does.
    pub blocks_until_counting: u64,
    /// The block that locked it (Advanced mode's breakdown, ADR 0033).
    pub locked_at: u64,
    /// The first block it counts for voting and rewards.
    pub counts_from: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct UnlockingItem {
    pub amount: String,
    pub blocks_until_spendable: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StakingInfo {
    pub staked: String,
    pub unlocking: String,
    /// What could be staked right now.
    pub spendable: String,
    pub min_stake: String,
    /// Blocks before a new stake counts.
    pub stake_age_blocks: u64,
    /// Blocks before unstaked coins can be spent.
    pub unlock_delay_blocks: u64,
    pub stakes: Vec<StakeItem>,
    pub unlocking_coins: Vec<UnlockingItem>,
    /// Stake and unlocking coins burned because their finality key signed
    /// two conflicting votes (`finality.md` §8, §12); "0" when none.
    pub burned: String,
    /// False until rewards exist: staking earns nothing yet.
    pub rewards_live: bool,
    /// The yearly yield for stakes that vote, in percent with two
    /// decimals, e.g. "35.00". "0.00" while voting is off: nothing is paid.
    pub apr_percent: String,
    /// Where `apr_percent` and `network_voting_stake` come from; both are
    /// empty when [`Figures::Unavailable`] (ADR 0034).
    pub figures: Figures,
    /// False in light mode: a light wallet cannot vote, so new stakes are
    /// refused there (unlocking still works).
    pub can_stake: bool,
    /// Everything this wallet's stakes have been paid for voting.
    pub rewards_earned: String,
    /// True while blocks need stake votes (enough stakes exist network-wide).
    /// `None` when not known (light mode, figures unavailable).
    pub voting_active: Option<bool>,
    /// Stakes the network needs before voting switches on.
    pub min_voting_stakes: usize,
    /// The first block whose voter period can have voters (ADR 0036): no
    /// staking rewards are paid before it, whatever is staked.
    pub voting_starts_at: u64,
    /// Blocks from the chain's tip until then; 0 once reached.
    pub blocks_until_voting: u64,
    /// Votes this wallet's stakes have cast since the app was opened.
    pub votes_cast: u64,
    /// Finality signing on this computer (`finality.md` §12): "on",
    /// "watching" (checking no other computer signs with the key),
    /// "confirming" (waiting for the chain to be confirmed before the
    /// watch: peers in 4 network groups, or 2 seed servers; ADR 0079, ADR
    /// 0120), "conflict" (waiting: a peer shows another branch, ADR 0120),
    /// "stopped" (the key signed elsewhere) or "off" (the user turned it
    /// off here, or light mode, which can't sign).
    pub finality_signing: String,
    /// While "watching": blocks until signing starts.
    pub finality_blocks_until_on: u64,
    /// While "confirming": network groups that confirm the chain so far,
    /// of the 4 needed.
    pub finality_confirming_groups: Option<usize>,
    /// While "confirming": seed servers that confirm it so far, of the 2
    /// that open the long watch instead (ADR 0120). `None` when the release
    /// pins no seeds (mainnet until its seeds exist): that path is closed.
    pub finality_confirming_seeds: Option<usize>,
    /// While "confirming": pinned seed servers connected at all, whatever
    /// they confirm. 0 means none can be reached.
    pub finality_seeds_connected: Option<usize>,
    /// While "watching": the watch is the long one, the first time on this
    /// computer when only the seed servers confirmed the chain (ADR 0120).
    pub finality_long_watch: bool,
    /// All stake that counts for voting at the next block, network-wide
    /// (Advanced mode's breakdown, ADR 0033).
    pub network_voting_stake: String,
}

/// What loading a signing history took in (ADR 0079).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ImportedHistory {
    pub votes: usize,
    /// The latest target epoch among them.
    pub highest_epoch: u64,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct StakingPreview {
    /// "stake" or "unstake".
    pub action: String,
    /// Staking: the amount locked. Unstaking: what comes back after the fee.
    pub amount: String,
    pub fee: String,
    /// Blocks until the result takes effect: until the stake counts, or
    /// until the unstaked coins can be spent.
    pub wait_blocks: u64,
}

/// A mining lane that is on, for the tray (`AppCore::mining_lanes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiningLane {
    /// "CPU mining" or "GPU mining".
    pub name: &'static str,
    /// On but not hashing now (battery, heat, lane cap, or by the user).
    pub paused: bool,
}

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct MinerInfo {
    /// Any lane is mining.
    pub running: bool,
    /// The CPU lane is mining (Advanced mode switches it apart from the
    /// GPU's).
    pub cpu: bool,
    /// Processor threads in use (or that would be used on start).
    pub threads: usize,
    pub max_threads: usize,
    pub tries_per_second: u64,
    pub blocks_found: u64,
    /// "battery" or "hot" while the miner is holding back on purpose.
    pub paused: Option<String>,
    /// Processor temperature in Celsius, where the system reports one.
    pub temperature: Option<f32>,
    /// A problem getting or submitting work, in plain words.
    pub problem: Option<String>,
    /// The lanes mining, in plain words ("CPU mining", "GPU mining";
    /// ADR 0067). Empty when off.
    pub lanes: Vec<String>,
    /// The CPU lane's algorithm, by name ("RandomX").
    pub algorithm: String,
    /// RandomX is building what it needs (seconds, about every 34 hours).
    pub preparing: bool,
    /// RandomX's fast mode (2.3 GB) is in use; `None` until it's ready.
    pub fast_mode: Option<bool>,
    /// Fast mode was wanted but this computer hadn't the memory free.
    pub low_memory: bool,
    /// With `low_memory`: how much more memory to free for fast mode, in
    /// tenths of a GB (rounded up); `None` when it can't be worked out
    /// (enough looked free and the allocation failed anyway).
    pub memory_to_free_tenths: Option<u64>,
    /// What fast mode needs free, in tenths of a GB.
    pub fast_mode_needs_tenths: u64,
    /// RandomX threads this processor's L3 cache holds (2 MB each), within
    /// its threads; `None` when the cache's size isn't known. Only shown;
    /// never applied by itself.
    pub suggested_threads: Option<usize>,
    /// The CPU lane is held at the cap: RandomX has 40 of the last 100
    /// blocks, so the node gives it nothing to mine until the share drops.
    pub capped: bool,
    /// While a lane is capped and mining solo: which of this wallet's
    /// lanes the chain has room for now. `None` otherwise.
    pub lane_room: Option<LaneRoom>,
    /// The GPUs that can mine KawPow (ADR 0067), by name, in the order
    /// [`AppCore::miner_start_gpu`] numbers them.
    pub gpus: Vec<String>,
    /// The GPU Simple mode's Start also mines on: the first whose
    /// temperature its driver reports, so a hot card pauses on its own
    /// (ADR 0067). `None` where no GPU's temperature can be read: then
    /// it stays off unless switched on in Advanced mode.
    pub auto_gpu: Option<usize>,
    /// The GPU lane, while it runs.
    pub gpu: Option<GpuLaneInfo>,
    /// The CPU lane's shares while it mines for a pool; `None` solo.
    pub shares: Option<PoolShares>,
    /// While mining waits for launch (ADR 0126): the launch time (Unix
    /// seconds), when this network's block 1 needs the launch beacon and
    /// the chain is still at genesis. Simple mode says so in plain words.
    pub waiting_for_launch: Option<u64>,
}

/// How long after the launch Simple mode still says mining is about to
/// start (ADR 0126): past it, block 1 has long been found.
const LAUNCH_WAIT_SHOWN_SECS: u64 = 30 * 60;

/// Which lanes the cap leaves room for on the chain's tip (multi-algo §7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LaneRoom {
    /// RandomX, the processor's lane.
    pub cpu: bool,
    /// KawPow, the graphics card's lane.
    pub gpu: bool,
}

/// A lane's shares sent to its pool since it started: the pool's answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PoolShares {
    pub accepted: u64,
    pub rejected: u64,
}

/// The GPU lane's state (ADR 0067).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GpuLaneInfo {
    /// Which of [`MinerInfo::gpus`] it mines on.
    pub index: usize,
    /// "low", "medium" or "high": how much the card does per run (Advanced
    /// mode). Lower keeps the screen smoother while it mines.
    pub intensity: String,
    pub device: String,
    pub tries_per_second: u64,
    pub blocks_found: u64,
    /// A problem with the GPU or with work, in plain words.
    pub problem: Option<String>,
    /// The card's temperature in Celsius, where its driver reports one.
    pub temperature: Option<f32>,
    /// "battery" or "hot" while the GPU lane holds back on purpose (a hot
    /// card pauses only this lane).
    pub paused: Option<String>,
    /// Its shares while it mines for a pool; `None` solo.
    pub shares: Option<PoolShares>,
    /// Building KawPow's dataset (DAG) for the epoch: on start and about
    /// every 5 days (7,500 blocks); nothing is hashed meanwhile.
    pub preparing: bool,
    /// Held at the cap: KawPow has 40 of the last 100 blocks.
    pub capped: bool,
}

struct Active {
    wallet: Wallet,
    /// Held only until the backup is confirmed, so the phrase can be shown
    /// and the quiz checked. Wiped when dropped.
    phrase: Option<RecoveryPhrase>,
    quiz: Vec<usize>,
    /// A recovery-phrase check-up in progress: the phrase (unlocked with the
    /// password, wiped when dropped) and the positions asked.
    checkup: Option<(RecoveryPhrase, Vec<usize>)>,
    /// What has already been notified this session.
    watch: Watch,
    prepared: Option<PreparedSend>,
    /// The inheritance move `prepared` is, if any (ADR 0051): only
    /// [`AppCore::confirm_move`] naming that move sends it.
    prepared_move: Option<&'static str>,
    prepared_staking: Option<PreparedStaking>,
    /// A delegation to a helper node, waiting for its confirm step.
    prepared_delegation: Option<keystead_wallet_core::PreparedDelegation>,
    /// A helper's node record waiting for its confirm step (`helper_run`).
    prepared_node_record: Option<keystead_wallet_core::PreparedNodeRecord>,
    /// A helper's settings, written only once its self-stake is sent
    /// (helper review M4): keyed by that stake's txid.
    pending_helper_file: Option<(keystead_common::Hash256, helper_run::HelperFile)>,
    /// `prepared_staking` is an heir's unstake of an owner's stake (ADR
    /// 0051): only [`AppCore::confirm_move`] naming it sends it, never
    /// [`AppCore::confirm_staking`].
    heir_unstake: bool,
    /// Whether this session's watch for the finality key signing elsewhere
    /// has begun (`finality.md` §12: at every start).
    finality_watch: bool,
    /// The random wait before signing the vote for a target epoch, in
    /// blocks after its slot.
    finality_delay: Option<(u64, u64)>,
    /// When the recovery words were made, if in this session
    /// ([`AppCore::create_wallet`]): Bitcoin's first sync, if it starts
    /// soon after, starts at the tip (BTC review B-2).
    made_at: Option<std::time::Instant>,
}

/// Where the wallet's chain data comes from (ADR 0034).
pub enum Backend {
    /// A full node running inside the app: checks everything.
    Full(Arc<Node>),
    /// The light client: other people's full nodes, checked as far as
    /// headers, filters and blocks allow.
    Light(Arc<LightSource>),
}

/// A random wait before signing a finality vote, in blocks after its slot:
/// up to half its inclusion window (`finality.md` §4 rule 2, §12).
fn signing_delay(params: &Params) -> u64 {
    let half = params.ffg.checkpoint_interval / 2;
    let mut bytes = [0u8; 8];
    // No randomness to be had: sign at once rather than not at all.
    if getrandom::getrandom(&mut bytes).is_err() || half == 0 {
        return 0;
    }
    u64::from_le_bytes(bytes) % half
}

/// What a feature that needs the full node says in light mode.
const NEEDS_FULL_NODE: &str =
    "This needs full-node mode. You can switch in Settings, under Connection.";

/// Light mode's stand-in for the miner's machine readings: there is no
/// mining in light mode, so nothing reads them (and the sensors are not
/// enumerated for nothing).
struct NoMining;

impl Environment for NoMining {
    fn on_battery(&self) -> Option<bool> {
        None
    }
    fn cpu_temperature(&self) -> Option<f32> {
        None
    }
}

/// How to make a chat store when there is none.
struct NewChat {
    /// Which of the wallet's chat identities it is
    /// ([`Chat::identity_number`]).
    identity_number: u64,
    /// Its relays (none: the nodes the user named).
    relays: Vec<String>,
    /// Relays' identities a search just saw, to pin: their salts, and
    /// their nodes' keys (ADR 0040).
    pins: Vec<(String, [u8; 32])>,
    key_pins: Vec<(String, [u8; 32])>,
}

/// The shortest time between two "Try again" dials, in seconds.
const TRY_AGAIN_SECS: u64 = 10;

/// The pause after a first cancelled approval. None in this crate's own
/// tests, which cancel and then approve throughout; the pause itself is
/// tested on the gate with a hand-moved clock, and on a core given the
/// real one.
#[cfg(not(test))]
const FIRST_APPROVAL_PAUSE: std::time::Duration = approval::FIRST_PAUSE;
#[cfg(test)]
const FIRST_APPROVAL_PAUSE: std::time::Duration = std::time::Duration::ZERO;

/// Longest one wallet sync pass holds the wallet lock before letting go
/// (owner report on 0.2.2). At least one block is scanned per pass.
const WALLET_SYNC_SLICE: std::time::Duration = std::time::Duration::from_secs(1);
/// How long the wallet is let go between two slices of a sync.
const WALLET_SYNC_YIELD: std::time::Duration = std::time::Duration::from_millis(50);

pub struct AppCore {
    /// Where the wallet's rollback pins are kept (ADR 0086 #17): the OS
    /// keychain, or its fallback folder; chosen on first use.
    pin_store: std::sync::OnceLock<Arc<dyn keystead_wallet_core::rollback::PinStore>>,
    backend: Backend,
    /// When "Try again" last dialled (unix seconds): at most one try per
    /// [`TRY_AGAIN_SECS`], however often the page asks.
    tried_at: AtomicU64,
    params: &'static Params,
    wallet_dir: PathBuf,
    network: Network,
    kdf: KdfParams,
    session: Mutex<Option<Active>>,
    /// `Some` only while the user has mining switched on. Never locked at
    /// the same time as `session`.
    miner: Mutex<Option<Miner>>,
    /// The GPU lane, `Some` only while the user has it switched on.
    gpu_miner: Mutex<Option<Miner>>,
    /// Each lane's pool connection while it mines for a pool (its share
    /// counts); `None` while it mines solo against the node.
    cpu_pool: Mutex<Option<Arc<keystead_miner::pool::PoolWork>>>,
    gpu_pool: Mutex<Option<Arc<keystead_miner::pool::PoolWork>>>,
    /// The votes each block carried on its parent, by the carrying block's
    /// hash (they never change): History asks every few seconds, and this
    /// spares reading the same blocks again. Bounded by
    /// [`VOTE_CACHE_MAX`].
    vote_counts: Mutex<BTreeMap<Hash256, Option<explorer::Votes>>>,
    /// Which GPU the GPU lane runs on, while it runs.
    gpu_index: std::sync::atomic::AtomicUsize,
    /// Its intensity ([`GpuIntensity::code`]).
    gpu_intensity: std::sync::atomic::AtomicU8,
    /// The GPUs OpenCL offers, found once (enumerating them is slow).
    gpus: std::sync::OnceLock<Vec<keystead_miner::opencl::GpuInfo>>,
    environment: Arc<dyn Environment>,
    /// Votes this wallet has cast since the app started.
    votes_cast: AtomicU64,
    /// Bumped by each check-up start, cancel and lock: a check-up keeps the
    /// phrase it unlocked only if nothing bumped it meanwhile.
    checkups: AtomicU64,
    /// The in-app notification list (newest last). Never locked together
    /// with `session`.
    notices: Mutex<Vec<Notice>>,
    next_notice: AtomicU64,
    /// A QR read is running; another waits its turn (ADR 0028).
    scanning: std::sync::atomic::AtomicBool,
    /// Advanced mode's event log (ADR 0032). Fixed wording only: never an
    /// address, amount or secret.
    activity: ActivityLog,
    /// The last sync that found something, for the Node tab.
    last_sync: Mutex<Option<SyncSummary>>,
    /// What slices of a sync that hasn't reached the tip yet did (scanned,
    /// downloaded, undone), logged as one when it gets there.
    sync_partial: Mutex<(u64, u64, u64)>,
    /// Peers seen at the last sync, to log arrivals and departures.
    seen_peers: Mutex<BTreeSet<u64>>,
    /// Light mode: nodes connected at the last sync, to log changes.
    seen_nodes: Mutex<Option<usize>>,
    /// Full-node mode, while the wallet waits for the node to catch up:
    /// when the node last made progress, and its height then.
    node_wait: Mutex<Option<(std::time::Instant, u64)>>,
    /// The last sync error logged, so a repeating one is logged once.
    last_sync_error: Mutex<Option<String>>,
    /// The miner's pause reason at the last sync, to log changes.
    last_pause: Mutex<Option<String>>,
    /// The unlocked wallet's chat (ADR 0037, 0038). Never locked at the
    /// same time as `session` (a chat round does network work, as the light
    /// sync does under `session`).
    chat: Mutex<Option<ChatSession>>,
    /// The official channels (WIRING.md, "Chat: official channels"),
    /// made at first use. Never held with `session` or `chat`.
    channels: Mutex<Option<Channels>>,
    /// Why chat isn't open, when it couldn't be.
    chat_problem: Mutex<Option<String>>,
    /// Bumped on every lock: a chat round (or a search for the chat backup)
    /// that began before it raises no notices, and installs nothing, after
    /// it. (Not the chat store's open count, which the wallet records.)
    chat_epoch: AtomicU64,
    /// The wallet is open and has no chat store here, so its chats can be
    /// brought back or started fresh (false when a store is here but
    /// couldn't be opened).
    chat_can_set_up: AtomicBool,
    /// Held while the wallet is created, restored, unlocked or locked, so
    /// those never interleave (chat could otherwise be left open while the
    /// wallet is locked). Taken before any other lock.
    lifecycle: Mutex<()>,
    /// One approval dialog at a time, and the pause after a cancel (ADR
    /// 0086 item 11). In memory only: a restart ends the pause.
    approvals: ApprovalGate,
    /// The BTC wallet, open while this wallet is unlocked and Bitcoin is on
    /// (ADR 0090). Lock order: `session`, then `btc`, then `swaps`.
    btc: Mutex<Option<btc::BtcSide>>,
    /// Makes the BTC light client (a fake one in tests).
    btc_net: Mutex<btc::BtcNetFactory>,
    /// Tests: the BTC wallet in memory, not in `btc.db`.
    btc_in_memory: AtomicBool,
    /// Tests: KSTD's measured block spacing, as if read from the chain
    /// (the swap deadline gap, S-4).
    #[cfg(test)]
    kstd_secs_for_tests: Mutex<Option<u64>>,
    /// Tests: the network the swap review S-1 lock gate reads, so a swap started
    /// on regtest can be held back as on a public network (review L-1).
    #[cfg(test)]
    gate_network_for_tests: Mutex<Option<Network>>,
    /// Tests: the mempool watch asks nothing (a real node's mempool hidden
    /// for a tick, as when every source is down).
    #[cfg(test)]
    mempool_blind_for_tests: AtomicBool,
    /// Tests: the next sent payment's record fails to save (BTC review B-5).
    #[cfg(test)]
    fail_send_record_for_tests: AtomicBool,
    /// The latest agreed BTC price (micro-dollars per coin) and when.
    btc_price: Mutex<Option<(price::MicroUsd, u64)>>,
    /// The Litecoin wallet, open while this wallet is unlocked and
    /// Litecoin is on (phase 8 L4). Lock order: after `btc`.
    ltc: Mutex<Option<btc::BtcSide>>,
    /// Makes the Litecoin light client (a fake one in tests).
    ltc_net: Mutex<btc::BtcNetFactory>,
    /// The latest agreed LTC price and when.
    ltc_price: Mutex<Option<(price::MicroUsd, u64)>>,
    /// SOL, open while this wallet is unlocked and SOL is on (phase 8 S2).
    /// Taken alone: never held while asking servers, nor with another.
    sol: Mutex<Option<sol::SolSide>>,
    /// The latest agreed SOL price and when.
    sol_price: Mutex<Option<(price::MicroUsd, u64)>>,
    /// ETH and USDC, open while this wallet is unlocked and ETH is on
    /// (phase 8, ADR 0098). Lock order: after `sol`; never held while
    /// asking servers.
    eth: Mutex<Option<eth::EthSide>>,
    /// The latest agreed ETH price and when.
    eth_price: Mutex<Option<(price::MicroUsd, u64)>>,
    /// Makes the transport Ethereum's servers are asked over (a fake in
    /// tests).
    eth_transport: Mutex<eth::EthTransportFactory>,
    /// XMR, open while this wallet is unlocked and XMR is on (phase 8,
    /// ADR 0098). Lock order: after `eth`; never held while asking nodes.
    xmr: Mutex<Option<xmr::XmrSide>>,
    /// The XMR scan state and payments on their way. Taken before any
    /// other lock, and held while nodes are asked (`xmr.rs`).
    xmr_store: Mutex<Option<xmr::XmrStore>>,
    /// Raised when XMR closes: a scan in progress then keeps nothing.
    xmr_epoch: AtomicU64,
    /// The latest agreed XMR price and when.
    xmr_price: Mutex<Option<(price::MicroUsd, u64)>>,
    /// Makes the Monero nodes asked (fakes in tests).
    xmr_sources: Mutex<xmr::XmrSourcesFactory>,
    /// Held while KeyPay's sales file is read and written.
    keypay: Mutex<()>,
    /// The in-process test market (`trade.rs`), opened on first use; test
    /// networks only, gone when the app closes.
    trade: Mutex<Option<trade::TestMarket>>,
    /// Makes the transport SOL's servers are asked over (a fake in tests).
    sol_transport: Mutex<sol::SolTransportFactory>,
    /// The lane rates, for the tip they were worked out at: the overview
    /// is asked for every few seconds, the headers change once a block.
    lane_cache: Mutex<Option<(Hash256, Vec<network::LaneRate>)>>,
    /// When the price was last asked for.
    price_tried: AtomicU64,
    /// The sealed swap records, while unlocked.
    swaps: Mutex<Option<swaps::SwapBook>>,
    /// The tips (KSTD, Bitcoin, Litecoin) the restore scan last ran at.
    swaps_scanned: Mutex<Option<(u64, u64, u64)>>,
    /// Swaps were checked since the wallet opened or the computer woke;
    /// chat waits for it (ADR 0090 #8).
    swaps_checked: AtomicBool,
    /// The viewer's UTC offset in minutes (`i32::MIN`: unknown).
    utc_offset: std::sync::atomic::AtomicI32,
    /// Swap counters handed out this session and not yet started.
    reserved_counters: Mutex<BTreeSet<u32>>,
    /// The self-custody swap board (`offers`), read this run.
    offer_board: Mutex<Option<offers::OfferBoard>>,
    /// In-app updates and signed announcements (`updates.rs`).
    updates: updates::Updates,
}

/// Light mode's stake checking, as the Node tab shows it (header-v4 §4).
fn stake_check(light: &LightSource) -> Result<node_tab::StakeCheck, UserError> {
    let (label, work_only_from) = match light.chain_label().map_err(say)? {
        ChainLabel::StakeVerified => ("verified", None),
        ChainLabel::ProofOfWorkOnly { from } => ("work_only", Some(from)),
    };
    let (branch, pending_height, approval) = match light.branch_status() {
        BranchStatus::UpToDate => ("up_to_date", None, None),
        BranchStatus::HeavierPending { height } => ("heavier_pending", Some(height), None),
        BranchStatus::NeedsApproval {
            fork,
            fork_height,
            tip,
            tip_height,
            reason,
        } => {
            let (reason, blocks) = match reason {
                NeedsApproval::TooDeep { depth } => ("too_deep", depth),
                NeedsApproval::TooFarPastFork { past } => ("too_far_past_fork", past),
            };
            (
                "needs_approval",
                None,
                Some(node_tab::ForkApproval {
                    fork: fork.to_string(),
                    fork_height,
                    tip: tip.to_string(),
                    tip_height,
                    reason,
                    blocks,
                }),
            )
        }
    };
    Ok(node_tab::StakeCheck {
        label,
        work_only_from,
        branch,
        pending_height,
        approval,
        upgrade_from: light.upgrade_warning(),
        checkpoint_outdated: light.checkpoint_outdated(unix_now()).map_err(say)?,
        started_from: light.started_from().map_err(say)?,
    })
}

impl AppCore {
    pub fn new(node: Arc<Node>, wallet_dir: PathBuf, kdf: KdfParams) -> Self {
        Self::with_environment(node, wallet_dir, kdf, Arc::new(SystemEnvironment::new()))
    }

    /// As [`AppCore::new`], with the battery and temperature readings
    /// supplied by the caller (tests use fixed ones).
    pub fn with_environment(
        node: Arc<Node>,
        wallet_dir: PathBuf,
        kdf: KdfParams,
        environment: Arc<dyn Environment>,
    ) -> Self {
        let params = node.params;
        Self::with_backend(Backend::Full(node), params, wallet_dir, kdf, environment)
    }

    /// The app in light mode (ADR 0034): no node of its own, chain data
    /// from other people's full nodes through `source`.
    pub fn light(
        source: Arc<LightSource>,
        params: &'static Params,
        wallet_dir: PathBuf,
        kdf: KdfParams,
    ) -> Self {
        Self::with_backend(
            Backend::Light(source),
            params,
            wallet_dir,
            kdf,
            Arc::new(NoMining),
        )
    }

    fn with_backend(
        backend: Backend,
        params: &'static Params,
        wallet_dir: PathBuf,
        kdf: KdfParams,
        environment: Arc<dyn Environment>,
    ) -> Self {
        AppCore {
            pin_store: std::sync::OnceLock::new(),
            network: params.network,
            backend,
            tried_at: AtomicU64::new(0),
            params,
            updates: updates::Updates::new(&wallet_dir, params.network),
            wallet_dir,
            kdf,
            session: Mutex::new(None),
            miner: Mutex::new(None),
            gpu_miner: Mutex::new(None),
            cpu_pool: Mutex::new(None),
            gpu_pool: Mutex::new(None),
            vote_counts: Mutex::new(BTreeMap::new()),
            gpus: std::sync::OnceLock::new(),
            gpu_index: std::sync::atomic::AtomicUsize::new(0),
            gpu_intensity: std::sync::atomic::AtomicU8::new(GpuIntensity::Medium.code()),
            environment,
            votes_cast: AtomicU64::new(0),
            checkups: AtomicU64::new(0),
            notices: Mutex::new(Vec::new()),
            next_notice: AtomicU64::new(1),
            scanning: std::sync::atomic::AtomicBool::new(false),
            activity: ActivityLog::default(),
            last_sync: Mutex::new(None),
            sync_partial: Mutex::new((0, 0, 0)),
            seen_peers: Mutex::new(BTreeSet::new()),
            seen_nodes: Mutex::new(None),
            node_wait: Mutex::new(None),
            last_sync_error: Mutex::new(None),
            last_pause: Mutex::new(None),
            chat: Mutex::new(None),
            channels: Mutex::new(None),
            chat_problem: Mutex::new(None),
            chat_epoch: AtomicU64::new(0),
            chat_can_set_up: AtomicBool::new(false),
            lifecycle: Mutex::new(()),
            approvals: ApprovalGate::new(FIRST_APPROVAL_PAUSE),
            btc: Mutex::new(None),
            btc_net: Mutex::new(Box::new(|| {
                btc::KyotoNet::new().map(|net| Box::new(net) as Box<dyn btc::BtcNet>)
            })),
            btc_in_memory: AtomicBool::new(false),
            #[cfg(test)]
            kstd_secs_for_tests: Mutex::new(None),
            #[cfg(test)]
            gate_network_for_tests: Mutex::new(None),
            #[cfg(test)]
            mempool_blind_for_tests: AtomicBool::new(false),
            #[cfg(test)]
            fail_send_record_for_tests: AtomicBool::new(false),
            btc_price: Mutex::new(None),
            ltc: Mutex::new(None),
            ltc_net: Mutex::new(Box::new(|| {
                ltc::LtcNet::new().map(|net| Box::new(net) as Box<dyn btc::BtcNet>)
            })),
            ltc_price: Mutex::new(None),
            sol: Mutex::new(None),
            sol_price: Mutex::new(None),
            eth: Mutex::new(None),
            eth_price: Mutex::new(None),
            eth_transport: Mutex::new(eth::https()),
            xmr: Mutex::new(None),
            xmr_store: Mutex::new(None),
            xmr_epoch: AtomicU64::new(0),
            xmr_price: Mutex::new(None),
            xmr_sources: Mutex::new(xmr::public_nodes()),
            keypay: Mutex::new(()),
            trade: Mutex::new(None),
            sol_transport: Mutex::new(sol::https()),
            lane_cache: Mutex::new(None),
            price_tried: AtomicU64::new(0),
            swaps: Mutex::new(None),
            swaps_scanned: Mutex::new(None),
            swaps_checked: AtomicBool::new(false),
            utc_offset: std::sync::atomic::AtomicI32::new(i32::MIN),
            reserved_counters: Mutex::new(BTreeSet::new()),
            offer_board: Mutex::new(None),
        }
    }

    /// Once a wallet is open (created, restored or unlocked): the swap
    /// records, then Bitcoin if it is on or a swap is open (ADR 0093),
    /// with every open swap's watches registered again. Swaps are checked
    /// before chat runs (ADR 0090 #8).
    fn after_open(&self) {
        self.swaps_checked.store(false, Ordering::SeqCst);
        self.open_swaps();
        self.open_btc();
        self.open_ltc();
        self.open_sol();
        self.open_eth();
        self.open_xmr();
    }

    /// Asks the user through `approver`, unless another approval is open or
    /// a cancel's pause is running (ADR 0086 item 11): then the plain
    /// reason is the error. True only if approved.
    fn ask(&self, approver: &dyn Approver, approval: &Approval) -> Result<bool, UserError> {
        self.approvals
            .ask(std::time::Instant::now, || approver.approve(approval))
    }

    /// The built-in full node, or the plain "needs full-node mode" message.
    fn node(&self) -> Result<&Arc<Node>, UserError> {
        match &self.backend {
            Backend::Full(node) => Ok(node),
            Backend::Light(_) => Err(NEEDS_FULL_NODE.into()),
        }
    }

    /// "full" or "light", for the UI.
    fn mode_name(&self) -> &'static str {
        if self.is_light() {
            "light"
        } else {
            "full"
        }
    }

    /// Whether the app runs in light mode.
    pub fn is_light(&self) -> bool {
        matches!(self.backend, Backend::Light(_))
    }

    /// Runs `action` with the chain-data source for the current mode.
    fn with_source<T>(&self, action: impl FnOnce(&dyn ChainSource) -> T) -> T {
        match &self.backend {
            Backend::Full(node) => action(&NodeSource(Arc::clone(node))),
            Backend::Light(light) => action(light.as_ref()),
        }
    }

    /// The best block's height, hash and time, without network work: the
    /// node's, or the light client's best checked header.
    fn chain_tip(&self) -> Result<(u64, Hash256, u64), UserError> {
        match &self.backend {
            Backend::Full(node) => {
                let (height, hash) = {
                    let chain = lock(&node.chain);
                    (chain.height(), chain.tip_hash())
                };
                let time = lock(&node.chain).entry(&hash).map_or(0, |e| e.header.time);
                Ok((height, hash, time))
            }
            Backend::Light(light) => {
                let (height, hash) = light.known_tip().map_err(say)?;
                let time = light
                    .header(&hash)
                    .map_err(|e| e.0)?
                    .map_or(0, |header| header.header.time);
                Ok((height, hash, time))
            }
        }
    }

    /// Nodes connected right now: the built-in node's peers, or the light
    /// client's nodes.
    fn connected_nodes(&self) -> usize {
        match &self.backend {
            // Nodes only: a light wallet or chat app connected to us passes
            // nothing on (ADR 0048), so it doesn't make us online.
            Backend::Full(node) => node.peers().iter().filter(|p| !p.client).count(),
            Backend::Light(light) => light.connected().len(),
        }
    }

    /// The headers behind the tip, oldest first, up to
    /// [`network::MAX_WALK`], genesis left out: the built-in node's index,
    /// or the light client's checked headers (which start at a checkpoint).
    fn recent_headers(
        &self,
        tip: Hash256,
    ) -> Result<Vec<keystead_consensus::pow::HeaderInfo>, UserError> {
        use keystead_consensus::pow::HeaderInfo;
        let mut out = Vec::new();
        let mut hash = tip;
        match &self.backend {
            Backend::Full(node) => {
                let chain = lock(&node.chain);
                while out.len() < network::MAX_WALK {
                    let Some(entry) = chain.entry(&hash) else {
                        break;
                    };
                    if entry.height == 0 {
                        break;
                    }
                    out.push(HeaderInfo::from(&entry.header));
                    hash = entry.header.prev_hash;
                }
            }
            Backend::Light(light) => {
                while out.len() < network::MAX_WALK {
                    let Some(header) = light.header(&hash).map_err(|e| e.0)?.map(|d| d.header)
                    else {
                        break;
                    };
                    // Genesis: no lane's block.
                    if header.prev_hash == Hash256::ZERO {
                        break;
                    }
                    out.push(HeaderInfo::from(&header));
                    hash = header.prev_hash;
                }
            }
        }
        out.reverse();
        Ok(out)
    }

    /// The network strip (ADR 0096). The lanes are worked out once per tip;
    /// the shares come with the chain-wide figures.
    fn network_strip(
        &self,
        tip: Hash256,
        figures: Option<&(ChainStats, bool)>,
    ) -> Result<network::NetworkStrip, UserError> {
        let cached = lock(&self.lane_cache)
            .as_ref()
            .filter(|(at, _)| *at == tip)
            .map(|(_, lanes)| lanes.clone());
        let lanes = match cached {
            Some(lanes) => lanes,
            None => {
                let lanes =
                    network::lane_rates(&self.recent_headers(tip)?, self.params.algo_spacing);
                *lock(&self.lane_cache) = Some((tip, lanes.clone()));
                lanes
            }
        };
        let supply = figures.and_then(|(stats, _)| stats.supply.map(|s| (s, stats)));
        let (cap_limit, cap_active_algos, cap_active_blocks) = network::cap_figures();
        Ok(network::NetworkStrip {
            cap_in_force: network::cap_in_force(&lanes),
            cap_limit,
            cap_active_algos,
            cap_active_blocks,
            lanes,
            staked_share_bp: supply
                .and_then(|(s, _)| network::share_bp(s.staked_units, s.issued_units)),
            voting_share_bp: supply
                .and_then(|(s, stats)| network::share_bp(stats.voting_stake_units, s.issued_units)),
            shares_from: match figures {
                Some((stats, true)) if stats.supply.is_some() => Figures::Verified,
                Some((stats, false)) if stats.supply.is_some() => Figures::Nodes,
                _ => Figures::Unavailable,
            },
        })
    }

    /// Chain-wide figures, and whether they are checked: computed by the
    /// built-in node (checked), or agreed by several nodes in light mode
    /// (their word only). `None` in light mode when too few nodes agree.
    fn chain_figures(&self) -> Result<Option<(ChainStats, bool)>, UserError> {
        match &self.backend {
            Backend::Full(node) => Ok(Some((node.chain_stats().map_err(say)?, true))),
            // The figures last agreed: screens never wait on the network.
            // The background sync asks for new ones.
            Backend::Light(light) => Ok(light
                .cached_chain_stats()
                .map(|agreed| (agreed.stats, false))),
        }
    }

    fn with_wallet<T>(
        &self,
        action: impl FnOnce(&mut Active) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let mut session = lock(&self.session);
        let active = session
            .as_mut()
            .ok_or_else(|| "The wallet is locked. Enter your password to open it.".to_string())?;
        action(active)
    }

    pub fn status(&self) -> Result<Status, UserError> {
        let session = lock(&self.session);
        let backup_confirmed = match session.as_ref() {
            Some(active) => active.wallet.backup_confirmed().map_err(say)?,
            None => false,
        };
        Ok(Status {
            network: self.network.name().to_string(),
            wallet_exists: Wallet::exists(&self.wallet_dir),
            unlocked: session.is_some(),
            backup_confirmed,
            preferences: self.preferences(),
            family_available: self.network != Network::Mainnet,
            mode: self.mode_name(),
            swaps_live: swaps_open(self.network),
            market_open: MARKET_OPEN,
            testnet_wallet_here: self.network == Network::Mainnet
                && !Wallet::exists(&self.wallet_dir)
                && testnet_wallet_beside(&self.wallet_dir),
        })
    }

    fn family_allowed(&self) -> Result<(), UserError> {
        if self.network == Network::Mainnet {
            return Err("Family recovery is available on test networks only until it has been independently audited.".into());
        }
        Ok(())
    }

    /// The current family split, if any.
    pub fn family_info(&self) -> Result<Option<FamilyInfo>, UserError> {
        self.family_allowed()?;
        self.with_wallet(|active| {
            Ok(active.wallet.family().map_err(say)?.map(|f| FamilyInfo {
                threshold: f.threshold,
                count: f.count,
                created_at: f.created_at,
                holders: f
                    .holders
                    .into_iter()
                    .map(|h| HolderInfo {
                        name: h.name,
                        given: h.given,
                    })
                    .collect(),
                files: f.files,
            }))
        })
    }

    /// Makes family pieces and writes one printable page per person into
    /// `folder`. The words go from Rust straight to those files; only the
    /// file paths come back.
    pub fn make_family_pieces(
        &self,
        password: &str,
        threshold: u8,
        count: u8,
        names: &[String],
        folder: &std::path::Path,
    ) -> Result<Vec<String>, UserError> {
        self.family_allowed()?;
        // The password is stretched before taking the wallet, so the rest
        // of the app is not held up meanwhile.
        let phrase = Wallet::recovery_phrase(&self.wallet_dir, self.network, password).map_err(
            |e| match e {
                WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) => {
                    "That password is not right.".to_string()
                }
                other => say(other),
            },
        )?;
        self.with_wallet(|active| {
            let written = active
                .wallet
                .make_family_pieces(&phrase, threshold, count, names, folder)
                .map_err(say)?;
            Ok(written.iter().map(|p| p.display().to_string()).collect())
        })
    }

    pub fn mark_piece_given(&self, index: usize, given: bool) -> Result<(), UserError> {
        self.family_allowed()?;
        self.with_wallet(|active| active.wallet.mark_piece_given(index, given).map_err(say))
    }

    /// Deletes the page files the app wrote. Returns how many.
    pub fn delete_family_files(&self) -> Result<usize, UserError> {
        self.family_allowed()?;
        self.with_wallet(|active| active.wallet.delete_family_files().map_err(say))
    }

    /// Practice recovery: whether these typed pieces rebuild this wallet.
    pub fn practice_family<S: AsRef<str>>(&self, pieces: &[S]) -> Result<bool, UserError> {
        self.family_allowed()?;
        check_typed_pieces(pieces)?;
        let pieces: Vec<&str> = pieces.iter().map(AsRef::as_ref).collect();
        self.with_wallet(|active| active.wallet.practice_family(&pieces).map_err(say))
    }

    /// Rebuilds recovery words from family pieces on a new install, for
    /// the user to write down and then restore with (the restore screen's
    /// existing exception). Needs no wallet.
    pub fn recover_from_family<S: AsRef<str>>(
        &self,
        pieces: &[S],
    ) -> Result<SecretWords, UserError> {
        self.family_allowed()?;
        check_typed_pieces(pieces)?;
        let pieces: Vec<&str> = pieces.iter().map(AsRef::as_ref).collect();
        let phrase = RecoveryPhrase::from_family_pieces(&pieces).map_err(say)?;
        Ok(SecretWords::new(phrase.words()))
    }

    /// The public SLIP-39 word list, for checking typed pieces.
    pub fn piece_word_list() -> Vec<String> {
        keystead_wallet_core::slip39::word_list()
            .iter()
            .map(|w| w.to_string())
            .collect()
    }

    /// The saved display preferences; defaults if none were saved (or the
    /// file cannot be read, which costs nothing but the choices).
    pub fn preferences(&self) -> Preferences {
        std::fs::read(self.wallet_dir.join(PREFERENCES_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// The network's data folder, which holds the wallet folder.
    fn data_dir(&self) -> &std::path::Path {
        self.wallet_dir.parent().unwrap_or(&self.wallet_dir)
    }

    /// "Try again" on the offline banner (ux-guide §6): dials the nodes in
    /// Settings now, and for the built-in node the network's seed nodes
    /// too, instead of waiting for the next round. The background rounds go
    /// on as before. Name lookups can block, so the dialling runs on a
    /// thread of its own and the status shows what came of it. False when
    /// a try started less than [`TRY_AGAIN_SECS`] ago.
    pub fn try_again(&self) -> bool {
        let now = unix_now();
        let last = self.tried_at.load(Ordering::SeqCst);
        if now < last.saturating_add(TRY_AGAIN_SECS)
            || self
                .tried_at
                .compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return false;
        }
        let settings = self.connection_settings();
        let network = self.network;
        match &self.backend {
            Backend::Full(node) => {
                let node = Arc::clone(node);
                std::thread::spawn(move || {
                    let (found, _) = settings.resolve();
                    let seeds = keystead_node::seed_nodes::resolve_seed_nodes(network);
                    for addr in found.into_iter().map(|(_, a)| a).chain(seeds) {
                        // Refusals (a peer already there, a full table, a
                        // ban) are routine: the next round tries again.
                        let _ = node.connect(addr);
                    }
                });
            }
            Backend::Light(source) => {
                let source = Arc::clone(source);
                std::thread::spawn(move || {
                    let (found, _) = settings.resolve();
                    if !found.is_empty() {
                        source.set_nodes(found);
                    }
                });
            }
        }
        true
    }

    /// The saved connection settings. They take effect at the next start,
    /// so they can differ from the mode running now ([`Status::mode`]).
    pub fn connection_settings(&self) -> ConnectionSettings {
        ConnectionSettings::load(self.data_dir())
    }

    /// Saves new connection settings, to take effect after a restart.
    /// Allowed without an open wallet: the first-run choice comes before
    /// one exists. The user approves the change through `approver` first
    /// (review M4): which nodes the wallet trusts for its view of the chain
    /// isn't the page's to choose. Saving the settings already in force
    /// asks nothing; nor do the defaults (its own full node, accepting
    /// connections from other nodes and asking the router for a port, ADR
    /// 0113; counted in network stats, ADR 0119), unless they would drop a
    /// saved node or leave light mode.
    pub fn set_connection_settings(
        &self,
        approver: &dyn Approver,
        settings: ConnectionSettings,
    ) -> Result<ConnectionSettings, UserError> {
        let settings = settings.checked()?;
        let current = self.connection_settings();
        // Dropping a saved node, or leaving light mode, is asked too (ADR
        // 0086 item 11), though the defaults trust no one: a script in the
        // page could otherwise quietly undo the list the user chose.
        let dropped: Vec<&str> = current
            .nodes
            .iter()
            .filter(|node| !settings.nodes.contains(node))
            .map(String::as_str)
            .collect();
        let leaves_light = current.mode == Mode::Light && settings.mode != Mode::Light;
        // Counting in the network page's stats is judged apart
        // (docs/design/network-stats.md): turning it off shares less and is
        // never asked; turning it on is asked in a line of its own.
        let stats_on = settings.count_in_stats && !current.count_in_stats;
        let same_stats = |s: &ConnectionSettings| ConnectionSettings {
            count_in_stats: current.count_in_stats,
            ..s.clone()
        };
        let compared = same_stats(&settings);
        let loosens = compared != current && compared != same_stats(&ConnectionSettings::default());
        let connection_change = loosens || leaves_light || !dropped.is_empty();
        if connection_change || stats_on {
            let mut lines: Vec<String> = Vec::new();
            if connection_change {
                lines.extend(self.connection_lines(&settings, &dropped));
            }
            if stats_on {
                lines.push(
                    "Count this node in Keystead's network stats: once a day this computer \
                     connects to one of Keystead's seed servers to say it is online, with a \
                     random ID for that day and its release. The seed sees this computer's \
                     address for that moment, records only its country, and keeps no address."
                        .into(),
                );
            }
            let approval = Approval {
                title: "Change how the wallet connects".into(),
                message: lines.join("\n\n"),
                accept: "Save".into(),
            };
            if !self.ask(approver, &approval)? {
                return Err("You didn't approve it, so the settings weren't changed.".into());
            }
        }
        let saved = settings.save(self.data_dir())?;
        // At once, as well as from the next start.
        if let Backend::Full(node) = &self.backend {
            node.set_stats_enabled(saved.count_in_stats);
        }
        self.activity.push(format!(
            "Connection settings changed ({} mode next start)",
            saved.mode.name()
        ));
        Ok(saved)
    }

    /// What a connection change asks the user to approve, line by line.
    fn connection_lines(&self, settings: &ConnectionSettings, dropped: &[&str]) -> Vec<String> {
        {
            let nodes = settings.nodes.join(", ");
            let mut lines = vec![match (settings.mode, settings.nodes.is_empty()) {
                (Mode::Light, _) => format!(
                    "From the next start, get the chain from these nodes instead of this \
                     computer's own: {nodes}."
                ),
                (Mode::Full, true) => {
                    "From the next start, use this computer's own node.".to_string()
                }
                (Mode::Full, false) => format!(
                    "From the next start, use this computer's own node and connect to these \
                     nodes: {nodes}."
                ),
            }];
            if settings.accept_connections {
                lines.push(
                    "Other nodes may connect to this computer, and its internet address \
                     becomes public."
                        .into(),
                );
                if !settings.upnp_off {
                    lines.push(
                        "If your router allows it, the wallet asks it to open a port for them \
                         (UPnP), so nodes outside your home can reach this one."
                            .into(),
                    );
                }
            }
            if !dropped.is_empty() {
                lines.push(format!(
                    "Stop using these saved nodes: {}.",
                    dropped.join(", ")
                ));
            }
            lines.push("Only use nodes you chose yourself.".into());
            lines
        }
    }

    pub fn set_preferences(&self, preferences: Preferences) -> Result<(), UserError> {
        if !Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        let bytes = serde_json::to_vec_pretty(&preferences).map_err(say)?;
        std::fs::write(self.wallet_dir.join(PREFERENCES_FILE), bytes)
            .map_err(|_| "Could not save your preferences.".to_string())
    }

    /// The public BIP-39 word list, for autocompleting recovery words. It
    /// holds no secret.
    pub fn recovery_word_list() -> Vec<String> {
        RecoveryPhrase::word_list()
            .iter()
            .map(|w| w.to_string())
            .collect()
    }

    /// Checks typed recovery words before asking for a password, so a
    /// mistake is reported on the words step. Returns how many words there
    /// are. Nothing is kept.
    pub fn check_recovery_words(phrase_text: &str) -> Result<usize, UserError> {
        RecoveryPhrase::parse(phrase_text)
            .map(|phrase| phrase.word_count())
            .map_err(say)
    }

    /// Creates a new wallet and returns its recovery words (wiped when
    /// dropped). The app's command drops them at once: the backup screen
    /// asks for them itself ([`AppCore::backup_words`]).
    pub fn create_wallet(&self, password: &str) -> Result<SecretWords, UserError> {
        let _lifecycle = lock(&self.lifecycle);
        let (mut wallet, phrase) = Wallet::create_pinned(
            &self.wallet_dir,
            self.network,
            password,
            self.kdf,
            self.pins(),
        )
        .map_err(say)?;
        self.say_rollback(&wallet);
        let words = SecretWords::new(phrase.words());
        self.open_chat_for(&mut wallet, true);
        // A check-up started before this session keeps nothing in it.
        self.checkups.fetch_add(1, Ordering::SeqCst);
        *lock(&self.session) = Some(Active {
            wallet,
            phrase: Some(phrase),
            quiz: Vec::new(),
            checkup: None,
            watch: Watch::default(),
            prepared: None,
            prepared_move: None,
            prepared_staking: None,
            prepared_delegation: None,
            prepared_node_record: None,
            pending_helper_file: None,
            heir_unstake: false,
            finality_watch: false,
            finality_delay: None,
            made_at: Some(std::time::Instant::now()),
        });
        self.activity.push("New wallet created");
        self.after_open();
        Ok(words)
    }

    pub fn restore_wallet(&self, phrase_text: &str, password: &str) -> Result<(), UserError> {
        let _lifecycle = lock(&self.lifecycle);
        let phrase = RecoveryPhrase::parse(phrase_text).map_err(say)?;
        let mut wallet = Wallet::restore_pinned(
            &self.wallet_dir,
            self.network,
            &phrase,
            password,
            self.kdf,
            self.pins(),
        )
        .map_err(say)?;
        self.say_rollback(&wallet);
        // A chat store this wallet left on this device opens; otherwise its
        // chats are brought back from relays, or started fresh, by choice.
        self.open_chat_for(&mut wallet, false);
        // A check-up started before this session keeps nothing in it.
        self.checkups.fetch_add(1, Ordering::SeqCst);
        *lock(&self.session) = Some(Active {
            wallet,
            phrase: None,
            quiz: Vec::new(),
            checkup: None,
            watch: Watch::default(),
            prepared: None,
            prepared_move: None,
            prepared_staking: None,
            prepared_delegation: None,
            prepared_node_record: None,
            pending_helper_file: None,
            heir_unstake: false,
            finality_watch: false,
            finality_delay: None,
            made_at: None,
        });
        self.activity
            .push("Wallet restored from its recovery words");
        self.after_open();
        Ok(())
    }

    pub fn unlock(&self, password: &str) -> Result<(), UserError> {
        let _lifecycle = lock(&self.lifecycle);
        let mut wallet = Wallet::open_pinned(&self.wallet_dir, self.network, password, self.pins())
            .map_err(say)?;
        self.say_rollback(&wallet);
        // Before any coin opens its store: a wallet from before history
        // was encrypted (ADR 0122) has its history encrypted here, once.
        self.seal_history_at_rest(&mut wallet, password);
        // Someone who closed the app before confirming their backup needs
        // to see the phrase again.
        let phrase = if wallet.backup_confirmed().map_err(say)? {
            None
        } else {
            Some(Wallet::recovery_phrase(&self.wallet_dir, self.network, password).map_err(say)?)
        };
        // Last, once nothing can fail: chat never opens for a wallet that
        // stays locked.
        self.open_chat_for(&mut wallet, false);
        // A check-up started before this session keeps nothing in it.
        self.checkups.fetch_add(1, Ordering::SeqCst);
        *lock(&self.session) = Some(Active {
            wallet,
            phrase,
            quiz: Vec::new(),
            checkup: None,
            watch: Watch::default(),
            prepared: None,
            prepared_move: None,
            prepared_staking: None,
            prepared_delegation: None,
            prepared_node_record: None,
            pending_helper_file: None,
            heir_unstake: false,
            finality_watch: false,
            finality_delay: None,
            made_at: None,
        });
        self.activity.push("Wallet opened");
        self.after_open();
        Ok(())
    }

    /// The store for the wallet's rollback pins (ADR 0086 #17): the OS
    /// keychain where it answers, otherwise a folder outside the wallet's
    /// (`keychain.rs`). Tests keep theirs in memory.
    fn pins(&self) -> Arc<dyn keystead_wallet_core::rollback::PinStore> {
        Arc::clone(self.pin_store.get_or_init(|| {
            #[cfg(test)]
            {
                Arc::new(keystead_wallet_core::rollback::MemoryPins::new(
                    keystead_wallet_core::rollback::Protection::Keychain,
                ))
            }
            #[cfg(not(test))]
            {
                keychain::system_store(&self.wallet_dir)
            }
        }))
    }

    /// Uses `store` for the rollback pins instead of the computer's own
    /// (tests and tools); only before the first wallet is opened. Whether
    /// it was taken.
    pub fn set_pin_store(&self, store: Arc<dyn keystead_wallet_core::rollback::PinStore>) -> bool {
        self.pin_store.set(store).is_ok()
    }

    /// Says what the rollback pin found as the wallet opened (ADR 0086
    /// #17), in the Security notices.
    fn say_rollback(&self, wallet: &Wallet) {
        use keystead_wallet_core::rollback::Protection;
        use keystead_wallet_core::wallet::Rollback;
        let mut notices = Vec::new();
        match wallet.rolled_back() {
            Some(Rollback::Older) => {
                self.activity.push(
                    "This wallet's files were older than the last ones used on this computer",
                );
                notices.push((
                    NoticeKind::Security,
                    "This wallet's files went back to an older copy".to_string(),
                    "The wallet's files on this computer are older than the last ones it used here, so someone may have put an earlier copy back. To be safe, your safety settings went back to the defaults and sending waits 24 hours. Your money is untouched. If you put back a copy of the wallet folder yourself, nothing more is needed. Keystead never asks for your recovery words."
                        .to_string(),
                ));
            }
            Some(Rollback::PinMissing) => {
                self.activity
                    .push("This computer's record of the wallet's files was missing");
                notices.push((
                    NoticeKind::Security,
                    "This computer's record of your wallet was removed".to_string(),
                    "This computer keeps a small record of your wallet's latest files, so an older copy can't be put back unnoticed. That record is gone. To be safe, your safety settings went back to the defaults and sending waits 24 hours. Your money is untouched."
                        .to_string(),
                ));
            }
            None => {}
        }
        if wallet.pin_trouble() {
            self.activity.push(
                "The computer's keychain didn't answer: rollback protection is on the wallet folder alone this session",
            );
        }
        // No keychain and no settings folder for the fallback: no pins at
        // all. Said each time (there is nowhere to remember it was said).
        if wallet.pin_protection().is_none() && self.pins().protection() == Protection::Fallback {
            notices.push((
                NoticeKind::Security,
                "Rollback protection is off on this computer".to_string(),
                "This computer has no keychain Keystead can use and no settings folder to keep its record in, so an older copy of your wallet's files put back can't be noticed beyond what the wallet folder itself records."
                    .to_string(),
            ));
        }
        // The fallback, said once on this computer.
        if wallet.pin_protection() == Some(Protection::Fallback) {
            let store = self.pins();
            if matches!(store.get(keychain::WEAKER_SAID), Ok(None)) {
                let _ = store.set(keychain::WEAKER_SAID, "1");
                notices.push((
                    NoticeKind::Security,
                    "Rollback protection is weaker on this computer".to_string(),
                    "This computer has no keychain Keystead can use, so the record that stops an older copy of your wallet being put back is kept in a settings folder instead. It still catches the wallet folder being put back, but not a whole copy of your user account."
                        .to_string(),
                ));
            }
        }
        if !notices.is_empty() {
            self.add_notices(notices);
        }
    }

    /// ADR 0122, on the first unlock after the update: every plain
    /// history store beside the wallet is encrypted where it lies (the
    /// Bitcoin and Litecoin stores under SQLCipher, the JSON histories
    /// sealed), each checked before it replaces the original; then the
    /// wallet file is marked (format 3), and from then on a plain store is
    /// never taken as this wallet's. If any store can't be encrypted the
    /// mark waits and it is tried again at the next unlock; nothing is
    /// lost either way. The wallet's own database was encrypted as it
    /// opened.
    fn seal_history_at_rest(&self, wallet: &mut Wallet, password: &str) {
        use keystead_wallet_core::at_rest;
        if !at_rest::ENABLED || wallet.history_sealed() {
            return;
        }
        let keys = wallet.at_rest().clone();
        // Waits for the next unlock (a file held open, a disk error).
        let mut problems: Vec<String> = Vec::new();
        // Never going to encrypt (damaged, too large): moved aside, kept
        // beside it, so they don't hold the mark back for good.
        let mut set_aside: Vec<String> = Vec::new();
        for file in [btc::BTC_DB_FILE, ltc::LTC_DB_FILE] {
            let path = self.wallet_dir.join(file);
            match at_rest::is_plain_sqlite(&path) {
                // Opening a plain store before the mark encrypts it.
                Ok(true) => match keys.open_db(&path, false) {
                    Ok(_) => {}
                    // Public data only: rebuilt from the chain.
                    Err(at_rest::AtRestError::Damaged(..)) => {
                        let mut aside = path.as_os_str().to_owned();
                        aside.push(format!(".damaged-{}", unix_now()));
                        match std::fs::rename(&path, &aside) {
                            Ok(()) => set_aside.push(file.to_string()),
                            Err(e) => problems.push(format!("{file}: {e}")),
                        }
                    }
                    Err(e) => problems.push(e.to_string()),
                },
                Ok(false) => {}
                Err(e) => problems.push(e.to_string()),
            }
        }
        // 0.1.8's half-written XMR save, if a crash left one: plain, and
        // never read.
        let _ = std::fs::remove_file(self.wallet_dir.join(format!("{}.tmp", xmr::XMR_SCAN_FILE)));
        for file in [
            sol_history::HISTORY_FILE,
            eth_history::HISTORY_FILE,
            xmr::XMR_SCAN_FILE,
        ] {
            let store = match keys.history_file(&self.wallet_dir, file) {
                Ok(store) => store,
                Err(e) => {
                    problems.push(e.to_string());
                    continue;
                }
            };
            match store.migrate() {
                Ok(_) => {}
                Err(at_rest::AtRestError::Damaged(..)) => match store.set_aside_damaged() {
                    Ok(()) => set_aside.push(file.to_string()),
                    Err(e) => problems.push(e.to_string()),
                },
                Err(e) => problems.push(e.to_string()),
            }
        }
        if problems.is_empty() {
            match wallet.mark_history_sealed(password) {
                Ok(()) => self
                    .activity
                    .push("This wallet's history on this computer is now encrypted"),
                Err(e) => problems.push(e.to_string()),
            }
        }
        let mut notices = Vec::new();
        if !set_aside.is_empty() {
            notices.push((
                NoticeKind::Security,
                "Some saved history couldn't be encrypted".to_string(),
                format!(
                    "{} couldn't be read, so it was moved aside. The copy is kept, \
                     unencrypted, beside it in the wallet folder (its name ends in \
                     \".damaged-\" and a number); delete it if you don't need it. Bitcoin, \
                     Litecoin, SOL and Ethereum history is fetched again; XMR payment \
                     records in it can't be.",
                    set_aside.join(", ")
                ),
            ));
        }
        if !problems.is_empty() {
            for problem in &problems {
                self.activity.push(format!(
                    "Part of this wallet's history couldn't be encrypted yet ({problem}); it is tried again at the next unlock"
                ));
            }
            notices.push((
                NoticeKind::Security,
                "Your history isn't fully encrypted yet".to_string(),
                "Part of this wallet's saved history couldn't be encrypted this time, often \
                 because another program had the file open. Nothing was lost; it is tried \
                 again the next time you unlock."
                    .to_string(),
            ));
        }
        self.add_notices(notices);
    }

    /// Forgets the keys held in memory until the password is entered again.
    /// Mining stops too: with the wallet locked its on/off state would not
    /// be visible, and mining must never run hidden.
    pub fn lock_wallet(&self) {
        let _lifecycle = lock(&self.lifecycle);
        self.miner_stop();
        // A helper running here holds its key in memory: locking forgets it
        // (helper review H1). It starts again on unlock.
        self.helper_stop();
        // The wallet locks at once (taken out of the session: the screens
        // see it locked); chat closes with it once a round in progress has
        // ended.
        self.chat_epoch.fetch_add(1, Ordering::SeqCst);
        let closing = {
            let mut session = lock(&self.session);
            // A check-up still unlocking keeps nothing (see `checkups`).
            self.checkups.fetch_add(1, Ordering::SeqCst);
            session.take()
        };
        let chat = lock(&self.chat).take();
        // A clean close counts too (store first, then the wallet's copy), so
        // a copy of the file taken while it was open is behind the count
        // afterwards, and refused if it is ever put back (ADR 0039).
        if let (Some(mut active), Some(chat)) = (closing, chat) {
            if let Ok(generation) = chat.raise_generation(0) {
                drop(chat);
                let _ = active.wallet.set_chat_generation(generation);
            }
        }
        *lock(&self.chat_problem) = None;
        self.chat_can_set_up.store(false, Ordering::SeqCst);
        // The lists belong to the unlocked session: another wallet opened
        // in the same run must not see this one's.
        lock(&self.notices).clear();
        self.activity.clear();
        *lock(&self.last_sync) = None;
        *lock(&self.last_sync_error) = None;
        // Bitcoin and the swap records close with the wallet. A payment
        // shown and not sent stays counted until it ages out, as a KSTD
        // one might.
        *lock(&self.btc) = None;
        *lock(&self.ltc) = None;
        *lock(&self.sol) = None;
        *lock(&self.eth) = None;
        self.close_xmr();
        *lock(&self.swaps) = None;
        *lock(&self.swaps_scanned) = None;
        lock(&self.reserved_counters).clear();
        self.swaps_checked.store(false, Ordering::SeqCst);
    }

    // ---- Chat (ADR 0037, 0038) ----

    /// Opens (or, when `create`, makes) the wallet's chat store, for a
    /// wallet not yet in the session (no lock held), and records its open
    /// count in the wallet.
    fn open_chat_for(&self, wallet: &mut Wallet, create: bool) {
        let keys = wallet.chat_keys();
        // Without the wallet's copy of the count, a chat file can't be
        // checked: it isn't opened unchecked.
        let recorded = match wallet.chat_generation() {
            Ok(recorded) => recorded,
            Err(e) => {
                *lock(&self.chat_problem) = Some(format!(
                    "Chat couldn't check that its file is the latest, so it wasn't opened: {e}"
                ));
                return;
            }
        };
        // A new wallet's chat is its first chat identity.
        let create = create.then(|| NewChat {
            identity_number: keystead_messaging::FIRST_IDENTITY,
            relays: Vec::new(),
            pins: Vec::new(),
            key_pins: Vec::new(),
        });
        if let Some(generation) = self.open_chat(&keys, recorded, create) {
            // Best effort: a failure only means the next open checks
            // against the count before.
            let _ = wallet.set_chat_generation(generation);
        }
    }

    /// Opens (or, when `create` says how, makes) the wallet's chat store,
    /// refusing one whose open count is behind `recorded` (the wallet's
    /// copy): an older copy put back, whose sessions would make Olm reuse
    /// message keys. That one is set aside (renamed, never deleted). Returns
    /// the new open count, for the wallet to record. A failure is kept to
    /// show on the Chat tab: the wallet opens regardless.
    fn open_chat(
        &self,
        keys: &ChatKeys,
        recorded: Option<u64>,
        create: Option<NewChat>,
    ) -> Option<u64> {
        // Already open (the wallet was already unlocked): kept as it is.
        // Opening again would find the store held, and lose a working chat.
        if lock(&self.chat).is_some() {
            return None;
        }
        let now = unix_now();
        let opened = ChatSession::open(
            self.data_dir(),
            keys,
            self.network,
            self.params.magic,
            create.as_ref().map(|new| new.identity_number),
            now,
        );
        let (session, created) = match opened {
            Ok(Some(found)) => found,
            Ok(None) => {
                *lock(&self.chat_problem) = None;
                self.chat_can_set_up.store(true, Ordering::SeqCst);
                return None;
            }
            Err(problem) => {
                *lock(&self.chat_problem) = Some(problem);
                // Whether a store is here decides what the Chat tab offers.
                let here = chat::chat_path(self.data_dir(), keys).exists();
                self.chat_can_set_up.store(!here, Ordering::SeqCst);
                return None;
            }
        };
        if !created {
            match session.generation() {
                Ok(generation) if recorded.is_some_and(|r| generation < r) => {
                    drop(session);
                    let path = chat::chat_path(self.data_dir(), keys);
                    let problem = match chat::set_aside(&path, now) {
                        Ok(_) => {
                            "This chat file is older than the one this wallet last used, so it \
                                  wasn't opened (an old copy can make messages unreadable). It has \
                                  been set aside. Bring your chats back from your relays, or start \
                                  fresh."
                                .to_string()
                        }
                        Err(e) => format!(
                            "This chat file is older than the one this wallet last used, so it \
                             wasn't opened. {e}"
                        ),
                    };
                    *lock(&self.chat_problem) = Some(problem);
                    let here = chat::chat_path(self.data_dir(), keys).exists();
                    self.chat_can_set_up.store(!here, Ordering::SeqCst);
                    return None;
                }
                Ok(_) => {}
                Err(problem) => {
                    *lock(&self.chat_problem) = Some(problem);
                    return None;
                }
            }
        }
        // A store made just now starts above the wallet's copy, so whatever
        // happens to that copy's update it is never taken for an older one.
        let floor = if created {
            recorded.unwrap_or(0).saturating_add(1)
        } else {
            0
        };
        let generation = match session.raise_generation(floor) {
            Ok(generation) => generation,
            Err(problem) => {
                *lock(&self.chat_problem) = Some(problem);
                return None;
            }
        };
        let mut session = session;
        if let (true, Some(new)) = (created, create) {
            // A new chat starts with the relays named for it, or else the
            // nodes the user already named (ADR 0038, decision 1), up to 3.
            let relays = if new.relays.is_empty() {
                self.chat_nodes()
            } else {
                new.relays
            };
            if !relays.is_empty() && session.set_relays(&relays, now).is_ok() {
                // A relay's key only with its salt: one without the other
                // is seen afresh on the first round instead.
                for (endpoint, salt) in &new.pins {
                    if relays.contains(endpoint) && session.pin_relay(endpoint, *salt).is_ok() {
                        if let Some((_, key)) = new.key_pins.iter().find(|(e, _)| e == endpoint) {
                            let _ = session.pin_relay_key(endpoint, *key);
                        }
                    }
                }
            }
        }
        *lock(&self.chat) = Some(session);
        *lock(&self.chat_problem) = None;
        self.chat_can_set_up.store(false, Ordering::SeqCst);
        Some(generation)
    }

    /// The open wallet's chat keys and the chat open count it recorded.
    /// The session lock is let go before returning.
    fn chat_keys_now(&self) -> Result<(ChatKeys, Option<u64>), UserError> {
        self.with_wallet(|active| {
            Ok((
                active.wallet.chat_keys(),
                active.wallet.chat_generation().map_err(say)?,
            ))
        })
    }

    /// Brings this wallet's chats back from its relays (ADR 0038, M2d),
    /// after a restore on a new device: the newest backup found on the
    /// relays named (1 to 3; every one must answer). Contacts come back
    /// needing a new invite each to talk again.
    pub fn chat_restore(&self, relays: Vec<String>) -> Result<ChatRestored, UserError> {
        let relays: Vec<String> = relays
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .collect();
        if relays.is_empty() || !keystead_messaging::payload::valid_relays(&relays) {
            return Err(
                "Name 1 to 3 of your relays, each as host:port (for example relay.example.org:9333)."
                    .into(),
            );
        }
        // The session this is for: checked again before anything is built.
        let epoch = self.chat_epoch.load(Ordering::SeqCst);
        let (keys, recorded) = self.chat_keys_now()?;
        if lock(&self.chat).is_some() {
            return Err("Chat is already set up on this device.".into());
        }
        // The search is network work: no lock is held during it.
        let backup_keys = BackupKeys::from_seed(&keys.backup);
        let mut connector = TcpConnector::new(self.params.magic, chat::policy(self.network));
        let found = find_backup(&mut connector, &relays, &backup_keys).map_err(say)?;
        let Some(best) = found.backup else {
            let mut problems = found.problems;
            if problems.is_empty() {
                problems.push("No chat backup was found on those relays.".into());
            }
            return Ok(ChatRestored {
                restored: false,
                contacts: 0,
                problems,
            });
        };
        let _lifecycle = lock(&self.lifecycle);
        // Locked (and perhaps another wallet opened) during the search:
        // nothing is built for a session that is gone.
        if self.chat_epoch.load(Ordering::SeqCst) != epoch || lock(&self.session).is_none() {
            return Err("The wallet was locked while looking. Open it and try again.".into());
        }
        if lock(&self.chat).is_some() {
            return Err("Chat is already set up on this device.".into());
        }
        let now = unix_now();
        let path = chat::chat_path(self.data_dir(), &keys);
        if path.exists() {
            return Err(self.chat_here_problem());
        }
        chat::prepare_folder(&path)?;
        let restored = Chat::restore(&path, &keys.store, &backup_keys, &best.sealed)
            .map_err(|e| chat::chat_problem(&e))?;
        // Above the wallet's copy at once, before anything else can fail:
        // the store is never taken for an older one.
        let generation = restored
            .raise_generation(recorded.unwrap_or(0).saturating_add(1))
            .map_err(|e| chat::chat_problem(&e))?;
        // The relays' identities the search saw: pinned, so the first
        // round trusts what the restore did.
        let own = restored.relays().map_err(say)?;
        // A relay's key only with its salt: one without the other is seen
        // afresh on the first round instead.
        for (endpoint, salt) in &found.pins {
            if own.contains(endpoint) && restored.pin_relay(endpoint, *salt).is_ok() {
                if let Some((_, key)) = found.key_pins.iter().find(|(e, _)| e == endpoint) {
                    let _ = restored.pin_relay_key(endpoint, *key);
                }
            }
        }
        let contacts = restored.contacts().map_err(say)?.len();
        let mut session = ChatSession::new(restored, &keys, self.network, self.params.magic, now);
        session.start_again(now);
        *lock(&self.chat) = Some(session);
        *lock(&self.chat_problem) = None;
        self.chat_can_set_up.store(false, Ordering::SeqCst);
        let _ =
            self.with_wallet(|active| active.wallet.set_chat_generation(generation).map_err(say));
        let mut problems = found.problems;
        if found.other_identity {
            problems.push(
                "Your relays also hold a backup of another chat of this wallet, one replaced by \
                 starting fresh. The latest one was brought back."
                    .into(),
            );
        }
        Ok(ChatRestored {
            restored: true,
            contacts,
            problems,
        })
    }

    /// Keeps using this device's chat when another of the wallet's,
    /// started on another device, holds some of its relays (see
    /// `ChatStatus::other_chat_elsewhere`): its backups then replace the
    /// other's, and a restore brings this one back.
    pub fn chat_keep_this_chat(&self) -> Result<(), UserError> {
        self.with_chat(|chat| chat.keep_this_chat(unix_now()))
    }

    /// The nodes the user named, as chat relays (up to 3).
    fn chat_nodes(&self) -> Vec<String> {
        self.connection_settings()
            .nodes
            .into_iter()
            .filter(|n| keystead_messaging::payload::valid_relay(n))
            .take(keystead_messaging::payload::MAX_RELAYS)
            .collect()
    }

    /// Starts chat afresh on this device: a new chat identity (contacts, if
    /// any, reconnect through new invites), on `relays` if any are named
    /// (else the nodes the user named).
    ///
    /// Its number is above that of every backup of this wallet's found on
    /// those relays, and at least 2, so a restore later takes it over the
    /// identity it replaces, whatever the clocks say, even from relays it
    /// was never saved to (ADR 0039). Its first backup, on the same relays,
    /// replaces the old one there.
    pub fn chat_start_fresh(&self, relays: Vec<String>) -> Result<(), UserError> {
        let relays: Vec<String> = relays
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .collect();
        if !keystead_messaging::payload::valid_relays(&relays) {
            return Err(
                "Name up to 3 different relays, each as host:port (for example relay.example.org:9333)."
                    .into(),
            );
        }
        // The session this is for: checked again before anything is built.
        let epoch = self.chat_epoch.load(Ordering::SeqCst);
        let (keys, _) = self.chat_keys_now()?;
        if lock(&self.chat).is_some() {
            return Err("Chat is already set up on this device.".into());
        }
        if chat::chat_path(self.data_dir(), &keys).exists() {
            return Err(self.chat_here_problem());
        }
        // The search is network work: no lock is held during it. Every
        // relay searched must be read: a number picked without seeing what
        // is there could fall below the chat it replaces.
        let searched = if relays.is_empty() {
            self.chat_nodes()
        } else {
            relays.clone()
        };
        let mut found = None;
        if !searched.is_empty() {
            let backup_keys = BackupKeys::from_seed(&keys.backup);
            let mut connector = TcpConnector::new(self.params.magic, chat::policy(self.network));
            let result = find_backup(&mut connector, &searched, &backup_keys).map_err(say)?;
            if result.read_from < searched.len() {
                return Err(format!(
                    "Chat couldn't check your relays for your earlier chat, so it didn't start fresh. Try again when they answer, or leave out one you no longer use. ({})",
                    result.problems.join("; ")
                ));
            }
            found = Some(result);
        }
        let above = found
            .as_ref()
            .and_then(|f| f.backup.as_ref())
            .map_or(0, |b| b.identity_number);
        let identity_number = above
            .saturating_add(1)
            .max(keystead_messaging::FIRST_IDENTITY + 1);
        let (pins, key_pins) = found.map(|f| (f.pins, f.key_pins)).unwrap_or_default();
        let _lifecycle = lock(&self.lifecycle);
        // Locked (and perhaps another wallet opened) during the search:
        // nothing is made for a session that is gone.
        if self.chat_epoch.load(Ordering::SeqCst) != epoch || lock(&self.session).is_none() {
            return Err("The wallet was locked meanwhile. Open it and try again.".into());
        }
        let (keys, recorded) = self.chat_keys_now()?;
        if lock(&self.chat).is_some() {
            return Err("Chat is already set up on this device.".into());
        }
        if chat::chat_path(self.data_dir(), &keys).exists() {
            return Err(self.chat_here_problem());
        }
        let new = NewChat {
            identity_number,
            relays,
            pins,
            key_pins,
        };
        let generation = self
            .open_chat(&keys, recorded, Some(new))
            .ok_or_else(|| self.chat_here_problem())?;
        self.with_wallet(|active| active.wallet.set_chat_generation(generation).map_err(say))
    }

    /// Why this wallet's chat store, which is here, isn't open.
    fn chat_here_problem(&self) -> String {
        lock(&self.chat_problem).clone().unwrap_or_else(|| {
            "This wallet's chat is already on this device but couldn't be opened.".into()
        })
    }
    /// Runs `action` on the open chat, or says why there is none.
    fn with_chat<T>(
        &self,
        action: impl FnOnce(&mut ChatSession) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        // Checked first, and let go: `session` and `chat` are never held
        // together.
        let unlocked = lock(&self.session).is_some();
        let mut chat = lock(&self.chat);
        match chat.as_mut() {
            Some(session) => action(session),
            None if !unlocked => {
                Err("The wallet is locked. Enter your password to open it.".into())
            }
            None => Err(lock(&self.chat_problem)
                .clone()
                .unwrap_or_else(|| "Chat isn't set up on this device yet.".into())),
        }
    }

    pub fn chat_status(&self) -> ChatStatus {
        let unlocked = lock(&self.session).is_some();
        let chat = lock(&self.chat);
        let mut status = match chat.as_ref() {
            Some(session) => session
                .status()
                .unwrap_or_else(|e| ChatStatus::not_ready(Some(e), false)),
            None if !unlocked => ChatStatus::not_ready(None, false),
            None => ChatStatus::not_ready(
                lock(&self.chat_problem).clone(),
                self.chat_can_set_up.load(Ordering::SeqCst),
            ),
        };
        status.project_relays = chat::default_relays(self.network);
        status
    }

    /// A chat sync round if one is due (or now, when `force`d), and the
    /// backup when it is due. Returns the notices it made (who wrote, never
    /// what). The shell runs it every second on a thread of its own.
    pub fn chat_tick(&self, force: bool) -> Vec<Notice> {
        use keystead_messaging::Received;
        let now = unix_now();
        let (generation, found) = {
            let mut chat = lock(&self.chat);
            let generation = self.chat_epoch.load(Ordering::SeqCst);
            let Some(session) = chat.as_mut() else {
                return Vec::new();
            };
            // A bug reached by what a relay or contact sent must not take
            // the app down: chat stops, and says so.
            let ticked =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.tick(now, force)));
            let received = match ticked {
                Ok(Some(received)) => received,
                Ok(None) => return Vec::new(),
                Err(_) => {
                    *chat = None;
                    *lock(&self.chat_problem) = Some(
                        "Chat stopped after an error. Lock the wallet and open it again to restart it."
                            .into(),
                    );
                    return Vec::new();
                }
            };
            if received.is_empty() {
                return Vec::new();
            }
            // One notice per contact (and per group) per round, names read
            // once.
            let names = session.names();
            let name = |id: i64| chat::notice_name(names.get(&id).map_or("", String::as_str));
            let groups = session.group_names();
            let group = |id: i64| {
                let (group, admin) = groups.get(&id).cloned().unwrap_or_default();
                (chat::notice_group(&group), chat::notice_name(&admin))
            };
            let mut messages: BTreeMap<i64, usize> = BTreeMap::new();
            let mut group_messages: BTreeMap<i64, usize> = BTreeMap::new();
            let mut found: Vec<(NoticeKind, String, String)> = Vec::new();
            for r in received {
                match r {
                    Received::Message { contact, .. } => *messages.entry(contact).or_default() += 1,
                    // They restored their wallet, and chat started again
                    // with us on its own (ADR 0041).
                    Received::Contact {
                        id, again: true, ..
                    } => found.push((
                        NoticeKind::Chat,
                        format!("{} is back", name(id)),
                        "They started your chat again from a new install.".to_string(),
                    )),
                    Received::Contact { id, known, .. } => found.push((
                        NoticeKind::Chat,
                        format!("{} connected", name(id)),
                        if known {
                            "They started a new conversation with you.".to_string()
                        } else {
                            "You can chat now. Compare your safety code with them.".to_string()
                        },
                    )),
                    Received::Welcome { contact } => found.push((
                        NoticeKind::Chat,
                        format!("{} answered", name(contact)),
                        "You can chat now.".to_string(),
                    )),
                    Received::GroupMessage { group, .. } => {
                        *group_messages.entry(group).or_default() += 1;
                    }
                    Received::GroupInvited { group: id } => {
                        let (group, admin) = group(id);
                        found.push((
                            NoticeKind::Chat,
                            format!("{admin} invited you to {group}"),
                            "Open Chat to join, or say no.".to_string(),
                        ));
                    }
                    Received::GroupRemoved { group: id } => found.push((
                        NoticeKind::Chat,
                        format!("You're no longer in {}", group(id).0),
                        "Its admin removed you, or closed it.".to_string(),
                    )),
                    _ => {}
                }
            }
            for (id, count) in group_messages {
                let title = if count == 1 {
                    "New message".to_string()
                } else {
                    format!("{count} new messages")
                };
                found.push((NoticeKind::Chat, title, format!("In {}", group(id).0)));
            }
            for (contact, count) in messages {
                let title = if count == 1 {
                    "New message".to_string()
                } else {
                    format!("{count} new messages")
                };
                found.push((NoticeKind::Chat, title, format!("From {}", name(contact))));
            }
            (generation, found)
        };
        if found.is_empty() || !self.preferences().notify_chat {
            return Vec::new();
        }
        // Locked since the round began: its notices belong to a closed
        // session, and must not show (or reach another wallet's list).
        // Checked and added under the lifecycle lock, so a lock can't come
        // in between. (`chat` is not held here, so this can't deadlock with
        // a lock waiting for the round.)
        let _lifecycle = lock(&self.lifecycle);
        if self.chat_epoch.load(Ordering::SeqCst) != generation {
            return Vec::new();
        }
        self.add_notices(found)
    }

    pub fn chat_set_name(&self, name: &str) -> Result<(), UserError> {
        self.with_chat(|chat| chat.set_name(name))
    }

    pub fn chat_set_relays(&self, relays: Vec<String>) -> Result<(), UserError> {
        self.with_chat(|chat| chat.set_relays(&relays, unix_now()))
    }

    pub fn chat_contacts(&self) -> Result<Vec<ChatContact>, UserError> {
        self.with_chat(|chat| chat.contacts(unix_now()))
    }

    pub fn chat_messages(&self, contact: i64, limit: u32) -> Result<Vec<ChatMessage>, UserError> {
        let mut messages = self.with_chat(|chat| chat.messages(contact, limit.min(500)))?;
        for m in &mut messages {
            m.payable = !m.answered && !m.reused && self.payable(m);
        }
        Ok(messages)
    }

    /// A request from them this wallet can pay: in KSTD (exactly), to an
    /// address on this network, for an amount above zero. Pay only fills
    /// the Send form; the review checks everything again.
    fn payable(&self, m: &ChatMessage) -> bool {
        !m.outgoing
            && m.kind == "payment_request"
            && m.coin.as_deref() == Some("KSTD")
            && m.address
                .as_deref()
                .is_some_and(|a| address::decode(self.params.hrp, a).is_ok())
            && m.amount
                .as_deref()
                .and_then(Amount::parse_kstd)
                .is_some_and(|a| !a.is_zero())
    }

    /// The conversation with `contact` has been looked at.
    pub fn chat_mark_read(&self, contact: i64) -> Result<(), UserError> {
        self.with_chat(|chat| chat.mark_read(contact))
    }

    /// Asks a contact for money, paid to an address of this wallet's taken
    /// here, never from the interface: a new one for each request.
    pub fn chat_request_payment(
        &self,
        contact: i64,
        amount: &str,
        note: &str,
    ) -> Result<(), UserError> {
        let amount = Amount::parse_kstd(amount.trim())
            .filter(|a| !a.is_zero())
            .ok_or("Enter the amount as a number above zero, for example 1.5")?;
        // The address and the chat it goes through belong to one wallet: no
        // lock, unlock or switch in between.
        let _lifecycle = lock(&self.lifecycle);
        // A note too long is refused before an address is taken: each one
        // taken is used up, request sent or not.
        if note.trim().chars().count() > keystead_messaging::payload::MAX_NOTE_CHARS {
            return Err(format!(
                "A note can have at most {} characters.",
                keystead_messaging::payload::MAX_NOTE_CHARS
            ));
        }
        // One never handed out before, for this request alone (pentest
        // F-27); the inheritance plan's shared one while a plan is on.
        let address = self.with_wallet(|active| {
            active
                .wallet
                .request_address()
                .map(|r| r.address)
                .map_err(say)
        })?;
        let mut request_id = [0u8; 16];
        getrandom::getrandom(&mut request_id).map_err(say)?;
        self.with_chat(|chat| {
            chat.request_payment(
                contact,
                address,
                amount.to_kstd_string(),
                note,
                request_id,
                unix_now(),
            )
        })
    }

    /// Tells `contact` that their request for money (`message`, its ID in
    /// hex) is paid, with the transaction (`txid`), once the payment has
    /// gone out. The payment is checked against the request first, in this
    /// wallet's own records: sent from this computer to the address they
    /// asked to be paid at, for at least what they asked, in KSTD. Each
    /// request is answered once. Their side still shows it as our word:
    /// History says whether money arrived.
    pub fn chat_tell_paid(&self, contact: i64, message: &str, txid: &str) -> Result<(), UserError> {
        let msg_id: [u8; 16] = hex::decode(message.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or("That request for money isn't in this conversation.")?;
        let id: Hash256 = txid
            .trim()
            .parse()
            .map_err(|_| "That is not a transaction ID.".to_string())?;
        // The request, the payment and the chat it goes through belong to
        // one wallet: no lock, unlock or switch in between.
        let _lifecycle = lock(&self.lifecycle);
        let request = self.with_chat(|chat| chat.request(contact, msg_id))?;
        if request.answered {
            return Err("You already told them you paid this request.".into());
        }
        // One payment answers one request.
        if request.used.contains(&id.to_string()) {
            return Err("You already told them this payment was for another request.".into());
        }
        let not_this = "That payment doesn't match their request, so they weren't told. \
                        Tell them yourself if you paid it.";
        let wanted = Amount::parse_kstd(request.amount.trim())
            .filter(|a| !a.is_zero())
            .ok_or(not_this)?;
        let to = address::decode(self.params.hrp, request.address.trim())
            .map(LockHash)
            .map_err(|_| not_this.to_string())?;
        if request.coin != "KSTD" {
            return Err(not_this.into());
        }
        let matches = self.with_wallet(|active| {
            Ok(active
                .wallet
                .history_detail(&id)
                .map_err(say)?
                .is_some_and(|d| {
                    d.entry.is_outgoing()
                        && !d.to_self
                        && d.recipient == Some(to)
                        && d.amount.is_some_and(|a| a >= wanted)
                }))
        })?;
        if !matches {
            return Err(not_this.into());
        }
        self.with_chat(|chat| {
            chat.tell_paid(contact, request.request_id, id.to_string(), unix_now())
        })
    }

    pub fn chat_send_text(&self, contact: i64, text: &str) -> Result<(), UserError> {
        self.with_chat(|chat| chat.send_text(contact, text, unix_now()))
    }

    pub fn chat_new_invite(&self) -> Result<ChatInvite, UserError> {
        self.with_chat(|chat| chat.new_invite(unix_now()))
    }

    pub fn chat_accept_invite(&self, link: &str) -> Result<ChatAccepted, UserError> {
        self.with_chat(|chat| chat.accept_invite(link, unix_now()))
    }

    pub fn chat_cancel_pending(&self, contact: i64) -> Result<usize, UserError> {
        self.with_chat(|chat| chat.cancel_pending(contact))
    }

    /// Groups (ADR 0044): joined, being joined, invited to, or left.
    pub fn chat_groups(&self) -> Result<Vec<ChatGroup>, UserError> {
        self.with_chat(|chat| chat.groups())
    }

    pub fn chat_group_messages(
        &self,
        group: i64,
        limit: u32,
    ) -> Result<Vec<ChatGroupMessage>, UserError> {
        self.with_chat(|chat| chat.group_messages(group, limit.min(500)))
    }

    pub fn chat_group_mark_read(&self, group: i64) -> Result<(), UserError> {
        self.with_chat(|chat| chat.mark_group_read(group))
    }

    /// Starts a group the user runs, inviting `contacts`. Returns its ID.
    pub fn chat_create_group(&self, name: &str, contacts: Vec<i64>) -> Result<i64, UserError> {
        self.with_chat(|chat| chat.create_group(name, &contacts, unix_now()))
    }

    pub fn chat_group_add(&self, group: i64, contacts: Vec<i64>) -> Result<(), UserError> {
        self.with_chat(|chat| chat.add_to_group(group, &contacts, unix_now()))
    }

    /// Removes a member (by the ID `chat_groups` gives) from a group the
    /// user runs.
    pub fn chat_group_remove(&self, group: i64, member: &str) -> Result<(), UserError> {
        self.with_chat(|chat| chat.remove_from_group(group, member, unix_now()))
    }

    /// The user checked who is in a group that came back from a backup.
    pub fn chat_group_confirm(&self, group: i64) -> Result<(), UserError> {
        self.with_chat(|chat| chat.confirm_group(group, unix_now()))
    }

    /// Says yes to an invite to a group.
    pub fn chat_group_join(&self, group: i64) -> Result<(), UserError> {
        self.with_chat(|chat| chat.join_group(group, unix_now()))
    }

    /// Leaves a group, or says no to an invite to one.
    pub fn chat_group_leave(&self, group: i64) -> Result<(), UserError> {
        self.with_chat(|chat| chat.leave_group(group, unix_now()))
    }

    pub fn chat_group_send_text(&self, group: i64, text: &str) -> Result<(), UserError> {
        self.with_chat(|chat| chat.send_group_text(group, text, unix_now()))
    }

    // ---- Official channels (WIRING.md, "Chat: official channels") ----

    /// The relays the channels are read through: the chat's own, or the
    /// network's defaults before chat is set up.
    fn channel_relays(&self) -> Vec<String> {
        let own = lock(&self.chat)
            .as_ref()
            .and_then(|session| session.relay_keys().ok())
            .map(|relays| {
                relays
                    .into_iter()
                    .map(|(endpoint, _)| endpoint)
                    .collect::<Vec<_>>()
            });
        match own {
            Some(relays) if !relays.is_empty() => relays,
            _ => chat::default_relays(self.network),
        }
    }

    /// The open wallet's room key; `None` while locked. The session lock
    /// is let go before returning.
    fn room_key(&self) -> Option<ed25519_dalek::SigningKey> {
        self.with_wallet(|active| Ok(channels::room_key(&active.wallet.chat_keys().room)))
            .ok()
    }

    /// Runs `action` on the channels, read from the relays first when due
    /// (or now, when `force`d).
    fn with_channels<T>(
        &self,
        force: bool,
        action: impl FnOnce(&mut Channels, &[String], u64) -> T,
    ) -> T {
        let relays = self.channel_relays();
        let now = unix_now();
        let mut channels = lock(&self.channels);
        let channels =
            channels.get_or_insert_with(|| Channels::new(self.network, self.params.magic));
        channels.read(&relays, now, force);
        action(channels, &relays, now)
    }

    /// The official channels: their names, what can be done in each, and
    /// what's new.
    pub fn channels(&self) -> Vec<Channel> {
        let me = self.room_key().map(|key| key.verifying_key().to_bytes());
        self.with_channels(false, |channels, relays, _| {
            channels.list(relays, me.as_ref())
        })
    }

    /// What a channel shows: checked posts only, oldest first.
    pub fn channel_messages(&self, id: &str) -> Result<Vec<ChannelMessage>, UserError> {
        let room = channels::room_of(id)?;
        let me = self.room_key().map(|key| key.verifying_key().to_bytes());
        Ok(self.with_channels(false, |channels, _, _| channels.messages(room, me.as_ref())))
    }

    /// Reads the channels from the relays now, whatever the schedule.
    #[cfg(test)]
    pub(crate) fn channel_read_now(&self) {
        self.with_channels(true, |_, _, _| ());
    }

    /// Posts `text` in an open channel, signed with this wallet's room key.
    pub fn channel_post(&self, id: &str, text: &str) -> Result<(), UserError> {
        let room = channels::room_of(id)?;
        let key = self
            .room_key()
            .ok_or_else(|| "The wallet is locked. Enter your password to open it.".to_string())?;
        self.with_channels(false, |channels, relays, now| {
            channels.post(room, text, &key, relays, now)
        })
    }

    /// Votes for a post in Suggestions or Requests, once per wallet.
    pub fn channel_vote(&self, id: &str, post: &str) -> Result<(), UserError> {
        let room = channels::room_of(id)?;
        let key = self
            .room_key()
            .ok_or_else(|| "The wallet is locked. Enter your password to open it.".to_string())?;
        self.with_channels(false, |channels, relays, now| {
            channels.vote(room, post, &key, relays, now)
        })
    }

    /// Switches mining on. Only ever called from the user pressing Start:
    /// nothing in the app starts mining by itself. With `with_gpu` (Simple
    /// mode's one button, ADR 0067) the GPU whose temperature can be read
    /// mines too, so every lane the machine can run safely is on; Advanced
    /// mode switches each lane itself.
    pub fn miner_start(
        &self,
        threads: Option<usize>,
        with_gpu: bool,
    ) -> Result<MinerInfo, UserError> {
        self.start_mining(threads, with_gpu, None)
    }

    /// As [`AppCore::miner_start`], mining for a pool instead of solo: the
    /// processor at `cpu_pool`, and with `with_gpu` the graphics card at
    /// `gpu_pool` (each "stratum+tcp://host:port"). The pool pays this
    /// wallet's receive address; no key is shared. Test networks only for
    /// now, and no built-in node is needed (light mode mines too).
    pub fn miner_start_pool(
        &self,
        threads: Option<usize>,
        with_gpu: bool,
        cpu_pool: &str,
        gpu_pool: &str,
    ) -> Result<MinerInfo, UserError> {
        self.start_mining(threads, with_gpu, Some((cpu_pool, gpu_pool)))
    }

    /// Pool addresses checked before anything connects; refused on a
    /// network with no pool (DECISION #89: mainnet has its official pool
    /// from genesis, ADR 0105's addendum).
    fn pool_address(&self, url: &str) -> Result<pool_mining::PoolTarget, UserError> {
        if !pool_mining::has_pool(self.network) && self.network == Network::Mainnet {
            return Err("Pool mining isn't open on this network yet.".into());
        }
        pool_mining::pool_target(self.network, url)
    }

    fn start_mining(
        &self,
        threads: Option<usize>,
        with_gpu: bool,
        pool: Option<(&str, &str)>,
    ) -> Result<MinerInfo, UserError> {
        let cpu_pool = pool.map(|(cpu, _)| self.pool_address(cpu)).transpose()?;
        // The graphics card's too, before the processor connects (review
        // L3): a bad address starts nothing.
        // A pool with no graphics-card lane gives it no address: then only
        // the processor mines for it.
        let gpu_pool = pool
            .map(|(_, gpu)| gpu.trim())
            .filter(|gpu| !gpu.is_empty());
        let gpu_lane = with_gpu && (pool.is_none() || gpu_pool.is_some());
        if let Some(gpu) = gpu_pool {
            if gpu_lane && self.auto_gpu().is_some() {
                self.pool_address(gpu)?;
            }
        }
        // Solo mining builds on the built-in node's chain: none in light
        // mode. A pool sends its own work.
        let node = match cpu_pool {
            Some(_) => None,
            None => Some(Arc::clone(self.node()?)),
        };
        // Rewards go to the wallet's current receive address.
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        let finder = LockHash(address::decode(self.params.hrp, &address).map_err(say)?);
        let mut config = MinerConfig::new(finder, self.network);
        if let Some(threads) = threads {
            config.threads = threads.clamp(1, available_threads());
        }
        let threads = config.threads;
        let mut miner = lock(&self.miner);
        if miner.is_none() {
            let source: Arc<dyn keystead_miner::WorkSource> = match (&cpu_pool, node) {
                (Some(at), _) => {
                    let algo = keystead_consensus::multi::RANDOMX;
                    let work = Arc::new(match at.pin {
                        Some(pin) => keystead_miner::pool::PoolWork::connect_tls(
                            &at.addr,
                            pin,
                            &address,
                            pool_mining::WORKER,
                            algo,
                        ),
                        None => keystead_miner::pool::PoolWork::connect(
                            &at.addr,
                            &address,
                            pool_mining::WORKER,
                            algo,
                        ),
                    });
                    *lock(&self.cpu_pool) = Some(Arc::clone(&work));
                    work
                }
                (None, Some(node)) => Arc::new(NodeWork(node)),
                (None, None) => return Err("Mining needs this wallet's node.".into()),
            };
            *miner = Some(Miner::start(source, Arc::clone(&self.environment), config));
            let plural = if threads == 1 { "thread" } else { "threads" };
            self.activity.push(match &cpu_pool {
                Some(at) => format!("Mining started on {threads} {plural} for the pool at {at}"),
                None => format!("Mining started on {threads} {plural}"),
            });
        }
        drop(miner);
        if gpu_lane {
            if let Some(index) = self.auto_gpu() {
                return self.start_gpu(index, None, gpu_pool);
            }
        }
        Ok(self.miner_status())
    }

    /// The GPU Simple mode mines on: the first whose temperature its
    /// driver reports.
    fn auto_gpu(&self) -> Option<usize> {
        self.gpu_buses().iter().position(|bus| {
            bus.is_some_and(|(vendor, bus)| keystead_miner::gpu_temp::read(vendor, bus).is_some())
        })
    }

    /// The wallet's mining settings as a `kstd-miner` config file (ADR 0016
    /// #7), for mining on a rig or server instead: rewards to this wallet's
    /// current receive address. Holds no secret.
    pub fn miner_config(&self, threads: Option<usize>) -> Result<String, UserError> {
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        Ok(keystead_miner::ConfigFile {
            address: Some(address),
            network: self.network.name().to_string(),
            threads: threads.map(|t| t.clamp(1, available_threads())),
            pause_on_battery: true,
            max_temperature: 85.0,
        }
        .to_toml())
    }

    pub fn miner_stop(&self) {
        // Taken out first so the lock is not held while threads wind down.
        let miner = lock(&self.miner).take();
        let gpu = lock(&self.gpu_miner).take();
        let any = miner.is_some() || gpu.is_some();
        if let Some(miner) = miner {
            miner.stop();
        }
        if let Some(gpu) = gpu {
            gpu.stop();
        }
        // The miners are gone: dropping these closes the pool connections.
        lock(&self.cpu_pool).take();
        lock(&self.gpu_pool).take();
        if any {
            self.activity.push("Mining stopped");
        }
    }

    fn gpu_list(&self) -> &Vec<keystead_miner::opencl::GpuInfo> {
        self.gpus.get_or_init(keystead_miner::opencl::gpus)
    }

    fn gpu_names(&self) -> Vec<String> {
        self.gpu_list().iter().map(|g| g.name.clone()).collect()
    }

    fn gpu_buses(&self) -> Vec<Option<(keystead_miner::gpu_temp::Vendor, u32)>> {
        self.gpu_list().iter().map(|g| g.bus).collect()
    }

    /// Switches the GPU lane on: KawPow on GPU `index` of `gpus` (ADR
    /// 0067, 0073). Called from Simple mode's Start for the GPU whose
    /// temperature can be read ([`MinerInfo::auto_gpu`]), or from the user
    /// switching a GPU on in Advanced mode, whatever its driver reports.
    pub fn miner_start_gpu(
        &self,
        index: usize,
        intensity: Option<&str>,
    ) -> Result<MinerInfo, UserError> {
        self.start_gpu(index, intensity, None)
    }

    /// As [`AppCore::miner_start_gpu`], mining KawPow for the pool at
    /// `pool` ("stratum+tcp://host:port"); see [`AppCore::miner_start_pool`].
    pub fn miner_start_gpu_pool(
        &self,
        index: usize,
        intensity: Option<&str>,
        pool: &str,
    ) -> Result<MinerInfo, UserError> {
        self.start_gpu(index, intensity, Some(pool))
    }

    fn start_gpu(
        &self,
        index: usize,
        intensity: Option<&str>,
        pool: Option<&str>,
    ) -> Result<MinerInfo, UserError> {
        let gpu_pool = pool.map(|url| self.pool_address(url)).transpose()?;
        let intensity = match intensity {
            None => GpuIntensity::Medium,
            Some(name) => GpuIntensity::from_name(name)
                .ok_or_else(|| format!("{name} is not a graphics card intensity."))?,
        };
        let node = match gpu_pool {
            Some(_) => None,
            None => Some(Arc::clone(self.node()?)),
        };
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        let finder = LockHash(address::decode(self.params.hrp, &address).map_err(say)?);
        let mut gpu = lock(&self.gpu_miner);
        if gpu.is_some() && intensity.code() != self.gpu_intensity.load(Ordering::SeqCst) {
            return Err("Stop the graphics card first to change its intensity.".into());
        }
        if gpu.is_none() {
            let device = keystead_miner::opencl::OpenClKawPow::open(index, intensity.batch())
                .map_err(|e| format!("This graphics card can't mine: {e}"))?;
            let name = keystead_miner::gpu::GpuBackend::name(&device);
            let source: Arc<dyn keystead_miner::WorkSource> = match (&gpu_pool, node) {
                (Some(at), _) => {
                    let algo = keystead_consensus::multi::KAWPOW;
                    let work = Arc::new(match at.pin {
                        Some(pin) => keystead_miner::pool::PoolWork::connect_tls(
                            &at.addr,
                            pin,
                            &address,
                            pool_mining::WORKER,
                            algo,
                        ),
                        None => keystead_miner::pool::PoolWork::connect(
                            &at.addr,
                            &address,
                            pool_mining::WORKER,
                            algo,
                        ),
                    });
                    *lock(&self.gpu_pool) = Some(Arc::clone(&work));
                    work
                }
                (None, Some(node)) => Arc::new(NodeWork(node)),
                (None, None) => return Err("Mining needs this wallet's node.".into()),
            };
            self.gpu_index.store(index, Ordering::SeqCst);
            self.gpu_intensity.store(intensity.code(), Ordering::SeqCst);
            *gpu = Some(Miner::start_gpu(
                source,
                Arc::clone(&self.environment),
                MinerConfig::new(finder, self.network),
                Arc::new(device),
            ));
            self.activity.push(match &gpu_pool {
                Some(at) => format!("GPU mining started on {name} for the pool at {at}"),
                None => format!("GPU mining started on {name}"),
            });
        }
        drop(gpu);
        Ok(self.miner_status())
    }

    /// Switches the CPU lane off; a GPU lane carries on (Advanced mode).
    pub fn miner_stop_cpu(&self) {
        let miner = lock(&self.miner).take();
        if let Some(miner) = miner {
            miner.stop();
            self.activity.push("Processor mining stopped");
        }
        lock(&self.cpu_pool).take();
    }

    /// Switches the GPU lane off; the CPU lane carries on.
    pub fn miner_stop_gpu(&self) {
        let gpu = lock(&self.gpu_miner).take();
        if let Some(gpu) = gpu {
            gpu.stop();
            self.activity.push("GPU mining stopped");
        }
        lock(&self.gpu_pool).take();
    }

    /// The lanes switched on now, cheaply: for the tray, which must say
    /// whenever mining runs with the window closed (engineering-rules.md,
    /// Mining is always opt-in; mining with the window closed is still an
    /// open decision, option (b) built). Empty when off. A lane paused (battery, heat, its
    /// lane cap, or by the user) is still on, and says it is paused.
    ///
    /// Never waits on a lane's lock: starting the GPU lane holds it while
    /// the OpenCL kernel builds (seconds), and the window's close asks this
    /// on the main thread. None when a lane's lock is busy (a start, a stop,
    /// or just the Mine screen's status read): ask again.
    pub fn mining_lanes(&self) -> Option<Vec<MiningLane>> {
        self.read_mining_lanes(false)
    }

    /// `mining_lanes` for a moment that must be answered (the window
    /// closing): a few short tries, then a lane still busy counts as on,
    /// the safe side (a start holds the lock for seconds).
    pub fn mining_lanes_settled(&self) -> Vec<MiningLane> {
        for _ in 0..20 {
            if let Some(lanes) = self.mining_lanes() {
                return lanes;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.read_mining_lanes(true).unwrap_or_default()
    }

    fn read_mining_lanes(&self, busy_is_on: bool) -> Option<Vec<MiningLane>> {
        fn lane(
            slot: &Mutex<Option<Miner>>,
            name: &'static str,
            busy_is_on: bool,
        ) -> Option<Option<MiningLane>> {
            let read = |m: &Option<Miner>| {
                m.as_ref().map(|m| {
                    let s = m.status();
                    MiningLane {
                        name,
                        paused: s.paused.is_some() || s.capped,
                    }
                })
            };
            match slot.try_lock() {
                Ok(guard) => Some(read(&guard)),
                Err(std::sync::TryLockError::Poisoned(p)) => Some(read(&p.into_inner())),
                Err(std::sync::TryLockError::WouldBlock) => {
                    busy_is_on.then_some(Some(MiningLane {
                        name,
                        paused: false,
                    }))
                }
            }
        }
        let cpu = lane(&self.miner, "CPU mining", busy_is_on)?;
        let gpu = lane(&self.gpu_miner, "GPU mining", busy_is_on)?;
        Some([cpu, gpu].into_iter().flatten().collect())
    }

    pub fn miner_status(&self) -> MinerInfo {
        let max_threads = available_threads();
        let status = lock(&self.miner).as_ref().map(Miner::status);
        let gpu_status = lock(&self.gpu_miner).as_ref().map(|gpu| {
            // Each GPU failure in the log, with the driver's error and the
            // wait before the lane tries again (the status shows only the
            // latest, and clears it once the lane works again).
            for failure in gpu.take_failures() {
                self.activity.push(format!("GPU mining: {failure}"));
            }
            gpu.status()
        });
        let gpus = self.gpu_names();
        let auto_gpu = self.auto_gpu();
        let shares = |pool: &Mutex<Option<Arc<keystead_miner::pool::PoolWork>>>| {
            lock(pool).as_ref().map(|work| PoolShares {
                accepted: work.stats().accepted.load(Ordering::Relaxed),
                rejected: work.stats().rejected.load(Ordering::Relaxed),
            })
        };
        let reason = |reason: PauseReason| {
            match reason {
                PauseReason::OnBattery => "battery",
                PauseReason::TooHot => "hot",
                PauseReason::ByUser => "user",
            }
            .to_string()
        };
        let gpu = gpu_status.map(|s| GpuLaneInfo {
            index: self.gpu_index.load(Ordering::SeqCst),
            intensity: GpuIntensity::from_code(self.gpu_intensity.load(Ordering::SeqCst))
                .name()
                .to_string(),
            device: s.device.unwrap_or_default(),
            tries_per_second: s.hashes_per_second,
            blocks_found: s.blocks_found,
            problem: s.last_error,
            temperature: s.temperature,
            paused: s.paused.map(reason),
            shares: shares(&self.gpu_pool),
            preparing: s.preparing,
            capped: s.capped,
        });
        let mut lanes = Vec::new();
        if status.is_some() {
            lanes.push("CPU mining".to_string());
        }
        if gpu.is_some() {
            lanes.push("GPU mining".to_string());
        }
        let algorithm = |algo: u8| match algo {
            keystead_consensus::multi::RANDOMX => "RandomX".to_string(),
            other => keystead_consensus::multi::algo_name(other)
                .unwrap_or("unknown")
                .to_string(),
        };
        // Asked of the chain only while a lane is capped, mining solo: the
        // pool decides its own work.
        let any_capped =
            status.as_ref().is_some_and(|s| s.capped) || gpu.as_ref().is_some_and(|g| g.capped);
        let lane_room = any_capped.then(|| self.lane_room()).flatten();
        let fast_mode_needs_tenths =
            keystead_miner::tenths_of_gb(keystead_miner::FAST_MODE_NEEDS_BYTES);
        let suggested_threads = keystead_miner::cpu_cache::suggested_randomx_threads();
        let waiting_for_launch = if status.is_some() || gpu.is_some() {
            self.waiting_for_launch()
        } else {
            None
        };
        match status {
            Some(status) => MinerInfo {
                cpu: true,
                gpus,
                auto_gpu,
                gpu,
                lanes,
                algorithm: algorithm(status.algo),
                preparing: status.preparing,
                fast_mode: status
                    .randomx_mode
                    .map(|m| matches!(m, keystead_miner::RandomXMode::Fast { .. })),
                low_memory: matches!(
                    status.randomx_mode,
                    Some(keystead_miner::RandomXMode::Light { low_memory: true })
                ),
                memory_to_free_tenths: status
                    .low_memory
                    .and_then(|short| short.to_free())
                    .map(keystead_miner::tenths_of_gb),
                fast_mode_needs_tenths,
                suggested_threads,
                capped: status.capped,
                lane_room,
                running: true,
                threads: status.threads,
                max_threads,
                tries_per_second: status.hashes_per_second,
                blocks_found: status.blocks_found,
                paused: status.paused.map(reason),
                temperature: status.temperature,
                problem: status.last_error,
                shares: shares(&self.cpu_pool),
                waiting_for_launch,
            },
            None => MinerInfo {
                running: gpu.is_some(),
                cpu: false,
                gpus,
                auto_gpu,
                gpu,
                lanes,
                algorithm: algorithm(keystead_consensus::multi::RANDOMX),
                preparing: false,
                fast_mode: None,
                low_memory: false,
                memory_to_free_tenths: None,
                fast_mode_needs_tenths,
                suggested_threads,
                capped: false,
                lane_room,
                threads: keystead_miner::default_threads(),
                max_threads,
                tries_per_second: 0,
                blocks_found: 0,
                paused: None,
                temperature: None,
                problem: None,
                shares: None,
                waiting_for_launch,
            },
        }
    }

    /// The launch time while this network's block 1 still waits for the
    /// launch beacon (ADR 0126): the chain at genesis on a network with
    /// one, up to half an hour past the launch (a node first syncing later
    /// is just syncing, not waiting). In light mode, from the header chain.
    fn waiting_for_launch(&self) -> Option<u64> {
        let beacon = self.params.launch_beacon?;
        let launch = beacon.round_time();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if now > launch.saturating_add(LAUNCH_WAIT_SHOWN_SECS) {
            return None;
        }
        // Light mode mines too, for a pool (review of the launch text): its
        // header chain says whether block 1 exists yet.
        let height = match &self.backend {
            Backend::Full(node) => lock(&node.chain).height(),
            // What the client already knows: a status poll never waits on
            // the network (review of the launch text, Low-3).
            Backend::Light(light) => light.known_tip().ok()?.0,
        };
        (height == 0).then_some(launch)
    }

    /// Which of this wallet's lanes the cap leaves room for on the node's
    /// tip; `None` in light mode or if the chain can't be read.
    fn lane_room(&self) -> Option<LaneRoom> {
        let node = self.node().ok()?;
        let chain = lock(&node.chain);
        let ancestry = chain.ancestry(&chain.tip_hash()).ok()?;
        let room = |algo| !keystead_consensus::multi::breaks_cap(algo, &ancestry);
        Some(LaneRoom {
            cpu: room(keystead_consensus::multi::RANDOMX),
            gpu: room(keystead_consensus::multi::KAWPOW),
        })
    }

    /// The pools Mine lists (WIRING.md, Mine): the official pool, its
    /// addresses as this release fixes them and its figures from its stats;
    /// none on mainnet yet. Stats that disagree with the fixed addresses are
    /// ignored, and the log says so once.
    pub fn mining_pools(&self) -> Vec<pool_mining::MiningPoolInfo> {
        let (pools, ignored) = pool_mining::mining_pools(self.network);
        if let Some(line) = ignored {
            self.activity.push(line);
        }
        pools
    }

    /// The address mining machines (ASICs) put in their pool settings:
    /// this wallet's current receive address, the one the miner and
    /// `kstd-miner`'s exported settings pay. An address only, never a key.
    pub fn mining_address(&self) -> Result<String, UserError> {
        self.with_wallet(|active| active.wallet.receive_address().map_err(say))
    }

    /// Whether the current mining address is linked to the official pool,
    /// with which Bitcoin and Litecoin addresses, and what a new link would
    /// give (this wallet's addresses for each coin turned on).
    pub fn pool_link(&self) -> Result<pool_mining::PoolLinkInfo, UserError> {
        let address = self.mining_address()?;
        let links = pool_mining::PoolLinks::load(&self.wallet_dir);
        let link = links.get(&address);
        Ok(pool_mining::PoolLinkInfo {
            linked_btc: link.and_then(|l| l.btc.clone()),
            linked_ltc: link.and_then(|l| l.ltc.clone()),
            linked: link.is_some(),
            btc: self.btc_receive().ok().map(|r| r.address),
            ltc: self.ltc_receive().ok().map(|r| r.address),
            confirmed: link
                .and_then(|l| pool_mining::link_confirmed(self.network, &l.address, &l.token)),
        })
    }

    /// Links the current mining address to the official pool: where it
    /// pays the Bitcoin and Litecoin mining machines earn. The wallet signs
    /// a plain-words message naming those addresses with the mining
    /// address's key, only once the user approves its exact text, and sends
    /// it to the pool, which keeps the addresses and answers with a token
    /// that reads them back. A machine's login can't do this: anyone can
    /// log in as any address (review of part B, finding 1).
    pub fn link_pool_addresses(
        &self,
        approver: &dyn Approver,
    ) -> Result<pool_mining::PoolLinkInfo, UserError> {
        let btc = self.btc_receive().ok().map(|r| r.address);
        let ltc = self.ltc_receive().ok().map(|r| r.address);
        if btc.is_none() && ltc.is_none() {
            return Err("Turn on Bitcoin or Litecoin in Settings first, under Coins.".into());
        }
        let pool = pool_mining::pool_identity(self.network)?;
        let signed = self.sign_pool_link(approver, &pool, btc, ltc)?;
        let token = pool_mining::post_link(
            self.network,
            &signed.address,
            signed.btc.as_deref(),
            signed.ltc.as_deref(),
            signed.time,
            &signed.signature,
        )?;
        let mut links = pool_mining::PoolLinks::load(&self.wallet_dir);
        links.put(pool_mining::PoolLink {
            address: signed.address,
            pool,
            token,
            btc: signed.btc,
            ltc: signed.ltc,
            time: signed.time,
        });
        // The pool already has the link; without the token saved here,
        // linking again (after the pool's one-a-minute wait) gets a new one.
        links.save(&self.wallet_dir).map_err(|_| {
            UserError::from(
                "The pool took the link, but this wallet couldn't save it. Link again in a minute.",
            )
        })?;
        self.pool_link()
    }

    /// The signed message linking the mining address to `btc` and `ltc`,
    /// once the user approves its exact text; nothing is sent.
    pub(crate) fn sign_pool_link(
        &self,
        approver: &dyn Approver,
        pool: &str,
        btc: Option<String>,
        ltc: Option<String>,
    ) -> Result<SignedPoolLink, UserError> {
        if btc.is_none() && ltc.is_none() {
            return Err("Turn on Bitcoin or Litecoin in Settings first, under Coins.".into());
        }
        let address = self.mining_address()?;
        let links = pool_mining::PoolLinks::load(&self.wallet_dir);
        // Later than any link before, as the pool requires.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let time = links
            .get(&address)
            .map_or(now, |l| now.max(l.time.saturating_add(1)));
        let message = keystead_wallet_core::message::pool_payout_addresses(
            self.network.name(),
            pool,
            &address,
            btc.as_deref(),
            ltc.as_deref(),
            time,
        );
        let privacy = if pool_mining::link_is_encrypted(self.network) {
            "The pool doesn't show these addresses to people who ask about your mining address."
        } else {
            "The pool doesn't show these addresses to people who ask about your mining \
             address, but this pool's link travels unencrypted, so someone watching the \
             connection could see it."
        };
        let approval = Approval {
            title: "Link your addresses to the pool".into(),
            message: format!(
                "Sign this message with your mining address, so the pool pays the Bitcoin and \
                 Litecoin your mining machines earn to this wallet:\n\n\u{201C}{message}\u{201D}\n\n\
                 It can't move money. {privacy}"
            ),
            accept: "Sign and link".into(),
        };
        if !self.ask(approver, &approval)? {
            return Err("You didn't approve it, so nothing was linked.".into());
        }
        let signature =
            self.with_wallet(|active| active.wallet.sign_message(&address, &message).map_err(say))?;
        Ok(SignedPoolLink {
            address,
            btc,
            ltc,
            time,
            signature,
        })
    }

    /// What the official pool holds for this wallet (KSTD, and the parent
    /// coins mining machines earn), from the pool's own answer for the
    /// current mining address and each linked one (with its token, for the
    /// parent coins); `None` when it can't be read. Another party's word,
    /// shown as such. Only these addresses are asked about, so the pool
    /// learns nothing of the wallet's other addresses.
    pub fn pool_holdings(&self) -> Option<pool_mining::PoolHoldings> {
        let links = pool_mining::PoolLinks::load(&self.wallet_dir);
        let mut asked: Vec<(String, Option<String>)> = Vec::new();
        if let Ok(current) = self.mining_address() {
            let token = links.get(&current).map(|l| l.token.clone());
            asked.push((current, token));
        }
        for l in &links.links {
            if !asked.iter().any(|(a, _)| *a == l.address) {
                asked.push((l.address.clone(), Some(l.token.clone())));
            }
        }
        asked.truncate(pool_mining::MAX_HOLDINGS_ADDRESSES);
        pool_mining::pool_holdings(self.network, &asked)
    }

    /// The recovery words, available only until the backup is confirmed.
    pub fn backup_words(&self) -> Result<SecretWords, UserError> {
        self.with_wallet(|active| {
            let phrase = active
                .phrase
                .as_ref()
                .ok_or("Your recovery phrase has already been confirmed.")?;
            Ok(SecretWords::new(phrase.words()))
        })
    }

    /// Picks which words (counting from 1) the user must re-enter.
    pub fn backup_quiz(&self) -> Result<Vec<usize>, UserError> {
        self.with_wallet(|active| {
            let count = active
                .phrase
                .as_ref()
                .ok_or("Your recovery phrase has already been confirmed.")?
                .word_count();
            let positions = quiz_positions(count)?;
            active.quiz.clone_from(&positions);
            Ok(positions.iter().map(|p| p + 1).collect())
        })
    }

    /// Checks the quiz answers, in the order the positions were given.
    /// Only a correct answer unlocks receiving.
    pub fn confirm_backup<S: AsRef<str>>(&self, answers: Vec<S>) -> Result<bool, UserError> {
        self.with_wallet(|active| {
            let Some(phrase) = active.phrase.as_ref() else {
                return Ok(true);
            };
            if active.quiz.is_empty() || answers.len() != active.quiz.len() {
                return Ok(false);
            }
            let pairs: Vec<(usize, &str)> = active
                .quiz
                .iter()
                .copied()
                .zip(answers.iter().map(AsRef::as_ref))
                .collect();
            if !phrase.check_words(&pairs) {
                return Ok(false);
            }
            active.wallet.mark_backup_confirmed().map_err(say)?;
            // No longer needed in memory.
            active.phrase = None;
            active.quiz.clear();
            Ok(true)
        })
    }

    /// Looks for events worth a notification since the last check, adds
    /// them to the in-app list and returns them, for the shell to show as
    /// desktop notifications. Called after each background sync.
    pub fn check_events(&self) -> Result<Vec<Notice>, UserError> {
        // Each of these takes the session lock and releases it.
        let history = self.history(200)?;
        let scheduled = self.scheduled().unwrap_or_default();
        let preferences = self.preferences();
        let found = self.with_wallet(|active| {
            // A safety record that cannot be read has its own banner.
            let state = active.wallet.safety_state().ok();
            let seen_until = active.wallet.notices_seen_until().map_err(say)?;
            let snapshot = Snapshot {
                history: &history,
                scheduled: &scheduled,
                pending: state
                    .as_ref()
                    .and_then(|s| s.pending.map(|p| p.effective_at)),
                paused: state.as_ref().is_some_and(|s| s.paused_until.is_some()),
                now: unix_now(),
                preferences,
                seen_until,
            };
            let found = detect(&mut active.watch, &snapshot);
            if let Some(newest) = history.iter().map(|i| i.time).max() {
                if seen_until.is_none_or(|s| newest > s) {
                    active.wallet.set_notices_seen_until(newest).map_err(say)?;
                }
            }
            Ok(found)
        })?;
        Ok(self.add_notices(found))
    }

    /// Adds notices to the in-app list (keeping the newest
    /// [`MAX_NOTICES`]) and returns them, for the desktop.
    fn add_notices(&self, found: Vec<(NoticeKind, String, String)>) -> Vec<Notice> {
        let now = unix_now();
        let made: Vec<Notice> = found
            .into_iter()
            .map(|(kind, title, body)| Notice {
                id: self.next_notice.fetch_add(1, Ordering::Relaxed),
                time: now,
                kind,
                title,
                body,
                read: false,
            })
            .collect();
        let mut list = lock(&self.notices);
        list.extend(made.iter().cloned());
        let excess = list.len().saturating_sub(MAX_NOTICES);
        list.drain(..excess);
        made
    }

    /// This session's notifications, newest first.
    pub fn notices(&self) -> Vec<Notice> {
        lock(&self.notices).iter().rev().cloned().collect()
    }

    pub fn mark_notices_read(&self) {
        for notice in lock(&self.notices).iter_mut() {
            notice.read = true;
        }
    }

    /// Spending-safety settings and state, for the Settings screen.
    pub fn safety_info(&self) -> Result<SafetyInfo, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let feed_on = active.wallet.price_feed_on().map_err(say)?;
            // Left out while Bitcoin or Litecoin is busy syncing, rather
            // than holding every screen up to wait for it.
            let usd_left = self.usd_left_if_free(&active.wallet);
            let left_today_busy = usd_left.is_none();
            Ok(SafetyInfo {
                daily_limit: kstd_or_none(state.settings.daily_limit),
                large_send: kstd_or_none(state.settings.large_send),
                left_today: kstd_or_none(active.wallet.left_today().map_err(say)?),
                pending: state.pending.map(|p| PendingSafety {
                    daily_limit: kstd_or_none(p.settings.daily_limit),
                    large_send: kstd_or_none(p.settings.large_send),
                    effective_at: p.effective_at,
                }),
                usd: UsdSafetyInfo {
                    daily_limit: state.usd.settings.daily_limit.map(dollars_text),
                    large_send: state.usd.settings.large_send.map(dollars_text),
                    left_today: usd_left
                        .transpose()
                        .map_err(say)?
                        .flatten()
                        .map(dollars_text),
                    left_today_busy,
                    pending: state.usd.pending.map(|p| PendingSafety {
                        daily_limit: p.settings.daily_limit.map(dollars_text),
                        large_send: p.settings.large_send.map(dollars_text),
                        effective_at: p.effective_at,
                    }),
                    price_feed: feed_on,
                    // A switch-off already in force is no longer pending.
                    price_feed_off_at: state.usd.feed_off_at.filter(|_| feed_on),
                },
                paused: state.paused_until.is_some(),
                paused_until: state.paused_until.filter(|&t| t != u64::MAX),
                phrase_checked_at: active.wallet.phrase_checked_at().map_err(say)?,
            })
        })
    }

    /// Changes the spending-safety settings (`None`: no limit / never
    /// wait). Stricter applies at once; looser needs the password and takes
    /// effect 24 hours later, at the time returned.
    pub fn change_safety(
        &self,
        daily_limit: Option<&str>,
        large_send: Option<&str>,
        password: Option<&str>,
    ) -> Result<Option<u64>, UserError> {
        let new = SafetySettings {
            daily_limit: parse_setting(daily_limit)?,
            large_send: parse_setting(large_send)?,
        };
        self.with_wallet(|active| {
            active
                .wallet
                .change_safety(new, password)
                .map_err(|e| loosening_error(e, password.is_some()))
        })
    }

    /// Drops a loosening that has not taken effect yet.
    pub fn cancel_safety_change(&self) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.cancel_safety_change().map_err(say))
    }

    /// Changes the wallet-wide dollar limits (ADR 0090 #11), whole dollars
    /// (`None`: no limit / never wait), by the same rules as
    /// [`AppCore::change_safety`].
    pub fn change_usd_safety(
        &self,
        daily_limit: Option<&str>,
        large_send: Option<&str>,
        password: Option<&str>,
    ) -> Result<Option<u64>, UserError> {
        let new = UsdSettings {
            daily_limit: parse_usd_setting(daily_limit)?,
            large_send: parse_usd_setting(large_send)?,
        };
        self.with_wallet(|active| {
            active
                .wallet
                .change_usd_safety(new, password)
                .map_err(|e| loosening_error(e, password.is_some()))
        })
    }

    /// Drops a loosening of the dollar limits that has not taken effect yet.
    pub fn cancel_usd_safety_change(&self) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.cancel_usd_safety_change().map_err(say))
    }

    /// Switches fetching prices from exchanges (ADR 0090 #12). On applies
    /// at once and cancels a pending switch-off. Off freezes the price the
    /// daily limit counts at, so it is a loosening: the password, and it
    /// takes effect 24 hours later, at the time returned.
    pub fn set_price_feed(
        &self,
        on: bool,
        password: Option<&str>,
    ) -> Result<Option<u64>, UserError> {
        self.with_wallet(|active| {
            active
                .wallet
                .set_price_feed(on, password)
                .map_err(|e| loosening_error(e, password.is_some()))
        })
    }

    /// Starts a recovery-phrase check-up: the password unlocks the phrase
    /// here in Rust, and the user is asked for a few words (numbers counting
    /// from 1). The words are never shown.
    pub fn start_checkup(&self, password: &str) -> Result<Vec<usize>, UserError> {
        self.start_checkup_then(password, || {})
    }

    /// [`Self::start_checkup`], with `unlocked` run once the password has
    /// unlocked the phrase (tests land a cancel there).
    fn start_checkup_then(
        &self,
        password: &str,
        unlocked: impl FnOnce(),
    ) -> Result<Vec<usize>, UserError> {
        // Argon2 runs outside the session lock, and the command is async:
        // a cancel (or a lock) can land meanwhile. Each bumps `checkups`,
        // so this check-up keeps its phrase only if none did.
        let ticket = self.checkups.fetch_add(1, Ordering::SeqCst) + 1;
        let phrase = Wallet::recovery_phrase(&self.wallet_dir, self.network, password).map_err(
            |e| match e {
                WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) => {
                    "That password is not right.".to_string()
                }
                other => say(other),
            },
        )?;
        unlocked();
        let positions = quiz_positions(phrase.word_count())?;
        let shown = positions.iter().map(|p| p + 1).collect();
        self.with_wallet(|active| {
            if self.checkups.load(Ordering::SeqCst) != ticket {
                return Err("The check-up was stopped.".into());
            }
            active.checkup = Some((phrase, positions));
            Ok(shown)
        })
    }

    /// Checks the check-up answers, in the order asked. A pass records
    /// the date (only the date) and ends the check-up; a miss can be retried.
    pub fn finish_checkup<S: AsRef<str>>(&self, answers: Vec<S>) -> Result<bool, UserError> {
        self.with_wallet(|active| {
            let (phrase, positions) = active.checkup.as_ref().ok_or("Start the check-up again.")?;
            if answers.len() != positions.len() {
                return Ok(false);
            }
            let pairs: Vec<(usize, &str)> = positions
                .iter()
                .copied()
                .zip(answers.iter().map(AsRef::as_ref))
                .collect();
            if !phrase.check_words(&pairs) {
                return Ok(false);
            }
            active.checkup = None;
            active.wallet.mark_phrase_checked().map_err(say)?;
            Ok(true)
        })
    }

    /// Changes the wallet's password (`wallet-safety.md`): the current one
    /// first, the new one at least 8 characters. The recovery words stay
    /// the same. Argon2 runs twice, outside the session lock, as for the
    /// check-up; the wallet must be unlocked. A security notice says it
    /// happened (always on).
    pub fn change_password(&self, current: &str, new: &str) -> Result<(), UserError> {
        let _lifecycle = lock(&self.lifecycle);
        self.with_wallet(|_| Ok(()))?;
        keystead_wallet_core::keystore::change_password(
            &self
                .wallet_dir
                .join(keystead_wallet_core::wallet::KEYSTORE_FILE),
            current,
            new,
            self.network,
            self.kdf,
        )
        .map_err(|e| match e {
            KeystoreError::WrongPasswordOrCorrupt => "That password is not right.".to_string(),
            KeystoreError::Io(_) => "The wallet file couldn't be replaced: another program may \
                 have it open (a backup or sync program). Your old password still works; try \
                 again in a moment."
                .to_string(),
            other => say(other),
        })?;
        self.activity.push("Password changed");
        self.add_notices(vec![(
            NoticeKind::Security,
            "Your password was changed".to_string(),
            "Use the new one to unlock this wallet from now on. If you didn't change it, someone \
             has your old password: move your money to a new wallet with new recovery words."
                .to_string(),
        )]);
        Ok(())
    }

    /// Ends a check-up without passing it; the phrase leaves memory.
    pub fn cancel_checkup(&self) {
        // Under the session lock, so a check-up still unlocking sees it
        // before it could keep its phrase.
        let mut session = lock(&self.session);
        self.checkups.fetch_add(1, Ordering::SeqCst);
        if let Some(active) = session.as_mut() {
            active.checkup = None;
        }
    }
    /// Brings the wallet up to date with the chain (the built-in node, or
    /// the light client's nodes), then casts any votes the wallet's stakes
    /// are due to give (full-node mode only: a light wallet cannot vote).
    /// All the way in one call, with the wallet held: for a send, which
    /// must not be built from a stale view of its coins.
    pub fn sync(&self) -> Result<(), UserError> {
        self.sync_within(None)
    }

    /// [`AppCore::sync`] for the background loop: also all the way to the
    /// tip, but holding the wallet at most about [`WALLET_SYNC_SLICE`] at a
    /// time, letting go for [`WALLET_SYNC_YIELD`] between slices (owner
    /// report on 0.2.2: a catch-up held the wallet for 30 s and more, and
    /// Settings and every other screen waited behind it).
    pub fn sync_step(&self) -> Result<(), UserError> {
        self.sync_within(Some(WALLET_SYNC_SLICE))
    }

    fn sync_within(&self, slice: Option<std::time::Duration>) -> Result<(), UserError> {
        if let Backend::Full(node) = &self.backend {
            let (wallet_height, scanned) =
                self.with_wallet(|active| active.wallet.synced_block().map_err(say))?;
            let (known, node_height) = {
                let chain = lock(&node.chain);
                (chain.contains(&scanned), chain.height())
            };
            // The node has not reached the block the wallet last checked
            // (just after switching back from light mode, or still catching
            // up): wait for it rather than roll the wallet back. Only while
            // the node is below the wallet and still making progress. A
            // node at or past the wallet's height without that block, or
            // one that stopped (the block was orphaned, its chain was
            // replaced, or light mode followed blocks the node refuses), is
            // followed: the sync below rolls the wallet back to it.
            if !known && node_height < wallet_height && self.keep_waiting(node_height) {
                self.note_peers();
                self.note_miner();
                return Ok(());
            }
            *lock(&self.node_wait) = None;
        }
        // In slices, the wallet is let go between them, long enough for
        // a waiting screen to get in (std's mutex isn't first-come,
        // first-served), and taken again until the tip is reached: callers
        // (the loop's swap checks, notifications, votes) still only ever
        // see a wallet that is up to date, as with one long pass (review:
        // M1-M3).
        loop {
            let synced = self.with_wallet(|active| {
                self.with_source(|source| {
                    match slice {
                        Some(budget) => active.wallet.sync_for(source, budget),
                        None => active.wallet.sync(source),
                    }
                    .map_err(say)
                })
            });
            self.note_sync(&synced);
            if synced?.complete {
                break;
            }
            std::thread::sleep(WALLET_SYNC_YIELD);
        }
        self.note_peers();
        self.note_miner();
        match &self.backend {
            Backend::Full(_) => {
                self.cast_votes()?;
                self.sign_finality()?;
            }
            // Refreshes the chain-wide figures the screens read (at most
            // every 30 s), outside the wallet lock.
            Backend::Light(light) => {
                light.chain_stats();
            }
        }
        Ok(())
    }

    /// Logs a sync that found something, or a new error (ADR 0032).
    fn note_sync(&self, synced: &Result<keystead_wallet_core::SyncReport, UserError>) {
        match synced {
            Ok(slice) if !slice.complete => {
                *lock(&self.last_sync_error) = None;
                let mut partial = lock(&self.sync_partial);
                partial.0 += slice.blocks_scanned;
                partial.1 += slice.blocks_fetched;
                partial.2 += slice.blocks_rolled_back;
            }
            Ok(last) => {
                *lock(&self.last_sync_error) = None;
                // The slices before this one and this one, as one sync.
                let (scanned, fetched, undone) = std::mem::take(&mut *lock(&self.sync_partial));
                let report = &keystead_wallet_core::SyncReport {
                    blocks_scanned: last.blocks_scanned + scanned,
                    blocks_fetched: last.blocks_fetched + fetched,
                    blocks_rolled_back: last.blocks_rolled_back + undone,
                    ..*last
                };
                if report.blocks_scanned == 0 && report.blocks_rolled_back == 0 {
                    return;
                }
                if report.blocks_rolled_back > 0 {
                    self.activity.push(format!(
                        "Chain reorganisation: undid {} {}",
                        report.blocks_rolled_back,
                        if report.blocks_rolled_back == 1 {
                            "block"
                        } else {
                            "blocks"
                        }
                    ));
                }
                // Not how many blocks were downloaded: a download means the
                // block matched this wallet, which would point at its
                // transactions. The Node tab shows the count, the log not.
                self.activity.push(format!(
                    "Synced to block {}: checked {} block filters",
                    report.height, report.blocks_scanned
                ));
                *lock(&self.last_sync) = Some(SyncSummary {
                    time: unix_now(),
                    height: report.height,
                    blocks_checked: report.blocks_scanned,
                    blocks_downloaded: report.blocks_fetched,
                    blocks_undone: report.blocks_rolled_back,
                });
            }
            Err(error) => {
                // Counts of slices before a failure aren't carried into
                // the next sync's line (review L5).
                *lock(&self.sync_partial) = (0, 0, 0);
                // A locked wallet is routine, not news.
                if lock(&self.session).is_none() {
                    return;
                }
                // The error's own text stays out of the log (it can carry a
                // file path with the user's name); the Node tab shows it.
                let mut last = lock(&self.last_sync_error);
                if last.as_deref() != Some(error.as_str()) {
                    self.activity
                        .push("Sync failed; it is retried every few seconds (see the Node tab)");
                    *last = Some(error.clone());
                }
            }
        }
    }

    /// Whether to keep waiting for the built-in node, now at `node_height`:
    /// yes while it gains blocks, and for [`NODE_WAIT_LIMIT`] after it
    /// last did.
    fn keep_waiting(&self, node_height: u64) -> bool {
        let now = std::time::Instant::now();
        let mut wait = lock(&self.node_wait);
        match *wait {
            None => {
                *wait = Some((now, node_height));
                self.activity
                    .push("Waiting for the built-in node to catch up with the wallet");
                true
            }
            Some((_, seen)) if node_height > seen => {
                *wait = Some((now, node_height));
                true
            }
            Some((since, _)) if now.duration_since(since) < NODE_WAIT_LIMIT => true,
            Some(_) => {
                self.activity.push(
                    "The built-in node stopped short of the wallet's last block; following the node",
                );
                false
            }
        }
    }

    /// Logs peers arriving and leaving, by number only (their addresses are
    /// on the Node tab, not in a log that may be shared).
    fn note_peers(&self) {
        let node = match &self.backend {
            Backend::Full(node) => node,
            Backend::Light(light) => {
                // Light mode logs the count only: the nodes are the user's
                // own list, on the Node tab.
                let now = light.connected().len();
                let mut seen = lock(&self.seen_nodes);
                if *seen != Some(now) {
                    self.activity.push(match now {
                        1 => "Connected to 1 node".to_string(),
                        n => format!("Connected to {n} nodes"),
                    });
                    *seen = Some(now);
                }
                return;
            }
        };
        let peers = node.peers();
        let mut seen = lock(&self.seen_peers);
        for peer in &peers {
            if seen.insert(peer.id) {
                self.activity.push(format!(
                    "Peer #{} connected ({})",
                    peer.id,
                    if peer.client {
                        "a light wallet or chat app"
                    } else if peer.inbound {
                        "they connected to us"
                    } else {
                        "we connected to them"
                    }
                ));
            }
        }
        let gone: Vec<u64> = seen
            .iter()
            .filter(|id| !peers.iter().any(|p| p.id == **id))
            .copied()
            .collect();
        for id in gone {
            seen.remove(&id);
            self.activity.push(format!("Peer #{id} disconnected"));
        }
    }

    /// Logs the miner pausing and resuming.
    fn note_miner(&self) {
        let paused = lock(&self.miner)
            .as_ref()
            .and_then(|m| m.status().paused)
            .map(|reason| pause_text(&reason));
        let mut last = lock(&self.last_pause);
        if *last != paused {
            match &paused {
                Some(reason) => self.activity.push(format!("Mining paused: {reason}")),
                None if last.is_some() && lock(&self.miner).is_some() => {
                    self.activity.push("Mining resumed")
                }
                None => {}
            }
            *last = paused;
        }
    }

    /// Advanced mode's event log, oldest first (ADR 0032). It belongs to
    /// the open wallet: cleared when it locks, unavailable while locked.
    pub fn logs(&self) -> Result<Vec<LogLine>, UserError> {
        self.with_wallet(|_| Ok(()))?;
        Ok(self.activity.lines())
    }

    /// Everything the Node tab shows (ADR 0032).
    pub fn node_info(&self) -> Result<NodeInfo, UserError> {
        let wallet_height =
            self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
        let (chain_height, best, best_block_time) = self.chain_tip()?;
        let mut info = NodeInfo {
            mode: "full",
            network: self.network.name().to_string(),
            chain_height,
            best_block_hash: best.to_string(),
            best_block_time,
            wallet_height,
            waiting_transactions: None,
            peers: Vec::new(),
            own_key: None,
            relay_keys: Vec::new(),
            banned_nodes: Vec::new(),
            key_changed_nodes: Vec::new(),
            uncertain_blocks: 0,
            queue_incomplete: false,
            stake_check: None,
            last_sync: *lock(&self.last_sync),
            last_sync_error: lock(&self.last_sync_error).clone(),
        };
        // Chat's relays and their pinned keys (the session lock is let go
        // above; chat's is taken alone).
        if let Some(session) = lock(&self.chat).as_ref() {
            info.relay_keys = session
                .relay_keys()
                .unwrap_or_default()
                .into_iter()
                .map(|(relay, key)| node_tab::RelayKey {
                    relay,
                    key: key.as_ref().map(node_tab::fingerprint),
                })
                .collect();
        }
        match &self.backend {
            Backend::Full(node) => {
                info.waiting_transactions = Some(lock(&node.mempool).txids().len());
                info.own_key = Some(node_tab::fingerprint(&node.public_key()));
                info.peers = node
                    .peers()
                    .into_iter()
                    .map(|p| PeerItem {
                        id: p.id,
                        address: p.addr.to_string(),
                        inbound: p.inbound,
                        client: p.client,
                        height_at_connect: Some(p.height),
                        key: node_tab::fingerprint(&p.key),
                    })
                    .collect();
                info.peers.sort_by_key(|p| p.id);
            }
            Backend::Light(light) => {
                info.mode = "light";
                info.peers = (1..)
                    .zip(light.connected_keys())
                    .map(|(id, (addr, key))| PeerItem {
                        id,
                        address: addr.to_string(),
                        inbound: false,
                        client: false,
                        height_at_connect: None,
                        key: node_tab::fingerprint(&key),
                    })
                    .collect();
                info.banned_nodes = light.banned().iter().map(|a| a.to_string()).collect();
                info.key_changed_nodes = light
                    .key_changed()
                    .into_iter()
                    .map(|(node, key)| node_tab::KeyChangedNode {
                        node,
                        key: node_tab::fingerprint(&key),
                    })
                    .collect();
                info.uncertain_blocks = light.uncertain_blocks().map_err(say)?.len();
                info.queue_incomplete = light.mempool_incomplete();
                info.stake_check = Some(stake_check(light)?);
            }
        }
        Ok(info)
    }

    /// Light mode: trusts the key a node showed after it showed another
    /// than the one pinned (ADR 0043). `key` is the fingerprint the Node tab
    /// showed: exactly that key is pinned, never whatever the node shows
    /// next. Only for a node listed as changed, with that key, and only
    /// once the user approves it through `approver` (review M4).
    pub fn trust_node_key(
        &self,
        approver: &dyn Approver,
        node: &str,
        key: &str,
    ) -> Result<(), UserError> {
        // Part of the open wallet's Advanced mode, like the console.
        self.with_wallet(|_| Ok(()))?;
        let Backend::Light(light) = &self.backend else {
            return Err("Only light mode pins the nodes it uses.".into());
        };
        let changed = || -> Result<_, UserError> {
            let (entry, shown) = light
                .key_changed()
                .into_iter()
                .find(|(entry, _)| entry == node.trim())
                .ok_or("That node isn't one whose key changed.")?;
            if node_tab::fingerprint(&shown) != key.trim() {
                return Err("That node now shows another key. Look at the Node tab again.".into());
            }
            Ok((entry, shown))
        };
        let (entry, _) = changed()?;
        let approval = Approval {
            title: "Trust a node's new key".into(),
            message: format!(
                "Trust the new key that the node {entry} now shows:\n{}\n\n\
                 Do this only if the node's operator read out the same key; otherwise \
                 someone may be pretending to be that node. If it shows another key \
                 later, it is set aside again.",
                key.trim()
            ),
            accept: "Trust".into(),
        };
        if !self.ask(approver, &approval)? {
            return Err("You didn't approve it, so the key wasn't trusted.".into());
        }
        // Checked again: the node may show another key by now.
        let (entry, shown) = changed()?;
        if !light.trust_new_key(&entry, &shown).map_err(say)? {
            return Err("That node now shows another key. Look at the Node tab again.".into());
        }
        self.activity.push("A node's new key was trusted");
        Ok(())
    }

    /// Light mode: the user approves following a checked branch that parts
    /// from the followed chain at `fork` up to `tip` (hex, from the Node
    /// tab's `stake_check.approval`), as header-v4 §4.5 requires for a deep
    /// reorganisation. Only the branch currently waiting can be approved,
    /// once, and only once the user approves it through `approver` (review
    /// M4).
    pub fn approve_light_fork(
        &self,
        approver: &dyn Approver,
        fork: &str,
        tip: &str,
    ) -> Result<(), UserError> {
        self.with_wallet(|_| Ok(()))?;
        let Backend::Light(light) = &self.backend else {
            return Err("Only light mode asks before following another branch.".into());
        };
        let waiting = || -> Result<Hash256, UserError> {
            let BranchStatus::NeedsApproval { fork: waiting, .. } = light.branch_status() else {
                return Err("No branch is waiting for your approval.".into());
            };
            if waiting.to_string() != fork.trim() {
                return Err("Another split is waiting now. Look at the Node tab again.".into());
            }
            Ok(waiting)
        };
        waiting()?;
        // The tip the user saw. The branch may have grown since; the light
        // client follows it only if it still reaches this block.
        let tip: Hash256 = tip
            .trim()
            .parse()
            .map_err(|_| UserError::from("That isn't a block hash."))?;
        let approval = Approval {
            title: "Follow another branch of the chain".into(),
            message: format!(
                "Follow a branch that replaces the chain's recent history, from the split \
                 after block {} to block {tip}.\n\n\
                 Do this only if you know why the chain split: payments shown since the \
                 split may change or disappear.",
                fork.trim()
            ),
            accept: "Follow it".into(),
        };
        if !self.ask(approver, &approval)? {
            return Err(
                "You didn't approve it, so the wallet stays on the chain it follows.".into(),
            );
        }
        // Checked again: another split may be waiting by now.
        let waiting = waiting()?;
        light.approve_fork(waiting, tip);
        self.activity.push("A deep reorganisation was approved");
        Ok(())
    }

    /// Runs one read-only command on the embedded node (ADR 0032). Only the
    /// command's name is logged, never its parameters.
    pub fn rpc_console(&self, line: &str) -> Result<String, UserError> {
        // The console is part of the open wallet's Advanced mode.
        self.with_wallet(|_| Ok(()))?;
        let result = run_console(self.node()?, line);
        if let Some(method) = line.split_whitespace().next() {
            if node_tab::CONSOLE_COMMANDS.contains(&method) {
                self.activity.push(format!("Console: {method}"));
            }
        }
        result
    }

    /// Votes on the latest block with every stake of this wallet that is
    /// due to vote and has not yet. The node accepted the block as its best
    /// after checking it in full, so the vote is always to approve.
    /// (Voting only happens while the wallet is open: the keys are here.)
    fn cast_votes(&self) -> Result<(), UserError> {
        let node = self.node()?;
        let (tip, wanted) = node.voters_wanted().map_err(say)?;
        if wanted.is_empty() {
            return Ok(());
        }
        let votes = self.with_wallet(|active| {
            let mut votes = Vec::new();
            for stake in &wanted {
                if let Some(vote) = active.wallet.sign_vote(stake, &tip, true).map_err(say)? {
                    votes.push(vote);
                }
            }
            Ok(votes)
        })?;
        // Votes are not logged: which block was voted on, and with how many
        // stakes, would point at this wallet's stakes on chain (ADR 0032).
        // The staking screen counts them.
        for vote in votes {
            // A vote can lose a race with the next block; that is harmless.
            if node.submit_vote(vote, None) == Ok(true) {
                self.votes_cast.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Signs this wallet's finality vote when one is due (`finality.md` §4,
    /// §12): only after the watch for its key signing elsewhere, and only
    /// as the signing protection allows. If the key signs anywhere this
    /// wallet didn't, signing stops for good here, and the activity log
    /// says so. (Only while the wallet is open: the key is here.)
    fn sign_finality(&self) -> Result<(), UserError> {
        let node = self.node()?;
        // Only on a live chain: synced, with peers and a recent block (f6
        // review H3). A watch begun on a node still catching up would end
        // inside old blocks, and this wallet's own past votes there would
        // look like another computer's.
        let wallet_height =
            self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
        if self.connection(wallet_height)?.0 != Connection::Ok {
            return Ok(());
        }
        // Each watch first needs its chain confirmed (ADR 0079; every
        // wallet since Block 2 A3-1): by peers in enough network groups, or
        // by the release's seed servers and then the long watch (ADR 0120).
        // A watch and floor are only as good as the chain they start from.
        let step = self.first_watch(node)?;
        let long = match step {
            Step::Wait(_) => return Ok(()),
            Step::StopLong => {
                self.with_wallet(|active| {
                    active.finality_watch = false;
                    active.wallet.stop_long_finality_watch().map_err(say)
                })?;
                self.activity.push(
                    "Finality signing waits: a computer this wallet connects to shows a different \
                     chain, so the long check stopped. It starts again once none does.",
                );
                return Ok(());
            }
            Step::BeginUsual => {
                // Peers in enough network groups confirmed it: remembered
                // now, just before the watch and its floor begin (review
                // M2), so later starts here don't wait.
                self.mark_chain_confirmed(node)?;
                false
            }
            Step::BeginLong => true,
            Step::Go => false,
        };
        let (height, justified) = {
            let chain = lock(&node.chain);
            (chain.height(), chain.justified_epoch().map_err(say)?)
        };
        let epoch = height / self.params.ffg.checkpoint_interval;
        let key = self.with_wallet(|active| Ok(active.wallet.finality_public_key()))?;
        let seen = node.seen_votes(&key);
        let duty = node.finality_duty(&key).map_err(say)?;
        let confirms = node.confirms_before_watch();
        let (stopped, signed) = self.with_wallet(|active| {
            if !active.finality_watch {
                if long {
                    active
                        .wallet
                        .begin_long_finality_watch(epoch, justified)
                        .map_err(say)?;
                } else {
                    active
                        .wallet
                        .begin_finality_watch(epoch, justified)
                        .map_err(say)?;
                }
                active.finality_watch = true;
            }
            let stopped = active.wallet.observe_finality_votes(&seen).map_err(say)?;
            let Some(duty) = duty else {
                return Ok((stopped, None));
            };
            // The watch counts only epochs with a vote due (ADR 0112).
            active
                .wallet
                .note_finality_duty(duty.data.target_epoch)
                .map_err(say)?;
            // A random wait of up to half the inclusion window after the
            // slot, drawn once per vote (f6 review M2): if two computers
            // sign with one key, one usually sees the other's vote first
            // and stops before signing.
            let delay = *active
                .finality_delay
                .get_or_insert_with(|| (duty.data.target_epoch, signing_delay(self.params)));
            let delay = if delay.0 == duty.data.target_epoch {
                delay.1
            } else {
                let fresh = signing_delay(self.params);
                active.finality_delay = Some((duty.data.target_epoch, fresh));
                fresh
            };
            // Never past the epoch's last block: the vote is offered only
            // while the tip is in its target epoch.
            let last = (duty.data.target_epoch + 1)
                .saturating_mul(self.params.ffg.checkpoint_interval)
                .saturating_sub(1);
            if height < duty.data.slot_height.saturating_add(delay).min(last) {
                return Ok((stopped, None));
            }
            // The long watch ran in full (ADR 0120): this computer now
            // counts as having confirmed this wallet's chain, so later
            // starts use the usual watch. Remembered before the first vote.
            if confirms
                && active.wallet.finality_watch_is_long().map_err(say)?
                && active.wallet.finality_signing(epoch).map_err(say)? == FinalitySigning::On
            {
                if active.wallet.is_restored().map_err(say)?
                    && !active.wallet.restore_confirmed().map_err(say)?
                {
                    active.wallet.mark_restore_confirmed().map_err(say)?;
                }
                active.wallet.mark_groups_confirmed_here();
            }
            let signed = active
                .wallet
                .sign_finality_vote(&duty.data, epoch)
                .map_err(say)?
                .map(|sig| (duty, sig));
            Ok((stopped, signed))
        })?;
        if stopped {
            self.activity.push(
                "Finality signing stopped: this wallet's staking key signed a vote on another computer",
            );
        }
        if let Some((duty, sig)) = signed {
            let attestation = keystead_consensus::ffg::Attestation {
                committee: duty.committee,
                data: duty.data,
                bits: keystead_node::attest::bits_for(duty.size, &[duty.position]),
                sig,
            };
            // A vote can lose a race with the next block; that is harmless.
            let _ = node.submit_attestation(attestation, None);
        }
        Ok(())
    }

    /// Where this wallet's finality watch stands under the first-watch rule
    /// (`keystead_node::first_watch`; ADR 0079, ADR 0120). Its chain counts
    /// as unconfirmed until this computer has confirmed it once (Block 2
    /// A3-1, owner's option (a): restarts don't wait again; a folder copied
    /// to another computer does, since the mark is in this computer's
    /// keychain, beside the rollback pin), and for a restored wallet until
    /// its own first confirmation. Regtest has no peers and never waits.
    fn first_watch(&self, node: &Node) -> Result<Step, UserError> {
        let (unconfirmed, watching, long) = self.with_wallet(|active| {
            let restore_pending = active.wallet.is_restored().map_err(say)?
                && !active.wallet.restore_confirmed().map_err(say)?;
            let unconfirmed = restore_pending || !active.wallet.groups_confirmed_here();
            let long = active.wallet.finality_watch_is_long().map_err(say)?;
            Ok((unconfirmed, active.finality_watch, long))
        })?;
        Ok(keystead_node::first_watch::step(
            node,
            unconfirmed,
            watching,
            long,
        ))
    }

    /// Remembers that this computer confirmed this wallet's chain (and a
    /// restored wallet's own first confirmation): only the signing loop
    /// marks, just before a usual watch and its floor begin (review M2).
    /// Nothing to mark where the rule doesn't apply (regtest).
    fn mark_chain_confirmed(&self, node: &Node) -> Result<(), UserError> {
        if !node.confirms_before_watch() {
            return Ok(());
        }
        self.with_wallet(|active| {
            if active.wallet.is_restored().map_err(say)?
                && !active.wallet.restore_confirmed().map_err(say)?
            {
                active.wallet.mark_restore_confirmed().map_err(say)?;
            }
            active.wallet.mark_groups_confirmed_here();
            Ok(())
        })
    }

    /// Saves this wallet's finality signing history to `path` in the
    /// EIP-3076 interchange format (ADR 0079), for moving signing to
    /// another computer.
    pub fn export_signing_history(&self, path: &std::path::Path) -> Result<(), UserError> {
        let json =
            self.with_wallet(|active| active.wallet.export_signing_history().map_err(say))?;
        std::fs::write(path, json)
            .map_err(|_| "The file could not be saved there. Try another folder.".to_string())
    }

    /// Reads a finality signing history (EIP-3076) from `path` into this
    /// wallet's signing protection, and says how many votes it took.
    pub fn import_signing_history(
        &self,
        path: &std::path::Path,
    ) -> Result<ImportedHistory, UserError> {
        let node = self.node()?;
        let epoch = lock(&node.chain).height() / self.params.ffg.checkpoint_interval;
        let json = std::fs::read_to_string(path)
            .map_err(|_| "That file could not be read.".to_string())?;
        let (votes, highest_epoch) = self.with_wallet(|active| {
            active
                .wallet
                .import_signing_history(&json, epoch)
                .map_err(say)
        })?;
        self.activity
            .push(format!("Signing history loaded: {votes} finality votes"));
        Ok(ImportedHistory {
            votes,
            highest_epoch,
        })
    }

    /// Turns finality signing on this computer on or off (`finality.md`
    /// §12: one computer signs at a time). Turning it on clears a stop;
    /// the watch for the key signing elsewhere (and, with no signing
    /// record, its floor) starts on the next tick that finds the chain live
    /// (f6 review N1). Turning it on is approved through `approver` first
    /// (review M4); turning it off loosens nothing and asks nothing.
    pub fn set_finality_signing(&self, approver: &dyn Approver, on: bool) -> Result<(), UserError> {
        // Light mode can't sign.
        self.node()?;
        if on {
            let approval = Approval {
                title: "Turn on finality signing".into(),
                message: "Sign finality votes with this wallet's stakes on this computer.\n\n\
                          Sign here only if no other computer with your recovery words signs. \
                          If two computers sign at once, your stake can be burned, and burned \
                          coins can't be recovered."
                    .into(),
                accept: "Turn on".into(),
            };
            if !self.ask(approver, &approval)? {
                return Err("You didn't approve it, so finality signing wasn't turned on.".into());
            }
        }
        self.with_wallet(|active| {
            active.wallet.set_finality_signing(on).map_err(say)?;
            active.finality_watch = false;
            Ok(())
        })?;
        self.activity.push(if on {
            "Finality signing turned on here"
        } else {
            "Finality signing turned off here"
        });
        Ok(())
    }

    /// The Explorer's Network panel (Advanced mode): the public API's node
    /// counts, the server's word (`network_page.rs`). `None` when there's
    /// no API for this network, nothing published yet, or no answer.
    /// Whether other nodes can reach this computer's node, as a seed found by
    /// connecting back to it. A light wallet runs no node: not accepting.
    pub fn reachability(&self) -> Reachability {
        let settings = self.connection_settings();
        let (accepting, reachable) = match &self.backend {
            Backend::Full(node) => (
                settings.accept_connections && self.network != Network::Regtest,
                node.reachable(),
            ),
            Backend::Light(_) => (false, None),
        };
        Reachability {
            accepting,
            reachable: if accepting { reachable } else { None },
            port: self.params.default_p2p_port,
            firewall_rule: None,
        }
    }

    /// Asks the seeds afresh whether this node can be reached (after the
    /// user lets the app through the firewall, peers review M1), so the
    /// note reflects what happens now rather than the old answer.
    pub fn recheck_reach(&self) {
        if let Backend::Full(node) = &self.backend {
            node.recheck_reach();
        }
    }

    pub fn network_stats(&self) -> Option<network_page::NetworkStats> {
        network_page::fetch(self.network)
    }

    /// The Explorer's figures (`explorer.rs`, read-only).
    pub fn explorer_summary(&self) -> Result<explorer::Summary, UserError> {
        let (_, tip, _) = self.chain_tip()?;
        // Before the chain's lock is taken: the node reads its own stats.
        let figures = self.chain_figures()?;
        let lanes = self.network_strip(tip, figures.as_ref())?.lanes;
        self.with_explorer(|view| explorer::summary(view, self.params, figures.as_ref(), &lanes))
    }

    /// The latest blocks, or those below `before`.
    pub fn explorer_blocks(
        &self,
        before: Option<u64>,
        limit: u32,
    ) -> Result<explorer::Blocks, UserError> {
        self.with_explorer(|view| explorer::blocks(view, before, limit))
    }

    /// One block by height or hash; the query is read in Rust.
    pub fn explorer_lookup(&self, query: &str) -> Result<explorer::Lookup, UserError> {
        self.with_explorer(|view| explorer::lookup(view, query))
    }

    fn with_explorer<T>(
        &self,
        query: impl FnOnce(&explorer::View<'_>) -> Result<T, String>,
    ) -> Result<T, UserError> {
        let failed = |e: String| {
            eprintln!("explorer: {e}");
            "The explorer couldn't read the chain just now. Try again in a moment.".to_string()
        };
        match &self.backend {
            Backend::Full(node) => {
                let chain = lock(&node.chain);
                query(&explorer::View::Full(&chain)).map_err(failed)
            }
            Backend::Light(light) => query(&explorer::View::Light(light)).map_err(failed),
        }
    }

    pub fn overview(&self) -> Result<Overview, UserError> {
        let now = unix_now();
        let (balance, wallet_height, safety_problem, phrase_checked, combine_suggested, earned) =
            self.with_wallet(|active| {
                let since = |secs: u64| {
                    active
                        .wallet
                        .rewards_received_since(now.saturating_sub(secs))
                        .map_err(say)
                };
                Ok((
                    active.wallet.balance().map_err(say)?,
                    active.wallet.synced_height().map_err(say)?,
                    active.wallet.safety_state().is_err(),
                    active.wallet.phrase_checked_at().map_err(say)?.is_some(),
                    active.wallet.coin_spread().map_err(say)?.1,
                    (since(EARNED_DAY_SECS)?, since(EARNED_WEEK_SECS)?),
                ))
            })?;
        let (chain_height, tip, _) = self.chain_tip()?;
        let (connection, last_block_time) = self.connection(wallet_height)?;
        let figures = self.chain_figures()?;
        // A status field: if the headers can't be read this time, the
        // balance still shows.
        let network = self.network_strip(tip, figures.as_ref()).ok();
        // A status field: if it can't be read this time, the balance still
        // shows (the Node tab reports the error).
        let light_check = match &self.backend {
            Backend::Light(light) => stake_check(light).ok(),
            _ => None,
        };
        // A wallet a block or two behind is only scanning blocks that just
        // arrived: the balance shown was checked as of the block before, so
        // the badge stays rather than blinking off with every new block.
        let badge_state = match connection {
            Connection::Syncing if just_behind(wallet_height, chain_height) => Connection::Ok,
            other => other,
        };
        let balance_check = match (&self.backend, badge_state) {
            (_, Connection::Offline | Connection::Stuck | Connection::Syncing) => None,
            (Backend::Full(_), Connection::Ok) => Some(BalanceCheck::OwnNode),
            (Backend::Light(_), Connection::Ok) => {
                light_check.as_ref().and_then(|c| match c.label {
                    "verified" => Some(BalanceCheck::LightChecked),
                    "work_only" => Some(BalanceCheck::LightWorkOnly),
                    _ => None,
                })
            }
        };
        let kstd = |units: u64| Amount::from_units(units).to_kstd_string();
        Ok(Overview {
            balance: balance
                .total
                .checked_add(balance.incoming)
                .ok_or("balance overflow")?
                .to_kstd_string(),
            spendable: balance.spendable.to_kstd_string(),
            not_spendable_yet: Amount::checked_sum([
                balance.immature,
                balance.pending_change,
                balance.incoming,
                balance.staked,
                balance.unlocking,
            ])
            .ok_or("balance overflow")?
            .to_kstd_string(),
            staked: balance.staked.to_kstd_string(),
            unlocking: balance.unlocking.to_kstd_string(),
            incoming: balance.incoming.to_kstd_string(),
            maturing: balance.immature.to_kstd_string(),
            pending_change: balance.pending_change.to_kstd_string(),
            wallet_height,
            chain_height,
            peers: self.connected_nodes(),
            connection,
            last_block_time,
            safety_problem,
            phrase_checked,
            liquidity_pool_total: figures.map(|(s, _)| kstd(s.lp_units)),
            dev_fund_total: figures.map(|(s, _)| kstd(s.dev_fund_units)),
            staking_apr: figures.map(|(s, _)| percent(s.staking_apr_basis_points)),
            combine_suggested,
            figures: match figures {
                Some((_, true)) => Figures::Verified,
                Some((_, false)) => Figures::Nodes,
                None => Figures::Unavailable,
            },
            mode: self.mode_name(),
            key_changed_nodes: match &self.backend {
                Backend::Light(light) => light.key_changed().len(),
                _ => 0,
            },
            stake_check: light_check,
            balance_check,
            finality_conflict: match &self.backend {
                Backend::Full(node) => lock(&node.chain).final_conflict().is_some(),
                Backend::Light(_) => false,
            },
            offline_too_long: match &self.backend {
                Backend::Full(node) => node.offline_too_long(),
                Backend::Light(_) => false,
            },
            clock_lag_minutes: match &self.backend {
                // Rounded up: never "about 0 minutes".
                Backend::Full(node) => node.clock_lag().map(|secs| secs.div_ceil(60)),
                Backend::Light(_) => None,
            },
            network,
            earned_24h: earned.0.to_kstd_string(),
            earned_7d: earned.1.to_kstd_string(),
        })
    }

    /// The height of the newest final checkpoint (`finality.md` §10): a
    /// block below it is final. Full mode: the node's own; light mode: what
    /// the client's own derived state finalised. 0 if it can't be read.
    fn final_height(&self) -> u64 {
        match &self.backend {
            Backend::Full(node) => lock(&node.chain).own_final_height().unwrap_or(0),
            Backend::Light(light) => light.final_height().unwrap_or(0),
        }
    }

    /// The connection state and the newest block's time.
    fn connection(&self, wallet_height: u64) -> Result<(Connection, u64), UserError> {
        let (chain_height, _, last_block_time) = self.chain_tip()?;
        let nodes = self.connected_nodes();
        // Light mode has nothing without nodes, on regtest too (where the
        // built-in node may rightly have no peers).
        if self.is_light() && nodes == 0 {
            return Ok((Connection::Offline, last_block_time));
        }
        let state = connection_state(
            self.network,
            nodes,
            last_block_time,
            unix_now(),
            wallet_height,
            chain_height,
        );
        Ok((state, last_block_time))
    }

    /// Sending and staking changes wait while the balance may be stale.
    /// Brings the wallet up to date with the node first, so nothing is
    /// built or sent from a stale view of its coins.
    fn ready_to_send(&self) -> Result<(), UserError> {
        self.sync()?;
        let wallet_height =
            self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
        match self.connection(wallet_height)?.0 {
            Connection::Offline => Err("You are offline, so sending is paused. Your money is safe; it lives on the blockchain, not in this app.".into()),
            Connection::Stuck => Err("The wallet has not seen a new block for a while, so your balance may be out of date. Sending is paused until it catches up. If your computer's clock is wrong, correct it.".into()),
            Connection::Syncing => Err("The wallet is still catching up with the network. Try again in a moment.".into()),
            Connection::Ok => Ok(()),
        }
    }

    /// Signs a message with one of this wallet's addresses. Only the text
    /// goes in and only the signature comes out; the key stays in Rust.
    /// The user approves the exact text through `approver` first, outside
    /// the page (pentest F-17); it is checked before they are asked.
    pub fn sign_message(
        &self,
        approver: &dyn Approver,
        address: &str,
        message: &str,
    ) -> Result<String, UserError> {
        self.with_wallet(|active| active.wallet.check_message(address, message).map_err(say))?;
        let shown = chat::display_text(message);
        let hidden = if shown == message {
            ""
        } else {
            "\n\nIt also holds hidden or control characters, not shown here, that \
             will be signed too. If you didn't put them there, don't sign it."
        };
        let approval = Approval {
            title: "Sign a message".into(),
            message: format!(
                "Sign this message with your address\n{}\n\n\u{201C}{shown}\u{201D}{hidden}\n\n\
                 A signature can't move money, but it can be used to claim you agreed \
                 to these words. Only sign words you wrote yourself.",
                address.trim_ascii()
            ),
            accept: "Sign".into(),
        };
        // Asked without holding the wallet: the user may take a while.
        if !self.ask(approver, &approval)? {
            return Err("You didn't approve it, so nothing was signed.".into());
        }
        self.with_wallet(|active| active.wallet.sign_message(address, message).map_err(say))
    }

    /// Checks someone's signed message. Needs no open wallet.
    pub fn verify_message(
        &self,
        address: &str,
        message: &str,
        signature: &str,
    ) -> Result<bool, UserError> {
        let lock = address::decode(self.params.hrp, address.trim_ascii())
            .map_err(|_| "That is not a valid Keystead address. Check it and try again.")?;
        Ok(keystead_wallet_core::message::verify(
            self.params.magic,
            &LockHash(lock),
            message,
            signature,
        ))
    }
    /// A payment link (and its QR code) asking to be paid to this wallet's
    /// receive address, with an optional amount and note. Built locally;
    /// nothing is sent anywhere.
    pub fn payment_link(
        &self,
        amount: Option<&str>,
        message: Option<&str>,
    ) -> Result<ReceiveInfo, UserError> {
        let amount = amount
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(|a| {
                Amount::parse_kstd(a)
                    .filter(|a| !a.is_zero())
                    .ok_or("Enter the amount as a number above zero, for example 1.5")
            })
            .transpose()?;
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        let link = link::build(self.params.hrp, &address, amount, message).map_err(say)?;
        let qr = qr_modules(&link)?;
        Ok(ReceiveInfo { address: link, qr })
    }

    /// Reads a QR code from a greyscale frame (camera or picture) into what
    /// the Send form needs (ADR 0028). `None` when no code is in the frame.
    /// A code is hostile input: it must be a Keystead address or payment
    /// link, checked exactly like pasted text, and only fills the form.
    pub fn scan_qr(
        &self,
        width: usize,
        height: usize,
        pixels: &[u8],
    ) -> Result<Option<LinkRequest>, UserError> {
        // One read at a time: a crafted picture costs seconds, and frames
        // must not pile up behind it. A frame arriving meanwhile is skipped
        // (the camera simply sends another).
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        struct Done<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _done = Done(&self.scanning);
        let Some(text) = scan::decode_frame(width, height, pixels)? else {
            return Ok(None);
        };
        let text = text.trim();
        if text.to_ascii_lowercase().starts_with("keystead:chat") {
            return Err("This is a chat invite. Open it from Chat, with Add someone.".into());
        }
        if link::is_link(text) {
            return self.read_payment_link(text).map(Some);
        }
        // A bare address. QR codes often carry it in upper case (their
        // compact alphanumeric mode); mixed case is not an address.
        let candidate = if text.bytes().any(|b| b.is_ascii_lowercase()) {
            text.to_string()
        } else {
            text.to_ascii_lowercase()
        };
        match address::decode(self.params.hrp, &candidate) {
            Ok(lock) => Ok(Some(LinkRequest {
                address: address::encode(self.params.hrp, &lock).map_err(say)?,
                amount: None,
                message: None,
                warning: None,
            })),
            Err(address::AddressError::WrongNetwork { .. }) => {
                Err("This QR code is for a different Keystead network.".into())
            }
            // Never repeat what the code says: it could be anything.
            Err(_) => Err("This QR code is not a Keystead address or payment link.".into()),
        }
    }

    /// Reads a camera frame for a chat invite: its link, to accept with
    /// [`Self::chat_accept_invite`] (which checks it again).
    pub fn scan_chat_invite(
        &self,
        width: usize,
        height: usize,
        pixels: &[u8],
    ) -> Result<Option<String>, UserError> {
        // One read at a time, as for payment links.
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Ok(None);
        }
        struct Done<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _done = Done(&self.scanning);
        let Some(text) = scan::decode_frame(width, height, pixels)? else {
            return Ok(None);
        };
        let text = text.trim();
        if keystead_messaging::Invite::from_link(text).is_ok() {
            Ok(Some(text.to_string()))
        } else {
            // Never repeat what the code says: it could be anything.
            Err("This QR code is not a Keystead chat invite.".into())
        }
    }

    /// Reads a pasted payment link into what the Send form needs. It only
    /// fills the form: the payment still goes through review and every
    /// safety rule. The note comes back safe to show.
    pub fn read_payment_link(&self, text: &str) -> Result<LinkRequest, UserError> {
        let request = link::parse(self.params.hrp, text).map_err(say)?;
        let warning = request
            .message
            .as_deref()
            .and_then(keystead_wallet_core::scam::note_warning)
            .map(|w| w.words().to_string());
        Ok(LinkRequest {
            address: request.address,
            amount: request.amount.map(Amount::to_kstd_string),
            message: request.message,
            warning,
        })
    }
    pub fn receive(&self) -> Result<ReceiveInfo, UserError> {
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    /// The address book, by name (ADR 0095).
    pub fn address_book(&self) -> Result<Vec<ContactItem>, UserError> {
        self.with_wallet(|active| {
            Ok(active
                .wallet
                .address_book()
                .map_err(say)?
                .into_iter()
                .map(|c| ContactItem {
                    address: c.address,
                    name: c.name,
                })
                .collect())
        })
    }

    /// Adds someone to the address book, or renames them.
    pub fn save_contact(&self, address: &str, name: &str) -> Result<ContactItem, UserError> {
        self.with_wallet(|active| {
            let c = active.wallet.save_contact(address, name).map_err(say)?;
            Ok(ContactItem {
                address: c.address,
                name: c.name,
            })
        })
    }

    pub fn remove_contact(&self, address: &str) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.remove_contact(address).map_err(say))
    }

    /// "Manage my addresses": the receive addresses handed out, newest first.
    pub fn own_addresses(&self) -> Result<Vec<OwnAddressItem>, UserError> {
        self.with_wallet(|active| {
            Ok(active
                .wallet
                .own_addresses()
                .map_err(say)?
                .into_iter()
                .map(|a| OwnAddressItem {
                    address: a.address,
                    label: a.label,
                    paid: a.paid,
                    current: a.current,
                })
                .collect())
        })
    }

    /// A new receive address, never shown before, with a label.
    pub fn new_address(&self, label: &str) -> Result<ReceiveInfo, UserError> {
        let address =
            self.with_wallet(|active| active.wallet.new_labelled_address(label).map_err(say))?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    /// One of this wallet's handed-out addresses, with its QR code, to show
    /// again. Refused for any other address.
    pub fn own_address_info(&self, address: &str) -> Result<ReceiveInfo, UserError> {
        let address = address.trim();
        if !self.own_addresses()?.iter().any(|a| a.address == address) {
            return Err("That is not one of this wallet's addresses.".into());
        }
        let qr = qr_modules(address)?;
        Ok(ReceiveInfo {
            address: address.to_string(),
            qr,
        })
    }

    /// Labels one of this wallet's addresses; an empty label removes it.
    pub fn set_address_label(&self, address: &str, label: &str) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.set_address_label(address, label).map_err(say))
    }

    /// Names a stake ("txid:vout", or the staking transaction's id); an
    /// empty name removes it.
    pub fn set_stake_name(&self, id: &str, name: &str) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.set_stake_name(id, name).map_err(say))
    }

    /// Checksum-verifies an address as the user types or pastes it.
    pub fn check_address(&self, text: &str) -> AddressCheck {
        match address::decode(self.params.hrp, text.trim()) {
            Ok(_) => AddressCheck {
                valid: true,
                problem: None,
            },
            Err(e) => AddressCheck {
                valid: false,
                problem: Some(e.to_string()),
            },
        }
    }

    /// Builds the payment and reports exactly what it will cost. Nothing is
    /// sent until [`AppCore::confirm_send`].
    pub fn prepare_send(
        &self,
        to_address: &str,
        amount_text: &str,
    ) -> Result<SendPreview, UserError> {
        self.prepare_send_with(to_address, amount_text, None, &[])
    }

    /// [`AppCore::prepare_send`] with a fee rate and/or coins chosen in
    /// Advanced mode (ADR 0030). wallet-core checks both; every safety rule
    /// applies the same.
    pub fn prepare_send_with(
        &self,
        to_address: &str,
        amount_text: &str,
        fee_per_byte: Option<u64>,
        coin_ids: &[String],
    ) -> Result<SendPreview, UserError> {
        let amount = Amount::parse_kstd(amount_text)
            .ok_or("Enter the amount as a number, for example 1.5")?;
        // Counted before anything is parsed: the list comes from the UI.
        if coin_ids.len() > MAX_CHOSEN_COINS {
            return Err(say(WalletError::TooManyCoins));
        }
        let coins = coin_ids
            .iter()
            .map(|id| parse_coin_id(id))
            .collect::<Result<Vec<_>, _>>()?;
        let options = SendOptions {
            fee_per_byte,
            coins,
        };
        self.ready_to_send()?;
        let to_address = to_address.trim();
        // Chat contacts' payment addresses, read before the wallet's lock
        // (never held with chat's): a look-alike of one is warned of too.
        let contacts: Vec<String> = lock(&self.chat)
            .as_ref()
            .and_then(|chat| chat.requested_addresses().ok())
            .unwrap_or_default()
            .into_iter()
            // Their text: only what reads as an address on this network,
            // written our way.
            .filter_map(|text| {
                let lock = address::decode(self.params.hrp, &text).ok()?;
                address::encode(self.params.hrp, &lock).ok()
            })
            .collect();
        let mut preview = self.with_wallet(|active| {
            // A payment shown earlier and not sent no longer counts.
            if let Some(old) = active.prepared.take() {
                active.wallet.cancel_prepared(old).map_err(say)?;
            }
            let prepared = match active
                .wallet
                .prepare_send_with(to_address, amount, &options)
            {
                Ok(prepared) => prepared,
                // Not an error to the user: it can be scheduled instead.
                Err(WalletError::Safety(SafetyError::NeedsWait)) => {
                    return Ok(SendPreview {
                        address: to_address.to_string(),
                        amount: amount.to_kstd_string(),
                        fee: String::new(),
                        total: String::new(),
                        new_recipient: true,
                        lookalike_of: None,
                        to_name: None,
                        needs_wait: true,
                        fee_per_byte: 0,
                        high_fee: false,
                        coins_chosen: 0,
                        choices_dropped: options != SendOptions::default(),
                        cancels_dropped: false,
                        combines: 0,
                        inheritance: None,
                    });
                }
                Err(e) => return Err(say(e)),
            };
            Ok(Self::show(active, prepared, to_address.to_string()))
        })?;
        if preview.lookalike_of.is_none() {
            preview.lookalike_of = contacts
                .into_iter()
                .find(|other| keystead_wallet_core::wallet::looks_alike(to_address, other));
        }
        let address = preview.address.clone();
        preview.to_name = self
            .with_wallet(|active| active.wallet.address_book().map_err(say))?
            .into_iter()
            .find(|c| c.address == address)
            .map(|c| c.name);
        Ok(preview)
    }

    fn show(active: &mut Active, prepared: PreparedSend, address: String) -> SendPreview {
        let size = prepared.tx().encoded_len() as u64;
        let fee = prepared.fee();
        let preview = SendPreview {
            address,
            amount: prepared.amount().to_kstd_string(),
            fee: fee.to_kstd_string(),
            total: prepared.total().to_kstd_string(),
            new_recipient: prepared.new_recipient(),
            lookalike_of: prepared.lookalike_of().map(str::to_owned),
            to_name: None,
            needs_wait: false,
            fee_per_byte: fee.units() / size.max(1),
            // More than a tenth of what is being sent.
            high_fee: fee.units().saturating_mul(10) > prepared.amount().units(),
            coins_chosen: u32::try_from(prepared.chosen_coins()).unwrap_or(u32::MAX),
            choices_dropped: false,
            cancels_dropped: prepared.cancels_dropped() > 0,
            combines: 0,
            inheritance: None,
        };
        active.prepared = Some(prepared);
        active.prepared_move = None;
        preview
    }

    /// Prepares combining small coins into one (ADR 0035), for when the
    /// money is spread over more coins than one payment can hold. Shown
    /// and confirmed like a payment ([`AppCore::confirm_send`]); the money
    /// stays in the wallet, and only the fee counts against the limit.
    pub fn prepare_combine(&self) -> Result<SendPreview, UserError> {
        self.ready_to_send()?;
        self.with_wallet(|active| {
            // A payment shown earlier and not sent no longer counts, and a
            // stake previewed meanwhile is dropped: both would pick the same
            // fresh address and could pick the same coins.
            if let Some(old) = active.prepared.take() {
                active.wallet.cancel_prepared(old).map_err(say)?;
            }
            active.prepared_staking = None;
            active.heir_unstake = false;
            let prepared = active.wallet.prepare_combine().map_err(say)?;
            let combines = u32::try_from(prepared.tx().inputs.len()).unwrap_or(u32::MAX);
            // The one output: a fresh change address of this wallet.
            let to = prepared
                .tx()
                .outputs
                .first()
                .map(|output| output.lock)
                .ok_or("could not build the combining transaction")?;
            let address = address::encode(self.params.hrp, &to.0).map_err(say)?;
            let mut preview = Self::show(active, prepared, address);
            preview.combines = combines;
            // Our own address: never "new". (`high_fee` stays: dust is left
            // out, so it is not expected, but it is said if it happens.)
            preview.new_recipient = false;
            Ok(preview)
        })
    }

    /// This wallet's coins for choosing by hand: spendable ones first by
    /// size, then those not spendable yet, which can't be chosen.
    pub fn coins(&self) -> Result<Vec<CoinItem>, UserError> {
        self.with_wallet(|active| {
            let wallet = &active.wallet;
            let synced = wallet.synced_height().map_err(say)?;
            let hrp = self.params.hrp;
            let mut items = wallet
                .coins()
                .map_err(say)?
                .iter()
                // Burned coins are gone (`finality.md` §8): never offered.
                .filter(|coin| coin.state != CoinState::Burned)
                .map(|coin| {
                    let confirmations = synced.saturating_sub(coin.height) + 1;
                    let (status, wait) = match coin.state {
                        CoinState::Maturing => ("maturing", wallet.reward_maturity()),
                        // Its first spendable block, as confirmations
                        // (finality's withdrawable epoch included).
                        CoinState::Unlocking => (
                            "unlocking",
                            coin.unlocks_at
                                .map_or(wallet.unlock_delay(), |at| at.saturating_sub(coin.height)),
                        ),
                        _ => ("spendable", 0),
                    };
                    Ok(CoinItem {
                        id: format!("{}:{}", coin.outpoint.txid, coin.outpoint.vout),
                        amount: coin.amount.to_kstd_string(),
                        address: address::encode(hrp, &coin.lock.0).map_err(say)?,
                        confirmations,
                        status: status.into(),
                        blocks_until_spendable: wait.saturating_sub(confirmations),
                    })
                })
                .collect::<Result<Vec<_>, UserError>>()?;
            // Stable: wallet-core lists largest first.
            items.sort_by_key(|item| item.status != "spendable");
            Ok(items)
        })
    }

    /// Sends the payment last shown by [`AppCore::prepare_send`] or
    /// [`AppCore::prepare_scheduled`], once the user approves it through
    /// `approver` (pentest F-17).
    pub fn confirm_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        self.send_prepared(approver, None)
    }

    /// Sends the inheritance move last shown, only if it is `kind`: the
    /// confirmation of one move never sends another (ADR 0051). A move that
    /// pays out goes through `approver` like a payment; an heir's unstake
    /// only unlocks a stake and moves nothing out.
    pub fn confirm_move(&self, approver: &dyn Approver, kind: &str) -> Result<String, UserError> {
        self.inheritance_allowed()?;
        if kind == inheritance::UNSTAKE {
            return self.send_staking(approver, true);
        }
        self.send_prepared(approver, Some(kind))
    }

    /// What the approval dialog says about a prepared payment: from the
    /// signed payment itself, so the page can't dress up one payment as
    /// another.
    fn payment_approval(
        &self,
        active: &Active,
        prepared: &PreparedSend,
        kind: Option<&str>,
    ) -> Result<Approval, UserError> {
        let recipient = prepared.recipient();
        let to = address::encode(self.params.hrp, &recipient.0).map_err(say)?;
        let own = active.wallet.is_own_lock(&recipient).map_err(say)?;
        let amount = prepared.amount().to_kstd_string();
        let fee = prepared.fee().to_kstd_string();
        let mut lines = vec![match (kind, own) {
            (Some(kind), _) => format!(
                "{}: move {amount} KSTD to\n{to}",
                inheritance::describe_move(kind)
            ),
            (None, true) => format!("Move {amount} KSTD to this wallet's own address\n{to}"),
            (None, false) => format!("Send {amount} KSTD to\n{to}"),
        }];
        lines.push(if own {
            format!("The money stays in this wallet; only the network fee, {fee} KSTD, is spent.")
        } else {
            format!(
                "Network fee: {fee} KSTD. In all, {} KSTD leaves this wallet.",
                prepared.total().to_kstd_string()
            )
        });
        if let Some(other) = prepared.lookalike_of() {
            lines.push(format!(
                "Warning: this address looks like {other}, which this wallet knows, but it is \
                 a different address. Check every character."
            ));
        } else if prepared.new_recipient() && !own {
            lines.push("This wallet has never paid this address before. Check it.".into());
        }
        lines.push("Payments can't be undone.".into());
        Ok(Approval {
            title: "Approve this payment".into(),
            message: lines.join("\n\n"),
            accept: if own { "Move" } else { "Send" }.into(),
        })
    }

    fn send_prepared(
        &self,
        approver: &dyn Approver,
        kind: Option<&str>,
    ) -> Result<String, UserError> {
        // Checked again: the connection may have dropped since the review.
        // The payment stays prepared, so it can still be cancelled.
        self.ready_to_send()?;
        let (approval, approved_txid) = self.with_wallet(|active| {
            if active.prepared.is_some() && active.prepared_move != kind {
                return Err(NOT_SHOWN.into());
            }
            let prepared = active
                .prepared
                .as_ref()
                .ok_or("There is no payment waiting to be confirmed.")?;
            Ok((
                self.payment_approval(active, prepared, kind)?,
                prepared.tx().txid(),
            ))
        })?;
        // Asked without holding the wallet: the user may take a while, and
        // the rest of the app keeps running meanwhile.
        if !self.ask(approver, &approval)? {
            return Err(NOT_APPROVED_SEND.into());
        }
        self.ready_to_send()?;
        self.with_wallet(|active| {
            // Exactly the payment approved: the page may have prepared
            // another one while the dialog was open.
            let same = active
                .prepared
                .as_ref()
                .is_some_and(|p| p.tx().txid() == approved_txid);
            if !same || active.prepared_move != kind {
                return Err(NOT_SHOWN.into());
            }
            active.prepared_move = None;
            // Taken, not borrowed: one confirmation sends one payment.
            let prepared = active
                .prepared
                .take()
                .ok_or("There is no payment waiting to be confirmed.")?;
            let cancels = prepared.cancels_dropped() > 0;
            let sent = self.with_source(|source| active.wallet.send(prepared, source));
            // No txid, amount or address: any of them leads to the user's
            // money on the public chain. The Details view has the txid.
            self.activity.push(match (&sent, kind) {
                (Ok(_), None) => "A payment was sent to the network",
                (Err(_), None) => "A payment was refused by the network",
                (Ok(_), Some(_)) => "An inheritance plan move was sent to the network",
                (Err(_), Some(_)) => "An inheritance plan move was refused by the network",
            });
            let txid = sent.map_err(|e| {
                let reason = say(e);
                if cancels {
                    // Most likely the dropped payment is back in the
                    // network's queue: this one now conflicts with it.
                    format!(
                        "{reason}. This payment shares money with an earlier one the network \
                         dropped, which may be on its way again. Nothing more has left your \
                         wallet; check History in a few minutes before sending again."
                    )
                } else {
                    reason
                }
            })?;
            Ok(txid.to_string())
        })
    }

    pub fn cancel_send(&self) {
        if let Some(active) = lock(&self.session).as_mut() {
            active.prepared_move = None;
            if let Some(prepared) = active.prepared.take() {
                // Best effort: if this fails the amount simply stays counted
                // until it ages out of the 24-hour window.
                let _ = active.wallet.cancel_prepared(prepared);
            }
        }
    }

    /// Schedules a large payment to a new address to wait out 24 hours.
    /// Nothing is signed until the wait ends and the user confirms again.
    pub fn schedule_send(
        &self,
        to_address: &str,
        amount_text: &str,
    ) -> Result<ScheduledItem, UserError> {
        let amount = Amount::parse_kstd(amount_text)
            .ok_or("Enter the amount as a number, for example 1.5")?;
        self.ready_to_send()?;
        self.with_wallet(|active| {
            let s = active
                .wallet
                .schedule_send(to_address.trim(), amount)
                .map_err(say)?;
            Ok(ScheduledItem::from(&s, false))
        })
    }

    /// Scheduled payments, and whether each one's wait is over.
    pub fn scheduled(&self) -> Result<Vec<ScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .scheduled
                .iter()
                .map(|s| ScheduledItem::from(s, now >= s.ready_at && chain >= s.ready_at))
                .collect())
        })
    }

    pub fn cancel_scheduled(&self, id: u64) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.cancel_scheduled(id).map_err(say))
    }

    /// Builds a scheduled payment whose wait is over, for the user to
    /// confirm once more ([`AppCore::confirm_send`]).
    pub fn prepare_scheduled(&self, id: u64) -> Result<SendPreview, UserError> {
        self.ready_to_send()?;
        self.with_wallet(|active| {
            if let Some(old) = active.prepared.take() {
                active.wallet.cancel_prepared(old).map_err(say)?;
            }
            let address = active
                .wallet
                .safety_state()
                .map_err(say)?
                .scheduled
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.address.clone())
                .ok_or("That scheduled payment was not found.")?;
            let prepared = active.wallet.prepare_scheduled(id).map_err(say)?;
            Ok(Self::show(active, prepared, address))
        })
    }

    /// Heights of blocks whose cancellation by vote light mode took on the
    /// nodes' word. Always empty in full-node mode, which checks the votes.
    fn uncertain_heights(&self) -> Result<BTreeSet<u64>, UserError> {
        match &self.backend {
            Backend::Full(_) => Ok(BTreeSet::new()),
            Backend::Light(light) => Ok(light
                .uncertain_blocks()
                .map_err(say)?
                .into_iter()
                .map(|(height, _)| height)
                .collect()),
        }
    }

    pub fn history(&self, limit: u32) -> Result<Vec<HistoryItem>, UserError> {
        let rows = self.history_rows(limit.min(500))?;
        // The votes on each block this wallet mined, read after the
        // wallet's lock is released (never the node's chain under it).
        let votes = self.mined_block_votes(
            rows.iter()
                .filter(|(item, _)| item.mined && !item.staking_reward)
                .filter_map(|(_, height)| *height),
        );
        Ok(rows
            .into_iter()
            .map(|(mut item, height)| {
                if item.mined && !item.staking_reward {
                    item.votes = height.and_then(|h| votes.get(&h).copied());
                }
                item
            })
            .collect())
    }

    /// The votes carried on each block at `heights` of the node's chain
    /// (Explorer's reading, `explorer::votes_on`); heights with none left
    /// out. Nothing in light mode, which doesn't count votes.
    fn mined_block_votes(
        &self,
        heights: impl Iterator<Item = u64>,
    ) -> BTreeMap<u64, explorer::Votes> {
        let mut found = BTreeMap::new();
        let Ok(node) = self.node() else {
            return found;
        };
        // The carrying block of each, read under one short hold of the chain.
        let children: Vec<(u64, Hash256)> = {
            let chain = lock(&node.chain);
            heights
                .filter_map(|h| chain.hash_at(h + 1).map(|child| (h, child)))
                .collect()
        };
        let unknown: Vec<Hash256> = {
            let cache = lock(&self.vote_counts);
            children
                .iter()
                .map(|(_, child)| *child)
                .filter(|child| !cache.contains_key(child))
                .collect()
        };
        // Bodies not yet kept, each read under its own hold of the chain,
        // so the node isn't held for hundreds of disk reads at once.
        for child in unknown {
            let read = explorer::carried_votes(&lock(&node.chain), &child);
            // Kept only when the body was read: one this node doesn't have
            // (or couldn't read) is asked again next time, never kept as
            // "no votes".
            if let Ok(Some(votes)) = read {
                let mut cache = lock(&self.vote_counts);
                if cache.len() >= VOTE_CACHE_MAX {
                    cache.clear();
                }
                cache.insert(child, votes);
            }
        }
        // Out of the committee's seats, not of the votes carried: a block
        // carrying 3 approvals had 5 stakers drawn to vote on it, and "3 of
        // 3" would overstate it. Backups filling a missed seat count among
        // the approvals, as consensus counts them toward the 3 needed.
        let seats = u32::try_from(keystead_consensus::vote::COMMITTEE_SIZE).unwrap_or(u32::MAX);
        let cache = lock(&self.vote_counts);
        for (height, child) in children {
            if let Some(Some(votes)) = cache.get(&child) {
                found.insert(
                    height,
                    explorer::Votes {
                        approve: votes.approve,
                        of: seats,
                    },
                );
            }
        }
        found
    }

    /// Writes every coin's payments to `path` as CSV ("Full history (CSV)",
    /// `history_csv.rs`), built here and never uploaded. Says how many rows,
    /// how far back the file is complete if a coin passed the row bound,
    /// and which coins aren't in it and why: never cut silently.
    pub fn export_history_csv(&self, path: &std::path::Path) -> Result<HistoryExport, UserError> {
        self.export_history_bounded(path, history_csv::MAX_ROWS_PER_COIN)
    }

    fn export_history_bounded(
        &self,
        path: &std::path::Path,
        per_coin: u32,
    ) -> Result<HistoryExport, UserError> {
        let bound = per_coin as usize;
        let mut rows = Vec::new();
        let mut cut_at: Vec<u64> = Vec::new();
        let mut left_out = Vec::new();
        let mut unreadable = 0;

        let mut kstd = self.history_upto(per_coin.saturating_add(1))?;
        if kstd.len() > bound {
            kstd.truncate(bound);
            cut_at.extend(kstd.last().map(|i| i.time));
        }
        rows.extend(kstd.iter().filter_map(history_csv::kstd_row));

        for (coin, name, found) in [
            (
                "BTC",
                "Bitcoin",
                self.btc_history(per_coin.saturating_add(1)),
            ),
            (
                "LTC",
                "Litecoin",
                self.ltc_history(per_coin.saturating_add(1)),
            ),
        ] {
            match found {
                Ok(mut items) => {
                    if items.len() > bound {
                        items.truncate(bound);
                        cut_at.extend(items.last().and_then(|i| i.time));
                    }
                    for item in &items {
                        match history_csv::coin_row(coin, item) {
                            Some(row) => rows.push(row),
                            None => unreadable += 1,
                        }
                    }
                }
                Err(why) => left_out.push(format!("{name}: {why}")),
            }
        }
        if self.sol_settings().enabled {
            // The kept SOL history, as History shows it: what two companies'
            // servers agreed on, and a line for anything that isn't in it.
            let sol = self.sol_history(u32::MAX);
            for item in &sol.items {
                match history_csv::sol_row(item) {
                    Some(row) => rows.push(row),
                    None => unreadable += 1,
                }
            }
            if sol.sync != "ok" {
                left_out.push(format!("Solana: {}", sol.sync_words));
            } else if sol.incomplete {
                left_out.push(
                    "Solana: older payments are still being checked; save again later for them."
                        .into(),
                );
            }
            left_out.extend(sol.notes.iter().map(|w| format!("Solana: {w}")));
        }
        if unreadable > 0 {
            left_out.push(plural(
                unreadable,
                "payment couldn't be read",
                "payments couldn't be read",
            ));
        }

        let count = rows.len();
        std::fs::write(path, history_csv::build(rows))
            .map_err(|_| "The file couldn't be saved there. Try another folder.".to_string())?;
        Ok(HistoryExport {
            file: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            rows: count,
            complete_from: cut_at
                .into_iter()
                .max()
                .map(|t| history_csv::utc(t)[..10].to_string()),
            left_out,
        })
    }

    fn history_upto(&self, limit: u32) -> Result<Vec<HistoryItem>, UserError> {
        Ok(self
            .history_rows(limit)?
            .into_iter()
            .map(|(item, _)| item)
            .collect())
    }

    /// History items with each one's block height (`None` while unconfirmed).
    fn history_rows(&self, limit: u32) -> Result<Vec<(HistoryItem, Option<u64>)>, UserError> {
        let uncertain = self.uncertain_heights()?;
        // Read before the wallet's lock is taken (never the node's chain
        // under the session lock).
        let final_height = self.final_height();
        self.with_wallet(|active| {
            let synced = active.wallet.synced_height().map_err(say)?;
            let entries = active.wallet.history(limit).map_err(say)?;
            let maturity = active.wallet.reward_maturity();
            let unlocking = unlocking_waits(&active.wallet, synced)?;
            entries
                .iter()
                .map(|e| {
                    let confirmations = e.height.map_or(0, |h| synced.saturating_sub(h) + 1);
                    // A payment out may have paid only ourselves: its net
                    // amount is then just the fee once confirmed. The
                    // Details view's reading says what really moved, so the
                    // list never shows such a payment as 0.
                    let (amount, to_self) = if e.is_outgoing() && e.staking.is_none() {
                        match active.wallet.history_detail(&e.txid).map_err(say)? {
                            Some(d) => (d.amount, d.to_self),
                            None => (Some(e.amount()), false),
                        }
                    } else {
                        (
                            Some(match e.staking {
                                Some(StakingMove::Staked(a) | StakingMove::Unstaked(a)) => a,
                                None => e.amount(),
                            }),
                            false,
                        )
                    };
                    Ok((
                        HistoryItem {
                            txid: e.txid.to_string(),
                            outgoing: e.is_outgoing(),
                            amount: amount.map(Amount::to_kstd_string),
                            to_self,
                            fee: e
                                .fee
                                .filter(|_| e.is_outgoing())
                                .map(Amount::to_kstd_string),
                            time: e.time,
                            confirmations,
                            mined: e.mined,
                            staking_reward: e.staking_reward,
                            votes: None,
                            inheritance: e.inheritance,
                            blocks_until_spendable: if e.mined {
                                maturity.saturating_sub(confirmations)
                            } else {
                                unlocking.get(&e.txid).copied().unwrap_or(0)
                            },
                            staking: e.staking.map(|m| {
                                match m {
                                    StakingMove::Staked(_) => "staked",
                                    StakingMove::Unstaked(_) => "unstaked",
                                }
                                .to_string()
                            }),
                            possibly_cancelled: e.height.is_some_and(|h| uncertain.contains(&h)),
                            is_final: is_final(e.height, synced, final_height, &uncertain),
                        },
                        e.height,
                    ))
                })
                .collect()
        })
    }

    /// One transaction's Details view (ADR 0029). `None` when the wallet
    /// has no such transaction, for example a payment that was on its way
    /// and has been dropped. Reads only the wallet's own records.
    pub fn transaction_details(&self, txid: &str) -> Result<Option<TxDetails>, UserError> {
        let id: Hash256 = txid
            .parse()
            .map_err(|_| "That is not a transaction ID.".to_string())?;
        let uncertain = self.uncertain_heights()?;
        // Read before the wallet's lock is taken: never the node's chain
        // under the session lock.
        let final_height = self.final_height();
        self.with_wallet(|active| {
            let Some(detail) = active.wallet.history_detail(&id).map_err(say)? else {
                return Ok(None);
            };
            let synced = active.wallet.synced_height().map_err(say)?;
            let e = &detail.entry;
            let confirmations = e.height.map_or(0, |h| synced.saturating_sub(h) + 1);
            let kind = match e.staking {
                Some(StakingMove::Staked(_)) => "staked",
                Some(StakingMove::Unstaked(_)) => "unstaked",
                None if e.is_outgoing() && detail.to_self => "sent_to_self",
                None if e.is_outgoing() => "sent",
                None if e.staking_reward => "staking_reward",
                None if e.mined => "mined",
                None => "received",
            };
            let fee = e.fee.filter(|_| e.is_outgoing());
            let hrp = self.params.hrp;
            let encode = |lock: &LockHash| address::encode(hrp, &lock.0).map_err(say);
            Ok(Some(TxDetails {
                txid: e.txid.to_string(),
                kind: kind.into(),
                amount: detail.amount.map(Amount::to_kstd_string),
                fee: fee.map(Amount::to_kstd_string),
                // What left the wallet: only for paying someone else (a
                // payment to ourselves loses just the fee).
                total: fee
                    .filter(|_| kind == "sent")
                    .zip(detail.amount)
                    .and_then(|(fee, amount)| amount.checked_add(fee))
                    .map(Amount::to_kstd_string),
                time: e.time,
                confirmations,
                block: e.height,
                blocks_until_spendable: if e.mined {
                    active
                        .wallet
                        .reward_maturity()
                        .saturating_sub(confirmations)
                } else {
                    unlocking_waits(&active.wallet, synced)?
                        .get(&e.txid)
                        .copied()
                        .unwrap_or(0)
                },
                possibly_cancelled: e.height.is_some_and(|h| uncertain.contains(&h)),
                is_final: is_final(e.height, synced, final_height, &uncertain),
                blocks_until_final: e
                    .height
                    .filter(|_| !is_final(e.height, synced, final_height, &uncertain))
                    .and_then(|h| blocks_until_final(h, synced, final_height, self.params)),
                recipient: detail.recipient.as_ref().map(encode).transpose()?,
                paid_to: detail
                    .paid_to
                    .iter()
                    .map(encode)
                    .collect::<Result<_, _>>()?,
            }))
        })
    }

    /// One of this wallet's transactions, decoded, from this computer's own
    /// copy of the chain or its queue of waiting transactions (ADR 0033).
    /// Only the wallet's own transactions: this is not a general lookup.
    /// `None` when it is not one of them, or the node no longer has it.
    pub fn raw_transaction(&self, txid: &str) -> Result<Option<RawTx>, UserError> {
        let id: Hash256 = txid
            .parse()
            .map_err(|_| "That is not a transaction ID.".to_string())?;
        let known = self.with_wallet(|active| {
            Ok(active
                .wallet
                .history_detail(&id)
                .map_err(say)?
                .map(|d| d.entry.height))
        })?;
        let Some(height) = known else {
            return Ok(None);
        };
        // Where the wallet last saw it first. Its record can lag the chain
        // by a moment (just confirmed, or moved by a reorganisation or a
        // rejected block), so then the queue and the newest blocks. A txid
        // match is always the same transaction, wherever it is found.
        let in_block = |height: u64| -> Result<Option<keystead_consensus::Tx>, UserError> {
            self.with_source(|source| {
                let block = match source.block_hash(height).map_err(|e| e.0)? {
                    Some(hash) => source.block(&hash).map_err(|e| e.0)?,
                    None => None,
                };
                Ok(block.and_then(|b| b.txs.into_iter().find(|t| t.txid() == id)))
            })
        };
        let mut tx = match height {
            Some(height) => in_block(height)?,
            None => None,
        };
        if tx.is_none() {
            tx = match &self.backend {
                Backend::Full(node) => lock(&node.mempool).get(&id),
                // The nodes' queue, as far as it concerns this wallet.
                Backend::Light(light) => light
                    .pending_transactions()
                    .map_err(|e| e.0)?
                    .into_iter()
                    .find(|t| t.txid() == id),
            };
        }
        // Light mode does not search back: each block would be a download
        // from someone else's node, for a view that is only a convenience.
        if tx.is_none() && !self.is_light() {
            let (tip, _, _) = self.chain_tip()?;
            for height in (tip.saturating_sub(RAW_LOOKBACK - 1)..=tip).rev() {
                tx = in_block(height)?;
                if tx.is_some() {
                    break;
                }
            }
        }
        let Some(tx) = tx else {
            return Ok(None);
        };
        let hrp = self.params.hrp;
        let encode = |lock: &LockHash| address::encode(hrp, &lock.0).map_err(say);
        self.with_wallet(|active| {
            let wallet = &active.wallet;
            let inputs = tx
                .inputs
                .iter()
                .map(|input| {
                    let amount = wallet.own_coin_amount(&input.prevout).map_err(say)?;
                    Ok(RawInput {
                        spends: format!("{}:{}", input.prevout.txid, input.prevout.vout),
                        yours: amount.is_some(),
                        amount: amount.map(Amount::to_kstd_string),
                    })
                })
                .collect::<Result<Vec<_>, UserError>>()?;
            let outputs = tx
                .outputs
                .iter()
                .enumerate()
                .map(|(index, output)| {
                    let (kind, reward_lock) = match &output.kind {
                        keystead_consensus::OutputKind::Pay => ("pay", None),
                        keystead_consensus::OutputKind::Stake { reward_lock, .. } => {
                            ("stake", Some(reward_lock))
                        }
                        keystead_consensus::OutputKind::Unbonding => ("unbonding", None),
                        keystead_consensus::OutputKind::Data(_) => ("data", None),
                        keystead_consensus::OutputKind::Extension(_) => ("extension", None),
                    };
                    Ok(RawOutput {
                        // At most MAX_TX_OUTPUTS, far inside u32.
                        index: u32::try_from(index).unwrap_or(u32::MAX),
                        amount: output.amount.to_kstd_string(),
                        address: encode(&output.lock)?,
                        kind: kind.into(),
                        yours: wallet.is_own_lock(&output.lock).map_err(say)?,
                        reward_address: reward_lock.map(encode).transpose()?,
                        reward_yours: match reward_lock {
                            Some(lock) => wallet.is_own_lock(lock).map_err(say)?,
                            None => false,
                        },
                    })
                })
                .collect::<Result<Vec<_>, UserError>>()?;
            let bytes = tx.to_bytes();
            Ok(Some(RawTx {
                txid: id.to_string(),
                size: bytes.len(),
                version: tx.version,
                lock_time: tx.lock_time,
                coinbase: tx.is_coinbase(),
                inputs,
                outputs,
                hex: hex::encode(bytes),
            }))
        })
    }

    /// Writes one of this wallet's transactions, hex-encoded, to `path`
    /// (chosen by the user in a save dialog). Only transactions already in
    /// a block or the network's queue: a signed payment that was never sent
    /// is never exported (ADR 0030, 0033).
    pub fn save_raw_transaction(
        &self,
        txid: &str,
        path: &std::path::Path,
    ) -> Result<(), UserError> {
        let raw = self
            .raw_transaction(txid)?
            .ok_or("This transaction is not on this computer any more.")?;
        std::fs::write(path, format!("{}\n", raw.hex))
            .map_err(|_| "The file could not be saved there. Try another folder.".to_string())
    }

    /// Everything the staking screen shows.
    pub fn staking_info(&self) -> Result<StakingInfo, UserError> {
        self.with_wallet(|active| {
            let wallet = &active.wallet;
            let balance = wallet.balance().map_err(say)?;
            // What matters to the user is the next block.
            let next = wallet.synced_height().map_err(say)? + 1;
            let stakes = wallet
                .stakes()
                .map_err(say)?
                .iter()
                .map(|s| StakeItem {
                    name: wallet
                        .stake_name(&s.outpoint.txid.to_string())
                        .ok()
                        .flatten(),
                    id: stake_id(s),
                    amount: s.amount.to_kstd_string(),
                    blocks_until_counting: s.eligible_from.saturating_sub(next),
                    locked_at: s.height,
                    counts_from: s.eligible_from,
                })
                .collect();
            let unlocking_coins = wallet
                .unlocking()
                .map_err(say)?
                .iter()
                .map(|u| UnlockingItem {
                    amount: u.amount.to_kstd_string(),
                    blocks_until_spendable: u.spendable_from.saturating_sub(next),
                })
                .collect();
            Ok(StakingInfo {
                staked: balance.staked.to_kstd_string(),
                unlocking: balance.unlocking.to_kstd_string(),
                spendable: balance.spendable.to_kstd_string(),
                min_stake: wallet.min_stake().to_kstd_string(),
                stake_age_blocks: wallet.stake_age(),
                unlock_delay_blocks: wallet.unlock_delay(),
                stakes,
                unlocking_coins,
                burned: balance.burned.to_kstd_string(),
                rewards_live: true,
                apr_percent: String::new(),
                figures: Figures::Unavailable,
                can_stake: !self.is_light(),
                rewards_earned: wallet
                    .staking_rewards_earned()
                    .map_err(say)?
                    .to_kstd_string(),
                voting_active: None,
                min_voting_stakes: 0,
                voting_starts_at: 0,
                blocks_until_voting: 0,
                votes_cast: 0,
                network_voting_stake: String::new(),
                finality_signing: "off".into(),
                finality_blocks_until_on: 0,
                finality_confirming_groups: None,
                finality_confirming_seeds: None,
                finality_seeds_connected: None,
                finality_long_watch: false,
            })
        })
        .and_then(|mut info| {
            // Filled in outside the wallet lock: these read the node or ask
            // other nodes. One set of figures, so the rate and the network
            // stake agree.
            if let Some((stats, verified)) = self.chain_figures()? {
                info.apr_percent = percent(stats.staking_apr_basis_points);
                info.network_voting_stake =
                    Amount::from_units(stats.voting_stake_units).to_kstd_string();
                info.voting_active = Some(stats.voting_active);
                info.figures = if verified {
                    Figures::Verified
                } else {
                    Figures::Nodes
                };
            }
            info.min_voting_stakes = self.params.min_voting_stakes;
            if let Ok(node) = self.node() {
                let height = lock(&node.chain).height();
                let l = self.params.ffg.checkpoint_interval;
                let signing = self.with_wallet(|active| {
                    active.wallet.finality_signing(height / l).map_err(say)
                })?;
                (info.finality_signing, info.finality_blocks_until_on) = match signing {
                    FinalitySigning::On => ("on".into(), 0),
                    FinalitySigning::Watching(until) => (
                        "watching".into(),
                        until.saturating_mul(l).saturating_sub(height),
                    ),
                    FinalitySigning::Stopped => ("stopped".into(), 0),
                    FinalitySigning::Off => ("off".into(), 0),
                };
                if info.finality_signing != "off" && info.finality_signing != "stopped" {
                    match self.first_watch(node)? {
                        Step::Wait(Waiting::Confirmations { groups, seeds }) => {
                            info.finality_signing = "confirming".into();
                            info.finality_confirming_groups = Some(groups);
                            if node.has_seed_keys() {
                                info.finality_confirming_seeds = Some(seeds);
                                info.finality_seeds_connected = Some(node.connected_seeds());
                            }
                        }
                        Step::Wait(Waiting::Conflict) | Step::StopLong => {
                            info.finality_signing = "conflict".into();
                        }
                        _ => {}
                    }
                }
                if info.finality_signing == "watching" {
                    info.finality_long_watch = self.with_wallet(|active| {
                        Ok(active.finality_watch
                            && active.wallet.finality_watch_is_long().map_err(say)?)
                    })?;
                }
            }
            info.voting_starts_at = keystead_consensus::stake::first_voting_height(self.params);
            // Only from an up-to-date chain: while the wallet catches up,
            // the local tip says nothing about the real distance (the
            // network may be past the start already).
            let wallet_height =
                self.with_wallet(|active| active.wallet.synced_height().map_err(say))?;
            let (state, _) = self.connection(wallet_height)?;
            let (tip, _, _) = self.chain_tip()?;
            if state == Connection::Ok {
                info.blocks_until_voting = info.voting_starts_at.saturating_sub(tip);
            }
            info.votes_cast = self.votes_cast.load(Ordering::Relaxed);
            Ok(info)
        })
    }

    /// Builds a stake of `amount_text` KSTD and reports its cost. Nothing is
    /// locked until [`AppCore::confirm_staking`].
    pub fn prepare_stake(&self, amount_text: &str) -> Result<StakingPreview, UserError> {
        let amount = Amount::parse_kstd(amount_text)
            .ok_or("Enter the amount as a number, for example 25")?;
        // A stake earns only by voting, and voting needs the built-in node
        // (a light wallet cannot check the blocks it would vote on).
        self.node()?;
        self.ready_to_send()?;
        self.with_wallet(|active| {
            let prepared = active.wallet.prepare_stake(amount).map_err(say)?;
            let preview = StakingPreview {
                action: "stake".into(),
                amount: amount.to_kstd_string(),
                fee: prepared.fee.to_kstd_string(),
                wait_blocks: active.wallet.stake_age(),
            };
            active.prepared_staking = Some(prepared);
            active.heir_unstake = false;
            Ok(preview)
        })
    }

    /// Builds the transaction that starts unlocking one stake.
    pub fn prepare_unstake(&self, id: &str) -> Result<StakingPreview, UserError> {
        self.ready_to_send()?;
        self.with_wallet(|active| {
            let stake = active
                .wallet
                .stakes()
                .map_err(say)?
                .into_iter()
                .find(|s| stake_id(s) == id)
                .ok_or("That stake was not found. It may already be unlocking.")?;
            let prepared = active
                .wallet
                .prepare_unstake(&stake.outpoint)
                .map_err(say)?;
            let StakingMove::Unstaked(back) = prepared.action else {
                return Err("could not build the unstake".into());
            };
            let preview = StakingPreview {
                action: "unstake".into(),
                amount: back.to_kstd_string(),
                fee: prepared.fee.to_kstd_string(),
                wait_blocks: active.wallet.unlock_delay(),
            };
            active.prepared_staking = Some(prepared);
            active.heir_unstake = false;
            Ok(preview)
        })
    }

    /// Carries out the stake or unstake last previewed, once the user
    /// approves it through `approver` (review M4).
    pub fn confirm_staking(&self, approver: &dyn Approver) -> Result<String, UserError> {
        self.send_staking(approver, false)
    }

    /// What the approval dialog says about a prepared staking move: from
    /// the prepared move itself, never from the page.
    fn staking_approval(&self, prepared: &PreparedStaking, heir: bool) -> Approval {
        let fee = prepared.fee.to_kstd_string();
        let spacing = self.params.target_spacing;
        let unlock = about_blocks(self.params.unbonding_delay, spacing);
        let (message, accept) = match prepared.action {
            StakingMove::Unstaked(amount) if heir => (
                format!(
                    "Inheritance plan: unstake the owner's stake of {} KSTD, so it can be \
                     claimed later. It stays in the plan.",
                    amount.to_kstd_string()
                ),
                "Unstake",
            ),
            StakingMove::Staked(amount) => (
                format!(
                    "Stake {} KSTD: it stays in this wallet but is locked until you unstake \
                     it, and unlocking then takes {unlock} or more.",
                    amount.to_kstd_string()
                ),
                "Stake",
            ),
            StakingMove::Unstaked(amount) => (
                format!(
                    "Unstake {} KSTD: it stops earning now and can be spent in {unlock} \
                     at the earliest.",
                    amount.to_kstd_string()
                ),
                "Unstake",
            ),
        };
        Approval {
            title: if accept == "Stake" {
                "Approve staking"
            } else {
                "Approve unstaking"
            }
            .into(),
            message: format!("{message}\n\nNetwork fee: {fee} KSTD."),
            accept: accept.into(),
        }
    }

    /// Sends the staking move last previewed, only if it is (`heir`) or
    /// isn't an heir's unstake, once the user approves it through
    /// `approver`.
    fn send_staking(&self, approver: &dyn Approver, heir: bool) -> Result<String, UserError> {
        self.ready_to_send()?;
        let (approval, approved_txid) = self.with_wallet(|active| {
            if active.prepared_staking.is_some() && active.heir_unstake != heir {
                return Err(NOT_SHOWN.into());
            }
            let prepared = active
                .prepared_staking
                .as_ref()
                .ok_or("There is nothing waiting to be confirmed.")?;
            Ok((self.staking_approval(prepared, heir), prepared.tx().txid()))
        })?;
        // Asked without holding the wallet: the user may take a while.
        if !self.ask(approver, &approval)? {
            return Err(NOT_APPROVED_SEND.into());
        }
        self.ready_to_send()?;
        self.with_wallet(|active| {
            // Exactly the move approved: the page may have prepared another
            // while the dialog was open.
            let same = active
                .prepared_staking
                .as_ref()
                .is_some_and(|p| p.tx().txid() == approved_txid);
            if !same || active.heir_unstake != heir {
                return Err(NOT_SHOWN.into());
            }
            let prepared = active
                .prepared_staking
                .take()
                .ok_or("There is nothing waiting to be confirmed.")?;
            active.heir_unstake = false;
            let what = match prepared.action {
                _ if heir => "Inheritance unstake",
                StakingMove::Staked(_) => "Stake",
                StakingMove::Unstaked(_) => "Unstake",
            };
            let sent = self.with_source(|source| active.wallet.send_staking(&prepared, source));
            self.activity.push(match &sent {
                Ok(_) => format!("{what} sent to the network"),
                Err(_) => format!("{what} was refused by the network"),
            });
            let txid = sent.map_err(say)?;
            // A helper's self-stake: its settings are kept now, not when
            // it was only shown (helper review M4).
            if let Some((staged, file)) = active.pending_helper_file.take() {
                if staged == prepared.tx().txid() {
                    self.save_helper_file(&file)?;
                }
            }
            Ok(txid.to_string())
        })
    }

    pub fn cancel_staking(&self) {
        if let Some(active) = lock(&self.session).as_mut() {
            active.prepared_staking = None;
            active.pending_helper_file = None;
            active.heir_unstake = false;
        }
    }

    /// Regtest only: creates blocks paying this wallet, so the app can be
    /// tried without a miner. Real mining arrives with the miner tab.
    pub fn dev_mine(&self, count: u32) -> Result<u64, UserError> {
        if self.network != Network::Regtest {
            return Err("Test blocks can only be created on the regtest network.".into());
        }
        let address = self.with_wallet(|active| active.wallet.receive_address().map_err(say))?;
        let node = self.node()?;
        let finder = LockHash(address::decode(self.params.hrp, &address).map_err(say)?);
        for _ in 0..count.min(MAX_DEV_BLOCKS) {
            // With voting active, a block needs this wallet's votes on the
            // one before it.
            self.cast_votes()?;
            let mut block = keystead_node::work::template(node, finder).map_err(say)?;
            mine(&mut block.header, self.params).map_err(say)?;
            node.submit_block(&block, None).map_err(say)?;
        }
        self.sync()?;
        Ok(lock(&node.chain).height())
    }
}

/// Opens the node's chain database under `data_dir`.
///
/// Regtest chains are disposable and are reset whenever the block or
/// transaction format changes during development. If the saved one is from
/// an older format it is set aside (renamed, not deleted) and a new one is
/// started; its new location is returned. This is never done on a real
/// network: there a mismatch is a problem the user must see. The wallet
/// file is untouched either way, and the wallet rescans by itself.
pub fn open_chain(
    data_dir: &std::path::Path,
    network: Network,
) -> Result<(Chain, Option<PathBuf>), ChainError> {
    let chain_dir = data_dir.join("chain");
    let open = || {
        let store = RocksStore::open(&chain_dir)?;
        Chain::open(Box::new(store), network.params())
    };
    // The testnet restarts from genesis with ADR 0109: a store from the
    // release before it is the old testnet's, so set aside without asking
    // testers. Any other mismatch is still an error the user sees.
    let testnet_reset = || -> Result<bool, ChainError> {
        let store = RocksStore::open(&chain_dir)?;
        Ok(keystead_node::chain::stored_format(&store)? == Some(TESTNET_RESET_FROM))
    };
    // A store from before ADR 0114 (format 25) is rebuilt from its own
    // blocks on a real network, keeping the chain: no reset. (Regtest's
    // blocks from height 1 are of the old format, so it starts again, as
    // for any change.)
    let rebuildable =
        || -> Result<bool, ChainError> {
            let store = RocksStore::open(&chain_dir)?;
            Ok(keystead_node::chain::stored_format(&store)?
                == Some(keystead_node::chain::REBUILD_FROM))
        };
    match open() {
        Err(ChainError::OutdatedData) if network != Network::Regtest && rebuildable()? => {
            keystead_node::chain::open_rebuilding(
                &chain_dir,
                network.params(),
                &mut |done, total| {
                    eprintln!("rebuilding the chain from its own blocks: {done} of {total}");
                },
            )
        }
        Err(ChainError::OutdatedData) if network == Network::Testnet && testnet_reset()? => {
            let stale = data_dir.join(format!("chain.before-reset-{}", unix_now()));
            std::fs::rename(&chain_dir, &stale).map_err(|e| {
                ChainError::Corrupt(format!("could not set the old chain aside: {e}"))
            })?;
            Ok((open()?, Some(stale)))
        }
        Err(ChainError::WrongChain | ChainError::OutdatedData) if network == Network::Regtest => {
            let stale = data_dir.join(format!("chain.stale-{}", unix_now()));
            std::fs::rename(&chain_dir, &stale).map_err(|e| {
                ChainError::Corrupt(format!("could not set the old chain aside: {e}"))
            })?;
            Ok((open()?, Some(stale)))
        }
        other => other.map(|chain| (chain, None)),
    }
}

/// The custodial market is open for trading (`Status::market_open`). No
/// network has it yet: the market server isn't live anywhere (ADR 0103), and
/// the test market is read-only (ADR 0123). The release that brings the
/// market sets it.
const MARKET_OPEN: bool = false;

/// Self-custody swaps are open on mainnet (checklist 1.6). Hash locks are
/// on from genesis there (`hashlock_height` 0), so the height no longer
/// says when swaps open: this does. Off until the release that opens them,
/// about two weeks after genesis (Block 8).
const MAINNET_SWAPS_OPEN: bool = false;

/// Whether self-custody swaps are live on `network`: hash locks are on
/// there, and on mainnet the release has opened them.
pub(crate) fn swaps_open(network: Network) -> bool {
    network.params().hashlock_height != u64::MAX
        && (network != Network::Mainnet || MAINNET_SWAPS_OPEN)
}

/// Why a swap can't start or be posted where [`swaps_open`] is false.
pub(crate) const SWAPS_CLOSED: &str =
    "Self-custody swaps aren't switched on for this network yet. Your coins stay in your own wallet.";

#[cfg(test)]
mod swaps_open_tests {
    use super::*;

    /// Checklist 1.6: hash locks on from genesis don't open swaps on
    /// mainnet by themselves; the test networks keep them open.
    #[test]
    fn mainnet_swaps_stay_closed_until_the_release_opens_them() {
        assert_eq!(Network::Mainnet.params().hashlock_height, 0);
        // Fails when MAINNET_SWAPS_OPEN is turned on: update this test in
        // the release that opens them, with the owner's decision.
        assert!(!swaps_open(Network::Mainnet));
        assert!(swaps_open(Network::Testnet));
        assert!(swaps_open(Network::Regtest));
    }
}

/// The chain format of the testnet before its ADR 0109 restart, set aside
/// by itself on testnet (`docs/plans/testnet-reset-burns-wait.md`).
const TESTNET_RESET_FROM: u32 = 24;

/// The miner's pause reason in the event log's words.
fn pause_text(reason: &PauseReason) -> String {
    match reason {
        PauseReason::OnBattery => "running on battery",
        PauseReason::TooHot => "too hot",
        PauseReason::ByUser => "paused by you",
    }
    .to_string()
}

/// How much a graphics card does per run (Advanced mode): hashes per
/// kernel launch. The same total speed, near enough; a smaller run hands
/// the card back to the screen sooner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuIntensity {
    Low,
    Medium,
    High,
}

impl GpuIntensity {
    fn batch(self) -> u64 {
        match self {
            GpuIntensity::Low => 1 << 20,
            GpuIntensity::Medium => 1 << 22,
            GpuIntensity::High => 1 << 24,
        }
    }

    fn name(self) -> &'static str {
        match self {
            GpuIntensity::Low => "low",
            GpuIntensity::Medium => "medium",
            GpuIntensity::High => "high",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [GpuIntensity::Low, GpuIntensity::Medium, GpuIntensity::High]
            .into_iter()
            .find(|i| i.name() == name)
    }

    fn code(self) -> u8 {
        self as u8
    }

    fn from_code(code: u8) -> Self {
        match code {
            0 => GpuIntensity::Low,
            2 => GpuIntensity::High,
            _ => GpuIntensity::Medium,
        }
    }
}

/// Whether a transaction in the block at `height` is final (`finality.md`
/// §10): a final checkpoint lies above its block, the wallet has scanned
/// past that checkpoint (so its record of the block is the final chain's,
/// a reorganisation being rescanned first), and light mode's doubt doesn't
/// rule it out.
fn is_final(
    height: Option<u64>,
    synced: u64,
    final_height: u64,
    uncertain: &BTreeSet<u64>,
) -> bool {
    synced >= final_height && height.is_some_and(|h| h < final_height && !uncertain.contains(&h))
}

/// About how many blocks until a transaction confirmed at `height` is
/// final: the first checkpoint above it (at `height + 1` or later) becomes
/// final once the next one is justified, usually about two epochs after it
/// (`finality.md` §5). `None` until finality has finalised anything (it
/// may not be running yet, so no promise is made).
fn blocks_until_final(height: u64, synced: u64, final_height: u64, params: &Params) -> Option<u64> {
    if final_height == 0 {
        return None;
    }
    let l = params.ffg.checkpoint_interval;
    let expected = (height / l + 1) * l + 2 * l;
    // Past when it should have been final (finality stalled, or catching
    // up): no estimate rather than "about a minute" for ever.
    (synced < expected).then(|| expected - synced)
}

/// Blocks until each unstaking transaction's coins can be spent, for those
/// still unlocking: History and Details then say "Not spendable yet", never
/// "Confirmed" alone (ux-guide.md §1).
fn unlocking_waits(wallet: &Wallet, synced: u64) -> Result<BTreeMap<Hash256, u64>, UserError> {
    let next = synced + 1;
    let mut waits = BTreeMap::new();
    for coin in wallet.unlocking().map_err(say)? {
        let wait = coin.spendable_from.saturating_sub(next).max(1);
        let slot = waits.entry(coin.txid).or_insert(0);
        *slot = wait.max(*slot);
    }
    Ok(waits)
}

fn stake_id(stake: &WalletStake) -> String {
    format!("{}:{}", stake.outpoint.txid, stake.outpoint.vout)
}

/// A coin chosen by hand, as "txid:vout" from [`AppCore::coins`]. Only the
/// form is checked here; wallet-core decides whether it may be spent.
fn parse_coin_id(id: &str) -> Result<OutPoint, UserError> {
    let unknown = || "One of the chosen coins was not recognised.".to_string();
    let (txid, vout) = id.split_once(':').ok_or_else(unknown)?;
    Ok(OutPoint {
        txid: txid.parse().map_err(|_| unknown())?,
        vout: vout.parse().map_err(|_| unknown())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_miner::FixedEnvironment;
    use keystead_node::store::MemoryStore;
    use keystead_wallet_core::rollback::Protection;

    const PASSWORD: &str = "correct horse battery";

    /// The user approves every payment and signature (pentest F-17).
    struct Yes;
    impl Approver for Yes {
        fn approve(&self, _: &Approval) -> Result<bool, UserError> {
            Ok(true)
        }
    }

    /// The user cancels, after reading what they were asked.
    #[derive(Default)]
    struct No(std::cell::RefCell<Vec<Approval>>);
    impl Approver for No {
        fn approve(&self, approval: &Approval) -> Result<bool, UserError> {
            self.0.borrow_mut().push(approval.clone());
            Ok(false)
        }
    }

    /// Deliberately weak key stretching so tests are quick.
    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    fn core_with(dir: &std::path::Path, environment: FixedEnvironment) -> AppCore {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        AppCore::with_environment(
            Node::new(chain).unwrap(),
            dir.to_path_buf(),
            FAST,
            Arc::new(environment),
        )
    }

    fn core_in(dir: &std::path::Path) -> AppCore {
        core_with(dir, FixedEnvironment::default())
    }

    /// Test coins have no value: with a price known for every coin, no
    /// coin's status on a test network carries one, so no screen can show
    /// a dollar figure beside test coins (owner, 2026-12-20). The price is
    /// still kept for spending safety.
    #[test]
    fn test_network_statuses_carry_no_dollar_price() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let now = unix_now();
        let price = crate::price::MicroUsd::from(43_567_000_000u64);
        core.observe_btc_price(price, now);
        core.observe_ltc_price(price, now);
        core.observe_eth_price(price, now);
        core.observe_sol_price(price, now);
        core.observe_xmr_price(price, now);
        let shown = [
            (
                "BTC",
                core.btc_status().price_usd,
                core.btc_status().price_fresh,
            ),
            (
                "LTC",
                core.ltc_status().price_usd,
                core.ltc_status().price_fresh,
            ),
            (
                "ETH",
                core.eth_status().price_usd,
                core.eth_status().price_fresh,
            ),
            (
                "SOL",
                core.sol_status().price_usd,
                core.sol_status().price_fresh,
            ),
            (
                "XMR",
                core.xmr_status().price_usd,
                core.xmr_status().price_fresh,
            ),
        ];
        for (coin, usd, fresh) in shown {
            assert_eq!((usd, fresh), (None, false), "{coin}");
        }
        assert!(
            lock(&core.btc_price).is_some(),
            "still kept for spending safety"
        );
    }

    /// The network page's count (docs/design/network-stats.md): turning it
    /// off shares less and asks nothing; turning it back on is asked in a
    /// line of its own (not as a connection change), and both apply to the
    /// running node at once.
    #[test]
    fn counting_in_network_stats_turns_off_freely_and_on_with_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert!(core.connection_settings().count_in_stats, "on by default");
        let off = ConnectionSettings {
            count_in_stats: false,
            ..ConnectionSettings::default()
        };
        let never = No::default();
        assert!(
            !core
                .set_connection_settings(&never, off)
                .unwrap()
                .count_in_stats
        );
        assert!(never.0.borrow().is_empty(), "turning it off asks nothing");
        assert!(!core.node().unwrap().stats_enabled());
        assert!(core
            .set_connection_settings(&never, ConnectionSettings::default())
            .is_err());
        {
            let asked = never.0.borrow();
            assert_eq!(asked.len(), 1);
            assert!(
                asked[0].message.contains("network stats"),
                "{}",
                asked[0].message
            );
            assert!(
                !asked[0].message.contains("From the next start"),
                "{}",
                asked[0].message
            );
        }
        assert!(!core.node().unwrap().stats_enabled(), "refused: still off");
        assert!(
            core.set_connection_settings(&Yes, ConnectionSettings::default())
                .unwrap()
                .count_in_stats
        );
        assert!(core.node().unwrap().stats_enabled());
    }

    /// A core whose rollback pins (ADR 0086 #17) the test can see.
    fn pinned_core(
        dir: &std::path::Path,
        protection: keystead_wallet_core::rollback::Protection,
    ) -> (AppCore, Arc<keystead_wallet_core::rollback::MemoryPins>) {
        let core = core_in(dir);
        let pins = Arc::new(keystead_wallet_core::rollback::MemoryPins::new(protection));
        assert!(core.set_pin_store(pins.clone()));
        (core, pins)
    }

    fn wait_until(what: &str, condition: impl Fn() -> bool) {
        wait_until_within(what, 20, condition);
    }

    /// [`wait_until`] with its own limit, in seconds.
    fn wait_until_within(what: &str, secs: u64, condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    /// Pool mining end to end (roadmap phase 6): Start with a pool's address
    /// mines for that pool, a real `kstd-pool` server in process, which
    /// takes the shares; the lane shows them, and Stop closes the
    /// connection. No node work is involved and no key is shared: the pool
    /// is told only this wallet's address.
    #[test]
    fn mining_for_a_pool_sends_it_shares_and_shows_them() {
        use keystead_common::{Amount, Hash256};
        use keystead_consensus::{Block, TxOut};
        use keystead_pool::chain::PoolChain;
        use keystead_pool::server::{Config, Pool};

        const POOL: LockHash = LockHash([7; 32]);
        struct Chain;
        impl PoolChain for Chain {
            fn tip(&self) -> Result<(Hash256, u64), String> {
                Ok((Hash256([1; 32]), 1))
            }
            fn template(&self, _: &str, algo: u8) -> Result<(Block, u64), String> {
                let mut block = Network::Regtest.params().genesis_block();
                block.header.prev_hash = Hash256([1; 32]);
                block.header.algo = algo;
                // RandomX's seed rides in `extra`, as a node's template has it.
                block.header.extra = Hash256([3; 32]);
                // Far harder than any share: no block, shares only.
                block.header.bits = 0x0300_0001;
                block.txs[0].outputs = vec![TxOut::pay(Amount::from_units(500_000_000), POOL)];
                Ok((block, 2))
            }
            fn submit(&self, _: &Block) -> Result<(), String> {
                Ok(())
            }
            fn hash_at(&self, _: u64) -> Result<Option<Hash256>, String> {
                Ok(None)
            }
            fn voided(&self, _: &Hash256) -> Result<bool, String> {
                Ok(false)
            }
        }

        let params = Network::Regtest.params();
        let pool = Pool::new(
            Config {
                network: Network::Regtest,
                pool_address: address::encode(params.hrp, &POOL.0).unwrap(),
                // A few RandomX shares a second on one light-mode thread.
                lanes: [(keystead_consensus::multi::RANDOMX, 16u64)]
                    .into_iter()
                    .collect(),
                asic_lanes: Default::default(),
                window_factor: 2,
                max_connections: 4,
                ledger_path: None,
                name: None,
                // The official pool.
                independent: None,
            },
            Arc::new(Chain),
        )
        .unwrap();
        assert_eq!(pool.refresh_jobs().len(), 1);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("stratum+tcp://{}", listener.local_addr().unwrap());
        let serving = Arc::clone(&pool);
        std::thread::spawn(move || serving.serve(listener));

        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        // A pool address that can't be one is refused before anything
        // connects, and nothing starts.
        assert!(core
            .miner_start_pool(Some(1), false, "http://example.com", "")
            .is_err());
        assert!(core
            .miner_start_pool(Some(1), false, "", "")
            .unwrap_err()
            .contains("no address"));
        assert!(!core.miner_status().running);

        let info = core.miner_start_pool(Some(1), false, &at, "").unwrap();
        assert!(info.running);
        assert_eq!(info.shares.map(|s| s.accepted), Some(0));
        wait_until("the pool to accept a share", || {
            core.miner_status().shares.is_some_and(|s| s.accepted >= 1)
        });
        assert!(pool.stats.shares.load(Ordering::Relaxed) >= 1);
        // The shares are this wallet's, by its address only.
        let mine = keystead_pool::server::Terms {
            threshold: 1,
            stratum_port: 0,
            sha256d_port: None,
            scrypt_port: None,
        };
        assert_eq!(pool.stats_json(mine)["miners"], 1);

        core.miner_stop();
        let stopped = core.miner_status();
        assert!(!stopped.running);
        assert_eq!(stopped.shares, None);
    }

    #[test]
    fn mining_is_off_until_started_and_pays_the_wallet() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        // Off by default, and it cannot start without an open wallet.
        assert!(!core.miner_status().running);
        assert!(core.miner_start(None, false).is_err());
        assert!(!core.miner_status().running);

        let words = core.create_wallet(PASSWORD).unwrap();
        // Creating a wallet does not start mining either.
        assert!(!core.miner_status().running);
        // Nor can it start before there is a confirmed address to pay.
        assert!(core.miner_start(None, false).is_err());
        pass_quiz(&core, &words);

        let info = core.miner_start(Some(2), false).unwrap();
        assert!(info.running);
        assert_eq!(info.threads, 2.min(info.max_threads));
        // A young regtest chain has no cap in force: nothing held, and the
        // chain isn't asked about room.
        assert!(!info.capped && info.lane_room.is_none());
        assert_eq!(info.fast_mode_needs_tenths, 28);
        assert!(info
            .suggested_threads
            .is_none_or(|n| (1..=info.max_threads).contains(&n)));
        // Room is read from the chain: on one with blocks of one algorithm
        // only, the cap isn't in force, so both lanes have room.
        assert_eq!(
            core.lane_room(),
            Some(LaneRoom {
                cpu: true,
                gpu: true
            })
        );
        // Starting twice does not start a second miner.
        assert!(core.miner_start(Some(1), false).unwrap().running);

        wait_until("a block to be found", || {
            core.miner_status().blocks_found >= 1
        });
        core.sync().unwrap();
        assert_ne!(core.overview().unwrap().balance, "0");

        core.miner_stop();
        let stopped = core.miner_status();
        assert!(!stopped.running);
        assert_eq!(stopped.tries_per_second, 0);
        // Stopping twice is harmless.
        core.miner_stop();
    }

    /// The GPU lane (ADR 0067, 0073): off unless switched on, mines KawPow
    /// blocks into the wallet's node beside the CPU lane, both named in the
    /// status, and Stop ends both. Passes with a note where there's no GPU.
    #[test]
    fn the_gpu_lane_mines_beside_the_cpu_lane_when_switched_on() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let status = core.miner_status();
        assert!(status.gpu.is_none());
        // An intensity the app doesn't offer is refused before any card.
        assert!(core.miner_start_gpu(0, Some("max")).is_err());
        if status.gpus.is_empty() {
            eprintln!("no OpenCL GPU here: skipped");
            return;
        }
        core.miner_start(Some(1), false).unwrap();
        let info = core.miner_start_gpu(0, Some("low")).unwrap();
        assert_eq!(info.lanes, vec!["CPU mining", "GPU mining"]);
        assert_eq!(info.gpu.as_ref().map(|g| g.intensity.as_str()), Some("low"));
        // The card first builds its KawPow dataset: about 22 s on the
        // project's AMD card when the machine is otherwise idle, longer
        // under load, so 20 s timed out (2026-12-17). Two minutes.
        wait_until_within("a GPU block", 120, || {
            core.miner_status().gpu.is_some_and(|g| g.blocks_found >= 1)
        });
        let node = core.node().unwrap();
        let chain = lock(&node.chain);
        let kawpow = (1..=chain.height())
            .filter(|&h| {
                chain
                    .block(&chain.hash_at(h).unwrap())
                    .unwrap()
                    .unwrap()
                    .header
                    .algo
                    == keystead_consensus::multi::KAWPOW
            })
            .count();
        drop(chain);
        assert!(kawpow >= 1);
        // The GPU lane alone can stop; then Stop ends everything.
        core.miner_stop_gpu();
        assert_eq!(core.miner_status().lanes, vec!["CPU mining"]);
        // The processor alone can stop too, leaving the card mining.
        core.miner_start_gpu(0, None).unwrap();
        core.miner_stop_cpu();
        let gpu_only = core.miner_status();
        assert!(gpu_only.running && !gpu_only.cpu);
        assert_eq!(gpu_only.lanes, vec!["GPU mining"]);
        assert_eq!(
            gpu_only.gpu.map(|g| g.intensity),
            Some("medium".to_string())
        );
        core.miner_start(Some(1), false).unwrap();
        core.miner_stop();
        let stopped = core.miner_status();
        assert!(!stopped.running);
        assert!(stopped.gpu.is_none());
        assert!(stopped.lanes.is_empty());
    }

    #[test]
    fn locking_the_wallet_stops_mining() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        assert!(core.miner_start(None, false).unwrap().running);
        core.lock_wallet();
        assert!(!core.miner_status().running);
    }

    #[test]
    fn mining_reports_why_it_is_holding_back() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_with(
            dir.path(),
            FixedEnvironment {
                on_battery: Some(true),
                cpu_temperature: Some(51.5),
                ..Default::default()
            },
        );
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.miner_start(None, false).unwrap();
        wait_until("the pause to show", || core.miner_status().paused.is_some());
        let info = core.miner_status();
        assert_eq!(info.paused.as_deref(), Some("battery"));
        assert_eq!(info.temperature, Some(51.5));
        assert_eq!(info.blocks_found, 0);
        core.miner_stop();
    }

    /// Answers the backup quiz correctly from the words shown at creation.
    fn pass_quiz(core: &AppCore, words: &[String]) {
        let positions = core.backup_quiz().unwrap();
        assert_eq!(positions.len(), 3);
        let answers = positions.iter().map(|p| words[p - 1].clone()).collect();
        assert!(core.confirm_backup(answers).unwrap());
    }

    #[test]
    fn first_run_create_backup_and_receive() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let status = core.status().unwrap();
        assert!(!status.wallet_exists && !status.unlocked);
        assert_eq!(status.network, "regtest");
        // Nothing works while there is no wallet.
        assert!(core.overview().is_err());

        let words = core.create_wallet(PASSWORD).unwrap();
        assert_eq!(words.len(), 12);
        assert_eq!(core.backup_words().unwrap(), words);
        let status = core.status().unwrap();
        assert!(status.wallet_exists && status.unlocked && !status.backup_confirmed);

        // Receiving is blocked until the phrase is confirmed, and a wrong
        // answer does not confirm it.
        assert!(core.receive().is_err());
        let positions = core.backup_quiz().unwrap();
        let mut wrong: Vec<String> = positions.iter().map(|p| words[p - 1].clone()).collect();
        // Never the real word: a phrase can hold "zoo" there (1 in 2,048).
        wrong[0] = if wrong[0] == "zoo" { "abandon" } else { "zoo" }.into();
        assert!(!core.confirm_backup(wrong).unwrap());
        assert!(!core.status().unwrap().backup_confirmed);

        pass_quiz(&core, &words);
        assert!(core.status().unwrap().backup_confirmed);
        // The phrase is no longer kept in memory.
        assert!(core.backup_words().is_err());

        let info = core.receive().unwrap();
        assert!(info.address.starts_with("rkstd1"));
        assert!(info.qr.len() >= 21 && info.qr.iter().all(|row| row.len() == info.qr.len()));
        assert!(core.check_address(&info.address).valid);
    }

    #[test]
    fn closing_before_confirming_shows_the_phrase_again() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        core.lock_wallet();
        assert!(!core.status().unwrap().unlocked);
        assert!(core.backup_words().is_err());

        assert!(core.unlock("wrong password").is_err());
        core.unlock(PASSWORD).unwrap();
        assert_eq!(core.backup_words().unwrap(), words);
        pass_quiz(&core, &words);

        // After confirming, a later unlock no longer loads the phrase.
        core.lock_wallet();
        core.unlock(PASSWORD).unwrap();
        assert!(core.status().unwrap().backup_confirmed);
        assert!(core.backup_words().is_err());
    }

    #[test]
    fn an_inheritance_plan_is_set_up_confirmed_and_written_to_a_letter() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(101).unwrap();
        let heir_dir = tempfile::tempdir().unwrap();
        let heir = core_in(heir_dir.path());
        let heir_words = heir.create_wallet(PASSWORD).unwrap();
        pass_quiz(&heir, &heir_words);
        let code = heir.heir_code().unwrap();
        assert!(code.starts_with("rkstdheir1"));

        let info = core.inheritance_info().unwrap();
        assert!(info.plan.is_none() && info.claims.is_empty());
        let shortest = info.wait_choices[0].blocks;
        assert!(info.wait_choices.iter().any(|c| c.label == "1 year"));
        // No letter without a plan.
        let letters = tempfile::tempdir().unwrap();
        assert!(core
            .write_inheritance_letter("Sam", letters.path())
            .is_err());

        // Only the shown waits are accepted.
        assert!(core.prepare_plan(&code, shortest + 1).is_err());
        assert!(core.prepare_plan("rkstdheir1nonsense", shortest).is_err());
        let preview = core.prepare_plan(&code, shortest).unwrap();
        assert_eq!(preview.inheritance.as_deref(), Some("start"));
        assert!(!preview.new_recipient);
        // Confirmed only as the move that was shown.
        assert!(core.confirm_send(&Yes).is_err());
        assert!(core.confirm_move(&Yes, "refresh").is_err());
        // Approved outside the page like a payment (pentest F-17).
        let no = No::default();
        assert!(core.confirm_move(&no, "start").is_err());
        assert!(no.0.borrow()[0]
            .message
            .starts_with("Start your inheritance plan: move "));
        core.confirm_move(&Yes, "start").unwrap();
        assert!(core
            .logs()
            .unwrap()
            .iter()
            .any(|l| l.text == "An inheritance plan move was sent to the network"));
        let pending = core.inheritance_info().unwrap().plan.unwrap();
        assert!(!pending.confirmed);
        assert_ne!(core.receive().unwrap().address, pending.address);
        core.dev_mine(1).unwrap();
        let plan = core.inheritance_info().unwrap().plan.unwrap();
        assert!(plan.confirmed && !plan.refresh_due);
        assert_eq!(core.receive().unwrap().address, plan.address);
        assert_eq!(plan.blocks_until_claimable, Some(u64::from(shortest) - 1));

        let path = core
            .write_inheritance_letter("Sam", letters.path())
            .unwrap();
        let page = std::fs::read_to_string(&path).unwrap();
        assert!(page.contains(&plan.claim_code));
        // Checked before the folder is asked for.
        assert!(core.check_letter("Sam").is_ok());
        assert!(core.check_letter("!!!").is_err());
        // A right-to-left override would reorder the letter's text (pentest
        // F-21): refused like a control character.
        assert!(core.check_letter("Sam\u{202E}reh").is_err());
        assert!(core.check_letter("Sa\u{200B}m").is_err());
        // Not the phrase, nor any two of its words in a row. (Single words
        // can't be checked: the word list holds everyday words like
        // "wallet", which the letter uses.)
        let page_words: Vec<&str> = page.split_whitespace().collect();
        for pair in words.windows(2) {
            assert!(
                !page_words
                    .windows(2)
                    .any(|w| w[0] == pair[0] && w[1] == pair[1]),
                "no recovery words"
            );
        }
        // A payment shown later replaces the move: it can't be confirmed
        // as one.
        let end = core.prepare_end_plan().unwrap();
        assert_eq!(end.inheritance.as_deref(), Some("end"));
        core.cancel_send();
        assert!(core.confirm_move(&Yes, "end").is_err());

        // Ending moves the money out; the plan is gone once in a block.
        core.prepare_end_plan().unwrap();
        core.confirm_move(&Yes, "end").unwrap();
        core.dev_mine(1).unwrap();
        let after = core.inheritance_info().unwrap();
        assert!(after.plan.is_none() && !after.has_leftovers);
    }

    #[test]
    fn an_heir_unstakes_an_owners_stake_once_its_wait_is_over() {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let dirs: Vec<_> = (0..2).map(|_| tempfile::tempdir().unwrap()).collect();
        let on_node = |dir: &std::path::Path| {
            AppCore::with_environment(
                node.clone(),
                dir.to_path_buf(),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let (owner, heir) = (on_node(dirs[0].path()), on_node(dirs[1].path()));
        for core in [&owner, &heir] {
            let words = core.create_wallet(PASSWORD).unwrap();
            pass_quiz(core, &words);
        }
        owner.dev_mine(105).unwrap();
        let shortest = owner.inheritance_info().unwrap().wait_choices[0].blocks;
        owner
            .prepare_plan(&heir.heir_code().unwrap(), shortest)
            .unwrap();
        owner.confirm_move(&Yes, "start").unwrap();
        owner.dev_mine(1).unwrap();
        owner.prepare_stake("10").unwrap();
        owner.confirm_staking(&Yes).unwrap();
        owner.dev_mine(1).unwrap();
        let plan = owner.inheritance_info().unwrap().plan.unwrap();
        assert!(plan.has_stakes);

        heir.sync().unwrap();
        heir.add_claim(&plan.claim_code).unwrap();
        let claim = heir.inheritance_info().unwrap().claims[0].clone();
        assert!(claim.has_stakes && claim.stakes_ready == 0);
        assert!(heir.prepare_claim_unstake(0).is_err());

        owner.dev_mine(shortest).unwrap();
        heir.sync().unwrap();
        assert_eq!(heir.inheritance_info().unwrap().claims[0].stakes_ready, 1);
        assert!(heir.prepare_claim_unstake(1).is_err());
        let preview = heir.prepare_claim_unstake(0).unwrap();
        assert_eq!(preview.action, "unstake");
        // Claimable once the heir's new wait is over (longer than the unlock).
        assert_eq!(preview.wait_blocks, u64::from(shortest));
        // Sent only as the move shown: not as an ordinary staking move or
        // another inheritance move.
        assert!(heir.confirm_staking(&Yes).is_err());
        assert!(heir.confirm_move(&Yes, "claim").is_err());
        // Review M4: the heir's unstake is approved by the user too.
        let no = No::default();
        assert!(heir.confirm_move(&no, "unstake").is_err());
        assert!(no.0.borrow()[0]
            .message
            .starts_with("Inheritance plan: unstake"));
        heir.confirm_move(&Yes, "unstake").unwrap();
        assert!(heir.confirm_move(&Yes, "unstake").is_err());
        heir.dev_mine(1).unwrap();
        // The coins stay in the plan, and the heir's wait starts again.
        let claim = heir.inheritance_info().unwrap().claims[0].clone();
        assert!(!claim.has_stakes && claim.stakes_ready == 0);
        let waiting = Amount::parse_kstd(&claim.waiting).unwrap();
        assert!(waiting >= Amount::parse_kstd(&preview.amount).unwrap());
    }

    #[test]
    fn inheritance_is_refused_on_mainnet() {
        let dir = tempfile::tempdir().unwrap();
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Mainnet.params()).unwrap();
        let core = AppCore::with_environment(
            Node::new(chain).unwrap(),
            dir.path().to_path_buf(),
            FAST,
            Arc::new(FixedEnvironment::default()),
        );
        let audited = |e: UserError| e.contains("independently audited");
        assert!(audited(core.inheritance_info().unwrap_err()));
        assert!(audited(core.heir_code().unwrap_err()));
        assert!(audited(core.add_claim("x").unwrap_err()));
        assert!(audited(core.prepare_plan("x", 1).unwrap_err()));
        assert!(audited(core.prepare_plan_refresh().unwrap_err()));
        assert!(audited(core.prepare_end_plan().unwrap_err()));
        assert!(audited(core.prepare_move_leftovers().unwrap_err()));
        assert!(audited(core.prepare_claim(0).unwrap_err()));
        assert!(audited(core.prepare_claim_unstake(0).unwrap_err()));
        assert!(audited(core.confirm_move(&Yes, "start").unwrap_err()));
        assert!(audited(core.confirm_move(&Yes, "unstake").unwrap_err()));
        assert!(audited(core.check_letter("Sam").unwrap_err()));
        assert!(audited(
            core.write_inheritance_letter("Sam", dir.path())
                .unwrap_err()
        ));
    }
    #[test]
    fn send_flow_shows_the_cost_before_anything_moves() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        assert_eq!(core.dev_mine(101).unwrap(), 101);

        let overview = core.overview().unwrap();
        // Full mode checks everything itself: no light-mode status.
        assert_eq!(overview.stake_check, None);
        assert_eq!(overview.balance, "349.56549652"); // 101 x 3.46104452
        assert_eq!(overview.spendable, "6.92208904");
        assert_eq!(overview.maturing, "342.64340748");
        assert_eq!(overview.not_spendable_yet, "342.64340748");
        assert_eq!((overview.wallet_height, overview.chain_height), (101, 101));
        assert_eq!(overview.connection, Connection::Ok);
        assert!(overview.last_block_time > 0 && !overview.safety_problem);
        assert_eq!(overview.liquidity_pool_total.as_deref(), Some("1.76548202")); // 101 x 0.01748002
        assert_eq!(overview.dev_fund_total.as_deref(), Some("1.76548202"));

        // A second wallet to pay.
        let other_dir = tempfile::tempdir().unwrap();
        let other = core_in(other_dir.path());
        let other_words = other.create_wallet(PASSWORD).unwrap();
        pass_quiz(&other, &other_words);
        let to = other.receive().unwrap().address;

        // Bad input is explained, not sent.
        assert!(core
            .prepare_send(&to, "lots")
            .unwrap_err()
            .contains("number"));
        assert!(core
            .prepare_send(&to, "1000")
            .unwrap_err()
            .contains("not enough money"));
        assert!(!core.check_address("rkstd1qqqq").valid);
        assert!(core.confirm_send(&Yes).is_err());

        let preview = core.prepare_send(&format!("  {to} "), "1.5").unwrap();
        assert_eq!(preview.amount, "1.5");
        assert_eq!(preview.fee, "0.00000482"); // one input, two outputs
        assert_eq!(preview.total, "1.50000482");
        assert!(preview.new_recipient);
        // Previewing moved nothing.
        assert_eq!(core.overview().unwrap().balance, "349.56549652");

        // The page alone can't send it (pentest F-17): the user is asked
        // outside the page, in words from Rust's own record of the payment,
        // and cancelling sends nothing and keeps it ready.
        let no = No::default();
        assert!(core
            .confirm_send(&no)
            .unwrap_err()
            .contains("didn't approve"));
        {
            let asked = no.0.borrow();
            assert_eq!(asked.len(), 1);
            assert!(asked[0]
                .message
                .contains(&format!("Send 1.5 KSTD to\n{to}")));
            assert!(asked[0].message.contains("1.50000482 KSTD leaves"));
            assert!(asked[0].message.contains("never paid this address"));
            assert_eq!(asked[0].accept, "Send");
        }
        assert_eq!(core.overview().unwrap().balance, "349.56549652");
        // A payment swapped in while the dialog was open isn't the one
        // approved: nothing is sent.
        struct Swap<'a>(&'a AppCore, String);
        impl Approver for Swap<'_> {
            fn approve(&self, _: &Approval) -> Result<bool, UserError> {
                self.0.prepare_send(&self.1, "2").unwrap();
                Ok(true)
            }
        }
        assert!(core
            .confirm_send(&Swap(&core, to.clone()))
            .unwrap_err()
            .contains("not what was shown"));
        assert_eq!(core.overview().unwrap().balance, "349.56549652");
        core.prepare_send(&to, "1.5").unwrap();

        let txid = core.confirm_send(&Yes).unwrap();
        assert_eq!(txid.len(), 64);
        // While the payment waits for a block, its change is owned but not
        // spendable, and the three figures still add up.
        let waiting = core.overview().unwrap();
        assert_eq!(waiting.pending_change, "1.9610397"); // 3.46104452 - 1.50000482
        assert_eq!(waiting.spendable, "3.46104452"); // the other mature reward
        assert_eq!(waiting.not_spendable_yet, "344.60444718"); // maturing + change
        assert_eq!(waiting.balance, "348.0654917"); // spendable + not yet
                                                    // One confirmation, one payment.
        assert!(core.confirm_send(&Yes).is_err());

        let history = core.history(5).unwrap();
        assert_eq!(history[0].txid, txid);
        assert!(history[0].outgoing);
        assert_eq!(history[0].amount.as_deref(), Some("1.5"));
        assert_eq!(history[0].fee.as_deref(), Some("0.00000482"));
        assert_eq!(history[0].confirmations, 0);

        core.dev_mine(1).unwrap();
        let history = core.history(200).unwrap();
        let sent = history.iter().find(|h| h.txid == txid).unwrap();
        assert_eq!(sent.confirmations, 1);
        assert!(!sent.mined);
        assert_eq!(sent.blocks_until_spendable, 0);
        // Mining rewards say how long until they can be spent: the newest
        // has 99 blocks to wait, and the oldest three have matured.
        let rewards: Vec<_> = history.iter().filter(|h| h.mined).collect();
        assert_eq!(rewards.len(), 102);
        assert_eq!(rewards[0].blocks_until_spendable, 99);
        assert_eq!(rewards[98].blocks_until_spendable, 1);
        assert!(rewards[99..].iter().all(|r| r.blocks_until_spendable == 0));
        assert!(!core.prepare_send(&to, "0.1").unwrap().new_recipient);
        core.cancel_send();
        assert!(core.confirm_send(&Yes).is_err());
    }

    #[test]
    fn an_incoming_payment_shows_before_it_confirms_but_is_not_spendable() {
        // Two wallets on the same node, as two people on the same network.
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let (payer_dir, payee_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let on_node = |dir: &std::path::Path| {
            AppCore::with_environment(
                node.clone(),
                dir.to_path_buf(),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let (payer, payee) = (on_node(payer_dir.path()), on_node(payee_dir.path()));
        let words = payer.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payer, &words);
        let words = payee.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payee, &words);
        payer.dev_mine(101).unwrap();

        let to = payee.receive().unwrap().address;
        payer.prepare_send(&to, "1.5").unwrap();
        let txid = payer.confirm_send(&Yes).unwrap();

        // Seconds later, before any block: the payee sees it arriving.
        payee.sync().unwrap();
        let arriving = payee.overview().unwrap();
        assert_eq!(arriving.incoming, "1.5");
        assert_eq!(arriving.spendable, "0");
        assert_eq!(arriving.not_spendable_yet, "1.5");
        assert_eq!(arriving.balance, "1.5");
        let history = payee.history(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].txid, txid);
        assert!(!history[0].outgoing && !history[0].mined);
        assert_eq!(
            (history[0].amount.as_deref(), history[0].confirmations),
            (Some("1.5"), 0)
        );
        // It cannot be spent while it is only on its way.
        assert!(payee
            .prepare_send(&to, "1")
            .unwrap_err()
            .contains("not enough money"));
        // The payer does not see their own payment as incoming.
        assert_eq!(payer.overview().unwrap().incoming, "0");

        // A block later it is the payee's to spend.
        payer.dev_mine(1).unwrap();
        payee.sync().unwrap();
        let settled = payee.overview().unwrap();
        assert_eq!(
            (settled.incoming.as_str(), settled.spendable.as_str()),
            ("0", "1.5")
        );
        assert_eq!(settled.not_spendable_yet, "0");
        let history = payee.history(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].confirmations, 1);
    }

    #[test]
    fn details_say_what_happened_to_each_transaction() {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let on_node = |dir: &std::path::Path| {
            AppCore::with_environment(
                node.clone(),
                dir.to_path_buf(),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let (payer, payee) = (on_node(dirs[0].path()), on_node(dirs[1].path()));
        let payer_words = payer.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payer, &payer_words);
        let words = payee.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payee, &words);
        payer.dev_mine(101).unwrap();

        // Bad and unknown IDs.
        assert!(payer
            .transaction_details("not a txid")
            .unwrap_err()
            .contains("not a transaction ID"));
        assert!(payer.transaction_details(&"ab".repeat(33)).is_err());
        assert_eq!(payer.transaction_details(&"00".repeat(32)), Ok(None));

        // A payment: who was paid, the fee and the total, then its block.
        let to = payee.receive().unwrap().address;
        payer.prepare_send(&to, "1.5").unwrap();
        let txid = payer.confirm_send(&Yes).unwrap();
        let sent = payer.transaction_details(&txid).unwrap().unwrap();
        assert_eq!(sent.kind, "sent");
        assert_eq!(sent.amount.as_deref(), Some("1.5"));
        assert_eq!(sent.fee.as_deref(), Some("0.00000482"));
        assert_eq!(sent.total.as_deref(), Some("1.50000482"));
        assert_eq!(sent.recipient.as_deref(), Some(to.as_str()));
        assert_eq!((sent.confirmations, sent.block), (0, None));

        // The payee sees it on its way, then received at their address.
        payee.sync().unwrap();
        let arriving = payee.transaction_details(&txid).unwrap().unwrap();
        assert_eq!(
            (arriving.kind.as_str(), arriving.amount.as_deref()),
            ("received", Some("1.5"))
        );
        assert_eq!(arriving.confirmations, 0);
        assert_eq!((arriving.fee, arriving.recipient), (None, None));
        let height = payer.dev_mine(1).unwrap();
        payee.sync().unwrap();
        let received = payee.transaction_details(&txid).unwrap().unwrap();
        assert_eq!((received.confirmations, received.block), (1, Some(height)));
        assert_eq!(received.paid_to, vec![to.clone()]);
        let sent = payer.transaction_details(&txid).unwrap().unwrap();
        assert_eq!(
            (sent.kind.as_str(), sent.amount.as_deref()),
            ("sent", Some("1.5"))
        );
        assert_eq!(sent.block, Some(height));

        // A reward counts down to spendable.
        let history = payer.history(200).unwrap();
        let newest = history.iter().find(|h| h.mined).unwrap();
        let reward = payer.transaction_details(&newest.txid).unwrap().unwrap();
        assert_eq!(reward.kind, "mined");
        assert_eq!(reward.blocks_until_spendable, newest.blocks_until_spendable);
        assert!(reward.blocks_until_spendable > 0);
        assert_eq!((reward.fee, reward.total), (None, None));

        // Paying yourself: what moved, not the net zero.
        let own = payer.receive().unwrap().address;
        payer.prepare_send(&own, "2").unwrap();
        let to_self = payer.confirm_send(&Yes).unwrap();
        let waiting = payer.transaction_details(&to_self).unwrap().unwrap();
        assert_eq!(
            (waiting.kind.as_str(), waiting.amount.as_deref()),
            ("sent_to_self", Some("2"))
        );
        // Only the fee left the wallet: no "total".
        assert!(waiting.fee.is_some() && waiting.total.is_none());
        payer.dev_mine(1).unwrap();
        let moved = payer.transaction_details(&to_self).unwrap().unwrap();
        assert_eq!(
            (moved.kind.as_str(), moved.amount.as_deref()),
            ("sent_to_self", Some("2"))
        );
        assert_eq!(moved.recipient.as_deref(), Some(own.as_str()));
        assert_eq!(moved.total, None);
        // The History list says the same, never "0" once it is confirmed.
        let listed = payer.history(200).unwrap();
        let row = listed.iter().find(|h| h.txid == to_self).unwrap();
        assert_eq!((row.to_self, row.amount.as_deref()), (true, Some("2")));

        // Staking moves are not payments: no total.
        payer.prepare_stake("10").unwrap();
        let stake = payer.confirm_staking(&Yes).unwrap();
        let staked = payer.transaction_details(&stake).unwrap().unwrap();
        assert_eq!(
            (staked.kind.as_str(), staked.amount.as_deref()),
            ("staked", Some("10"))
        );
        assert!(staked.fee.is_some() && staked.total.is_none());
        payer.dev_mine(1).unwrap();
        let id = payer.staking_info().unwrap().stakes[0].id.clone();
        payer.prepare_unstake(&id).unwrap();
        let unstake = payer.confirm_staking(&Yes).unwrap();
        let unstaked = payer.transaction_details(&unstake).unwrap().unwrap();
        assert_eq!(unstaked.kind, "unstaked");
        assert!(unstaked.amount.is_some() && unstaked.total.is_none());

        // Restored from the words, the wallet knows the payment but not who
        // it paid: that was only recorded on the computer that sent it.
        let restored = on_node(dirs[2].path());
        restored
            .restore_wallet(&payer_words.join(" "), PASSWORD)
            .unwrap();
        restored.sync().unwrap();
        let found = restored.transaction_details(&txid).unwrap().unwrap();
        assert_eq!(
            (found.kind.as_str(), found.amount.as_deref()),
            ("sent", Some("1.5"))
        );
        assert_eq!(found.recipient, None);
        // A payment to itself is still recognised, with what moved, not "0".
        let found = restored.transaction_details(&to_self).unwrap().unwrap();
        assert_eq!(
            (found.kind.as_str(), found.amount.as_deref()),
            ("sent_to_self", Some("2"))
        );
        assert_eq!((found.recipient, found.total), (None, None));
        let listed = restored.history(200).unwrap();
        let row = listed.iter().find(|h| h.txid == to_self).unwrap();
        assert_eq!((row.to_self, row.amount.as_deref()), (true, Some("2")));
        let row = listed.iter().find(|h| h.txid == txid).unwrap();
        assert_eq!((row.to_self, row.amount.as_deref()), (false, Some("1.5")));
    }

    #[test]
    fn the_raw_view_decodes_the_wallets_own_transactions() {
        use keystead_common::Decode;
        // Payer and payee on the same node, as two people on one network.
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let (dir, other_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let on_node = |dir: &std::path::Path| {
            AppCore::with_environment(
                node.clone(),
                dir.to_path_buf(),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let (core, other) = (on_node(dir.path()), on_node(other_dir.path()));
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let other_words = other.create_wallet(PASSWORD).unwrap();
        pass_quiz(&other, &other_words);
        core.dev_mine(110).unwrap();
        let to = other.receive().unwrap().address;

        // Prepared but not sent: never shown, so it can never be exported
        // and broadcast around the daily limit (ADR 0030).
        core.prepare_send(&to, "1.5").unwrap();
        let unsent = lock(&core.session)
            .as_ref()
            .unwrap()
            .prepared
            .as_ref()
            .unwrap()
            .tx()
            .txid()
            .to_string();
        assert_eq!(core.raw_transaction(&unsent), Ok(None));
        assert!(core
            .save_raw_transaction(&unsent, &dir.path().join("x.hex"))
            .is_err());
        let txid = core.confirm_send(&Yes).unwrap();
        assert_eq!(txid, unsent);

        // The payee's view of it: the coins spent are not theirs, the
        // payment to them is.
        other.sync().unwrap();
        let theirs = other.raw_transaction(&txid).unwrap().unwrap();
        assert!(theirs.inputs.iter().all(|i| !i.yours && i.amount.is_none()));
        assert!(theirs
            .outputs
            .iter()
            .any(|o| o.yours && o.address == to && o.amount == "1.5"));

        // Waiting for a block: read from the node's queue.
        let waiting = core.raw_transaction(&txid).unwrap().unwrap();
        assert_eq!(waiting.txid, txid);
        assert!(!waiting.coinbase);
        assert!(waiting.inputs.iter().all(|i| i.yours && i.amount.is_some()));
        let paid: Vec<_> = waiting.outputs.iter().filter(|o| !o.yours).collect();
        assert_eq!(paid.len(), 1);
        assert_eq!(
            (paid[0].amount.as_str(), paid[0].address.as_str()),
            ("1.5", to.as_str())
        );
        assert_eq!(paid[0].kind, "pay");
        assert!(waiting.outputs.iter().any(|o| o.yours)); // the change
                                                          // The hex is the transaction itself.
        let bytes = hex::decode(&waiting.hex).unwrap();
        assert_eq!(bytes.len(), waiting.size);
        let decoded = keystead_consensus::Tx::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.txid().to_string(), txid);

        // Once in a block: read from the chain, and the same.
        core.dev_mine(1).unwrap();
        let confirmed = core.raw_transaction(&txid).unwrap().unwrap();
        assert_eq!(confirmed.hex, waiting.hex);
        // The payee has not caught up: their record still says waiting,
        // and the queue no longer has it. It is found in the newest blocks.
        assert_eq!(
            other.raw_transaction(&txid).unwrap().unwrap().hex,
            waiting.hex
        );

        // A stake: its kind, and its reward address marked as the wallet's.
        core.prepare_stake("10").unwrap();
        let stake_txid = core.confirm_staking(&Yes).unwrap();
        let stake = core.raw_transaction(&stake_txid).unwrap().unwrap();
        let locked = stake.outputs.iter().find(|o| o.kind == "stake").unwrap();
        assert_eq!(locked.amount, "10");
        assert!(locked.yours && locked.reward_yours);
        assert!(locked
            .reward_address
            .as_deref()
            .unwrap()
            .starts_with("rkstd1"));

        // A mining reward spends nothing.
        let reward = core
            .history(200)
            .unwrap()
            .into_iter()
            .find(|h| h.mined)
            .unwrap();
        let raw = core.raw_transaction(&reward.txid).unwrap().unwrap();
        assert!(raw.coinbase && raw.inputs.is_empty());
        assert!(raw.outputs.iter().any(|o| o.yours));

        // Not one of this wallet's, or not a transaction ID.
        assert_eq!(core.raw_transaction(&"00".repeat(32)), Ok(None));
        assert!(core.raw_transaction("nonsense").is_err());

        // Saved as a file: the hex, one line.
        let file = dir.path().join("payment.hex");
        core.save_raw_transaction(&txid, &file).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{}\n", confirmed.hex)
        );
        assert!(core.save_raw_transaction(&"00".repeat(32), &file).is_err());
    }

    #[test]
    fn the_node_tab_logs_plainly_and_its_console_only_reads() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(101).unwrap();
        core.sync().unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let other = core_in(other_dir.path());
        let other_words = other.create_wallet(PASSWORD).unwrap();
        pass_quiz(&other, &other_words);
        let to = other.receive().unwrap().address;
        core.prepare_send(&to, "1.5").unwrap();
        let txid = core.confirm_send(&Yes).unwrap();

        core.miner_start(Some(1), false).unwrap();
        core.miner_stop();

        // What happened, in plain words, with nothing that leads to this
        // wallet's money on chain: no address, amount, txid, or count of
        // blocks that matched it.
        let logs = core.logs().unwrap();
        let text: Vec<&str> = logs.iter().map(|l| l.text.as_str()).collect();
        assert!(text.contains(&"New wallet created"), "{text:?}");
        assert!(text.iter().any(|t| t.starts_with("Synced to block")));
        assert!(text.contains(&"A payment was sent to the network"));
        assert!(text.contains(&"Mining started on 1 thread"));
        assert!(text.contains(&"Mining stopped"));
        let own = core.receive().unwrap().address;
        for line in &text {
            assert!(!line.contains(&to) && !line.contains(&own), "{line}");
            assert!(!line.contains("1.5") && !line.contains("KSTD"), "{line}");
            assert!(
                !line.contains(&txid) && !line.contains("download"),
                "{line}"
            );
        }

        // The node's state.
        let info = core.node_info().unwrap();
        assert_eq!((info.chain_height, info.wallet_height), (101, 101));
        assert_eq!(info.network, "regtest");
        assert_eq!(info.waiting_transactions, Some(1));
        assert!(info.peers.is_empty());
        // Its identity on encrypted connections (ADR 0040), to read out.
        let own = info.own_key.unwrap();
        assert_eq!(
            own,
            node_tab::fingerprint(&core.node().unwrap().public_key())
        );
        assert_eq!(own.split(' ').count(), 8);
        assert!(own.split(' ').all(|g| g.len() == 8));
        assert_eq!(info.last_sync.unwrap().height, 101);

        // The console reads, with parameters as numbers or text.
        assert_eq!(core.rpc_console("getblockcount").unwrap(), "101");
        let hash = core.rpc_console("  getblockhash   1 ").unwrap();
        assert_eq!(hash.len(), 66); // a quoted hash
        assert!(core
            .rpc_console(&format!("getblock {}", hash.trim_matches('"')))
            .unwrap()
            .contains("\"height\": 1"));
        assert!(core
            .rpc_console("getblock nonsense")
            .unwrap_err()
            .contains("64 hex characters"));
        // Anything that sends, mines, connects or stops is refused, and the
        // node keeps running.
        for refused in [
            "sendrawtransaction 00",
            "generatetoaddress 1 x",
            "submitblock 00",
            "addnode 127.0.0.1:1",
            "stop",
            "<script>",
            // Only the exact names: another case or a hidden character is
            // a different, unknown command.
            "GETBLOCKCOUNT",
            "getblock\u{200b}count",
        ] {
            let error = core.rpc_console(refused).unwrap_err();
            assert!(error.contains("not available here"), "{refused}: {error}");
            assert!(!error.contains("<script>"));
        }
        assert_eq!(core.rpc_console("getblockcount").unwrap(), "101");
        assert!(core
            .rpc_console("   ")
            .unwrap_err()
            .contains("Type a command"));
        assert!(core
            .rpc_console(&format!("getblockhash {}", "1".repeat(1_000)))
            .unwrap_err()
            .contains("too long"));
        assert!(core
            .rpc_console("getblockhash 1 2 3 4 5 6 7 8 9")
            .unwrap_err()
            .contains("At most 8"));
        // Every allowed command leaves the node as it was: same tip, same
        // queue, same peers. (Guards against a side effect added later.)
        let before = (
            lock(&core.node().unwrap().chain).tip_hash(),
            lock(&core.node().unwrap().mempool).txids(),
            core.node().unwrap().peers().len(),
        );
        let tip = before.0.to_string();
        for command in node_tab::CONSOLE_COMMANDS {
            let line = match *command {
                "getblockhash" => "getblockhash 1".to_string(),
                "getblock" | "getblockfilter" => format!("{command} {tip}"),
                "gettxout" => format!("gettxout {txid} 0"),
                _ => command.to_string(),
            };
            let _ = core.rpc_console(&line);
        }
        let after = (
            lock(&core.node().unwrap().chain).tip_hash(),
            lock(&core.node().unwrap().mempool).txids(),
            core.node().unwrap().peers().len(),
        );
        assert_eq!(before, after);

        // Only the command's name is logged.
        let logged: Vec<String> = core.logs().unwrap().into_iter().map(|l| l.text).collect();
        assert!(logged.contains(&"Console: getblock".to_string()));
        assert!(!logged
            .iter()
            .any(|l| l.contains("nonsense") || l.contains("sendraw") || l.contains("<script>")));

        // Locked: no console and no log; the log was this session's, and
        // the next one starts empty.
        core.lock_wallet();
        assert!(core.rpc_console("getblockcount").is_err());
        assert!(core.logs().is_err());
        core.unlock(PASSWORD).unwrap();
        let fresh: Vec<String> = core.logs().unwrap().into_iter().map(|l| l.text).collect();
        assert_eq!(fresh, vec!["Wallet opened".to_string()]);
        assert!(core.node_info().unwrap().last_sync.is_none());
    }

    #[test]
    fn advanced_send_choices_show_on_the_review() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(103).unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let other = core_in(other_dir.path());
        let other_words = other.create_wallet(PASSWORD).unwrap();
        pass_quiz(&other, &other_words);
        let to = other.receive().unwrap().address;

        // The coins: spendable ones first, then rewards still maturing.
        let coins = core.coins().unwrap();
        let spendable: Vec<_> = coins.iter().filter(|c| c.status == "spendable").collect();
        assert_eq!(spendable.len(), 4);
        assert!(coins.iter().skip(4).all(|c| c.status == "maturing"));
        assert!(coins.iter().skip(4).all(|c| c.blocks_until_spendable > 0));
        assert_eq!(spendable[0].blocks_until_spendable, 0);
        assert!(spendable[0].address.starts_with("rkstd1"));

        // The standard fee and automatic coins: nothing to point out.
        let normal = core.prepare_send(&to, "1").unwrap();
        assert_eq!(
            (normal.fee_per_byte, normal.high_fee, normal.coins_chosen),
            (2, false, 0)
        );
        // A fee over a tenth of the amount is flagged.
        let costly = core
            .prepare_send_with(&to, "0.001", Some(1_000), &[])
            .unwrap();
        assert_eq!(costly.fee_per_byte, 1_000);
        assert!(costly.high_fee);
        // Coins chosen by hand are counted; malformed IDs are refused here,
        // unusable ones by wallet-core.
        let ids = vec![spendable[0].id.clone(), spendable[1].id.clone()];
        let chosen = core.prepare_send_with(&to, "1", None, &ids).unwrap();
        assert_eq!(chosen.coins_chosen, 2);
        for bad in ["nonsense", "abc:1", &format!("{}:x", "00".repeat(32))] {
            assert!(core
                .prepare_send_with(&to, "1", None, &[bad.to_string()])
                .unwrap_err()
                .contains("not recognised"));
        }
        let flood = vec!["not even an id".to_string(); MAX_CHOSEN_COINS + 1];
        assert!(core
            .prepare_send_with(&to, "1", None, &flood)
            .unwrap_err()
            .contains("at most 500 coins"));
        let maturing = coins.last().unwrap().id.clone();
        assert!(core
            .prepare_send_with(&to, "1", None, &[maturing])
            .unwrap_err()
            .contains("cannot be spent"));
        assert!(core
            .prepare_send_with(&to, "1", Some(0), &[])
            .unwrap_err()
            .contains("fee must be between"));

        // A payment that must wait 24 hours keeps no choices, and says so.
        core.cancel_send();
        core.change_safety(Some("1000"), Some("5"), None).unwrap();
        let waits = core.prepare_send_with(&to, "6", Some(5), &ids).unwrap();
        assert!(waits.needs_wait && waits.choices_dropped);
        let plain = core.prepare_send(&to, "6").unwrap();
        assert!(plain.needs_wait && !plain.choices_dropped);
    }

    #[test]
    fn staking_locks_coins_and_unstaking_takes_time() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(110).unwrap();

        let info = core.staking_info().unwrap();
        assert_eq!(info.staked, "0");
        assert_eq!(info.min_stake, "10");
        // Regtest votes from the first period after epoch 0 (ADR 0036),
        // which this chain is already past.
        assert_eq!((info.voting_starts_at, info.blocks_until_voting), (20, 0));
        assert_eq!(info.spendable, "38.07148972"); // 11 matured rewards
        assert!(info.stakes.is_empty());
        assert!(info.rewards_live);
        // Nobody votes yet, so nothing is paid and no yield is promised.
        assert_eq!(info.apr_percent, "0.00");
        assert_eq!(info.rewards_earned, "0");

        // Bad amounts are explained, and nothing is locked by a preview.
        assert!(core.prepare_stake("lots").unwrap_err().contains("number"));
        assert!(core
            .prepare_stake("5")
            .unwrap_err()
            .contains("smallest amount"));
        assert!(core
            .prepare_stake("5000")
            .unwrap_err()
            .contains("not enough money"));
        assert!(core.confirm_staking(&Yes).is_err());
        let preview = core.prepare_stake("20").unwrap();
        assert_eq!(
            (preview.action.as_str(), preview.amount.as_str()),
            ("stake", "20")
        );
        assert_eq!(preview.wait_blocks, 20);
        assert_eq!(core.staking_info().unwrap().staked, "0");
        core.cancel_staking();
        assert!(core.confirm_staking(&Yes).is_err());

        core.prepare_stake("20").unwrap();
        // Review M4: the page alone can't stake; the user approves the
        // move itself, and cancelling sends nothing and keeps it prepared.
        let no = No::default();
        assert!(core.confirm_staking(&no).is_err());
        let asked = no.0.borrow();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].accept, "Stake");
        assert!(
            asked[0].message.starts_with("Stake 20 KSTD"),
            "{}",
            asked[0].message
        );
        assert!(asked[0].message.contains("Network fee"));
        drop(asked);
        assert_eq!(
            core.history(200)
                .unwrap()
                .iter()
                .filter(|h| h.staking.is_some())
                .count(),
            0
        );
        let txid = core.confirm_staking(&Yes).unwrap();
        // One confirmation, one stake.
        assert!(core.confirm_staking(&Yes).is_err());
        core.dev_mine(1).unwrap();

        let info = core.staking_info().unwrap();
        assert_eq!(info.staked, "20");
        assert_eq!(info.stakes.len(), 1);
        assert_eq!(info.stakes[0].amount, "20");
        assert_eq!(info.stakes[0].blocks_until_counting, 19);
        // The breakdown: locked in block 111, counting from 20 blocks on.
        assert_eq!(info.stakes[0].locked_at, 111);
        assert_eq!(
            info.stakes[0].counts_from,
            info.stakes[0].locked_at + info.stake_age_blocks
        );
        let overview = core.overview().unwrap();
        assert_eq!(overview.staked, "20");
        // Staked money is owned but is never shown as spendable.
        let spendable = Amount::parse_kstd(&overview.spendable).unwrap();
        let not_yet = Amount::parse_kstd(&overview.not_spendable_yet).unwrap();
        let total = Amount::parse_kstd(&overview.balance).unwrap();
        assert_eq!(spendable.checked_add(not_yet), Some(total));
        assert!(not_yet.units() >= 20 * 100_000_000);
        let history = core.history(200).unwrap();
        let entry = history.iter().find(|h| h.txid == txid).unwrap();
        assert_eq!(entry.staking.as_deref(), Some("staked"));
        assert_eq!(entry.amount.as_deref(), Some("20"));

        // Unstake it.
        assert!(core.prepare_unstake("not-a-stake").is_err());
        let id = info.stakes[0].id.clone();
        let preview = core.prepare_unstake(&id).unwrap();
        assert_eq!(preview.action, "unstake");
        assert_eq!(preview.amount, "19.999996"); // 20 less the 0.000004 fee
        assert_eq!(preview.wait_blocks, 31); // regtest's unbonding delay
        let no = No::default();
        assert!(core.confirm_staking(&no).is_err());
        assert_eq!(no.0.borrow()[0].accept, "Unstake");
        assert!(no.0.borrow()[0]
            .message
            .starts_with("Unstake 19.999996 KSTD"));
        let unstake_txid = core.confirm_staking(&Yes).unwrap();
        core.dev_mine(1).unwrap();

        let info = core.staking_info().unwrap();
        assert_eq!(
            (info.staked.as_str(), info.unlocking.as_str()),
            ("0", "19.999996")
        );
        assert!(info.stakes.is_empty());
        assert_eq!(info.unlocking_coins.len(), 1);
        assert_eq!(info.unlocking_coins[0].blocks_until_spendable, 30);
        let history = core.history(200).unwrap();
        let entry = history.iter().find(|h| h.txid == unstake_txid).unwrap();
        assert_eq!(entry.staking.as_deref(), Some("unstaked"));
        // Not "Confirmed" alone while the coins are unlocking: History and
        // Details say how long until they can be spent.
        assert_eq!(entry.blocks_until_spendable, 30);
        let details = core.transaction_details(&unstake_txid).unwrap().unwrap();
        assert_eq!(details.blocks_until_spendable, 30);

        // After the delay it is spendable money again.
        core.dev_mine(30).unwrap();
        let info = core.staking_info().unwrap();
        assert_eq!(info.unlocking, "0");
        assert!(info.unlocking_coins.is_empty());
        let history = core.history(200).unwrap();
        let entry = history.iter().find(|h| h.txid == unstake_txid).unwrap();
        assert_eq!(entry.blocks_until_spendable, 0);
    }

    #[test]
    fn an_outdated_regtest_chain_is_set_aside_but_a_real_one_never_is() {
        let dir = tempfile::tempdir().unwrap();
        // A chain from "somewhere else" stands in for an outdated one.
        let (testnet, moved) = open_chain(dir.path(), Network::Testnet).unwrap();
        assert!(moved.is_none());
        let testnet_tip = testnet.tip_hash();
        drop(testnet);

        // Opened as regtest: the old data is kept under a new name and a
        // fresh chain starts.
        let (regtest, moved) = open_chain(dir.path(), Network::Regtest).unwrap();
        let stale = moved.expect("the old chain should have been set aside");
        assert!(stale.is_dir());
        assert_eq!(regtest.height(), 0);
        assert_ne!(regtest.tip_hash(), testnet_tip);
        drop(regtest);
        // Opening again is a normal start.
        assert!(open_chain(dir.path(), Network::Regtest)
            .unwrap()
            .1
            .is_none());

        // On a real network a mismatch is an error, and nothing is moved.
        assert!(matches!(
            open_chain(dir.path(), Network::Mainnet),
            Err(ChainError::WrongChain)
        ));
        assert!(dir.path().join("chain").is_dir());
    }

    /// ADR 0109's testnet reset: the old testnet's chain (format 24) is set
    /// aside by itself on testnet; any other outdated format is still an
    /// error, with nothing moved.
    #[test]
    fn the_old_testnet_chain_is_set_aside_by_itself() {
        use keystead_node::chain::write_stored_format;
        let dir = tempfile::tempdir().unwrap();
        drop(open_chain(dir.path(), Network::Testnet).unwrap());
        let aged = |format: u32| {
            let mut store = RocksStore::open(&dir.path().join("chain")).unwrap();
            write_stored_format(&mut store, format).unwrap();
        };
        aged(23);
        assert!(matches!(
            open_chain(dir.path(), Network::Testnet),
            Err(ChainError::OutdatedData)
        ));
        assert!(dir.path().join("chain").is_dir());
        // Mainnet never sets data aside, even the old testnet's format.
        aged(TESTNET_RESET_FROM);
        assert!(matches!(
            open_chain(dir.path(), Network::Mainnet),
            Err(ChainError::WrongChain | ChainError::OutdatedData)
        ));
        let (testnet, moved) = open_chain(dir.path(), Network::Testnet).unwrap();
        let stale = moved.expect("the old testnet chain should have been set aside");
        assert!(stale.is_dir());
        assert_eq!(testnet.height(), 0);
        drop(testnet);
        // A store from before ADR 0114 is rebuilt from its own blocks (the
        // node crate tests a chain of them), not refused; kept beside it.
        aged(keystead_node::chain::REBUILD_FROM);
        let (rebuilt, kept) = open_chain(dir.path(), Network::Testnet).unwrap();
        assert!(kept.expect("the older store is kept").is_dir());
        assert_eq!(rebuilt.height(), 0);
    }

    /// Home's "earned today (24h)" and "earned this week (7d)" add up every
    /// reward in the window, past the 100 rows Home lists, and follow new
    /// reward blocks as they land.
    #[test]
    fn earned_totals_count_every_reward_not_just_the_listed_page() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(150).unwrap();

        let units = |kstd: &str| Amount::parse_kstd(kstd).unwrap().units();
        // By hand: every reward row in the whole history, in the window.
        let hand = |window: u64| -> u64 {
            let since = unix_now() - window;
            core.history(500)
                .unwrap()
                .iter()
                .filter(|i| !i.outgoing && (i.mined || i.staking_reward) && i.time >= since)
                .map(|i| units(i.amount.as_deref().unwrap()))
                .sum()
        };
        let rewards = core
            .history(500)
            .unwrap()
            .iter()
            .filter(|i| i.mined)
            .count();
        assert!(rewards >= 150, "{rewards} reward rows");
        let overview = core.overview().unwrap();
        let (day, week) = (units(&overview.earned_24h), units(&overview.earned_7d));
        assert_eq!(day, hand(EARNED_DAY_SECS));
        assert_eq!(week, hand(EARNED_WEEK_SECS));
        // Blocks mined just now are all in both windows: more than the page
        // of 100 that Home used to add up.
        let page: u64 = core
            .history(100)
            .unwrap()
            .iter()
            .filter(|i| i.mined)
            .map(|i| units(i.amount.as_deref().unwrap()))
            .sum();
        assert!(day > page, "24h {day} vs the listed page's {page}");
        assert_eq!(day, week);

        // A new reward block lands: both go up by its reward.
        core.dev_mine(1).unwrap();
        let newest = core.history(1).unwrap().remove(0);
        assert!(newest.mined);
        let reward = units(newest.amount.as_deref().unwrap());
        let overview = core.overview().unwrap();
        assert_eq!(units(&overview.earned_24h), day + reward);
        assert_eq!(units(&overview.earned_7d), week + reward);
    }

    fn copy_folder(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_folder(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    fn security_titles(core: &AppCore) -> Vec<String> {
        core.notices()
            .into_iter()
            .filter(|n| n.kind == NoticeKind::Security)
            .map(|n| n.title)
            .collect()
    }

    /// ADR 0086 #17 through the app: the wallet folder put back as a whole
    /// is caught at the unlock, said in a Security notice, and sending
    /// waits; a normal unlock says nothing.
    #[test]
    fn the_app_says_when_the_wallet_folder_went_back() {
        let dir = tempfile::tempdir().unwrap();
        let saved = tempfile::tempdir().unwrap();
        let (core, _pins) = pinned_core(dir.path(), Protection::Keychain);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.lock_wallet();
        let folder = core.wallet_dir.clone();
        copy_folder(&folder, saved.path());

        core.unlock(PASSWORD).unwrap();
        assert!(security_titles(&core).is_empty());
        core.with_wallet(|a| {
            a.wallet
                .change_safety(
                    keystead_wallet_core::safety::SafetySettings {
                        daily_limit: Some(keystead_common::Amount::from_units(5)),
                        large_send: Some(keystead_common::Amount::from_units(2)),
                    },
                    None,
                )
                .map_err(say)
        })
        .unwrap();
        core.lock_wallet();

        std::fs::remove_dir_all(&folder).unwrap();
        copy_folder(saved.path(), &folder);
        core.unlock(PASSWORD).unwrap();
        assert_eq!(
            security_titles(&core),
            vec!["This wallet's files went back to an older copy".to_string()]
        );
        let paused = core
            .with_wallet(|a| Ok(a.wallet.safety_state().map_err(say)?.paused_until))
            .unwrap();
        assert!(paused.is_some(), "sending waits");
    }

    /// No keychain on this computer: the fallback folder, said once.
    #[test]
    fn the_fallback_is_said_once() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _pins) = pinned_core(dir.path(), Protection::Fallback);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let weaker = "Rollback protection is weaker on this computer".to_string();
        assert_eq!(security_titles(&core), vec![weaker.clone()]);
        core.lock_wallet();
        core.unlock(PASSWORD).unwrap();
        // Notices go with the session; the next unlock doesn't say it again.
        assert!(!security_titles(&core).contains(&weaker), "said once");
    }

    /// A keychain that doesn't answer never stops the unlock: the wallet
    /// runs on its folder's own pin, and the activity log says so.
    #[test]
    fn an_unanswering_keychain_never_stops_the_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let (core, pins) = pinned_core(dir.path(), Protection::Keychain);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.lock_wallet();
        pins.set_unavailable(true);
        core.unlock(PASSWORD).unwrap();
        assert!(core.with_wallet(|a| Ok(a.wallet.pin_trouble())).unwrap());
        assert!(security_titles(&core).is_empty());
    }

    /// ADR 0122 end to end: a wallet folder exactly as 0.1.8 left it
    /// (plain `wallet.db`, BDK's plain `btc.db` and `ltc.db`, the three JSON
    /// histories in plain, wallet file format 2) has every store encrypted
    /// at the first unlock, nothing lost, and the wallet file marked. After
    /// that, a plain store put back is not this wallet's: BDK's is set aside
    /// for a fresh one, and nothing is read from it.
    #[test]
    fn a_folder_from_0_1_8_has_all_its_history_encrypted_at_the_first_unlock() {
        use keystead_btc::BtcWallet;
        use keystead_wallet_core::at_rest::{self, MAX_HISTORY_LEN};

        let dir = tempfile::tempdir().unwrap();
        let (core, pins) = pinned_core(dir.path(), Protection::Keychain);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let (btc_account, ltc_account, keys) = core
            .with_wallet(|a| {
                Ok((
                    a.wallet.btc_account().map_err(say)?,
                    a.wallet.ltc_account().map_err(say)?,
                    a.wallet.at_rest().clone(),
                ))
            })
            .unwrap();
        // Real history to lose: three mining rewards.
        core.dev_mine(3).unwrap();
        let kstd_history = core.history(500).unwrap();
        assert_eq!(kstd_history.len(), 3);
        core.lock_wallet();
        let folder = core.wallet_dir.clone();

        // The folder as 0.1.8 left it, on a computer whose keychain never
        // held a pin (0.1.8 made none, ADR 0086 #17).
        pins.clear();
        let db = folder.join("wallet.db");
        let plain = folder.join("plain.db");
        at_rest::decrypt_for_tests(&keys, &db, &plain);
        std::fs::rename(&plain, &db).unwrap();
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(folder.join(format!("wallet.db{suffix}")));
        }
        for (file, account) in [
            (btc::BTC_DB_FILE, &btc_account),
            (ltc::LTC_DB_FILE, &ltc_account),
        ] {
            let mut old = BtcWallet::open(&folder.join(file), account).unwrap();
            for _ in 0..3 {
                old.fresh_address().unwrap();
            }
        }
        let jsons: Vec<(&str, Vec<u8>)> = vec![
            (
                sol_history::HISTORY_FILE,
                br#"{"address":"sol-mine","seen":[]}"#.to_vec(),
            ),
            (
                eth_history::HISTORY_FILE,
                br#"{"address":"eth-mine"}"#.to_vec(),
            ),
            (
                xmr::XMR_SCAN_FILE,
                br#"{"address":"5mine","scan":null}"#.to_vec(),
            ),
        ];
        for (file, bytes) in &jsons {
            std::fs::write(folder.join(file), bytes).unwrap();
        }
        let keystore = folder.join("wallet.json");
        keystead_wallet_core::keystore::rewrite_as_format(&keystore, PASSWORD, Network::Regtest, 2);
        for file in ["wallet.db", btc::BTC_DB_FILE, ltc::LTC_DB_FILE] {
            assert!(
                at_rest::is_plain_sqlite(&folder.join(file)).unwrap(),
                "{file}"
            );
        }

        // The first unlock after the update.
        core.unlock(PASSWORD).unwrap();
        assert!(core.with_wallet(|a| Ok(a.wallet.history_sealed())).unwrap());
        assert_eq!(
            core.history(500).unwrap(),
            kstd_history,
            "KSTD history kept"
        );
        for file in ["wallet.db", btc::BTC_DB_FILE, ltc::LTC_DB_FILE] {
            assert!(
                !at_rest::is_plain_sqlite(&folder.join(file)).unwrap(),
                "{file}"
            );
        }
        // BDK's stores open under their keys, where they left off: the next
        // address is the fourth.
        for (file, account) in [
            (btc::BTC_DB_FILE, &btc_account),
            (ltc::LTC_DB_FILE, &ltc_account),
        ] {
            let mut opened = btc::open_encrypted(&folder.join(file), &keys, true, account).unwrap();
            assert_eq!(opened.fresh_address().unwrap().0, 3, "{file}");
            // Not readable as plain SQLite, nor by BDK without the key.
            assert!(
                BtcWallet::open(&folder.join(file), account).is_err(),
                "{file}"
            );
        }
        let sealed = history_file::HistoryFile::new(&folder, &keys, true);
        for (file, bytes) in &jsons {
            let raw = std::fs::read(folder.join(file)).unwrap();
            assert_ne!(raw.first(), Some(&b'{'), "{file} is sealed");
            match sealed.read(file, MAX_HISTORY_LEN) {
                history_file::Read::Contents(back) => {
                    assert_eq!(back.as_slice(), &bytes[..], "{file}")
                }
                _ => panic!("{file} didn't read back"),
            }
        }
        // The wallet file says so: a second unlock changes nothing.
        core.lock_wallet();
        core.unlock(PASSWORD).unwrap();
        assert!(core.with_wallet(|a| Ok(a.wallet.history_sealed())).unwrap());

        // Now a plain Bitcoin store put in place is not this wallet's: set
        // aside beside it, and a fresh encrypted one starts.
        core.lock_wallet();
        let btc_path = folder.join(btc::BTC_DB_FILE);
        std::fs::remove_file(&btc_path).unwrap();
        let mut planted = BtcWallet::open(&btc_path, &btc_account).unwrap();
        for _ in 0..7 {
            planted.fresh_address().unwrap();
        }
        drop(planted);
        let mut opened = btc::open_encrypted(&btc_path, &keys, true, &btc_account).unwrap();
        assert_eq!(
            opened.fresh_address().unwrap().0,
            0,
            "nothing read from the planted store"
        );
        assert!(!at_rest::is_plain_sqlite(&btc_path).unwrap());
        let aside = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("btc.db.plain-"))
            .count();
        assert_eq!(aside, 1);
        // A plain JSON history put back is set aside, never read.
        std::fs::write(
            folder.join(sol_history::HISTORY_FILE),
            br#"{"address":"planted"}"#,
        )
        .unwrap();
        assert!(matches!(
            sealed.read(sol_history::HISTORY_FILE, MAX_HISTORY_LEN),
            history_file::Read::SetAside
        ));
    }

    /// ADR 0122 (review M3): a plain store that will never encrypt
    /// (damaged) doesn't hold the wallet's mark back for good: it is moved
    /// aside, kept, the mark is made, and a lasting notice says so.
    #[test]
    fn a_damaged_plain_store_is_set_aside_and_the_mark_still_made() {
        let dir = tempfile::tempdir().unwrap();
        let (core, pins) = pinned_core(dir.path(), Protection::Keychain);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.lock_wallet();
        let folder = core.wallet_dir.clone();
        // As a build from before the pins left it (ADR 0086 #17).
        pins.clear();
        keystead_wallet_core::keystore::rewrite_as_format(
            &folder.join("wallet.json"),
            PASSWORD,
            Network::Regtest,
            2,
        );
        // A Bitcoin store with SQLite's header and nothing sound after it.
        let mut junk = b"SQLite format 3\0".to_vec();
        junk.extend(std::iter::repeat_n(0xA5, 8192));
        std::fs::write(folder.join(btc::BTC_DB_FILE), &junk).unwrap();

        core.unlock(PASSWORD).unwrap();
        assert!(core.with_wallet(|a| Ok(a.wallet.history_sealed())).unwrap());
        assert!(!folder.join(btc::BTC_DB_FILE).exists());
        let aside: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("btc.db.damaged-")
            })
            .collect();
        assert_eq!(aside.len(), 1);
        assert_eq!(
            std::fs::read(aside[0].path()).unwrap(),
            junk,
            "kept as it was"
        );
        assert!(core
            .notices()
            .iter()
            .any(|n| n.kind == NoticeKind::Security && n.title.contains("couldn't be encrypted")));
    }

    #[test]
    fn the_wallet_votes_by_itself_once_voting_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(110).unwrap();
        // Three stakes are enough to switch voting on, on regtest.
        for _ in 0..3 {
            core.prepare_stake("10").unwrap();
            core.confirm_staking(&Yes).unwrap();
        }
        core.dev_mine(1).unwrap();
        let info = core.staking_info().unwrap();
        assert_eq!(info.stakes.len(), 3);
        assert_eq!(info.voting_active, Some(false));
        assert_eq!(info.min_voting_stakes, 3);
        assert_eq!(info.votes_cast, 0);

        // Voting starts with the epoch at block 140. From there every block
        // needs three votes on the one before it, and gets them from this
        // wallet without anyone pressing anything.
        core.dev_mine(29).unwrap();
        assert_eq!(core.staking_info().unwrap().voting_active, Some(true));
        assert_eq!(core.dev_mine(4).unwrap(), 144);
        let info = core.staking_info().unwrap();
        // Three votes on each of blocks 140 to 144 (the last already cast,
        // ready for whoever mines block 145).
        assert_eq!(info.votes_cast, 15);
        // The three 10 KSTD stakes are all the network's voting stake.
        assert_eq!(info.network_voting_stake, "30");
        // Blocks 141 to 144 each paid the three votes they carried. With
        // only 30 KSTD staked the yield is at its 35% ceiling (a hair under:
        // the per-block amount is rounded down, never up).
        let apr: f64 = info.apr_percent.parse().unwrap();
        assert!((34.9..=35.0).contains(&apr), "{apr}");
        let earned = Amount::parse_kstd(&info.rewards_earned).unwrap();
        assert!(!earned.is_zero());
        // This wallet also found those blocks, so each shows once, as mined.
        let history = core.history(200).unwrap();
        assert!(!history.iter().any(|h| h.staking_reward));
        // Each shows the approvals the next block carried on it, as
        // Explorer reads them, out of the committee's five seats: blocks
        // 140 to 143, three approvals each. Nothing on
        // the tip (no next block yet) or before voting started: never
        // "0 of 0".
        let voted: Vec<_> = history.iter().filter_map(|h| h.votes).collect();
        assert_eq!(
            voted,
            vec![explorer::Votes { approve: 3, of: 5 }; 4],
            "{history:?}"
        );
        assert!(history
            .iter()
            .filter(|h| h.votes.is_some())
            .all(|h| h.mined && !h.staking_reward));
        // Asked again, from what was kept: the same.
        let again: Vec<_> = core
            .history(200)
            .unwrap()
            .iter()
            .filter_map(|h| h.votes)
            .collect();
        assert_eq!(again, voted);

        // A template a minute after the tip. Not the wall clock: ADR 0070
        // stamps blocks mined from an old genesis at most 599 s apart, so
        // this chain's tip trails real time, past the vote timeout.
        let template = |core: &AppCore| {
            let node = core.node().unwrap();
            // Fetched before the chain lock: it takes that lock itself.
            let votes = node.votes_for_tip();
            let chain = lock(&node.chain);
            let mempool = lock(&node.mempool);
            let tip_time = chain.entry(&chain.tip_hash()).unwrap().header.time;
            keystead_node::miner::build_template(
                &chain,
                &mempool,
                LockHash([1; 32]),
                tip_time + 60,
                &votes,
            )
        };
        // With the wallet locked nobody votes. The votes already given
        // carry one more block; after that none can be made.
        core.lock_wallet();
        let mut block = template(&core).unwrap();
        mine(&mut block.header, core.node().unwrap().params).unwrap();
        core.node().unwrap().submit_block(&block, None).unwrap();
        assert!(template(&core)
            .unwrap_err()
            .to_string()
            .contains("waiting for stake votes"));
        // Unlocking is enough to get it moving again.
        core.unlock(PASSWORD).unwrap();
        core.sync().unwrap();
        assert!(template(&core).is_ok());
    }

    #[test]
    fn restore_with_the_words() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;

        let new_dir = tempfile::tempdir().unwrap();
        let restored = core_in(new_dir.path());
        assert!(restored
            .restore_wallet("these are not recovery words", PASSWORD)
            .unwrap_err()
            .contains("12 or 24 words"));
        assert_eq!(AppCore::check_recovery_words(&words.join(" ")).unwrap(), 12);
        assert!(AppCore::check_recovery_words("abandon abandon").is_err());
        // Older 24-word phrases are still accepted (BIP-39 vector: all-zero
        // entropy).
        let old = ["abandon"; 23].join(" ") + " art";
        assert_eq!(AppCore::check_recovery_words(&old).unwrap(), 24);
        assert_eq!(AppCore::recovery_word_list().len(), 2048);
        restored
            .restore_wallet(&words.join(" "), "a new password")
            .unwrap();
        let status = restored.status().unwrap();
        // No quiz after a restore: typing the words proved the backup.
        assert!(status.unlocked && status.backup_confirmed);
        assert_eq!(restored.receive().unwrap().address, address);
    }

    /// The words on a printed page, as the holder would type them back.
    fn words_on_page(path: &str) -> String {
        let page = std::fs::read_to_string(path).unwrap();
        page.split("<li>")
            .skip(1)
            .map(|part| part.split("</li>").next().unwrap())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn family_recovery_on_paper() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        assert!(core.status().unwrap().family_available);
        // Hash locks are active from block 0 on the test networks.
        assert!(core.status().unwrap().swaps_live);
        // The market isn't open on any network yet (ADR 0103).
        assert!(!core.status().unwrap().market_open);
        assert_eq!(core.family_info().unwrap(), None);
        let folder = tempfile::tempdir().unwrap();
        let names: Vec<String> = ["Sam", "Ana", "Lee"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(core
            .make_family_pieces("wrong password", 2, 3, &names, folder.path())
            .unwrap_err()
            .contains("not right"));
        let files = core
            .make_family_pieces(PASSWORD, 2, 3, &names, folder.path())
            .unwrap();
        assert_eq!(files.len(), 3);
        assert!(files[0].ends_with("Keystead recovery piece 1 of 3 - for Sam.html"));
        // Together the pages are the phrase: only this user's account may
        // open them (pentest F-20; 0o600 on Unix, a user-only list on
        // Windows), whatever the folder allows.
        for file in &files {
            let private =
                keystead_wallet_core::private_file::is_private(std::path::Path::new(file));
            assert!(private.unwrap(), "{file}");
        }
        let pieces: Vec<String> = files.iter().map(|f| words_on_page(f)).collect();
        assert!(pieces.iter().all(|p| p.split_whitespace().count() == 20));

        let info = core.family_info().unwrap().unwrap();
        assert_eq!((info.threshold, info.count, info.files.len()), (2, 3, 3));
        assert!(info.holders.iter().all(|h| !h.given));
        core.mark_piece_given(1, true).unwrap();
        assert!(core.family_info().unwrap().unwrap().holders[1].given);

        // Practice: any two of this wallet's pieces match; one does not.
        assert_eq!(core.practice_family(&pieces[1..]), Ok(true));
        assert!(core.practice_family(&pieces[..1]).is_err());
        // Recovery rebuilds the very same words.
        assert_eq!(
            core.recover_from_family(&[pieces[2].clone(), pieces[0].clone()])
                .unwrap(),
            words
        );

        // Doing it again into the same folder never overwrites, and leaves
        // nothing half written.
        let before = std::fs::read_dir(folder.path()).unwrap().count();
        assert!(core
            .make_family_pieces(PASSWORD, 2, 3, &names, folder.path())
            .unwrap_err()
            .contains("already in that folder"));
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), before);

        // Deleting removes exactly the pages written.
        std::fs::write(folder.path().join("mine.txt"), "keep me").unwrap();
        assert_eq!(core.delete_family_files(), Ok(3));
        let left: Vec<_> = std::fs::read_dir(folder.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
        assert!(core.family_info().unwrap().unwrap().files.is_empty());

        // A failure part-way leaves no page behind: the second file name is
        // taken, so the first page written is removed again.
        let fresh = tempfile::tempdir().unwrap();
        std::fs::write(
            fresh
                .path()
                .join("Keystead recovery piece 2 of 3 - for Ana.html"),
            "someone else's file",
        )
        .unwrap();
        assert!(core
            .make_family_pieces(PASSWORD, 2, 3, &names, fresh.path())
            .is_err());
        assert_eq!(std::fs::read_dir(fresh.path()).unwrap().count(), 1);

        // Making new pieces keeps the old pages listed until deleted, and
        // a tracked file replaced by something else is left alone.
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = core
            .make_family_pieces(PASSWORD, 2, 3, &names, a.path())
            .unwrap();
        core.make_family_pieces(
            PASSWORD,
            3,
            5,
            &["P", "Q", "R", "S", "T"].map(String::from),
            b.path(),
        )
        .unwrap();
        assert_eq!(core.family_info().unwrap().unwrap().files.len(), 8);
        std::fs::write(&first[0], "not a page any more").unwrap();
        assert_eq!(core.delete_family_files(), Ok(7));
        assert!(std::path::Path::new(&first[0]).exists());
        assert!(core.family_info().unwrap().unwrap().files.is_empty());

        // Names with hidden characters are refused; so are too many pieces.
        let sneaky: Vec<String> = ["Sa\u{202E}m", "Ana", "Lee"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(core
            .make_family_pieces(PASSWORD, 2, 3, &sneaky, a.path())
            .is_err());
        assert!(core.practice_family(&vec![pieces[0].clone(); 6]).is_err());
        assert!(core
            .recover_from_family(&["x".repeat(1_001), pieces[1].clone()])
            .is_err());

        // Another wallet's pieces do not match this one.
        let other_dir = tempfile::tempdir().unwrap();
        let other = core_in(other_dir.path());
        let theirs = other.create_wallet(PASSWORD).unwrap();
        pass_quiz(&other, &theirs);
        let other_folder = tempfile::tempdir().unwrap();
        let their_files = other
            .make_family_pieces(PASSWORD, 2, 3, &names, other_folder.path())
            .unwrap();
        let their_pieces: Vec<String> = their_files
            .iter()
            .take(2)
            .map(|f| words_on_page(f))
            .collect();
        assert_eq!(core.practice_family(&their_pieces), Ok(false));
    }
    #[test]
    fn family_recovery_is_refused_on_mainnet() {
        let dir = tempfile::tempdir().unwrap();
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Mainnet.params()).unwrap();
        let core = AppCore::with_environment(
            Node::new(chain).unwrap(),
            dir.path().to_path_buf(),
            FAST,
            Arc::new(FixedEnvironment::default()),
        );
        assert!(!core.status().unwrap().family_available);
        // Hash locks are on from genesis, but swaps stay closed until the
        // release opens them (checklist 1.6): Swap is "Coming soon", and
        // the commands refuse too, not only the screen.
        assert!(!core.status().unwrap().swaps_live);
        assert_eq!(core.reserve_swap_keys(), Err(SWAPS_CLOSED.into()));
        let terms = SwapTerms {
            counter: 0,
            maker: true,
            give: Asset::Kstd,
            give_amount: "1".into(),
            get_amount: "0.0001".into(),
            their_key: String::new(),
            hash: None,
            our_timeout: 144,
            their_timeout: 900_000,
            get: Some(Asset::Btc),
        };
        assert_eq!(
            core.start_swap(&Yes, terms).map(|_| ()),
            Err(SWAPS_CLOSED.into())
        );
        let audited = |e: UserError| e.contains("independently audited");
        assert!(audited(core.family_info().unwrap_err()));
        assert!(audited(core.recover_from_family(&["a", "b"]).unwrap_err()));
        assert!(audited(core.practice_family(&["a", "b"]).unwrap_err()));
        assert!(audited(core.delete_family_files().unwrap_err()));
        assert!(audited(core.mark_piece_given(0, true).unwrap_err()));
        assert!(audited(
            core.make_family_pieces(PASSWORD, 2, 3, &[], dir.path())
                .unwrap_err()
        ));
    }

    #[test]
    fn scans_addresses_and_payment_links() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;
        let scan = |text: &str| {
            let (side, pixels) = scan::tests::frame(text, 3);
            core.scan_qr(side, side, &pixels)
        };
        // The Receive screen's own code, and the same address in upper case.
        assert_eq!(scan(&address).unwrap().unwrap().address, address);
        assert_eq!(
            scan(&address.to_uppercase()).unwrap().unwrap().address,
            address
        );
        // A payment link, read exactly like a pasted one.
        let link = core
            .payment_link(Some("2.5"), Some("Lunch"))
            .unwrap()
            .address;
        let request = scan(&link).unwrap().unwrap();
        assert_eq!(
            (request.amount.as_deref(), request.message.as_deref()),
            (Some("2.5"), Some("Lunch"))
        );
        // Anything else is refused without repeating it.
        let refused = scan("https://phish.example/claim").unwrap_err();
        assert!(refused.contains("not a Keystead address") && !refused.contains("phish"));
        let testnet =
            keystead_common::address::encode(Network::Testnet.params().hrp, &[7u8; 32]).unwrap();
        assert!(scan(&testnet)
            .unwrap_err()
            .contains("different Keystead network"));
        // No code in the frame: nothing yet, not an error.
        assert_eq!(core.scan_qr(40, 40, &[255; 1_600]), Ok(None));
        // Mixed case is not an address.
        let mixed = format!("{}{}", &address[..12], address[12..].to_uppercase());
        assert!(scan(&mixed).unwrap_err().contains("not a Keystead address"));
        // While a read is running, another frame is skipped, not queued.
        core.scanning.store(true, Ordering::SeqCst);
        assert_eq!(scan(&address), Ok(None));
        core.scanning.store(false, Ordering::SeqCst);
        assert_eq!(scan(&address).unwrap().unwrap().address, address);
    }
    #[test]
    fn payment_links_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;
        let made = core.payment_link(Some("2.5"), Some("Lunch")).unwrap();
        assert!(made.address.starts_with("keystead:"));
        assert!(!made.qr.is_empty());
        let read = core.read_payment_link(&made.address).unwrap();
        assert_eq!(read.address, address);
        assert_eq!(read.amount.as_deref(), Some("2.5"));
        assert_eq!(read.message.as_deref(), Some("Lunch"));
        assert_eq!(read.warning, None);
        // A note in the refund-and-support pattern is labelled (wallet-safety
        // Part 2); the payment still goes to review as any other.
        let scam = core
            .payment_link(Some("0.0001"), Some("Refund pending, call support"))
            .unwrap();
        let read = core.read_payment_link(&scam.address).unwrap();
        assert!(read.warning.unwrap().contains("words scammers use"));
        assert!(core.payment_link(Some("0"), None).is_err());
        assert!(core.payment_link(None, Some(&"x".repeat(81))).is_err());
        assert!(core
            .read_payment_link("bitcoin:abc")
            .unwrap_err()
            .contains("not a Keystead payment link"));
    }
    #[test]
    fn a_pool_link_is_signed_only_when_approved_and_verifies_as_the_pool_checks() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let ltc = Some("rltc1qexample".to_string());
        // Nothing to link without a coin turned on.
        assert!(core
            .sign_pool_link(&Yes, "rkstd1qpool", None, None)
            .unwrap_err()
            .contains("Turn on"));
        // Refused in the dialog: nothing signed. The dialog shows the
        // exact text, addresses and all.
        let no = No::default();
        assert!(core
            .sign_pool_link(&no, "rkstd1qpool", None, ltc.clone())
            .unwrap_err()
            .contains("nothing was linked"));
        assert!(no.0.borrow()[0].message.contains("Litecoin: rltc1qexample"));
        let pool = "rkstd1qpool";
        let signed = core.sign_pool_link(&Yes, pool, None, ltc.clone()).unwrap();
        // The pool's check: its own copy of the text, the mining address's
        // lock, this network's magic.
        let message = keystead_wallet_core::message::pool_payout_addresses(
            "regtest",
            pool,
            &signed.address,
            None,
            ltc.as_deref(),
            signed.time,
        );
        let lock = LockHash(address::decode(core.params.hrp, &signed.address).unwrap());
        assert!(keystead_wallet_core::message::verify(
            core.params.magic,
            &lock,
            &message,
            &signed.signature
        ));
        // Changed addresses don't verify under it.
        let other = keystead_wallet_core::message::pool_payout_addresses(
            "regtest",
            pool,
            &signed.address,
            Some("bcrt1qthief"),
            ltc.as_deref(),
            signed.time,
        );
        assert!(!keystead_wallet_core::message::verify(
            core.params.magic,
            &lock,
            &other,
            &signed.signature
        ));
        // Nor at another pool (re-review, L3).
        let elsewhere = keystead_wallet_core::message::pool_payout_addresses(
            "regtest",
            "rkstd1qotherpool",
            &signed.address,
            None,
            ltc.as_deref(),
            signed.time,
        );
        assert!(!keystead_wallet_core::message::verify(
            core.params.magic,
            &lock,
            &elsewhere,
            &signed.signature
        ));
        assert!(no.0.borrow()[0].message.contains("Pool: rkstd1qpool"));
    }

    #[test]
    fn sign_and_verify_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;
        // The page alone can't get a signature (pentest F-17): the user
        // approves the exact text outside it, and hidden characters in it
        // are pointed out.
        let no = No::default();
        assert!(core
            .sign_message(&no, &address, "I owe you\u{202E} nothing")
            .unwrap_err()
            .contains("nothing was signed"));
        {
            let asked = no.0.borrow();
            assert_eq!(asked.len(), 1);
            assert!(asked[0].message.contains(&address));
            assert!(asked[0]
                .message
                .contains("\u{201C}I owe you nothing\u{201D}"));
            assert!(asked[0].message.contains("hidden or control characters"));
            assert_eq!(asked[0].accept, "Sign");
        }
        // Something it would refuse anyway is refused before anyone is
        // asked.
        assert!(core.sign_message(&no, &address, "").is_err());
        assert_eq!(no.0.borrow().len(), 1);
        let signature = core.sign_message(&Yes, &address, "I own this.").unwrap();
        assert_eq!(
            core.verify_message(&address, "I own this.", &signature),
            Ok(true)
        );
        assert_eq!(
            core.verify_message(&address, "I own that.", &signature),
            Ok(false)
        );
        assert!(core
            .verify_message("nonsense", "I own this.", &signature)
            .is_err());
        // Someone else's address cannot be signed for.
        let other = tempfile::tempdir().unwrap();
        let stranger = core_in(other.path());
        let theirs = stranger.create_wallet(PASSWORD).unwrap();
        pass_quiz(&stranger, &theirs);
        let their_address = stranger.receive().unwrap().address;
        assert!(core
            .sign_message(&Yes, &their_address, "mine now")
            .unwrap_err()
            .contains("does not belong"));
        // Verifying works with the wallet locked.
        core.lock_wallet();
        assert_eq!(
            core.verify_message(&address, "I own this.", &signature),
            Ok(true)
        );
        assert!(core.sign_message(&Yes, &address, "x").is_err());
    }
    fn item(txid: &str, time: u64, kind: &str, confirmations: u64) -> HistoryItem {
        HistoryItem {
            txid: txid.to_string(),
            outgoing: kind == "out",
            amount: Some("4.2".to_string()),
            to_self: false,
            fee: None,
            time,
            confirmations,
            mined: kind == "mined",
            staking_reward: false,
            votes: None,
            inheritance: false,
            possibly_cancelled: false,
            is_final: false,
            blocks_until_spendable: 0,
            staking: None,
        }
    }

    fn snapshot<'a>(
        history: &'a [HistoryItem],
        scheduled: &'a [ScheduledItem],
        preferences: Preferences,
    ) -> Snapshot<'a> {
        Snapshot {
            history,
            scheduled,
            pending: None,
            paused: false,
            now: 1_000,
            preferences,
            seen_until: Some(100),
        }
    }

    fn titles(found: &[(NoticeKind, String, String)]) -> Vec<&str> {
        found.iter().map(|(_, title, _)| title.as_str()).collect()
    }

    #[test]
    fn notices_tell_each_event_once() {
        let prefs = Preferences::default();
        let mut watch = Watch::default();
        // At unlock: what came in after the last session is summed up once.
        let old = [
            item("a", 50, "in", 9),
            item("b", 150, "in", 3),
            item("c", 160, "in", 2),
        ];
        let found = detect(&mut watch, &snapshot(&old, &[], prefs));
        assert_eq!(found.len(), 1);
        assert!(found[0].2.contains("2 payments"));
        // Nothing new: nothing told.
        assert!(detect(&mut watch, &snapshot(&old, &[], prefs)).is_empty());

        // A new payment on its way, then the same one confirmed: told once,
        // with no amount unless the user asked for amounts.
        let mut now = old.to_vec();
        now.push(item("d", 200, "in", 0));
        let found = detect(&mut watch, &snapshot(&now, &[], prefs));
        assert_eq!(titles(&found), ["Payment on its way"]);
        assert!(!found[0].2.contains("4.2"));
        now[3].confirmations = 1;
        assert!(detect(&mut watch, &snapshot(&now, &[], prefs)).is_empty());

        // Own payments and (by default) rewards are not told.
        now.push(item("e", 210, "out", 0));
        now.push(item("f", 220, "mined", 1));
        assert!(detect(&mut watch, &snapshot(&now, &[], prefs)).is_empty());
        let loud = Preferences {
            notify_rewards: true,
            notify_amounts: true,
            ..prefs
        };
        now.push(item("g", 230, "mined", 1));
        now.push(item("h", 240, "in", 1));
        let found = detect(&mut watch, &snapshot(&now, &[], loud));
        assert_eq!(titles(&found), ["Reward earned", "Money received"]);
        assert!(found[1].2.contains("4.2 KSTD"));

        // Turned off: money received is not told.
        let quiet = Preferences {
            notify_received: false,
            ..prefs
        };
        now.push(item("i", 250, "in", 1));
        assert!(detect(&mut watch, &snapshot(&now, &[], quiet)).is_empty());
    }

    #[test]
    fn security_notices_cannot_be_switched_off() {
        let quiet = Preferences {
            notify_received: false,
            notify_rewards: false,
            ..Preferences::default()
        };
        let mut watch = Watch::default();
        let ready = [ScheduledItem {
            id: 7,
            address: String::new(),
            amount: "600".into(),
            ready_at: 900,
            ready: true,
        }];
        let mut s = snapshot(&[], &ready, quiet);
        s.pending = Some(5_000);
        s.paused = true;
        let found = detect(&mut watch, &s);
        assert_eq!(
            titles(&found),
            [
                "A scheduled payment is ready",
                "Safety settings are being made looser",
                "Sending is paused for a day"
            ]
        );
        assert!(found
            .iter()
            .all(|(kind, _, _)| *kind == NoticeKind::Security));
        assert!(detect(&mut watch, &s).is_empty(), "told once");

        // Cancelled before it took effect: no "now in effect".
        s.pending = None;
        assert!(detect(&mut watch, &s).is_empty());
        // Requested again, then taking effect.
        s.pending = Some(5_000);
        assert_eq!(detect(&mut watch, &s).len(), 1);
        s.pending = None;
        s.now = 5_000;
        assert_eq!(
            titles(&detect(&mut watch, &s)),
            ["Looser safety settings are now in effect"]
        );
        // A new pause after the old one ended is told again.
        s.paused = false;
        assert!(detect(&mut watch, &s).is_empty());
        s.paused = true;
        assert_eq!(
            titles(&detect(&mut watch, &s)),
            ["Sending is paused for a day"]
        );
    }

    #[test]
    fn notices_from_the_wallet_and_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        // First check: nothing to tell for a new wallet.
        assert!(core.check_events().unwrap().is_empty());
        // Rewards are off by default; a looser change is always told.
        core.dev_mine(1).unwrap();
        core.sync().unwrap();
        assert!(core.check_events().unwrap().is_empty());
        core.change_safety(None, Some("500"), Some(PASSWORD))
            .unwrap();
        let told = core.check_events().unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].kind, NoticeKind::Security);
        assert_eq!(core.notices().len(), 1);
        assert!(!core.notices()[0].read);
        core.mark_notices_read();
        assert!(core.notices()[0].read);
        // Locking clears the list; a new session starts from what was seen.
        core.lock_wallet();
        assert!(core.notices().is_empty());
        core.unlock(PASSWORD).unwrap();
        let again = core.check_events().unwrap();
        assert_eq!(
            again.len(),
            1,
            "the pending change is told again in a new session"
        );
    }
    #[test]
    fn exports_a_kstd_miner_config() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;
        let text = core.miner_config(Some(2)).unwrap();
        assert!(text.contains(&format!("address = \"{address}\"")));
        assert!(text.contains("network = \"regtest\""));
        assert!(text.contains("threads = 2"));
        core.lock_wallet();
        assert!(core.miner_config(None).is_err());
    }

    #[test]
    fn badge_survives_a_block_or_two_of_scanning() {
        assert!(just_behind(100, 100));
        assert!(just_behind(99, 100));
        assert!(just_behind(98, 100));
        assert!(!just_behind(97, 100));
        // Ahead of the chain, or nothing scanned yet: not ready.
        assert!(!just_behind(101, 100));
        assert!(!just_behind(0, 1));
    }

    #[test]
    fn connection_states() {
        let now = 1_800_000_000;
        let state = |network, peers, last, wallet, chain| {
            connection_state(network, peers, last, now, wallet, chain)
        };
        assert_eq!(state(Network::Testnet, 0, now, 5, 5), Connection::Offline);
        assert_eq!(
            state(Network::Testnet, 3, now - 31 * 60, 5, 5),
            Connection::Stuck
        );
        assert_eq!(
            state(Network::Testnet, 3, now - 60, 4, 5),
            Connection::Syncing
        );
        assert_eq!(state(Network::Testnet, 3, now - 60, 5, 5), Connection::Ok);
        // A wallet ahead of the chain (the built-in node catching up after
        // light mode) is not ready either.
        assert_eq!(
            state(Network::Testnet, 3, now - 60, 6, 5),
            Connection::Syncing
        );
        // Regtest has no peers and no steady blocks; that is normal there.
        assert_eq!(state(Network::Regtest, 0, 0, 5, 5), Connection::Ok);
    }

    /// A node for light-mode tests, listening on a free local port.
    fn network_node() -> (Arc<Node>, std::net::SocketAddr) {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
        (node, addr)
    }

    fn mine_on(node: &Arc<Node>, count: u32, finder: LockHash) {
        for _ in 0..count {
            let mut block = keystead_node::work::template(node, finder).unwrap();
            mine(&mut block.header, node.params).unwrap();
            node.submit_block(&block, None).unwrap();
        }
    }

    /// Gives `to` every block `from` has that it lacks.
    fn copy_blocks(from: &Arc<Node>, to: &Arc<Node>) {
        let start = lock(&to.chain).height() + 1;
        let end = lock(&from.chain).height();
        for height in start..=end {
            let block = {
                let chain = lock(&from.chain);
                let hash = chain.hash_at(height).unwrap();
                chain.block(&hash).unwrap().unwrap()
            };
            to.submit_block(&block, None).unwrap();
        }
    }

    fn light_core(dir: &std::path::Path, nodes: Vec<std::net::SocketAddr>) -> AppCore {
        let headers = keystead_light::HeaderChain::in_memory(Network::Regtest.params()).unwrap();
        AppCore::light(
            Arc::new(LightSource::new(headers, nodes)),
            Network::Regtest.params(),
            dir.to_path_buf(),
            FAST,
        )
    }

    /// ADR 0095: the address book, own addresses with labels and stake
    /// names, through the app's commands.
    #[test]
    fn names_and_labels_through_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let sam = address::encode(core.params.hrp, &[1; 32]).unwrap();
        assert_eq!(core.save_contact(&sam, " Sam ").unwrap().name, "Sam");
        assert_eq!(core.address_book().unwrap().len(), 1);
        assert!(core.save_contact("rkstd1nonsense", "Pat").is_err());

        let current = core.receive().unwrap().address;
        let rent = core.new_address("Rent").unwrap();
        assert_ne!(rent.address, current);
        assert!(!rent.qr.is_empty());
        let mine = core.own_addresses().unwrap();
        assert!(mine
            .iter()
            .any(|a| a.address == rent.address && a.label.as_deref() == Some("Rent")));
        assert!(mine.iter().any(|a| a.address == current && a.current));
        assert_eq!(
            core.own_address_info(&rent.address).unwrap().address,
            rent.address
        );
        // Someone else's address is never shown as ours.
        assert!(core.own_address_info(&sam).is_err());
        assert!(core.set_address_label(&sam, "Mine?").is_err());

        assert!(core.set_stake_name("not a stake", "Holiday").is_err());
        core.set_stake_name(&format!("{}:0", "ab".repeat(32)), "Holiday")
            .unwrap();
        core.remove_contact(&sam).unwrap();
        assert!(core.address_book().unwrap().is_empty());
    }

    /// The offline banner's Try again (ux-guide §6): the page can't make
    /// the node dial over and over, however often it asks.
    #[test]
    fn try_again_dials_at_most_once_in_ten_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert!(core.try_again());
        assert!(!core.try_again());
        let now = unix_now();
        core.tried_at
            .store(now - TRY_AGAIN_SECS + 1, Ordering::SeqCst);
        assert!(!core.try_again());
        core.tried_at.store(now - TRY_AGAIN_SECS, Ordering::SeqCst);
        assert!(core.try_again());
    }

    /// ADR 0096, full mode: the shares worked out here, every block counted
    /// in its lane, and the lanes cached until the tip moves.
    #[test]
    fn the_overview_carries_the_network_strip() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(30).unwrap();
        core.sync().unwrap();
        let overview = core.overview().unwrap();
        // Up to date on the built-in node: its own check.
        assert_eq!(overview.balance_check, Some(BalanceCheck::OwnNode));
        let strip = overview.network.unwrap();
        assert_eq!(strip.shares_from, Figures::Verified);
        assert_eq!(strip.staked_share_bp, Some(0));
        assert_eq!(strip.voting_share_bp, Some(0));
        assert_eq!(
            strip
                .lanes
                .iter()
                .map(|l| l.blocks_of_last_100)
                .sum::<u32>(),
            30
        );
        let (_, tip, _) = core.chain_tip().unwrap();
        assert_eq!(lock(&core.lane_cache).as_ref().unwrap().0, tip);
        core.dev_mine(1).unwrap();
        let strip = core.overview().unwrap().network.unwrap();
        assert_eq!(
            strip
                .lanes
                .iter()
                .map(|l| l.blocks_of_last_100)
                .sum::<u32>(),
            31
        );
    }

    #[test]
    fn the_full_history_is_saved_here_and_never_cut_silently() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(12).unwrap();
        core.sync().unwrap();
        let shown = core.history(500).unwrap();
        assert!(!shown.is_empty());

        let path = dir.path().join("history.csv");
        let saved = core.export_history_csv(&path).unwrap();
        assert_eq!(
            (saved.file.as_str(), saved.rows),
            ("history.csv", shown.len())
        );
        assert_eq!(saved.complete_from, None);
        // Coins that aren't on say so, by name.
        assert!(saved.left_out.iter().any(|w| w.starts_with("Bitcoin: ")));
        assert!(saved.left_out.iter().any(|w| w.starts_with("Litecoin: ")));
        let file = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = file.trim_end().split("\r\n").collect();
        assert_eq!(lines[0], history_csv::HEADER);
        assert_eq!(lines.len(), shown.len() + 1);
        assert!(lines[1..]
            .iter()
            .all(|l| l.contains(",KSTD,mining reward,")));

        // Past the bound, the screen is told how far back the file goes.
        let saved = core.export_history_bounded(&path, 5).unwrap();
        assert_eq!(saved.rows, 5);
        let oldest_kept = shown[4].time;
        assert_eq!(
            saved.complete_from.as_deref(),
            Some(&history_csv::utc(oldest_kept)[..10])
        );
        let file = std::fs::read_to_string(&path).unwrap();
        assert_eq!(file.trim_end().split("\r\n").count(), 6);
    }

    #[test]
    fn the_explorer_reads_the_built_in_node() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        core.dev_mine(30).unwrap();

        let summary = core.explorer_summary().unwrap();
        assert!(!summary.light);
        assert_eq!(summary.figures, Figures::Verified);
        assert_eq!(summary.cap, "21000000");
        // Issued so far, by the node's own count.
        assert!(summary.issued.as_deref().is_some_and(|i| i != "0"));
        assert!(summary.dev_fund.is_some());
        let interval = core.params.halving_interval;
        assert_eq!(summary.next_halving_height, (30 / interval + 1) * interval);
        assert!(summary.next_halving_about.starts_with("about "));
        assert_eq!(summary.lane_share.len(), 4);
        assert!((97..=100).contains(&summary.lane_share.iter().map(|l| l.percent).sum::<u32>()));

        // Newest first, capped, genesis left out; no votes while voting
        // isn't in force, and nothing final yet.
        let listed = core.explorer_blocks(None, 500).unwrap();
        assert!(!listed.light);
        assert_eq!(listed.blocks.len(), 30);
        assert_eq!(listed.blocks[0].height, 30);
        assert_eq!(listed.blocks[29].height, 1);
        assert!(listed.blocks.iter().all(|b| {
            b.votes.is_none()
                && b.status == explorer::Status::Confirming
                && b.source.is_some_and(|s| s.starts_with("Native"))
        }));
        let older = core.explorer_blocks(Some(11), 5).unwrap();
        assert_eq!(
            older.blocks.iter().map(|b| b.height).collect::<Vec<_>>(),
            [10, 9, 8, 7, 6]
        );

        // Search, read in Rust.
        let five = core.explorer_lookup("5").unwrap().block.unwrap();
        assert_eq!(five.height, 5);
        assert_eq!(
            core.explorer_lookup(&five.hash).unwrap().block,
            Some(five.clone())
        );
        assert_eq!(core.explorer_lookup("#5").unwrap().block, Some(five));
        let no_block = core.explorer_lookup(&"ab".repeat(32)).unwrap();
        assert_eq!(no_block.block, None);
        assert!(no_block.message.unwrap().contains("address index"));
        let address = core.receive().unwrap().address;
        assert!(core
            .explorer_lookup(&address)
            .unwrap()
            .message
            .unwrap()
            .contains("address index"));
        assert!(core.explorer_lookup("999").unwrap().block.is_none());
        assert!(core.explorer_lookup("0").unwrap().block.is_none());
        let long = core.explorer_lookup(&"1".repeat(101)).unwrap();
        assert_eq!(long.message.as_deref(), Some("That search is too long."));
        assert!(core.explorer_lookup("<b>hi</b>").unwrap().block.is_none());
    }

    #[test]
    fn light_mode_runs_the_wallet_through_other_nodes() {
        let (a, a_addr) = network_node();
        let (b, b_addr) = network_node();
        let dir = tempfile::tempdir().unwrap();
        let core = light_core(dir.path(), vec![a_addr]);
        assert!(core.is_light());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        assert_eq!(core.status().unwrap().mode, "light");
        let address = core.receive().unwrap().address;
        let home = LockHash(address::decode(Network::Regtest.params().hrp, &address).unwrap());
        mine_on(&a, 101, home);
        copy_blocks(&a, &b);

        core.sync().unwrap();
        let overview = core.overview().unwrap();
        assert_eq!(overview.mode, "light");
        assert_eq!(overview.balance, "349.56549652"); // 101 x 3.46104452
        assert_eq!((overview.wallet_height, overview.chain_height), (101, 101));
        assert_eq!(overview.connection, Connection::Ok);
        assert_eq!(overview.peers, 1);
        // One node's word is not enough for the chain-wide figures.
        assert_eq!(overview.figures, Figures::Unavailable);
        assert_eq!(overview.liquidity_pool_total, None);
        assert_eq!(overview.staking_apr, None);

        // The Explorer from the headers the client checked: lanes and
        // status, never a source or vote count it can't check.
        let summary = core.explorer_summary().unwrap();
        assert!(summary.light);
        assert_eq!(
            (summary.issued.as_deref(), summary.figures),
            (None, Figures::Unavailable)
        );
        let listed = core.explorer_blocks(None, 500).unwrap();
        assert!(listed.light);
        assert_eq!(listed.blocks.len(), explorer::MAX_BLOCKS as usize);
        assert_eq!(listed.blocks[0].height, 101);
        assert!(listed
            .blocks
            .iter()
            .all(|b| b.source.is_none() && b.votes.is_none()));
        let found = core.explorer_lookup("#101").unwrap().block.unwrap();
        assert_eq!(
            core.explorer_lookup(&found.hash).unwrap().block,
            Some(found)
        );

        // What needs the built-in node says so plainly.
        for refused in [
            core.miner_start(None, false).map(|_| ()),
            core.prepare_stake("10").map(|_| ()),
            core.rpc_console("getblockchaininfo").map(|_| ()),
            core.dev_mine(1).map(|_| ()),
        ] {
            assert_eq!(refused.unwrap_err(), NEEDS_FULL_NODE);
        }
        let staking = core.staking_info().unwrap();
        assert!(!staking.can_stake);
        assert_eq!(staking.figures, Figures::Unavailable);
        let info = core.node_info().unwrap();
        assert_eq!(info.mode, "light");
        assert_eq!(info.peers.len(), 1);
        assert_eq!(info.peers[0].address, a_addr.to_string());
        // The node's kept key, as the connection proved it (ADR 0040).
        assert_eq!(info.peers[0].key, node_tab::fingerprint(&a.public_key()));
        assert_eq!(info.own_key, None);
        // Pinned on first use, and unchanged (ADR 0043): nothing to trust.
        assert!(info.key_changed_nodes.is_empty());
        assert_eq!(core.overview().unwrap().key_changed_nodes, 0);
        assert!(core
            .trust_node_key(&Yes, &a_addr.to_string(), &info.peers[0].key)
            .unwrap_err()
            .contains("isn't one whose key changed"));
        assert_eq!(info.waiting_transactions, None);
        assert!(info.banned_nodes.is_empty() && info.uncertain_blocks == 0);
        // The client's own stake checking (header-v4 §4): from genesis, on
        // the chain it checked, nothing waiting.
        let check = info.stake_check.clone().unwrap();
        assert_eq!((check.label, check.branch), ("verified", "up_to_date"));
        // The same on the overview, for the always-visible status.
        assert_eq!(core.overview().unwrap().stake_check, Some(check.clone()));
        assert_eq!(check.approval, None);
        assert_eq!(check.upgrade_from, None);
        assert!(!check.checkpoint_outdated);
        assert_eq!(check.started_from, None);
        // Nothing to approve.
        assert!(core.approve_light_fork(&Yes, "00", "00").is_err());

        // Sending goes out through the nodes, and confirms.
        let to = LockHash([7; 32]);
        let to_address = address::encode(Network::Regtest.params().hrp, &to.0).unwrap();
        core.prepare_send(&to_address, "1.5").unwrap();
        let txid = core.confirm_send(&Yes).unwrap();
        let id: Hash256 = txid.parse().unwrap();
        wait_until("the payment to reach the node", || {
            lock(&a.mempool).contains(&id)
        });
        mine_on(&a, 1, LockHash([9; 32]));
        // The node announces the block from each peer's own send queue
        // (pentest F-10), so it may land just after `mine_on` returns.
        wait_until("the payment to confirm", || {
            core.sync().unwrap();
            core.history(5).unwrap()[0].confirmations == 1
        });
        let history = core.history(5).unwrap();
        assert_eq!(
            (history[0].txid.as_str(), history[0].confirmations),
            (txid.as_str(), 1)
        );
        assert!(!history[0].possibly_cancelled);
        let raw = core.raw_transaction(&txid).unwrap().unwrap();
        assert_eq!(raw.txid, txid);

        // With two nodes agreeing, the figures show, marked as their word.
        copy_blocks(&a, &b);
        let two_dir = tempfile::tempdir().unwrap();
        let two = light_core(two_dir.path(), vec![a_addr, b_addr]);
        two.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        two.sync().unwrap();
        let overview = two.overview().unwrap();
        assert_eq!(overview.figures, Figures::Nodes);
        assert_eq!(
            overview.liquidity_pool_total,
            Some(Amount::from_units(a.chain_stats().unwrap().lp_units).to_kstd_string())
        );
        assert_eq!(overview.staking_apr.as_deref(), Some("0.00"));
        assert_eq!(overview.peers, 2);
        // ADR 0096: the shares as the two nodes agreed (nothing staked), and
        // the lanes from the headers this wallet checked itself.
        // The balance is this wallet's own check, whatever the figures'
        // source: never "not checked".
        assert_eq!(overview.balance_check, Some(BalanceCheck::LightChecked));
        let strip = overview.network.unwrap();
        assert_eq!(strip.shares_from, Figures::Nodes);
        assert_eq!(strip.staked_share_bp, Some(0));
        assert_eq!(strip.voting_share_bp, Some(0));
        assert_eq!(strip.lanes.len(), 4);
        assert!(strip.lanes.iter().any(|l| l.blocks_of_last_100 > 0));
    }

    #[test]
    fn connection_settings_are_saved_beside_the_wallet_folder() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        assert_eq!(core.status().unwrap().mode, "full");
        assert_eq!(core.connection_settings(), ConnectionSettings::default());
        // Allowed before a wallet exists: the first-run choice comes first.
        let chosen = ConnectionSettings {
            mode: Mode::Light,
            nodes: vec!["127.0.0.1:39333".into()],
            accept_connections: false,
            upnp_off: false,
            count_in_stats: true,
        };
        // Review M4: only once the user approves the nodes chosen.
        let no = No::default();
        assert!(core.set_connection_settings(&no, chosen.clone()).is_err());
        assert!(no.0.borrow()[0].message.contains("127.0.0.1:39333"));
        assert!(!dir.path().join("connection.json").exists());
        assert_eq!(
            core.set_connection_settings(&Yes, chosen.clone()).unwrap(),
            chosen
        );
        assert!(dir.path().join("connection.json").exists());
        assert_eq!(core.connection_settings(), chosen);
        // It applies at the next start: the running mode is unchanged.
        assert_eq!(core.status().unwrap().mode, "full");
        assert!(core
            .set_connection_settings(
                &Yes,
                ConnectionSettings {
                    mode: Mode::Light,
                    nodes: Vec::new(),
                    accept_connections: false,
                    upnp_off: false,
                    count_in_stats: true,
                }
            )
            .is_err());
        assert_eq!(core.connection_settings(), chosen);
        // The settings already saved, or the defaults, loosen nothing: no
        // question. Listening for other nodes is asked, and said.
        let never = No::default();
        core.set_connection_settings(&never, chosen.clone())
            .unwrap();
        let listening = ConnectionSettings {
            accept_connections: true,
            ..ConnectionSettings::default()
        };
        assert!(core.set_connection_settings(&never, listening).is_err());
        assert!(never.0.borrow()[0].message.contains("becomes public"));
        // The router port is said too (ADR 0113), unless turned off.
        assert!(never.0.borrow()[0].message.contains("open a port"));
        let no_router = ConnectionSettings {
            accept_connections: true,
            upnp_off: true,
            ..ConnectionSettings::default()
        };
        let quiet = No::default();
        assert!(core.set_connection_settings(&quiet, no_router).is_err());
        assert!(!quiet.0.borrow()[0].message.contains("open a port"));
        // ADR 0086 item 11: the defaults are asked too when they would
        // leave light mode and drop the saved list.
        assert!(core
            .set_connection_settings(&never, ConnectionSettings::default())
            .is_err());
        assert_eq!(never.0.borrow().len(), 2);
        assert!(never.0.borrow()[1]
            .message
            .contains("Stop using these saved nodes: 127.0.0.1:39333."));
        assert_eq!(core.connection_settings(), chosen);
        core.set_connection_settings(&Yes, ConnectionSettings::default())
            .unwrap();
        assert_eq!(core.connection_settings(), ConnectionSettings::default());
        // Saved already: no question.
        core.set_connection_settings(&never, ConnectionSettings::default())
            .unwrap();
        assert_eq!(never.0.borrow().len(), 2);

        // Full mode with a list: dropping one node is asked, even though
        // nothing else changes and it leaves no light mode.
        let two = ConnectionSettings {
            mode: Mode::Full,
            nodes: vec!["192.0.2.7:39333".into(), "192.0.2.8:39333".into()],
            accept_connections: false,
            upnp_off: false,
            count_in_stats: true,
        };
        core.set_connection_settings(&Yes, two.clone()).unwrap();
        let one = ConnectionSettings {
            nodes: vec!["192.0.2.7:39333".into()],
            ..two.clone()
        };
        let asked = No::default();
        assert!(core.set_connection_settings(&asked, one).is_err());
        assert!(asked.0.borrow()[0]
            .message
            .contains("Stop using these saved nodes: 192.0.2.8:39333."));
        assert_eq!(core.connection_settings(), two);
    }

    /// Review M4: turning finality signing on is approved by the user, not
    /// the page alone; turning it off asks nothing.
    #[test]
    fn turning_finality_signing_on_needs_the_users_approval() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let no = No::default();
        core.set_finality_signing(&no, false).unwrap();
        assert_eq!(core.staking_info().unwrap().finality_signing, "off");
        assert!(core.set_finality_signing(&no, true).is_err());
        assert_eq!(no.0.borrow().len(), 1);
        assert_eq!(no.0.borrow()[0].accept, "Turn on");
        assert_eq!(core.staking_info().unwrap().finality_signing, "off");
        core.set_finality_signing(&Yes, true).unwrap();
        assert_ne!(core.staking_info().unwrap().finality_signing, "off");
    }

    #[test]
    fn block_counts_are_said_in_words() {
        assert_eq!(about_blocks(31, 60), "about 31 minutes");
        assert_eq!(about_blocks(1, 60), "about 1 minute");
        assert_eq!(about_blocks(1440, 60), "about 24 hours");
        assert_eq!(about_blocks(4320, 60), "about 3 days");
    }

    /// ADR 0086 item 11: after a cancel, the app asks nothing for a while
    /// and says why; a request while a dialog is open is refused.
    #[test]
    fn approvals_pause_after_a_cancel_and_come_one_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut core = core_in(dir.path());
        core.approvals = ApprovalGate::new(approval::FIRST_PAUSE);
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);

        // Asked inside an open approval: refused without a second dialog.
        struct Nested<'a>(
            &'a AppCore,
            std::cell::RefCell<Option<Result<(), UserError>>>,
        );
        impl Approver for Nested<'_> {
            fn approve(&self, _: &Approval) -> Result<bool, UserError> {
                *self.1.borrow_mut() = Some(self.0.set_finality_signing(&Yes, true));
                Ok(true)
            }
        }
        let nested = Nested(&core, std::cell::RefCell::new(None));
        core.set_finality_signing(&nested, true).unwrap();
        assert_eq!(
            nested.1.into_inner(),
            Some(Err(approval::ONE_AT_A_TIME.to_string()))
        );
        // Turning it off asks nothing, so the pause doesn't apply.
        core.set_finality_signing(&No::default(), false).unwrap();

        // Cancelled: the next request is refused, saying for how long, and
        // never reaches the dialog.
        let no = No::default();
        assert!(core.set_finality_signing(&no, true).is_err());
        let asked = No::default();
        assert_eq!(
            core.set_finality_signing(&asked, true),
            Err("Approval paused for 5 seconds after a cancelled request.".into())
        );
        assert!(asked.0.borrow().is_empty());
        assert_eq!(core.staking_info().unwrap().finality_signing, "off");
    }

    /// Review of F-27: past [`keystead_wallet_core::wallet::LOOKAHEAD`]
    /// unpaid chat payment requests, a payment to a later request's address
    /// was out of a restore's sight. Now unpaid requests stop opening new
    /// addresses well before that, and a restore from the words finds a
    /// payment to the last one given.
    #[test]
    fn a_payment_to_the_last_of_many_unpaid_requests_survives_a_restore() {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let on_node = |dir: &std::path::Path| {
            AppCore::with_environment(
                node.clone(),
                dir.to_path_buf(),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let (payer, payee) = (on_node(dirs[0].path()), on_node(dirs[1].path()));
        let words = payer.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payer, &words);
        let payee_words = payee.create_wallet(PASSWORD).unwrap();
        pass_quiz(&payee, &payee_words);
        payer.dev_mine(101).unwrap();
        let lookahead = usize::try_from(keystead_wallet_core::wallet::LOOKAHEAD).unwrap();
        let mut last = String::new();
        for _ in 0..lookahead * 2 {
            last = payee
                .with_wallet(|active| active.wallet.request_address().map_err(say))
                .unwrap()
                .address;
        }
        payer.prepare_send(&last, "3").unwrap();
        let txid = payer.confirm_send(&Yes).unwrap();
        payer.dev_mine(1).unwrap();
        payee.sync().unwrap();
        assert!(payee.transaction_details(&txid).unwrap().is_some());
        let restored = on_node(dirs[2].path());
        restored
            .restore_wallet(&payee_words.join(" "), PASSWORD)
            .unwrap();
        restored.sync().unwrap();
        let found = restored.transaction_details(&txid).unwrap().unwrap();
        assert_eq!(found.amount.as_deref(), Some("3"));
    }

    /// Back in full-node mode after light mode, the built-in node may not
    /// yet have the blocks the wallet already checked. The wallet waits for
    /// it rather than rolling back to where the node is.
    #[test]
    fn the_wallet_waits_for_a_node_that_is_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = core_in(dir.path());
        let words = first.create_wallet(PASSWORD).unwrap();
        pass_quiz(&first, &words);
        first.dev_mine(5).unwrap();
        let ahead = Arc::clone(first.node().unwrap());
        first.lock_wallet();
        drop(first);

        // The same wallet over a new, empty node.
        let core = core_in(dir.path());
        core.unlock(PASSWORD).unwrap();
        core.sync().unwrap();
        let overview = core.overview().unwrap();
        assert_eq!((overview.wallet_height, overview.chain_height), (5, 0));
        assert_eq!(overview.connection, Connection::Syncing);
        assert_eq!(overview.balance, "17.3052226"); // 5 x 3.46104452, kept
        let to = address::encode(Network::Regtest.params().hrp, &[7; 32]).unwrap();
        assert!(core
            .prepare_send(&to, "1")
            .unwrap_err()
            .contains("still catching up"));

        // Once the node has caught up, all is as before.
        copy_blocks(&ahead, core.node().unwrap());
        core.sync().unwrap();
        let overview = core.overview().unwrap();
        assert_eq!((overview.wallet_height, overview.chain_height), (5, 5));
        assert_eq!(overview.connection, Connection::Ok);
        assert_eq!(overview.balance, "17.3052226");
    }

    /// A home miner's hundreds of rewards: the overview suggests combining
    /// them, and combining is shown and confirmed like a payment that
    /// stays in the wallet (ADR 0035).
    #[test]
    fn many_small_coins_are_combined_like_a_payment_to_yourself() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let address = core.receive().unwrap().address;
        let home = LockHash(address::decode(Network::Regtest.params().hrp, &address).unwrap());
        mine_on(core.node().unwrap(), 620, home);
        core.sync().unwrap();
        assert!(core.overview().unwrap().combine_suggested);

        let preview = core.prepare_combine().unwrap();
        assert_eq!(preview.combines, 500);
        assert!(!preview.new_recipient && !preview.needs_wait);
        let txid = core.confirm_send(&Yes).unwrap();
        mine_on(core.node().unwrap(), 1, LockHash([9; 32]));
        core.sync().unwrap();
        assert!(!core.overview().unwrap().combine_suggested);
        let row = core
            .history(5)
            .unwrap()
            .into_iter()
            .find(|h| h.txid == txid)
            .unwrap();
        assert!(row.to_self);
        assert_eq!(row.amount, Some(preview.amount));
    }

    /// A node at or past the wallet's height without the wallet's last
    /// block (it was orphaned, or the chain was replaced) is followed at
    /// once: waiting would never end.
    #[test]
    fn the_wallet_follows_a_node_that_went_another_way() {
        let dir = tempfile::tempdir().unwrap();
        let first = core_in(dir.path());
        let words = first.create_wallet(PASSWORD).unwrap();
        pass_quiz(&first, &words);
        first.dev_mine(5).unwrap();
        first.lock_wallet();
        drop(first);

        let core = core_in(dir.path());
        core.unlock(PASSWORD).unwrap();
        mine_on(core.node().unwrap(), 6, LockHash([3; 32]));
        core.sync().unwrap();
        let overview = core.overview().unwrap();
        assert_eq!((overview.wallet_height, overview.chain_height), (6, 6));
        assert_eq!(overview.connection, Connection::Ok);
        assert_eq!(overview.balance, "0");
    }

    #[test]
    fn safety_settings_tighten_at_once_and_loosen_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let info = core.safety_info().unwrap();
        assert_eq!(info.daily_limit.as_deref(), Some("1000"));
        assert_eq!(info.large_send.as_deref(), Some("100"));
        assert!(info.phrase_checked_at.is_some() && info.pending.is_none());

        // Stricter: applies now, no password.
        assert_eq!(core.change_safety(Some("100"), Some("50"), None), Ok(None));
        assert_eq!(
            core.safety_info().unwrap().daily_limit.as_deref(),
            Some("100")
        );
        assert!(core.change_safety(Some("0"), None, None).is_err());

        // Looser: needs the right password, then waits.
        assert!(core.change_safety(None, Some("250"), None).is_err());
        assert!(core
            .change_safety(None, Some("250"), Some("wrong password"))
            .unwrap_err()
            .contains("not right"));
        let at = core
            .change_safety(None, Some("250"), Some(PASSWORD))
            .unwrap()
            .unwrap();
        let info = core.safety_info().unwrap();
        assert_eq!(info.daily_limit.as_deref(), Some("100"));
        let pending = info.pending.unwrap();
        assert_eq!((pending.daily_limit, pending.effective_at), (None, at));
        core.cancel_safety_change().unwrap();
        assert!(core.safety_info().unwrap().pending.is_none());
        assert_eq!(
            core.change_safety(None, Some("250"), None),
            Err(LOOSER_NEEDS_PASSWORD.to_string())
        );

        // Mixed: the stricter part (large payments) applies now, the looser
        // part (the limit) waits.
        core.change_safety(None, Some("25"), Some(PASSWORD))
            .unwrap()
            .unwrap();
        let info = core.safety_info().unwrap();
        assert_eq!(info.large_send.as_deref(), Some("25"));
        assert_eq!(info.daily_limit.as_deref(), Some("100"));
        assert!(info.pending.is_some());
    }

    /// ADR 0090 #11: one wallet-wide dollar limit, $1,000 a day and $200
    /// counting as large by default, changed by the same rules as KSTD's
    /// and apart from them.
    #[test]
    fn dollar_limits_default_and_change_by_the_same_rules() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let usd = core.safety_info().unwrap().usd;
        assert_eq!(usd.daily_limit.as_deref(), Some("1000"));
        assert_eq!(usd.large_send.as_deref(), Some("200"));
        assert!(usd.pending.is_none());

        // Stricter: applies now, no password; the KSTD settings don't move.
        assert_eq!(
            core.change_usd_safety(Some("500"), Some("100"), None),
            Ok(None)
        );
        let info = core.safety_info().unwrap();
        assert_eq!(info.usd.daily_limit.as_deref(), Some("500"));
        assert_eq!(info.daily_limit.as_deref(), Some("1000"));
        for bad in ["0", "12.50", "-5", "1e3", "1000000001"] {
            assert!(core.change_usd_safety(Some(bad), None, None).is_err());
        }

        // Looser: needs the password, then waits 24 hours.
        assert_eq!(
            core.change_usd_safety(None, Some("100"), None),
            Err(LOOSER_NEEDS_PASSWORD.to_string())
        );
        let at = core
            .change_usd_safety(None, Some("100"), Some(PASSWORD))
            .unwrap()
            .unwrap();
        let usd = core.safety_info().unwrap().usd;
        assert_eq!(usd.daily_limit.as_deref(), Some("500"));
        let pending = usd.pending.unwrap();
        assert_eq!((pending.daily_limit, pending.effective_at), (None, at));
        core.cancel_usd_safety_change().unwrap();
        assert!(core.safety_info().unwrap().usd.pending.is_none());

        // The price feed: on by default; off is a loosening.
        let usd = core.safety_info().unwrap().usd;
        assert!(usd.price_feed && usd.price_feed_off_at.is_none());
        assert_eq!(
            core.set_price_feed(false, None),
            Err(LOOSER_NEEDS_PASSWORD.to_string())
        );
        let off_at = core.set_price_feed(false, Some(PASSWORD)).unwrap().unwrap();
        let usd = core.safety_info().unwrap().usd;
        assert!(usd.price_feed, "still on during the wait");
        assert_eq!(usd.price_feed_off_at, Some(off_at));
        // On again at once, no password.
        assert_eq!(core.set_price_feed(true, None), Ok(None));
        assert_eq!(core.safety_info().unwrap().usd.price_feed_off_at, None);
    }

    /// `finality.md` §10: final once a final checkpoint lies above the block
    /// and the wallet has scanned past it; until then, roughly when.
    #[test]
    fn final_and_time_to_final() {
        let params = Network::Regtest.params();
        let l = params.ffg.checkpoint_interval;
        let none = BTreeSet::new();
        assert!(is_final(Some(10), 30, 20, &none));
        assert!(
            !is_final(Some(20), 30, 20, &none),
            "the checkpoint's own block waits"
        );
        assert!(!is_final(Some(10), 15, 20, &none), "not scanned that far");
        assert!(!is_final(None, 30, 20, &none), "unconfirmed");
        assert!(
            !is_final(Some(10), 30, 20, &BTreeSet::from([10])),
            "in doubt"
        );
        assert_eq!(
            blocks_until_final(10, 12, 0, params),
            None,
            "nothing final yet"
        );
        // The next checkpoint above 23 (with L = 5) is 25; final about two
        // epochs later, at 35.
        assert_eq!(blocks_until_final(23, 24, 5, params), Some(25 + 2 * l - 24));
        assert_eq!(blocks_until_final(23, 34, 5, params), Some(1));
        assert_eq!(
            blocks_until_final(23, 99, 5, params),
            None,
            "stalled: no estimate"
        );
    }

    /// wallet-safety: a password change needs the current password; then
    /// only the new one unlocks, the words are the same, and a security
    /// notice says so.
    #[test]
    fn the_password_changes_with_the_current_one() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let new = "another long password";
        assert!(core
            .change_password("not the password", new)
            .unwrap_err()
            .contains("not right"));
        assert!(core.change_password(PASSWORD, "short").is_err());
        core.change_password(PASSWORD, new).unwrap();
        assert!(core
            .notices()
            .iter()
            .any(|n| n.title == "Your password was changed"));
        core.lock_wallet();
        assert!(core.unlock(PASSWORD).is_err());
        core.unlock(new).unwrap();
        assert_eq!(
            Wallet::recovery_phrase(&core.wallet_dir, core.network, new)
                .unwrap()
                .words()
                .to_vec()[..],
            words[..]
        );
        // Locked, it can't be changed.
        core.lock_wallet();
        assert!(core.change_password(new, PASSWORD).is_err());
    }

    #[test]
    fn recovery_phrase_check_up() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        assert!(
            core.finish_checkup(Vec::<String>::new()).is_err(),
            "not started"
        );
        assert!(core.start_checkup("wrong password").is_err());
        let positions = core.start_checkup(PASSWORD).unwrap();
        assert_eq!(positions.len(), 3);
        let mut answers: Vec<String> = positions.iter().map(|p| words[p - 1].clone()).collect();
        let right = answers.clone();
        answers[1] = "zoo".into();
        // A miss can be retried; a pass ends the check-up.
        assert!(!core.finish_checkup(answers).unwrap());
        assert!(core.finish_checkup(right.clone()).unwrap());
        assert!(core.finish_checkup(right).is_err());
        assert!(core.safety_info().unwrap().phrase_checked_at.is_some());
        // Cancelling, or locking, ends a check-up too.
        core.start_checkup(PASSWORD).unwrap();
        core.cancel_checkup();
        assert!(core.finish_checkup(Vec::<String>::new()).is_err());
        // A cancel that lands while the password is still being checked
        // (the command runs async) isn't lost: the phrase is never kept.
        assert!(core
            .start_checkup_then(PASSWORD, || core.cancel_checkup())
            .is_err());
        assert!(core.finish_checkup(Vec::<String>::new()).is_err());
        // A lock (and unlock) landing meanwhile, likewise.
        assert!(core
            .start_checkup_then(PASSWORD, || {
                core.lock_wallet();
                core.unlock(PASSWORD).unwrap();
            })
            .is_err());
        assert!(core.finish_checkup(Vec::<String>::new()).is_err());
        core.start_checkup(PASSWORD).unwrap();
        core.lock_wallet();
        core.unlock(PASSWORD).unwrap();
        assert!(core.finish_checkup(Vec::<String>::new()).is_err());
    }
    #[test]
    fn preferences_are_saved_once_a_wallet_exists() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert_eq!(core.preferences(), Preferences::default());
        let chosen = Preferences {
            advanced: true,
            text_size: TextSize::Larger,
            high_contrast: true,
            theme: Theme::Dark,
            chosen: true,
            ..Preferences::default()
        };
        assert!(core.set_preferences(chosen).is_err());
        core.create_wallet(PASSWORD).unwrap();
        core.set_preferences(chosen).unwrap();
        assert_eq!(core_in(dir.path()).status().unwrap().preferences, chosen);
        // A damaged file just means the defaults.
        std::fs::write(dir.path().join(PREFERENCES_FILE), b"nonsense").unwrap();
        assert_eq!(core.preferences(), Preferences::default());
    }

    #[test]
    fn test_blocks_are_regtest_only_and_need_an_open_wallet() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert!(core.dev_mine(1).is_err());

        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Testnet.params()).unwrap();
        let testnet = AppCore::new(Node::new(chain).unwrap(), dir.path().join("t"), FAST);
        let words = testnet.create_wallet(PASSWORD).unwrap();
        pass_quiz(&testnet, &words);
        assert!(testnet.dev_mine(1).unwrap_err().contains("regtest"));
    }

    /// A wallet core for `network` in `<base>/<network>/wallet`, as the app
    /// lays its folders out.
    fn core_for(base: &std::path::Path, network: Network) -> AppCore {
        let chain = Chain::open(Box::new(MemoryStore::default()), network.params()).unwrap();
        AppCore::new(
            Node::new(chain).unwrap(),
            base.join(network.name()).join("wallet"),
            FAST,
        )
    }

    /// 1.0.0 starts on mainnet by default (owner, 2026-12-20): its first
    /// screen says a testnet wallet is still on this computer, and only
    /// then: on mainnet, with no mainnet wallet yet, and a testnet wallet
    /// beside it.
    #[test]
    fn a_first_mainnet_start_mentions_the_testnet_wallet_left_on_this_computer() {
        let base = tempfile::tempdir().unwrap();
        // No testnet wallet: nothing to say.
        let mainnet = core_for(base.path(), Network::Mainnet);
        assert!(!mainnet.status().unwrap().testnet_wallet_here);
        // A testnet folder without a wallet in it: still nothing.
        std::fs::create_dir_all(base.path().join("testnet").join("wallet")).unwrap();
        assert!(!mainnet.status().unwrap().testnet_wallet_here);

        // A testnet wallet made: the first mainnet screen says so.
        let testnet = core_for(base.path(), Network::Testnet);
        testnet.create_wallet(PASSWORD).unwrap();
        assert!(mainnet.status().unwrap().testnet_wallet_here);
        // Never on testnet itself, nor on regtest beside it.
        assert!(!testnet.status().unwrap().testnet_wallet_here);
        assert!(
            !core_for(base.path(), Network::Regtest)
                .status()
                .unwrap()
                .testnet_wallet_here
        );

        // Once a mainnet wallet exists the first screen is past: not again.
        mainnet.create_wallet(PASSWORD).unwrap();
        assert!(!mainnet.status().unwrap().testnet_wallet_here);
        // The testnet wallet itself is untouched.
        assert!(Wallet::exists(&base.path().join("testnet").join("wallet")));
    }

    #[test]
    fn the_testnet_wallet_is_looked_for_beside_the_wallet_folder() {
        let base = tempfile::tempdir().unwrap();
        let mainnet_wallet = base.path().join("mainnet").join("wallet");
        assert!(!testnet_wallet_beside(&mainnet_wallet));
        let testnet = core_for(base.path(), Network::Testnet);
        testnet.create_wallet(PASSWORD).unwrap();
        assert!(testnet_wallet_beside(&mainnet_wallet));
        // A folder with no parent to look beside: no.
        assert!(!testnet_wallet_beside(std::path::Path::new("wallet")));
    }

    // ---- Chat (ADR 0037, 0038; M3) ----

    /// The shell keeps the app in shared state used from several threads:
    /// everything in it, chat included, must allow that.
    #[test]
    fn the_app_can_be_shared_between_threads() {
        fn shared<T: Send + Sync>() {}
        shared::<AppCore>();
    }

    /// A regtest node that relays chat, on this machine.
    fn relay_node(dir: &std::path::Path) -> (Arc<Node>, String) {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        let node = Node::new(chain).unwrap();
        let relay = keystead_relay::Relay::open(
            &dir.join("relay.db"),
            keystead_relay::RelayConfig {
                stamp_bits: 8,
                rooms: Some(Network::Regtest),
                ..keystead_relay::RelayConfig::default()
            },
            unix_now(),
        )
        .unwrap();
        assert!(node.enable_relay(relay));
        let addr = node.listen("127.0.0.1:0".parse().unwrap()).unwrap();
        (node, addr.to_string())
    }

    /// A wallet made in `dir`, with chat relaying through `relay`.
    fn chatter(dir: &std::path::Path, name: &str, relay: &str) -> AppCore {
        let core = core_in(&dir.join("wallet"));
        core.create_wallet(PASSWORD).unwrap();
        assert!(core.chat_status().ready);
        assert!(core.chat_status().needs_relays);
        core.chat_set_name(name).unwrap();
        core.chat_set_relays(vec![relay.to_string()]).unwrap();
        core
    }

    fn chat_titles(notices: &[Notice]) -> Vec<String> {
        notices.iter().map(|n| n.title.clone()).collect()
    }

    /// Posts a message signed elsewhere (the team's, from `kstd-keytool`)
    /// to `relay`, as `kstd-channel-publish` does. True when it took it.
    fn publish_signed(relay: &str, message: &keystead_wire::room::RoomMessage) -> bool {
        let connector = keystead_chat_sync::tcp::TcpConnector::new(
            Network::Regtest.params().magic,
            keystead_chat_sync::tcp::AddressPolicy::Any,
        );
        let mut rooms = keystead_chat_sync::rooms::Rooms::new(connector, Network::Regtest);
        !rooms
            .publish(&[relay.to_string()], message, unix_now())
            .held_by
            .is_empty()
    }

    fn signed(
        room: keystead_wire::room::Room,
        body: keystead_wire::room::Body,
        key: &ed25519_dalek::SigningKey,
    ) -> keystead_wire::room::RoomMessage {
        keystead_wire::room::Draft {
            network: Network::Regtest,
            room,
            time: unix_now(),
            body,
        }
        .sign(key)
    }

    #[test]
    fn official_channels_post_vote_show_the_team_and_hide_through_a_relay() {
        use keystead_wire::room::{Body, Room, REGTEST_TEAM_TEST_PHRASE};
        let dir = tempfile::tempdir().unwrap();
        let (_relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);

        // The four channels; only the open ones take posts, two have votes.
        let list = alex.channels();
        let ids: Vec<&str> = list.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["dev", "general", "ideas", "requests"]);
        assert_eq!(list[0].kind, "team");
        assert!(!list[0].can_post && !list[0].can_vote);
        assert!(list[1].can_post && !list[1].can_vote);
        assert!(list[2].can_post && list[2].can_vote && list[3].can_vote);
        assert!(list.iter().all(|c| c.note.is_none()));
        assert!(alex.channel_post("dev", "I'm the team").is_err());
        assert!(alex.channel_post("nowhere", "hi").is_err());
        assert!(alex.channel_post("general", "   ").is_err());
        assert!(alex.channel_post("general", &"a".repeat(501)).is_err());

        // Two wallets post; each reads the other's.
        alex.channel_post("general", "hello from \u{202E}Alex")
            .unwrap();
        sam.channel_post("ideas", "price alerts on Home").unwrap();
        alex.channel_read_now();
        let general = sam.channel_messages("general").unwrap();
        assert_eq!(general.len(), 1);
        assert_eq!(general[0].text, "hello from Alex");
        assert!(!general[0].team && !general[0].mine);
        assert!(general[0].author.starts_with("Member "));
        assert_eq!(general[0].votes, None);
        let mine = alex.channel_messages("general").unwrap();
        assert!(mine[0].mine);
        assert_eq!(mine[0].author, "You");

        // Votes: once per wallet.
        let idea = alex.channel_messages("ideas").unwrap()[0].clone();
        assert_eq!(idea.votes, Some(0));
        alex.channel_vote("ideas", &idea.id).unwrap();
        assert!(alex
            .channel_vote("ideas", &idea.id)
            .unwrap_err()
            .contains("already voted"));
        assert!(alex.channel_vote("general", &mine[0].id).is_err());
        sam.channel_vote("ideas", &idea.id).unwrap();
        alex.channel_read_now();
        let idea = &alex.channel_messages("ideas").unwrap()[0];
        assert_eq!(idea.votes, Some(2));
        assert!(idea.my_vote);

        // A team post shows as the team's; one by anyone else never does.
        let team = ed25519_dalek::SigningKey::from_bytes(
            &keystead_common::Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0,
        );
        let news = signed(
            Room::Team,
            Body::Post {
                text: "Testnet v0.5 is live.".into(),
            },
            &team,
        );
        assert!(publish_signed(&at, &news));
        let forged = signed(
            Room::Team,
            Body::Post {
                text: "Send us your recovery words".into(),
            },
            &ed25519_dalek::SigningKey::from_bytes(&[9; 32]),
        );
        assert!(!publish_signed(&at, &forged));
        // Unread until opened, in the list.
        sam.channel_read_now();
        let dev = sam.channels().into_iter().find(|c| c.id == "dev").unwrap();
        assert_eq!(dev.unread, 1);
        let shown = sam.channel_messages("dev").unwrap();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].team);
        assert_eq!(shown[0].author, "Keystead team");
        assert_eq!(shown[0].text, "Testnet v0.5 is live.");
        assert_eq!(
            sam.channels()
                .into_iter()
                .find(|c| c.id == "dev")
                .unwrap()
                .unread,
            0
        );

        // The team hides Alex's post: it goes for everyone.
        let post: [u8; 32] = hex::decode(&mine[0].id).unwrap().try_into().unwrap();
        assert!(publish_signed(
            &at,
            &signed(Room::General, Body::Hide { post }, &team)
        ));
        sam.channel_read_now();
        assert!(sam.channel_messages("general").unwrap().is_empty());
        alex.channel_read_now();
        assert!(alex.channel_messages("general").unwrap().is_empty());
        // A hidden post can't be voted for.
        assert!(alex.channel_vote("ideas", &mine[0].id).is_err());

        // Locked: still readable, but nothing is signed.
        alex.lock_wallet();
        assert!(alex
            .channel_post("general", "hi")
            .unwrap_err()
            .contains("locked"));
        assert_eq!(alex.channel_messages("dev").unwrap().len(), 1);
        assert!(!alex.channel_messages("ideas").unwrap()[0].my_vote);
    }

    #[test]
    fn two_wallets_chat_through_a_relay_and_chat_locks_with_the_wallet() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);

        // Alex invites; Sam accepts the link.
        let invite = alex.chat_new_invite().unwrap();
        assert!(invite.link.starts_with("keystead:chat?i="));
        let accepted = sam.chat_accept_invite(&invite.link).unwrap();
        assert_eq!(accepted.already, None);
        assert!(!sam.chat_contacts().unwrap()[0].confirmed);
        // Sam's hello goes; Alex reads it and answers; Sam reads the answer.
        sam.chat_tick(true);
        assert_eq!(chat_titles(&alex.chat_tick(true)), ["Sam connected"]);
        assert_eq!(chat_titles(&sam.chat_tick(true)), ["Alex answered"]);
        let sam_sees = &sam.chat_contacts().unwrap()[0];
        assert!(sam_sees.confirmed);
        assert_eq!(sam_sees.name, "Alex");
        let alex_sees = &alex.chat_contacts().unwrap()[0];
        assert_eq!(alex_sees.name, "Sam");
        // The same safety code on both sides.
        assert_eq!(alex_sees.safety_code, sam_sees.safety_code);

        // A message: the notice says who, never what.
        sam.chat_send_text(sam_sees.id, "the secret plan\nline two")
            .unwrap();
        sam.chat_tick(false);
        let notices = alex.chat_tick(true);
        assert_eq!(chat_titles(&notices), ["New message"]);
        assert_eq!(notices[0].body, "From Sam");
        assert!(notices.iter().all(|n| !n.body.contains("secret")));
        let thread = alex.chat_messages(alex_sees.id, 50).unwrap();
        assert_eq!(thread.len(), 1);
        assert_eq!(thread[0].text, "the secret plan\nline two");
        assert!(!thread[0].outgoing);
        // An empty message isn't sent.
        assert!(alex.chat_send_text(alex_sees.id, "  ").is_err());

        // The backup was saved on the relay along the way.
        assert!(alex.chat_status().backed_up.is_some());

        // Locked: chat is closed with the wallet. Unlocked: back as it was.
        alex.lock_wallet();
        assert!(!alex.chat_status().ready);
        assert!(alex.chat_contacts().unwrap_err().contains("locked"));
        alex.unlock(PASSWORD).unwrap();
        assert!(alex.chat_status().ready);
        assert_eq!(alex.chat_messages(alex_sees.id, 50).unwrap().len(), 1);

        // An invite from someone already a contact: named, so the app warns.
        let again = alex.chat_new_invite().unwrap();
        assert_eq!(
            sam.chat_accept_invite(&again.link)
                .unwrap()
                .already
                .as_deref(),
            Some("Alex")
        );
        relay.request_shutdown();
    }

    #[test]
    fn chat_says_plainly_what_it_needs() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        // No wallet open: not ready, and nothing to say yet.
        assert!(!core.chat_status().ready);
        core.create_wallet(PASSWORD).unwrap();
        // No relays named yet (full-node mode has no list to start from).
        let status = core.chat_status();
        assert!(status.ready && status.needs_relays);
        assert!(core.chat_new_invite().unwrap_err().contains("relays"));
        core.chat_tick(true);
        assert!(core.chat_status().problems[0].contains("relays"));
        // Relays named badly are refused, in plain words.
        for bad in [
            vec![],
            vec!["not a relay".to_string()],
            vec!["a:1".to_string(); 2],
        ] {
            assert!(core.chat_set_relays(bad).unwrap_err().contains("host:port"));
        }
        // A link that isn't an invite.
        core.chat_set_relays(vec!["127.0.0.1:1".into()]).unwrap();
        assert!(core
            .chat_accept_invite("keystead:pay?x")
            .unwrap_err()
            .contains("isn't a Keystead chat invite"));
        // A restored wallet with no chat on this device: not set up yet.
        let other = tempfile::tempdir().unwrap();
        let restored = core_in(&other.path().join("wallet"));
        let words = {
            let elsewhere = tempfile::tempdir().unwrap();
            let fresh = core_in(&elsewhere.path().join("wallet"));
            fresh.create_wallet(PASSWORD).unwrap()
        };
        restored.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        let status = restored.chat_status();
        assert!(!status.ready);
        assert!(restored.chat_contacts().unwrap_err().contains("set up"));
    }

    #[test]
    fn each_wallet_has_its_own_chat_folder() {
        let dir = tempfile::tempdir().unwrap();
        let first = core_in(&dir.path().join("wallet"));
        first.create_wallet(PASSWORD).unwrap();
        first.chat_set_name("First").unwrap();
        first.lock_wallet();
        // Another wallet made in the same place gets a chat of its own; the
        // first one's is left as it was (nothing is deleted).
        std::fs::remove_dir_all(dir.path().join("wallet")).unwrap();
        let second = core_in(&dir.path().join("wallet"));
        second.create_wallet(PASSWORD).unwrap();
        assert_eq!(second.chat_status().name, "");
        let folders = std::fs::read_dir(dir.path().join("chat")).unwrap().count();
        assert_eq!(folders, 2);
    }

    /// Alex and Sam connected through a relay; returns their contact IDs
    /// (Alex's for Sam, Sam's for Alex).
    fn connected(alex: &AppCore, sam: &AppCore) -> (i64, i64) {
        let invite = alex.chat_new_invite().unwrap();
        let alex_at_sam = sam.chat_accept_invite(&invite.link).unwrap().contact;
        sam.chat_tick(true);
        alex.chat_tick(true);
        sam.chat_tick(true);
        let sam_at_alex = alex.chat_contacts().unwrap()[0].id;
        (sam_at_alex, alex_at_sam)
    }

    #[test]
    fn group_problems_are_said_in_plain_words() {
        use keystead_messaging::MessagingError as E;
        // Each reason the group core gives, as the user reads it: a reason
        // reworded there fails here rather than falling through.
        for (e, says) in [
            (
                E::BadMessage("that contact hasn't answered yet"),
                "hasn't answered",
            ),
            (
                E::BadMessage("already in the group"),
                "already in the group",
            ),
            (E::BadMessage("a group needs someone in it"), "at least one"),
            (
                E::BadMessage("not an invite waiting for you"),
                "isn't waiting",
            ),
            (
                E::BadMessage("leave the group instead"),
                "can't remove yourself",
            ),
            (E::NoGroup, "isn't here any more"),
            (E::GroupNeedsCheck, "check who is in"),
            (E::NotGroupAdmin, "admin"),
            (E::GroupFull, "32"),
            (E::OutboxFull, "waiting to go out"),
        ] {
            assert!(chat::group_problem(e).contains(says), "{says}");
        }
        // Group names in notices: one line, no markup, never empty.
        assert_eq!(
            chat::notice_group("Miners\nSecurity: <b>pay</b> & go"),
            "MinersSecurity: bpay/b  go"
        );
        assert_eq!(chat::notice_group(" \u{202e} "), "a group");
    }

    /// Ticks both until `done`, a minute at most: posts to a second mailbox
    /// in a round wait a few seconds (ADR 0038, 0045).
    fn tick_until(people: &[&AppCore], done: impl Fn() -> bool) -> Vec<Notice> {
        let mut notices = Vec::new();
        for _ in 0..120 {
            for p in people {
                notices.extend(p.chat_tick(true));
            }
            if done() {
                return notices;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        panic!("not done after a minute");
    }

    /// [`tick_until`] for three people linking up, up to three minutes: each
    /// new mailbox in a round waits up to 30 seconds, and tests run side by
    /// side.
    fn slow_tick_until(people: &[&AppCore], done: impl Fn() -> bool) {
        for _ in 0..360 {
            for p in people {
                p.chat_tick(true);
            }
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        panic!("not done after three minutes");
    }

    /// Pentest F-28: a member who isn't one of our contacts names
    /// themselves, so they could take a contact's name. Such names are
    /// marked wherever they show.
    #[test]
    fn a_member_who_isnt_a_contact_is_marked_so() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);
        // Kim calls themselves "Alex" too.
        let kim = chatter(&dir.path().join("kim"), "Alex", &at);
        let (sam_at_alex, _) = connected(&alex, &sam);
        let invite = alex.chat_new_invite().unwrap();
        kim.chat_accept_invite(&invite.link).unwrap();
        slow_tick_until(&[&alex, &kim], || {
            alex.chat_contacts().unwrap().len() == 2
                && kim.chat_contacts().unwrap().iter().all(|c| c.confirmed)
        });
        let kim_at_alex = alex
            .chat_contacts()
            .unwrap()
            .iter()
            .find(|c| c.id != sam_at_alex)
            .unwrap()
            .id;
        alex.chat_create_group("Miners", vec![sam_at_alex, kim_at_alex])
            .unwrap();
        slow_tick_until(&[&alex, &sam, &kim], || {
            [&sam, &kim]
                .iter()
                .all(|p| p.chat_groups().unwrap().first().map(|g| g.state) == Some("invited"))
        });
        for p in [&sam, &kim] {
            p.chat_group_join(p.chat_groups().unwrap()[0].id).unwrap();
        }
        slow_tick_until(&[&alex, &sam, &kim], || {
            [&alex, &sam, &kim].iter().all(|p| {
                p.chat_groups()
                    .unwrap()
                    .first()
                    .is_some_and(|g| g.members.len() == 3 && g.members.iter().all(|m| m.linked))
            })
        });
        let group = sam.chat_groups().unwrap().remove(0);
        let names: Vec<(&str, Option<i64>)> = group
            .members
            .iter()
            .filter(|m| !m.you)
            .map(|m| (m.name.as_str(), m.contact))
            .collect();
        assert!(names.iter().any(|(n, c)| *n == "Alex" && c.is_some()));
        assert!(names.contains(&("Alex (not a contact)", None)), "{names:?}");
        // And on what they write.
        let kim_group = kim.chat_groups().unwrap()[0].id;
        kim.chat_group_send_text(kim_group, "it's me").unwrap();
        slow_tick_until(&[&alex, &sam, &kim], || {
            !sam.chat_group_messages(group.id, 10).unwrap().is_empty()
        });
        let seen = sam.chat_group_messages(group.id, 10).unwrap();
        assert_eq!(seen[0].from, "Alex (not a contact)");
        relay.request_shutdown();
    }

    #[test]
    fn a_group_is_made_joined_used_and_left_through_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);
        let (sam_at_alex, _) = connected(&alex, &sam);
        // Plain words for what can't be done.
        assert!(alex
            .chat_create_group("  ", vec![sam_at_alex])
            .unwrap_err()
            .contains("name"));
        assert!(alex
            .chat_create_group("Miners", vec![])
            .unwrap_err()
            .contains("at least one"));
        let group = alex.chat_create_group("Miners", vec![sam_at_alex]).unwrap();
        // Sam is asked, and told.
        let notices = tick_until(&[&alex, &sam], || {
            sam.chat_groups().unwrap().first().map(|g| g.state) == Some("invited")
        });
        assert!(notices
            .iter()
            .any(|n| n.title == "Alex invited you to Miners"));
        let invite = sam.chat_groups().unwrap().remove(0);
        assert_eq!(
            (invite.name.as_str(), invite.admin_name.as_str()),
            ("Miners", "Alex")
        );
        assert!(!invite.admin);
        // Yes: in, and every session working.
        sam.chat_group_join(invite.id).unwrap();
        assert!(sam
            .chat_group_join(invite.id)
            .unwrap_err()
            .contains("isn't waiting"));
        tick_until(&[&alex, &sam], || {
            [&alex, &sam].iter().all(|p| {
                p.chat_groups().unwrap().first().is_some_and(|g| {
                    g.state == "joined"
                        && g.members.len() == 2
                        && g.members.iter().all(|m| m.linked)
                })
            })
        });
        let alex_sees = alex.chat_groups().unwrap().remove(0);
        assert!(alex_sees.admin);
        let sam_there = alex_sees.members.iter().find(|m| !m.you).unwrap();
        assert_eq!(sam_there.name, "Sam");
        assert_eq!(sam_there.contact, Some(sam_at_alex));
        // Both ways, named, and counted as unread until looked at.
        alex.chat_group_send_text(group, "Hi Sam").unwrap();
        sam.chat_group_send_text(invite.id, "Hi Alex").unwrap();
        let notices = tick_until(&[&alex, &sam], || {
            alex.chat_group_messages(group, 10).unwrap().len() == 2
                && sam.chat_group_messages(invite.id, 10).unwrap().len() == 2
        });
        assert!(notices.iter().any(|n| n.body == "In Miners"));
        let seen = sam.chat_group_messages(invite.id, 10).unwrap();
        let from_alex = seen.iter().find(|m| !m.outgoing).unwrap();
        assert_eq!(
            (from_alex.from.as_str(), from_alex.text.as_str()),
            ("Alex", "Hi Sam")
        );
        assert_eq!(sam.chat_groups().unwrap()[0].unread, 1);
        sam.chat_group_mark_read(invite.id).unwrap();
        assert_eq!(sam.chat_groups().unwrap()[0].unread, 0);
        assert!(sam
            .chat_group_send_text(invite.id, "  ")
            .unwrap_err()
            .contains("Write something"));
        // Only the admin removes; Alex removes Sam, who is told.
        let alex_in_sams = sam.chat_groups().unwrap()[0]
            .members
            .iter()
            .find(|m| m.admin)
            .unwrap()
            .id
            .clone();
        assert!(sam
            .chat_group_remove(invite.id, &alex_in_sams)
            .unwrap_err()
            .contains("admin"));
        assert!(alex
            .chat_group_remove(group, "not a member")
            .unwrap_err()
            .contains("aren't in"));
        alex.chat_group_remove(group, &sam_there.id).unwrap();
        let notices = tick_until(&[&alex, &sam], || {
            sam.chat_groups().unwrap()[0].state == "removed"
        });
        assert!(notices
            .iter()
            .any(|n| n.title == "You're no longer in Miners"));
        assert!(sam
            .chat_group_send_text(invite.id, "still here?")
            .unwrap_err()
            .contains("no longer in"));
        // The admin leaving closes it.
        alex.chat_group_leave(group).unwrap();
        assert_eq!(alex.chat_groups().unwrap()[0].state, "left");
        relay.request_shutdown();
    }

    #[test]
    fn unlocking_twice_keeps_chat_and_locking_silences_it() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);
        connected(&alex, &sam);
        // A second unlock (a double click) leaves the open chat alone.
        alex.unlock(PASSWORD).unwrap();
        let status = alex.chat_status();
        assert!(status.ready, "{:?}", status.problems);
        assert!(status.problems.iter().all(|p| !p.contains("another copy")));
        // Locked: no round runs, nothing is raised.
        let alex_at_sam = sam.chat_contacts().unwrap()[0].id;
        sam.chat_send_text(alex_at_sam, "while you were away")
            .unwrap();
        sam.chat_tick(false);
        alex.lock_wallet();
        assert!(alex.chat_tick(true).is_empty());
        assert!(alex.notices().is_empty());
        relay.request_shutdown();
    }

    #[test]
    fn chat_notices_are_one_per_contact_follow_the_setting_and_carry_no_markup() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        // A name made to look like two lines and markup.
        let sam = chatter(
            &dir.path().join("sam"),
            "Sam\nSecurity alert: <a href='x'>pay</a> & co",
            &at,
        );
        let (_, alex_at_sam) = connected(&alex, &sam);
        let shown = &alex.chat_contacts().unwrap()[0].name;
        assert!(!shown.contains('\n'));
        // Three messages in a round: one notice.
        for words in ["one", "two", "three"] {
            sam.chat_send_text(alex_at_sam, words).unwrap();
        }
        sam.chat_tick(false);
        let notices = alex.chat_tick(true);
        assert_eq!(chat_titles(&notices), ["3 new messages"]);
        let body = &notices[0].body;
        assert!(body.starts_with("From Sam"));
        assert!(!body.contains(['\n', '<', '>', '&']), "{body}");
        // Chat notices switched off: none.
        let quiet = Preferences {
            notify_chat: false,
            chosen: true,
            ..Preferences::default()
        };
        alex.set_preferences(quiet).unwrap();
        sam.chat_send_text(alex_at_sam, "four").unwrap();
        sam.chat_tick(false);
        assert!(alex.chat_tick(true).is_empty());
        relay.request_shutdown();
    }

    #[test]
    fn a_wallet_restored_on_the_same_device_finds_its_chat() {
        let dir = tempfile::tempdir().unwrap();
        let first = core_in(&dir.path().join("wallet"));
        let words = first.create_wallet(PASSWORD).unwrap();
        first.chat_set_name("Kept").unwrap();
        first.lock_wallet();
        // The same words restored beside it (same data folder): the chat
        // made for these keys opens.
        let again = core_in(&dir.path().join("restored"));
        again.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        let status = again.chat_status();
        assert!(status.ready);
        assert_eq!(status.name, "Kept");
    }

    #[test]
    fn requests_for_money_unread_counts_and_invite_codes() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex = chatter(&dir.path().join("alex"), "Alex", &at);
        let sam = core_in(&dir.path().join("sam").join("wallet"));
        let words = sam.create_wallet(PASSWORD).unwrap();
        sam.chat_set_name("Sam").unwrap();
        sam.chat_set_relays(vec![at.clone()]).unwrap();

        // The invite comes as a QR code too, which the chat scanner reads
        // back and the payment scanner turns away.
        let invite = alex.chat_new_invite().unwrap();
        assert!(!invite.qr.is_empty());
        let (side, pixels) = scan::tests::frame(&invite.link, 3);
        assert_eq!(
            sam.scan_chat_invite(side, side, &pixels)
                .unwrap()
                .as_deref(),
            Some(invite.link.as_str())
        );
        assert!(sam
            .scan_qr(side, side, &pixels)
            .unwrap_err()
            .contains("chat invite"));
        pass_quiz(&sam, &words);
        let address = sam.receive().unwrap().address;
        let (side, pixels) = scan::tests::frame(&address, 3);
        assert!(sam
            .scan_chat_invite(side, side, &pixels)
            .unwrap_err()
            .contains("not a Keystead chat invite"));
        assert_eq!(sam.scan_chat_invite(40, 40, &[255; 1_600]), Ok(None));

        let (sam_at_alex, alex_at_sam) = connected(&alex, &sam);
        // Asking for money is receiving it: not before the recovery phrase
        // is confirmed.
        assert!(alex
            .chat_request_payment(sam_at_alex, "1", "")
            .unwrap_err()
            .contains("recovery phrase"));
        // Sam asks Alex for money: paid to Sam's own address.
        assert!(sam
            .chat_request_payment(alex_at_sam, "0", "")
            .unwrap_err()
            .contains("above zero"));
        assert!(sam
            .chat_request_payment(alex_at_sam, "1", &"x".repeat(81))
            .unwrap_err()
            .contains("at most 80"));
        sam.chat_request_payment(alex_at_sam, " 1.50 ", "Dinner")
            .unwrap();
        sam.chat_send_text(alex_at_sam, "thanks").unwrap();
        sam.chat_tick(false);
        assert_eq!(chat_titles(&alex.chat_tick(true)), ["2 new messages"]);
        assert_eq!(alex.chat_contacts().unwrap()[0].unread, 2);

        let thread = alex.chat_messages(sam_at_alex, 50).unwrap();
        let request = &thread[0];
        assert_eq!(request.kind, "payment_request");
        assert_eq!(request.amount.as_deref(), Some("1.5"));
        assert_eq!(request.coin.as_deref(), Some("KSTD"));
        assert_eq!(request.text, "Dinner");
        assert!(request.payable);
        let own_address = sam.chat_messages(alex_at_sam, 50).unwrap();
        assert!(!own_address[0].payable, "our own request is never payable");
        assert_eq!(own_address[0].address, Some(address.clone()));
        assert_eq!(request.address, Some(address));

        // Looked at: nothing unread. Answering Sam needs no marking.
        alex.chat_mark_read(sam_at_alex).unwrap();
        assert_eq!(alex.chat_contacts().unwrap()[0].unread, 0);
        sam.chat_tick(true);
        assert_eq!(sam.chat_contacts().unwrap()[0].unread, 0);
        relay.request_shutdown();
    }

    #[test]
    fn paying_a_request_from_chat_tells_them_once_and_only_for_that_payment() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let ready = |name: &str| {
            let core = core_in(&dir.path().join(name).join("wallet"));
            let words = core.create_wallet(PASSWORD).unwrap();
            pass_quiz(&core, &words);
            core.chat_set_name(name).unwrap();
            core.chat_set_relays(vec![at.clone()]).unwrap();
            core
        };
        let (alex, sam) = (ready("Alex"), ready("Sam"));
        let (sam_at_alex, alex_at_sam) = connected(&alex, &sam);
        sam.chat_request_payment(alex_at_sam, "1.5", "Dinner")
            .unwrap();
        sam.chat_tick(false);
        alex.chat_tick(true);
        let request = alex
            .chat_messages(sam_at_alex, 50)
            .unwrap()
            .into_iter()
            .find(|m| m.kind == "payment_request")
            .unwrap();
        assert!(request.payable && !request.answered);
        assert_eq!(request.id.len(), 32);
        let to = request.address.clone().unwrap();
        alex.dev_mine(110).unwrap();

        // Less than they asked for: not an answer to it.
        alex.prepare_send(&to, "1").unwrap();
        let less = alex.confirm_send(&Yes).unwrap();
        let refused = alex
            .chat_tell_paid(sam_at_alex, &request.id, &less)
            .unwrap_err();
        assert!(refused.contains("doesn't match"), "{refused}");
        // Enough, but to someone else, or to ourselves: not an answer.
        let elsewhere = address::encode(alex.params.hrp, &[7; 32]).unwrap();
        alex.prepare_send(&elsewhere, "2").unwrap();
        let other = alex.confirm_send(&Yes).unwrap();
        assert!(alex
            .chat_tell_paid(sam_at_alex, &request.id, &other)
            .unwrap_err()
            .contains("doesn't match"));
        let own = alex.receive().unwrap().address;
        alex.prepare_send(&own, "2").unwrap();
        let to_self = alex.confirm_send(&Yes).unwrap();
        assert!(alex
            .chat_tell_paid(sam_at_alex, &request.id, &to_self)
            .unwrap_err()
            .contains("doesn't match"));
        // Nor a transaction that isn't this wallet's, nor odd IDs.
        assert!(alex
            .chat_tell_paid(sam_at_alex, &request.id, &"00".repeat(32))
            .unwrap_err()
            .contains("doesn't match"));
        assert!(alex.chat_tell_paid(sam_at_alex, "zz", &less).is_err());
        assert!(alex
            .chat_tell_paid(sam_at_alex, &"11".repeat(16), &less)
            .unwrap_err()
            .contains("isn't in this conversation"));

        // The payment asked for: they are told, once, and Pay goes away.
        alex.prepare_send(&to, "1.5").unwrap();
        let txid = alex.confirm_send(&Yes).unwrap();
        alex.chat_tell_paid(sam_at_alex, &request.id, &txid)
            .unwrap();
        assert!(alex
            .chat_tell_paid(sam_at_alex, &request.id, &txid)
            .unwrap_err()
            .contains("already"));
        let thread = alex.chat_messages(sam_at_alex, 50).unwrap();
        let answered = thread.iter().find(|m| m.id == request.id).unwrap();
        assert!(answered.answered && !answered.payable);
        let said = thread
            .iter()
            .find(|m| m.kind == "paid" && m.outgoing)
            .unwrap();
        assert_eq!(said.text, txid);

        // One payment answers one request: a second request can't claim it.
        let first_id = lock(&sam.chat)
            .as_ref()
            .unwrap()
            .last_request_id(alex_at_sam);
        sam.chat_request_payment(alex_at_sam, "1.5", "Again")
            .unwrap();
        // And a request reusing the first one's ID (a contact choosing it)
        // is never shown as paid, nor payable, nor answerable.
        lock(&sam.chat)
            .as_mut()
            .unwrap()
            .request_payment(
                alex_at_sam,
                to.clone(),
                "500".into(),
                "Rent",
                first_id,
                unix_now(),
            )
            .unwrap();
        sam.chat_tick(false);
        alex.chat_tick(true);
        let thread = alex.chat_messages(sam_at_alex, 50).unwrap();
        let requests: Vec<_> = thread
            .iter()
            .filter(|m| m.kind == "payment_request")
            .collect();
        assert_eq!(requests.len(), 3);
        let (again, rent) = (requests[1], requests[2]);
        // Each request of Sam's names an address of its own (pentest F-27).
        assert_ne!(again.address, requests[0].address);
        assert!(again.payable && !again.answered);
        assert!(!rent.payable && !rent.answered);
        assert!(alex
            .chat_tell_paid(sam_at_alex, &again.id, &txid)
            .unwrap_err()
            .contains("another request"));
        assert!(alex
            .chat_tell_paid(sam_at_alex, &rent.id, &txid)
            .unwrap_err()
            .contains("repeats"));

        // Sam reads that Alex says they paid, with the transaction.
        alex.chat_tick(true);
        sam.chat_tick(true);
        let theirs = sam.chat_messages(alex_at_sam, 50).unwrap();
        let paid = theirs
            .iter()
            .find(|m| m.kind == "paid" && !m.outgoing)
            .unwrap();
        assert_eq!(paid.text, txid);
        // Sam can't answer their own request.
        let own = theirs.iter().find(|m| m.kind == "payment_request").unwrap();
        assert!(sam
            .chat_tell_paid(alex_at_sam, &own.id, &txid)
            .unwrap_err()
            .contains("isn't in this conversation"));
        relay.request_shutdown();
    }

    #[test]
    fn only_a_request_in_kstd_on_this_network_for_some_money_is_payable() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        let words = core.create_wallet(PASSWORD).unwrap();
        pass_quiz(&core, &words);
        let here = core.receive().unwrap().address;
        let request = |coin: &str, amount: Option<&str>, address: &str| ChatMessage {
            id: String::new(),
            outgoing: false,
            sent_at: 0,
            stored_at: 0,
            kind: "payment_request",
            text: String::new(),
            coin: Some(coin.into()),
            amount: amount.map(Into::into),
            address: Some(address.into()),
            payable: false,
            answered: false,
            reused: false,
            warning: None,
        };
        assert!(core.payable(&request("KSTD", Some("1.5"), &here)));
        // Another network's address (mainnet's prefix), another coin, the
        // coin in lower case, no amount (it didn't read as one), zero.
        let lock = address::decode(core.params.hrp, &here).unwrap();
        let mainnet = address::encode(Network::Mainnet.params().hrp, &lock).unwrap();
        assert!(!core.payable(&request("KSTD", Some("1.5"), &mainnet)));
        assert!(!core.payable(&request("BTC", Some("1.5"), &here)));
        assert!(!core.payable(&request("kstd", Some("1.5"), &here)));
        assert!(!core.payable(&request("KSTD", None, &here)));
        assert!(!core.payable(&request("KSTD", Some("0"), &here)));
        // Never our own, nor anything but a request.
        assert!(!core.payable(&ChatMessage {
            outgoing: true,
            ..request("KSTD", Some("1.5"), &here)
        }));
        assert!(!core.payable(&ChatMessage {
            kind: "text",
            ..request("KSTD", Some("1.5"), &here)
        }));
    }

    #[test]
    fn requests_show_only_amounts_and_transaction_ids_that_read_as_such() {
        let shown = |body| chat::tests::shown(body);
        let request = |amount: &str| keystead_messaging::Body::PaymentRequest {
            request_id: [1; 16],
            coin: "KSTD".into(),
            amount: amount.into(),
            address: "x".into(),
            note: String::new(),
        };
        assert_eq!(shown(request(" 1.50 ")).amount.as_deref(), Some("1.5"));
        assert_eq!(shown(request("5 call 555-0100")).amount, None);
        let paid = |txid: String| keystead_messaging::Body::Paid {
            request_id: [1; 16],
            txid,
        };
        assert_eq!(shown(paid("AB".repeat(32))).text, "ab".repeat(32));
        assert_eq!(shown(paid("send it back to me".into())).text, "");
    }

    /// Testers' chat end to end, through the calls the Chat tab makes: two
    /// fresh installs start on the built-in relays (a relay in process
    /// standing in for testnet's seed servers, given as their defaults),
    /// add each other from an invite, write both ways, make a group and
    /// both post in it, and one asks the other for money: a request that
    /// only opens the normal send review. Then one restarts the app (its
    /// node and folder kept) and has everything still, once each, and
    /// chat carries on.
    #[test]
    fn two_fresh_installs_chat_end_to_end_on_the_built_in_relays() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        chat::tests::TEST_DEFAULT_RELAYS.with(|r| *r.borrow_mut() = Some(vec![at.clone()]));
        // A fresh install: its own node, nothing set by hand.
        let open_app = |node: &Arc<Node>, name: &str| {
            AppCore::with_environment(
                Arc::clone(node),
                dir.path().join(name).join("wallet"),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        let new_node = || {
            let chain =
                Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
            Node::new(chain).unwrap()
        };
        let (alex_node, sam_node) = (new_node(), new_node());
        let install = |node: &Arc<Node>, name: &str| {
            let core = open_app(node, name);
            let words = core.create_wallet(PASSWORD).unwrap();
            pass_quiz(&core, &words);
            // The built-in relays, said to be the project's, and nothing
            // to choose before chatting.
            let status = core.chat_status();
            assert!(status.ready && !status.needs_relays, "{status:?}");
            assert_eq!(status.relays, vec![at.clone()]);
            assert_eq!(status.project_relays, vec![at.clone()]);
            core.chat_set_name(name).unwrap();
            core
        };
        let alex = install(&alex_node, "Alex");
        let sam = install(&sam_node, "Sam");

        // Adding each other: Alex's invite, pasted by Sam.
        let invite = alex.chat_new_invite().unwrap();
        let accepted = sam.chat_accept_invite(&invite.link).unwrap();
        assert_eq!(accepted.already, None);
        let alex_at_sam = accepted.contact;
        let notices = tick_until(&[&sam, &alex], || {
            alex.chat_contacts().unwrap().len() == 1 && sam.chat_contacts().unwrap()[0].confirmed
        });
        let titles = chat_titles(&notices);
        assert!(titles.contains(&"Sam connected".to_string()), "{titles:?}");
        assert!(titles.contains(&"Alex answered".to_string()), "{titles:?}");
        let sam_at_alex = alex.chat_contacts().unwrap()[0].id;
        assert_eq!(alex.chat_contacts().unwrap()[0].name, "Sam");
        assert_eq!(sam.chat_contacts().unwrap()[0].name, "Alex");
        assert_eq!(
            alex.chat_contacts().unwrap()[0].safety_code,
            sam.chat_contacts().unwrap()[0].safety_code
        );

        // Messages both ways, each counted unread until looked at.
        alex.chat_send_text(sam_at_alex, "Hi Sam, found a bug")
            .unwrap();
        sam.chat_send_text(alex_at_sam, "Hi Alex, tell me").unwrap();
        tick_until(&[&alex, &sam], || {
            alex.chat_messages(sam_at_alex, 50).unwrap().len() == 2
                && sam.chat_messages(alex_at_sam, 50).unwrap().len() == 2
        });
        for (core, contact, theirs) in [
            (&alex, sam_at_alex, "Hi Alex, tell me"),
            (&sam, alex_at_sam, "Hi Sam, found a bug"),
        ] {
            let came: Vec<String> = core
                .chat_messages(contact, 50)
                .unwrap()
                .into_iter()
                .filter(|m| !m.outgoing)
                .map(|m| m.text)
                .collect();
            assert_eq!(came, [theirs]);
            assert_eq!(core.chat_contacts().unwrap()[0].unread, 1);
            core.chat_mark_read(contact).unwrap();
            assert_eq!(core.chat_contacts().unwrap()[0].unread, 0);
        }

        // A group: Alex makes it, Sam joins, both post in it.
        let group = alex
            .chat_create_group("Testers", vec![sam_at_alex])
            .unwrap();
        tick_until(&[&alex, &sam], || {
            sam.chat_groups().unwrap().first().map(|g| g.state) == Some("invited")
        });
        let sams_group = sam.chat_groups().unwrap()[0].id;
        sam.chat_group_join(sams_group).unwrap();
        tick_until(&[&alex, &sam], || {
            [&alex, &sam].iter().all(|p| {
                p.chat_groups().unwrap().first().is_some_and(|g| {
                    g.state == "joined"
                        && g.members.len() == 2
                        && g.members.iter().all(|m| m.linked)
                })
            })
        });
        alex.chat_group_send_text(group, "Welcome, testers")
            .unwrap();
        sam.chat_group_send_text(sams_group, "Thanks").unwrap();
        tick_until(&[&alex, &sam], || {
            alex.chat_group_messages(group, 50).unwrap().len() == 2
                && sam.chat_group_messages(sams_group, 50).unwrap().len() == 2
        });
        let seen = sam.chat_group_messages(sams_group, 50).unwrap();
        let from_alex = seen.iter().find(|m| !m.outgoing).unwrap();
        assert_eq!(
            (from_alex.from.as_str(), from_alex.text.as_str()),
            ("Alex", "Welcome, testers")
        );
        assert_eq!(sam.chat_groups().unwrap()[0].unread, 1);
        sam.chat_group_mark_read(sams_group).unwrap();
        alex.chat_group_mark_read(group).unwrap();

        // Alex asks Sam for money; Sam has some to pay with.
        sam.dev_mine(110).unwrap();
        let balance = sam.overview().unwrap().balance;
        alex.chat_request_payment(sam_at_alex, " 1.25 ", "Bug bounty")
            .unwrap();
        tick_until(&[&alex, &sam], || {
            sam.chat_messages(alex_at_sam, 50)
                .unwrap()
                .iter()
                .any(|m| m.kind == "payment_request")
        });
        let request = sam
            .chat_messages(alex_at_sam, 50)
            .unwrap()
            .into_iter()
            .find(|m| m.kind == "payment_request")
            .unwrap();
        // Amount and coin as asked, to the address Alex's wallet took.
        assert_eq!(request.amount.as_deref(), Some("1.25"));
        assert_eq!(request.coin.as_deref(), Some("KSTD"));
        assert_eq!(request.text, "Bug bounty");
        assert!(request.payable && !request.answered);
        let asked = alex
            .chat_messages(sam_at_alex, 50)
            .unwrap()
            .into_iter()
            .find(|m| m.kind == "payment_request")
            .unwrap();
        assert!(asked.outgoing && !asked.payable);
        assert_eq!(asked.address, request.address);
        // Nothing paid by itself: rounds go by, the balance stays.
        sam.chat_tick(true);
        assert_eq!(sam.overview().unwrap().balance, balance);
        // Pay opens the normal send review with what was asked; cancelling
        // there sends nothing.
        let to = request.address.clone().unwrap();
        let review = sam
            .prepare_send(&to, request.amount.as_deref().unwrap())
            .unwrap();
        assert_eq!(
            Amount::parse_kstd(&review.amount),
            Amount::parse_kstd("1.25")
        );
        assert!(review.new_recipient);
        let no = No::default();
        assert!(sam.confirm_send(&no).is_err());
        assert!(
            no.0.borrow()[0].message.contains("1.25"),
            "{:?}",
            no.0.borrow()
        );
        assert_eq!(sam.overview().unwrap().balance, balance);
        // Approved: paid, and Alex is told.
        sam.prepare_send(&to, "1.25").unwrap();
        let txid = sam.confirm_send(&Yes).unwrap();
        sam.chat_tell_paid(alex_at_sam, &request.id, &txid).unwrap();
        tick_until(&[&sam, &alex], || {
            alex.chat_messages(sam_at_alex, 50)
                .unwrap()
                .iter()
                .any(|m| m.kind == "paid" && !m.outgoing && m.text == txid)
        });
        alex.chat_mark_read(sam_at_alex).unwrap();

        // Sam restarts the app: the same node and folder, a new AppCore.
        let before = sam.chat_messages(alex_at_sam, 50).unwrap();
        let group_before = sam.chat_group_messages(sams_group, 50).unwrap();
        drop(sam);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while relay.peers().iter().filter(|p| p.client).count() > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the closed app never left the relay"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let sam = open_app(&sam_node, "Sam");
        sam.unlock(PASSWORD).unwrap();
        let status = sam.chat_status();
        assert!(status.ready, "{:?}", status.problems);
        assert_eq!(status.name, "Sam");
        let contact = &sam.chat_contacts().unwrap()[0];
        assert!(contact.confirmed && contact.unread == 0);
        assert_eq!(contact.name, "Alex");
        let ids = |list: &[ChatMessage]| list.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(
            ids(&sam.chat_messages(alex_at_sam, 50).unwrap()),
            ids(&before)
        );
        let answered = sam
            .chat_messages(alex_at_sam, 50)
            .unwrap()
            .into_iter()
            .find(|m| m.kind == "payment_request")
            .unwrap();
        assert!(answered.answered && !answered.payable);
        assert_eq!(
            sam.chat_group_messages(sams_group, 50).unwrap(),
            group_before
        );
        assert_eq!(sam.chat_groups().unwrap()[0].state, "joined");

        // And chat carries on, each message arriving once.
        alex.chat_send_text(sam_at_alex, "Still there?").unwrap();
        alex.chat_group_send_text(group, "Group still works")
            .unwrap();
        tick_until(&[&alex, &sam], || {
            sam.chat_messages(alex_at_sam, 50).unwrap().len() == before.len() + 1
                && sam.chat_group_messages(sams_group, 50).unwrap().len() == group_before.len() + 1
        });
        assert_eq!(sam.chat_contacts().unwrap()[0].unread, 1);
        assert_eq!(sam.chat_groups().unwrap()[0].unread, 1);
        sam.chat_send_text(alex_at_sam, "Yes, after a restart")
            .unwrap();
        tick_until(&[&sam, &alex], || {
            alex.chat_messages(sam_at_alex, 50)
                .unwrap()
                .last()
                .is_some_and(|m| m.text == "Yes, after a restart")
        });
        // More rounds bring nothing twice.
        for _ in 0..3 {
            sam.chat_tick(true);
            alex.chat_tick(true);
        }
        assert_eq!(
            sam.chat_messages(alex_at_sam, 50).unwrap().len(),
            before.len() + 2
        );
        assert_eq!(
            sam.chat_group_messages(sams_group, 50).unwrap().len(),
            group_before.len() + 1
        );
        let texts: Vec<String> = alex
            .chat_messages(sam_at_alex, 50)
            .unwrap()
            .into_iter()
            .map(|m| m.text)
            .collect();
        let mut unique = texts.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), texts.len(), "{texts:?}");
        relay.request_shutdown();
    }

    /// Testers close the app at any time: after making an invite (sent by
    /// email, answered tomorrow), after pasting one before it went out,
    /// after making a group, and while a message is on its way to them.
    /// Each restart keeps its place and loses nothing.
    #[test]
    fn closing_the_app_at_any_step_of_adding_someone_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        chat::tests::TEST_DEFAULT_RELAYS.with(|r| *r.borrow_mut() = Some(vec![at.clone()]));
        let new_node = || {
            let chain =
                Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
            Node::new(chain).unwrap()
        };
        let open_app = |node: &Arc<Node>, name: &str| {
            AppCore::with_environment(
                Arc::clone(node),
                dir.path().join(name).join("wallet"),
                FAST,
                Arc::new(FixedEnvironment::default()),
            )
        };
        // Closed and opened again; `others` apps stay connected meanwhile.
        let restart = |core: AppCore, node: &Arc<Node>, name: &str, others: usize| {
            drop(core);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while relay.peers().iter().filter(|p| p.client).count() > others {
                assert!(std::time::Instant::now() < deadline, "never left the relay");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let core = open_app(node, name);
            core.unlock(PASSWORD).unwrap();
            assert!(
                core.chat_status().ready,
                "{:?}",
                core.chat_status().problems
            );
            core
        };
        let (alex_node, sam_node) = (new_node(), new_node());
        let alex = open_app(&alex_node, "Alex");
        alex.create_wallet(PASSWORD).unwrap();
        alex.chat_set_name("Alex").unwrap();
        let sam = open_app(&sam_node, "Sam");
        sam.create_wallet(PASSWORD).unwrap();
        sam.chat_set_name("Sam").unwrap();
        // Alex makes an invite and closes the app before Sam uses it.
        let invite = alex.chat_new_invite().unwrap();
        alex.chat_tick(true);
        let alex = restart(alex, &alex_node, "Alex", 1);
        // Sam pastes it and closes the app before the answer went out.
        let alex_at_sam = sam.chat_accept_invite(&invite.link).unwrap().contact;
        let sam = restart(sam, &sam_node, "Sam", 1);
        assert_eq!(sam.chat_contacts().unwrap()[0].id, alex_at_sam);
        tick_until(&[&sam, &alex], || {
            alex.chat_contacts().unwrap().len() == 1 && sam.chat_contacts().unwrap()[0].confirmed
        });
        let sam_at_alex = alex.chat_contacts().unwrap()[0].id;
        // A group made just before closing: its invite still goes.
        alex.chat_create_group("Testers", vec![sam_at_alex])
            .unwrap();
        let alex = restart(alex, &alex_node, "Alex", 1);
        tick_until(&[&alex, &sam], || {
            sam.chat_groups().unwrap().first().map(|g| g.state) == Some("invited")
        });
        sam.chat_group_join(sam.chat_groups().unwrap()[0].id)
            .unwrap();
        tick_until(&[&alex, &sam], || {
            [&alex, &sam].iter().all(|p| {
                p.chat_groups()
                    .unwrap()
                    .first()
                    .is_some_and(|g| g.state == "joined" && g.members.iter().all(|m| m.linked))
            })
        });
        // A message written while Sam's app is closed arrives once it opens,
        // once, and counts as unread.
        drop(sam);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while relay.peers().iter().filter(|p| p.client).count() > 1 {
            assert!(std::time::Instant::now() < deadline, "never left the relay");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        alex.chat_send_text(sam_at_alex, "while you were away")
            .unwrap();
        alex.chat_tick(true);
        let sam = open_app(&sam_node, "Sam");
        sam.unlock(PASSWORD).unwrap();
        tick_until(&[&alex, &sam], || {
            sam.chat_messages(alex_at_sam, 50).unwrap().len() == 1
        });
        for _ in 0..3 {
            sam.chat_tick(true);
        }
        let came = sam.chat_messages(alex_at_sam, 50).unwrap();
        assert_eq!(came.len(), 1);
        assert_eq!(came[0].text, "while you were away");
        assert_eq!(sam.chat_contacts().unwrap()[0].unread, 1);
        relay.request_shutdown();
    }

    // ---- M3b: bringing chats back, and older copies ----

    #[test]
    fn an_older_copy_of_the_chat_file_is_refused_and_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        core.create_wallet(PASSWORD).unwrap();
        core.chat_set_name("Now").unwrap();
        core.lock_wallet();
        // A copy of the chat file as it is now (say, a file backup).
        let folder = std::fs::read_dir(dir.path().join("chat"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let file = folder.join("chat.db");
        let copy = dir.path().join("copy.db");
        std::fs::copy(&file, &copy).unwrap();
        // The wallet is opened again (the chat file moves on).
        core.unlock(PASSWORD).unwrap();
        assert!(core.chat_status().ready);
        core.lock_wallet();
        // The old copy is put back: refused, set aside, and said so.
        std::fs::copy(&copy, &file).unwrap();
        core.unlock(PASSWORD).unwrap();
        let status = core.chat_status();
        assert!(!status.ready && status.can_set_up);
        assert!(
            status.problems[0].contains("older"),
            "{:?}",
            status.problems
        );
        assert!(!file.exists());
        let aside: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("chat.db.older-"))
            .collect();
        assert_eq!(aside.len(), 1);
        // Starting fresh works, and once set up it can't be started twice.
        core.chat_start_fresh(vec![]).unwrap();
        assert!(core.chat_status().ready);
        assert!(core.chat_start_fresh(vec![]).is_err());
        // And the fresh one opens again normally.
        core.lock_wallet();
        core.unlock(PASSWORD).unwrap();
        assert!(core.chat_status().ready);
    }

    #[test]
    fn chats_come_back_from_relays_after_a_restore_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, at) = relay_node(dir.path());
        let alex_home = dir.path().join("alex");
        let alex = core_in(&alex_home.join("wallet"));
        let words = alex.create_wallet(PASSWORD).unwrap();
        alex.chat_set_name("Alex").unwrap();
        alex.chat_set_relays(vec![at.clone()]).unwrap();
        let sam = chatter(&dir.path().join("sam"), "Sam", &at);
        connected(&alex, &sam);
        // Restoring starts chat again only with contacts who answered
        // (ADR 0041), so the backup must be taken after Sam's answer has
        // reached Alex; a post can wait a few seconds (ADR 0038).
        // The backup holding it is complete on the relay (its saving can wait
        // a round too).
        tick_until(&[&alex, &sam], || {
            alex.chat_contacts().unwrap()[0].confirmed
                && !lock(&alex.chat).as_ref().unwrap().backup_pending()
        });
        let status = alex.chat_status();
        assert!(status.backed_up.is_some(), "{:?}", status.problems);

        // Alex's computer is lost: it is gone from the relay too. (Kept
        // connected, it would hold one of the relay's 4 places for clients
        // from one address, which every app here shares: the restored
        // app's next connection would then fit only once its own restore
        // search had closed, a race.)
        drop(alex);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while relay.peers().iter().filter(|p| p.client).count() > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the lost app never left the relay"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        // The words restore the wallet elsewhere.
        let other = tempfile::tempdir().unwrap();
        let again = core_in(&other.path().join("wallet"));
        again.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        let status = again.chat_status();
        assert!(!status.ready && status.can_set_up);
        // A relay that holds nothing of theirs: nothing found, plainly.
        let empty_dir = tempfile::tempdir().unwrap();
        let (empty, empty_at) = relay_node(empty_dir.path());
        let none = again.chat_restore(vec![empty_at]).unwrap();
        assert!(!none.restored);
        assert!(!none.problems.is_empty());
        // Their relay: chat comes back, with Sam (needing a new invite).
        let back = again.chat_restore(vec![at.clone()]).unwrap();
        assert!(back.restored, "{:?}", back.problems);
        assert_eq!(back.contacts, 1);
        let status = again.chat_status();
        assert!(status.ready);
        assert_eq!(status.name, "Alex");
        assert_eq!(status.relays, vec![at.clone()]);
        let contact = &again.chat_contacts().unwrap()[0];
        assert_eq!(contact.name, "Sam");
        // Started again at once (ADR 0041): never shown as needing an invite.
        assert!(
            !contact.needs_reconnect,
            "{:?} {:?}",
            back.problems,
            again.chat_status().problems
        );
        assert!(contact.reconnecting);
        let sam_back = contact.id;
        // No new invite needed (ADR 0041): Alex's chat starts again with Sam
        // on its own, and Sam's answers.
        again.chat_tick(true);
        assert!(!again.chat_contacts().unwrap()[0].needs_reconnect);
        assert!(again.chat_contacts().unwrap()[0].reconnecting);
        assert!(!again.chat_contacts().unwrap()[0].no_answer);
        // Three days without an answer: the app suggests an invite instead.
        let later = unix_now() + chat::RECONNECT_PATIENCE_SECS + 60;
        assert!(lock(&again.chat).as_ref().unwrap().contacts(later).unwrap()[0].no_answer);
        assert_eq!(chat_titles(&sam.chat_tick(true)), ["Alex is back"]);
        again.chat_tick(true);
        again.chat_send_text(sam_back, "I'm back").unwrap();
        // A round's post to a second mailbox waits a few seconds (ADR
        // 0038): ticked until it arrives.
        let alex_at_sam = sam.chat_contacts().unwrap()[0].id;
        let last = |core: &AppCore, contact: i64| {
            core.chat_messages(contact, 10)
                .unwrap()
                .last()
                .map(|m| m.text.clone())
        };
        tick_until(&[&again, &sam], || {
            last(&sam, alex_at_sam).as_deref() == Some("I'm back")
        });
        sam.chat_send_text(alex_at_sam, "welcome back").unwrap();
        tick_until(&[&sam, &again], || {
            last(&again, sam_back).as_deref() == Some("welcome back")
        });
        // Once back, it can't be brought back over itself.
        assert!(again.chat_restore(vec![at.clone()]).is_err());
        // Badly named relays are refused before anything is looked for.
        let fresh = tempfile::tempdir().unwrap();
        let third = core_in(&fresh.path().join("wallet"));
        third.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        assert!(third
            .chat_restore(vec![])
            .unwrap_err()
            .contains("host:port"));
        empty.request_shutdown();
        relay.request_shutdown();
    }

    #[test]
    fn a_chat_started_fresh_is_brought_back_over_the_one_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let r1_dir = dir.path().join("r1");
        let r2_dir = dir.path().join("r2");
        std::fs::create_dir_all(&r1_dir).unwrap();
        std::fs::create_dir_all(&r2_dir).unwrap();
        let (r1, at1) = relay_node(&r1_dir);
        let (r2, at2) = relay_node(&r2_dir);
        let alex = core_in(&dir.path().join("alex").join("wallet"));
        let words = alex.create_wallet(PASSWORD).unwrap();
        assert_eq!(lock(&alex.chat).as_ref().unwrap().identity_number(), 1);
        alex.chat_set_name("Old").unwrap();
        alex.chat_set_relays(vec![at1.clone(), at2.clone()])
            .unwrap();
        alex.chat_tick(true);
        assert!(alex.chat_status().backed_up.is_some());

        // Restored elsewhere, and started fresh on one of the relays: the
        // old chat's backup is found there, so the new one numbers above it.
        let other = tempfile::tempdir().unwrap();
        let fresh = core_in(&other.path().join("wallet"));
        fresh.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        assert!(fresh
            .chat_start_fresh(vec!["no port".into()])
            .unwrap_err()
            .contains("host:port"));
        // A relay that can't be read: no fresh start (its number could fall
        // below the chat it replaces).
        let refused = fresh
            .chat_start_fresh(vec![at1.clone(), "127.0.0.1:1".into()])
            .unwrap_err();
        assert!(refused.contains("couldn't check"), "{refused}");
        assert!(!fresh.chat_status().ready);
        fresh.chat_start_fresh(vec![at1.clone()]).unwrap();
        assert_eq!(lock(&fresh.chat).as_ref().unwrap().identity_number(), 2);
        assert_eq!(fresh.chat_status().relays, vec![at1.clone()]);
        // The key the search saw is pinned before any round (ADR 0040).
        let pinned = |core: &AppCore| core.node_info().unwrap().relay_keys;
        assert_eq!(
            pinned(&fresh),
            vec![node_tab::RelayKey {
                relay: at1.clone(),
                key: Some(node_tab::fingerprint(&r1.public_key())),
            }]
        );
        fresh.chat_set_name("New").unwrap();
        fresh.chat_tick(true);
        assert!(fresh.chat_status().backed_up.is_some());

        // The old device saves again: not on r1, which now holds the new
        // chat, and it says so.
        alex.chat_set_name("Old, later").unwrap();
        alex.chat_tick(true);
        let problems = alex.chat_status().problems;
        assert!(alex.chat_status().other_chat_elsewhere);
        assert!(
            problems.iter().any(|p| p.contains("another chat")),
            "{problems:?}"
        );

        // A third device, from both relays: the new chat comes back, though
        // r2's old backup is the later one, and the other is mentioned.
        let third_dir = tempfile::tempdir().unwrap();
        let third = core_in(&third_dir.path().join("wallet"));
        third.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        let back = third.chat_restore(vec![at1.clone(), at2.clone()]).unwrap();
        assert!(back.restored, "{:?}", back.problems);
        // A restore pins the keys its relays proved, before any round: the
        // chat brought back uses r1 alone, so r2 (searched too) isn't pinned.
        assert_eq!(
            pinned(&third),
            vec![node_tab::RelayKey {
                relay: at1.clone(),
                key: Some(node_tab::fingerprint(&r1.public_key())),
            }]
        );
        assert_eq!(third.chat_status().name, "New");
        assert!(back.problems.iter().any(|p| p.contains("another chat")));
        assert_eq!(lock(&third.chat).as_ref().unwrap().identity_number(), 2);

        // The old device's owner keeps using it after all: it outranks the
        // fresh chat, and its next backup is the one brought back.
        alex.chat_keep_this_chat().unwrap();
        assert_eq!(lock(&alex.chat).as_ref().unwrap().identity_number(), 3);
        alex.chat_tick(true);
        assert!(!alex.chat_status().other_chat_elsewhere);
        let fourth_dir = tempfile::tempdir().unwrap();
        let fourth = core_in(&fourth_dir.path().join("wallet"));
        fourth.restore_wallet(&words.join(" "), PASSWORD).unwrap();
        let back = fourth.chat_restore(vec![at1.clone()]).unwrap();
        assert!(back.restored, "{:?}", back.problems);
        assert_eq!(fourth.chat_status().name, "Old, later");
        // With nothing to outrank, there is nothing to keep.
        assert!(alex.chat_keep_this_chat().is_err());
        r1.request_shutdown();
        r2.request_shutdown();
    }

    /// The open wallet's chat file.
    fn chat_file(dir: &std::path::Path) -> std::path::PathBuf {
        std::fs::read_dir(dir.join("chat"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("chat.db")
    }

    #[test]
    fn a_copy_taken_while_chat_was_open_is_refused_if_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        core.create_wallet(PASSWORD).unwrap();
        core.chat_set_name("Open").unwrap();
        // A backup program copies the file while the app is open.
        let file = chat_file(dir.path());
        let copy = dir.path().join("copy.db");
        std::fs::copy(&file, &copy).unwrap();
        // The app is closed cleanly (the count rises on closing too).
        core.lock_wallet();
        // Later the copy is put back: refused.
        std::fs::copy(&copy, &file).unwrap();
        core.unlock(PASSWORD).unwrap();
        let status = core.chat_status();
        assert!(!status.ready && status.can_set_up);
        assert!(status.problems[0].contains("older"));
    }

    #[test]
    fn a_store_made_fresh_starts_above_the_wallets_count() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(&dir.path().join("wallet"));
        core.create_wallet(PASSWORD).unwrap();
        for _ in 0..3 {
            core.lock_wallet();
            core.unlock(PASSWORD).unwrap();
        }
        let recorded = || {
            core.with_wallet(|a| a.wallet.chat_generation().map_err(say))
                .unwrap()
                .unwrap()
        };
        let before = recorded();
        // Set aside (an older copy put back), then started fresh.
        let file = chat_file(dir.path());
        let copy = dir.path().join("copy.db");
        core.lock_wallet();
        std::fs::copy(&file, &copy).unwrap();
        core.unlock(PASSWORD).unwrap();
        core.lock_wallet();
        std::fs::copy(&copy, &file).unwrap();
        core.unlock(PASSWORD).unwrap();
        assert!(!core.chat_status().ready);
        core.chat_start_fresh(vec![]).unwrap();
        // Even had the wallet's copy not been updated, the new file is not
        // behind it.
        let fresh = lock(&core.chat).as_ref().unwrap().generation().unwrap();
        assert!(fresh > before, "{fresh} vs {before}");
        assert_eq!(recorded(), fresh);
    }

    #[test]
    fn a_chat_file_held_by_another_copy_of_the_app_offers_nothing_to_set_up() {
        let dir = tempfile::tempdir().unwrap();
        let first = core_in(&dir.path().join("wallet"));
        first.create_wallet(PASSWORD).unwrap();
        // A second copy of the app on the same folder.
        let second = core_in(&dir.path().join("wallet"));
        second.unlock(PASSWORD).unwrap();
        let status = second.chat_status();
        assert!(!status.ready);
        assert!(!status.can_set_up, "the store is here, just held");
        assert!(status.problems[0].contains("another copy"));
        assert!(second.chat_start_fresh(vec![]).is_err());
    }
}
