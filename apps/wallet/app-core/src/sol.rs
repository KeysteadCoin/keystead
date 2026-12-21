//! SOL in the wallet app (phase 8, S2 and S3; ADR 0091): the balance,
//! checked by independent servers, receiving, and sending.
//!
//! - **Off unless chosen, and never on mainnet** (ADR 0091 #7): devnet on
//!   testnet; on regtest a local validator (`KEYSTEAD_SOL_RPC`, or
//!   `solana-test-validator`'s default address). Turned on in Advanced settings or with `KEYSTEAD_SOL=1`.
//! - **No key here:** the address comes from `wallet-core`; nothing in the
//!   app sees the seed.
//! - **Balance:** at least two of the default providers must give the same
//!   number (`keystead_sol::rpc`); one that differs is said plainly, and if
//!   none agree no balance is shown. The rent-exempt minimum is kept back
//!   and shown as not spendable yet. Refreshed from the price thread at
//!   most every 30 seconds, with no lock held while servers are asked.
//! - **Sending** (S3): `wallet-core` signs off a payment against the dollar
//!   limit, at SOL's price, before anything is signed (large ones to a new
//!   address wait 24 hours). The app's own window is then asked, a fresh
//!   blockhash fetched, and only then is it signed and handed to the
//!   servers. Paying an empty account less than Solana's rent minimum is
//!   refused before (the network would refuse it). Lock order: session,
//!   `btc`, `ltc`, then `sol`; no lock is held while servers are asked.

use std::path::Path;
use std::sync::Arc;

use keystead_btc::BtcWallet;
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_sol::{
    address_warning, cluster_for, parse_address, BalanceReading, Cluster, Https, SolAddress,
    SolRpc, Transport,
};
use keystead_wallet_core::safety::SafetyError;
use keystead_wallet_core::wallet::{PreparedSolSend, SOL};
use keystead_wallet_core::WalletError;
use serde::{Deserialize, Serialize};

use crate::btc::{price_note, say_priced, BtcScheduledItem};
use crate::sol_history::{
    Kept, SolHistory, SolHistoryItem, DISPUTED, HISTORY_SECS, NEW_PER_REFRESH, PAGES_PER_REFRESH,
    SPLITS_SAID, SPLIT_RETRY_SECS,
};
use crate::{qr_modules, say, AppCore, Approval, Approver, ReceiveInfo, UserError};

/// Makes the transport SOL's servers are asked over (a fake in tests).
pub(crate) type SolTransportFactory = Box<dyn Fn() -> Box<dyn Transport> + Send + Sync>;

/// The real one: HTTPS.
pub(crate) fn https() -> SolTransportFactory {
    Box::new(|| Box::new(Https::default()) as Box<dyn Transport>)
}

type Rpc = SolRpc<Box<dyn Transport>>;

/// The SOL setting, beside the wallet. Not secret.
pub const SOL_SETTINGS_FILE: &str = "sol.json";
/// A local `solana-test-validator`'s default RPC address (regtest).
const LOCAL_VALIDATOR: &str = "http://127.0.0.1:8899";
/// How often the balance is asked for.
const REFRESH_SECS: u64 = 30;
/// After the balance moves, the history is asked again once this long has
/// passed since it last was, rather than waiting out [`HISTORY_SECS`]: a
/// payment shows within about a minute.
const MOVED_SECS: u64 = 60;
/// Early refreshes between two full ones. Anyone can move the balance (a
/// tiny payment costs nothing on devnet), so this bounds what they can
/// make the wallet ask of rate-limited servers (review, M1).
const MOVED_RUNS: u32 = 2;

/// How much one history refresh asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refresh {
    /// The newest page, a few pages further back, and reads.
    Full,
    /// After the newest page split: that page again, and only if it agrees
    /// now, the rest as [`Refresh::Full`].
    SplitRetry,
    /// After the balance moved: the newest page and reads only, nothing
    /// further back. At most 1 + [`NEW_PER_REFRESH`] questions.
    Moved,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SolSettings {
    /// SOL in this wallet (devnet only for now). Off by default.
    #[serde(default)]
    pub enabled: bool,
}

impl SolSettings {
    pub(crate) fn load(wallet_dir: &Path) -> Self {
        std::fs::read(wallet_dir.join(SOL_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, wallet_dir: &Path) -> Result<(), UserError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(say)?;
        std::fs::write(wallet_dir.join(SOL_SETTINGS_FILE), bytes)
            .map_err(|_| "Could not save the SOL setting.".to_string())
    }
}

/// Whether SOL may run: never on mainnet; on a test network when the
/// setting or `KEYSTEAD_SOL=1` turns it on.
pub fn sol_allowed(
    network: Network,
    settings: &SolSettings,
    env_on: bool,
) -> Result<(), UserError> {
    cluster_for(network).map_err(|_| {
        "SOL isn't available on the main network yet: it waits for a separate review and a \
         test-network run."
            .to_string()
    })?;
    if !(settings.enabled || env_on) {
        return Err("SOL is off. You can turn it on in Settings, under Advanced.".into());
    }
    Ok(())
}

fn env_on() -> bool {
    std::env::var("KEYSTEAD_SOL").is_ok_and(|v| v == "1")
}

/// Lamports as SOL text, exact ("1.5", "0.00065024").
pub fn sol_text(lamports: u64) -> String {
    let whole = lamports / 1_000_000_000;
    let frac = lamports % 1_000_000_000;
    if frac == 0 {
        return whole.to_string();
    }
    let digits = format!("{frac:09}");
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// The open SOL side: its address, and the latest reading.
pub(crate) struct SolSide {
    address: SolAddress,
    rpc: Arc<Rpc>,
    /// A payment shown for confirming, not yet sent.
    pending: Option<PreparedSolSend>,
    reading: Option<BalanceReading>,
    /// The last balance servers agreed on, kept when a payment clears
    /// `reading`, so the reading after it still tells whether the balance
    /// moved (review, L2).
    seen_lamports: Option<u64>,
    /// The last failure, in plain words (servers disagreeing, or too few).
    problem: Option<String>,
    /// When the balance was last asked for.
    asked_at: u64,
    /// Payments signed here so far: a reading asked for before one is
    /// dropped when it comes back.
    sends: u64,
    history: HistoryState,
}

/// The history kept, and how its last refresh went.
struct HistoryState {
    /// Where it is kept, sealed at rest (ADR 0122).
    file: crate::history_file::HistoryFile,
    kept: Kept,
    /// When it was last asked for (0: never yet).
    asked_at: u64,
    /// Too few servers answered, or none could be read: in plain words.
    problem: Option<String>,
    /// Refreshes running in which the newest page split.
    splits: u32,
    /// A page further back that servers disagreed on: read again next time.
    disputed_page: bool,
    /// A gap's list ended before reaching known history: read again next
    /// time, and said.
    stalled: bool,
    /// Two agreed, but another server said something else.
    dissent: bool,
    /// The balance changed (or a payment went out) and no refresh has yet
    /// listed the newest page since.
    moved: bool,
    /// Early refreshes since the last full one.
    moved_runs: u32,
}

impl SolSide {
    /// A payment may be out: the balance seen before can't be spent again
    /// until the servers are asked anew (review of S3, M1), and a reading
    /// already on its way is dropped.
    fn payment_out(&mut self) {
        self.reading = None;
        self.asked_at = 0;
        self.sends = self.sends.wrapping_add(1);
    }
}

/// What one refresh found, asked with no lock held.
struct Fetched {
    kept: Kept,
    problem: Option<String>,
    split: bool,
    disputed_page: bool,
    stalled: bool,
    dissent: bool,
    /// Pages further back were asked for (so `disputed_page` and `stalled`
    /// are this refresh's word on them).
    paged: bool,
}

/// One refresh: the newest page (what is new is listed; more new than a
/// page leaves a gap), then down through any gap and further back a few
/// pages, then up to [`NEW_PER_REFRESH`] listed transactions read. What
/// servers disagree on stays listed and is asked for again, never the whole
/// history; what they agree they no longer keep is passed over; too few
/// answering stops the refresh, as the balance's does.
///
/// Servers a moment apart can list a different newest page (review of the
/// SOL history, M5): that split is retried sooner and said only when it
/// lasts. A retry (`split_retry`) asks for the newest page alone, so a
/// lasting split costs one page a minute for a few minutes, then a
/// normal refresh every [`HISTORY_SECS`] (second review, M1). At most
/// 1 + [`PAGES_PER_REFRESH`] + [`NEW_PER_REFRESH`] questions a refresh.
fn fetch_history(
    rpc: &Rpc,
    address: &SolAddress,
    mut kept: Kept,
    now: u64,
    how: Refresh,
) -> Fetched {
    use keystead_sol::history::MAX_PAGE;
    use keystead_sol::BalanceError;
    let mut problem = None;
    let (mut split, mut disputed_page, mut stalled, mut dissent) = (false, false, false, false);
    let mut paged = false;
    match rpc.signatures(address, None, MAX_PAGE) {
        Ok((page, d)) => {
            dissent |= d;
            kept.list_newest(&page);
        }
        Err(BalanceError::Disagree) => split = true,
        Err(e) => problem = Some(e.to_string()),
    }
    if split && how != Refresh::Full {
        return Fetched {
            kept,
            problem,
            split,
            disputed_page,
            stalled,
            dissent,
            paged,
        };
    }
    if problem.is_none() && how != Refresh::Moved {
        paged = true;
        for _ in 0..PAGES_PER_REFRESH {
            let Some((before, gap)) = kept.next_page() else {
                break;
            };
            match rpc.signatures(address, Some(&before), MAX_PAGE) {
                Ok((page, d)) => {
                    dissent |= d;
                    if gap {
                        if kept.list_gap(&page) {
                            stalled = true;
                            break;
                        }
                    } else {
                        kept.list_older(&page);
                    }
                }
                Err(BalanceError::Disagree) => {
                    disputed_page = true;
                    break;
                }
                Err(e) => {
                    problem = Some(e.to_string());
                    break;
                }
            }
        }
    }
    if problem.is_none() {
        for listed in kept.to_read(now, NEW_PER_REFRESH) {
            match rpc.transaction_effect(&listed.id, address) {
                Ok((Some(effect), d)) => {
                    dissent |= d;
                    kept.read(&listed, &effect);
                }
                Ok((None, d)) => {
                    dissent |= d;
                    kept.not_kept(&listed.id, now);
                }
                Err(BalanceError::Disagree) => kept.dispute(&listed.id, now),
                Err(e) => {
                    problem = Some(e.to_string());
                    break;
                }
            }
        }
    }
    Fetched {
        kept,
        problem,
        split,
        disputed_page,
        stalled,
        dissent,
        paged,
    }
}

/// SOL for the Home and SOL screens. Amounts are SOL text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SolStatus {
    /// SOL can be turned on here (a test network).
    pub available: bool,
    pub enabled: bool,
    /// The SOL side is open (enabled, and this wallet unlocked).
    pub running: bool,
    /// What can be sent: the balance less the rent-exempt minimum.
    pub spendable: String,
    /// Kept back as Solana's rent-exempt minimum.
    pub not_spendable_yet: String,
    /// "off", "starting", "ok", "disagree" or "problem".
    pub sync: &'static str,
    pub sync_words: String,
    /// The latest agreed dollar price of one SOL, if any.
    pub price_usd: Option<String>,
    pub price_fresh: bool,
    /// "devnet" or "localnet".
    pub network: String,
}

impl AppCore {
    pub fn sol_settings(&self) -> SolSettings {
        SolSettings::load(&self.wallet_dir)
    }

    /// Saves the SOL setting, opening or closing SOL at once if this wallet
    /// is unlocked. Turning it on is refused on mainnet.
    pub fn set_sol_settings(&self, settings: SolSettings) -> Result<SolSettings, UserError> {
        if settings.enabled {
            sol_allowed(self.network, &settings, false)?;
        }
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        settings.save(&self.wallet_dir)?;
        if self.sol_gate().is_ok() {
            self.open_sol();
        } else {
            *lock(&self.sol) = None;
        }
        Ok(settings)
    }

    pub(crate) fn sol_gate(&self) -> Result<(), UserError> {
        sol_allowed(self.network, &self.sol_settings(), env_on())
    }

    /// Opens SOL for the unlocked wallet, if it is on. Logged, never fatal.
    pub(crate) fn open_sol(&self) {
        if self.sol_gate().is_err() || lock(&self.sol).is_some() {
            return;
        }
        let Ok(cluster) = cluster_for(self.network) else {
            return;
        };
        let transport = (lock(&self.sol_transport))();
        let rpc = match (cluster, std::env::var("KEYSTEAD_SOL_RPC").ok()) {
            // Still checked to be on this network (review of S2, M1).
            (_, Some(url)) => SolRpc::own_node(url.trim(), cluster, transport),
            (Cluster::Devnet, None) => SolRpc::public(cluster, transport),
            // A local `solana-test-validator`, on its default port.
            (Cluster::Localnet, None) => SolRpc::own_node(LOCAL_VALIDATOR, cluster, transport),
        };
        // Stored while the session is held: locking takes the session
        // before it clears SOL, so a lock can't leave this behind (review
        // of S2, L1). Lock order: session, then `sol`.
        let rpc = Arc::new(rpc);
        let opened = self.with_wallet(|active| {
            let address = active.wallet.sol_address().map_err(say)?;
            let file = crate::history_file::HistoryFile::new(
                &self.wallet_dir,
                active.wallet.at_rest(),
                active.wallet.history_sealed(),
            );
            let mut sol = lock(&self.sol);
            if sol.is_none() {
                *sol = Some(SolSide {
                    address,
                    rpc,
                    pending: None,
                    reading: None,
                    seen_lamports: None,
                    problem: None,
                    asked_at: 0,
                    sends: 0,
                    history: HistoryState {
                        kept: Kept::load(&file, &address.to_string()),
                        file,
                        asked_at: 0,
                        problem: None,
                        splits: 0,
                        disputed_page: false,
                        stalled: false,
                        dissent: false,
                        moved: false,
                        moved_runs: 0,
                    },
                });
            }
            Ok(())
        });
        if opened.is_ok() {
            self.activity.push("SOL opened");
        }
    }

    /// Asks the servers for the balance, at most every 30 seconds. Blocking
    /// (it asks servers over the internet): called from the price thread.
    /// No lock is held while they are asked.
    pub fn sol_tick(&self) {
        if self.sol_gate().is_err() {
            return;
        }
        self.sol_balance_tick();
        self.sol_history_tick();
    }

    /// The history, at most every [`HISTORY_SECS`]; no lock is held while
    /// the servers are asked.
    fn sol_history_tick(&self) {
        let now = unix_now();
        let asked = {
            let mut sol = lock(&self.sol);
            let Some(side) = sol.as_mut() else {
                return;
            };
            let h = &mut side.history;
            let since = now.saturating_sub(h.asked_at);
            let how = if h.asked_at == 0 || since >= HISTORY_SECS {
                Refresh::Full
            } else if h.splits > 0 && h.splits < SPLITS_SAID && since >= SPLIT_RETRY_SECS {
                // A split newest page is asked again sooner, a few times only.
                Refresh::SplitRetry
            } else if h.moved && h.moved_runs < MOVED_RUNS && since >= MOVED_SECS {
                Refresh::Moved
            } else {
                return;
            };
            h.asked_at = now;
            match how {
                Refresh::Full => h.moved_runs = 0,
                Refresh::Moved => h.moved_runs += 1,
                Refresh::SplitRetry => {}
            }
            (Arc::clone(&side.rpc), side.address, h.kept.clone(), how)
        };
        let (rpc, address, kept, how) = asked;
        let fetched = fetch_history(&rpc, &address, kept.clone(), now, how);
        if let Some(side) = lock(&self.sol).as_mut() {
            // Still the same wallet (it may have been locked meanwhile).
            if side.address != address {
                return;
            }
            let h = &mut side.history;
            let listed_newest = !fetched.split && fetched.problem.is_none();
            h.problem = fetched.problem;
            h.dissent = fetched.dissent;
            if fetched.split {
                h.splits = h.splits.saturating_add(1);
            } else {
                h.splits = 0;
            }
            // A refresh that read nothing further back leaves what was
            // found there last time standing.
            if fetched.paged {
                h.disputed_page = fetched.disputed_page;
                h.stalled = fetched.stalled;
            }
            // The newest page listed: whatever moved the balance is in it
            // (or a later refresh lists it). Kept on a split or a problem,
            // so the payment isn't left for the 5-minute one (review, L3).
            if listed_newest {
                h.moved = false;
            }
            if fetched.kept != kept {
                fetched.kept.save(&h.file);
                h.kept = fetched.kept;
            }
        }
    }

    /// The balance, at most every 30 seconds.
    fn sol_balance_tick(&self) {
        if self.sol_gate().is_err() {
            return;
        }
        let now = unix_now();
        let (rpc, address, sends) = {
            let mut sol = lock(&self.sol);
            let Some(side) = sol.as_mut() else {
                return;
            };
            if side.asked_at != 0 && now.saturating_sub(side.asked_at) < REFRESH_SECS {
                return;
            }
            side.asked_at = now;
            (Arc::clone(&side.rpc), side.address, side.sends)
        };
        let result = rpc.balance(&address);
        if let Some(side) = lock(&self.sol).as_mut() {
            // Still the same wallet (it may have been locked meanwhile),
            // and no payment went out while the servers were asked.
            if side.address != address || side.sends != sends {
                return;
            }
            match result {
                Ok(reading) => {
                    // A payment in or out: its history row soon after.
                    if side.seen_lamports.is_some_and(|l| l != reading.lamports) {
                        side.history.moved = true;
                    }
                    side.seen_lamports = Some(reading.lamports);
                    side.reading = Some(reading);
                    side.problem = None;
                }
                Err(e) => side.problem = Some(e.to_string()),
            }
        }
    }

    /// The SOL history, newest first, worded as the balance is: what two
    /// servers run by different companies agreed on, with a line for what
    /// they didn't, and the balance's own words when too few answered.
    pub fn sol_history(&self, limit: u32) -> SolHistory {
        let mut history = SolHistory {
            items: Vec::new(),
            sync: "off",
            sync_words: "SOL is off.".into(),
            incomplete: false,
            notes: Vec::new(),
        };
        if self.sol_gate().is_err() {
            return history;
        }
        let sol = lock(&self.sol);
        let Some(side) = sol.as_ref() else {
            history.sync_words = "SOL opens when this wallet is unlocked.".into();
            return history;
        };
        let h = &side.history;
        // What was agreed stays shown beside any problem since.
        history.items = h
            .kept
            .seen
            .iter()
            .take(limit as usize)
            .map(SolHistoryItem::from)
            .collect();
        history.incomplete = h.kept.incomplete() || h.splits > 0;
        history.notes = h.kept.notes();
        let disputed = h.kept.disputed() || h.disputed_page || h.splits >= SPLITS_SAID;
        (history.sync, history.sync_words) = if let Some(problem) = &h.problem {
            (
                "problem",
                format!("Your SOL history couldn't be checked: {problem}. It will be tried again."),
            )
        } else if h.asked_at == 0 {
            ("starting", "Asking Solana servers for your history…".into())
        } else if h.stalled {
            (
                "problem",
                "Your SOL history couldn't be checked: Solana servers stopped listing it \
                 partway. It will be tried again."
                    .into(),
            )
        } else if disputed {
            ("disagree", DISPUTED.into())
        } else if h.dissent {
            (
                "disagree",
                "Solana servers run by different companies agree on your history, but another \
                 said something else. Using your own Solana node is safest."
                    .into(),
            )
        } else if side.rpc.is_own_node() {
            ("ok", "Checked by your own Solana node.".into())
        } else {
            (
                "ok",
                "Checked by Solana servers run by different companies.".into(),
            )
        };
        history
    }

    pub fn sol_status(&self) -> SolStatus {
        let network = match cluster_for(self.network) {
            Ok(Cluster::Devnet) => "devnet",
            Ok(Cluster::Localnet) => "localnet",
            Err(_) => "mainnet",
        }
        .to_string();
        let (price_usd, price_fresh) =
            crate::price::shown_price(self.network, *lock(&self.sol_price), unix_now());
        let mut status = SolStatus {
            available: self.network != Network::Mainnet,
            enabled: self.sol_gate().is_ok(),
            running: false,
            spendable: "0".into(),
            not_spendable_yet: "0".into(),
            sync: "off",
            sync_words: "SOL is off.".into(),
            price_usd,
            price_fresh,
            network,
        };
        if !status.enabled {
            return status;
        }
        let sol = lock(&self.sol);
        let Some(side) = sol.as_ref() else {
            status.sync_words = "SOL opens when this wallet is unlocked.".into();
            return status;
        };
        status.running = true;
        // A figure only while it is current (none beside an error).
        if let (Some(reading), None) = (&side.reading, &side.problem) {
            status.spendable = sol_text(reading.spendable());
            status.not_spendable_yet = sol_text(reading.kept_for_rent());
        }
        (status.sync, status.sync_words) = match (&side.reading, &side.problem) {
            (_, Some(problem)) => (
                "problem",
                format!("Your SOL balance couldn't be checked: {problem}. It will be tried again."),
            ),
            (None, None) => ("starting", "Asking Solana servers for your balance…".into()),
            (Some(r), None) if r.disagreement => (
                "disagree",
                format!(
                    "{} Solana servers run by different companies agree, but another said \
                     something else. Using your own Solana node is safest.",
                    r.agreeing
                ),
            ),
            (Some(_), None) if side.rpc.is_own_node() => {
                ("ok", "Checked by your own Solana node.".into())
            }
            (Some(r), None) => (
                "ok",
                format!(
                    "Checked by {} Solana servers run by different companies.",
                    r.agreeing
                ),
            ),
        };
        status
    }

    /// An address to receive SOL at, with its QR code.
    pub fn sol_receive(&self) -> Result<ReceiveInfo, UserError> {
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        self.sol_gate()?;
        let address = lock(&self.sol)
            .as_ref()
            .map(|side| side.address.to_string())
            .ok_or_else(|| "SOL opens when this wallet is unlocked.".to_string())?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    /// Takes an agreed SOL price (micro-dollars per coin) seen at `now`.
    pub(crate) fn observe_sol_price(&self, price: crate::price::MicroUsd, now: u64) {
        *lock(&self.sol_price) = Some((price, now));
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self.with_wallet(|active| {
                active
                    .wallet
                    .observe_usd_price(keystead_wallet_core::wallet::SOL, per_coin)
                    .map_err(say)
            });
        }
    }

    pub(crate) fn observe_sol_disagreement(&self) {
        let _ = self.with_wallet(|active| {
            active
                .wallet
                .observe_usd_disagreement(keystead_wallet_core::wallet::SOL)
                .map_err(say)
        });
    }
}

/// A SOL payment shown for confirming. Amounts are SOL text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SolSendPreview {
    pub address: String,
    pub amount: String,
    pub fee: String,
    pub total: String,
    pub new_recipient: bool,
    /// Large and to a new address: nothing was signed; it can only be
    /// scheduled.
    pub needs_wait: bool,
    /// The fee is more than a tenth of the amount.
    pub high_fee: bool,
    /// Set while the price is over an hour old (ADR 0090 #12).
    pub price_note: Option<String>,
    /// The address looks like another chain's with a typo, or isn't an
    /// ordinary wallet's: check it.
    pub warning: Option<String>,
}

/// SOL text as lamports, exact (9 decimals), or the plain error.
pub fn parse_sol(text: &str) -> Result<u64, UserError> {
    let refused = || "Enter the amount in SOL as a number, for example 0.5".to_string();
    let text = text.trim();
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && frac.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 9
    {
        return Err(refused());
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| refused())?
    };
    let frac: u64 = format!("{frac:0<9}").parse().map_err(|_| refused())?;
    whole
        .checked_mul(1_000_000_000)
        .and_then(|w| w.checked_add(frac))
        .filter(|l| *l > 0)
        .ok_or_else(refused)
}

const SOL_NOT_APPROVED: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";

impl AppCore {
    /// What the servers agreed the account can spend, and its servers.
    /// No figure while the last check failed or none has come yet.
    fn sol_spendable(&self) -> Result<(u64, u64, Arc<Rpc>), UserError> {
        let sol = lock(&self.sol);
        let side = sol
            .as_ref()
            .ok_or_else(|| "SOL opens when this wallet is unlocked.".to_string())?;
        match (&side.reading, &side.problem) {
            (Some(r), None) => Ok((r.spendable(), r.rent_min, Arc::clone(&side.rpc))),
            _ => Err(
                "Your SOL balance hasn't been checked by the servers yet, so nothing can \
                      be sent. Try again in a moment."
                    .into(),
            ),
        }
    }

    /// Paying an empty account less than the rent minimum: refused before
    /// anything is counted (the network refuses it anyway). Asked of the
    /// servers, two agreeing, with no lock held.
    fn sol_check_recipient(
        rpc: &Rpc,
        to: &str,
        lamports: u64,
        rent_min: u64,
    ) -> Result<(), UserError> {
        if lamports >= rent_min {
            return Ok(());
        }
        let to = parse_address(to.trim()).map_err(say)?;
        let reading = rpc.balance(&to).map_err(say)?;
        if reading.lamports == 0 {
            return Err(format!(
                "That SOL account is empty, and Solana needs at least {} SOL in an account. \
                 Send at least that much.",
                sol_text(rent_min)
            ));
        }
        Ok(())
    }

    /// Runs `f` with the open Bitcoin and Litecoin wallets (for the dollar
    /// limit's history floor), then holding `sol`. Called with the session
    /// held: the lock order is session, `btc`, `ltc`, `sol`.
    fn with_sol_and_others<T>(
        &self,
        f: impl FnOnce(&mut SolSide, &[&BtcWallet]) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let btc = lock(&self.btc);
        let ltc = lock(&self.ltc);
        let others: Vec<&BtcWallet> = btc
            .iter()
            .chain(ltc.iter())
            .map(|side| &side.wallet)
            .collect();
        let mut sol = lock(&self.sol);
        let side = sol
            .as_mut()
            .ok_or_else(|| "SOL opens when this wallet is unlocked.".to_string())?;
        f(side, &others)
    }

    fn sol_price_note(wallet: &keystead_wallet_core::Wallet) -> Option<String> {
        price_note(wallet.safety_state().ok()?.usd_price(SOL, unix_now())?)
            .map(|n| n.replace("Bitcoin", "SOL"))
    }

    /// Builds a SOL payment under the spending-safety rules and shows what
    /// it costs. Nothing is signed until [`AppCore::confirm_sol_send`].
    pub fn prepare_sol_send(
        &self,
        to: &str,
        amount_text: &str,
    ) -> Result<SolSendPreview, UserError> {
        self.sol_gate()?;
        let lamports = parse_sol(amount_text)?;
        let to = to.trim().to_string();
        let (spendable, rent_min, rpc) = self.sol_spendable()?;
        Self::sol_check_recipient(&rpc, &to, lamports, rent_min)?;
        self.with_wallet(|active| {
            let note = Self::sol_price_note(&active.wallet);
            self.with_sol_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.sol_not_sent(old);
                }
                match active
                    .wallet
                    .prepare_sol_send(&to, lamports, spendable, others)
                {
                    Ok(prepared) => {
                        let preview = sol_preview(&prepared, &to);
                        side.pending = Some(prepared);
                        Ok(preview)
                    }
                    Err(WalletError::Safety(SafetyError::NeedsWait)) => Ok(SolSendPreview {
                        address: to.clone(),
                        amount: sol_text(lamports),
                        fee: String::new(),
                        total: String::new(),
                        new_recipient: true,
                        needs_wait: true,
                        high_fee: false,
                        price_note: note,
                        warning: sol_warning(&to),
                    }),
                    Err(e) => Err(say_priced(e, note)),
                }
            })
        })
    }

    /// Sends the SOL payment last shown, once the user approves it through
    /// `approver`: a fresh blockhash is fetched, the payment signed in
    /// `wallet-core`, and handed to the servers.
    pub fn confirm_sol_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, shown) = {
            let sol = lock(&self.sol);
            let prepared = sol
                .as_ref()
                .and_then(|s| s.pending.as_ref())
                .ok_or("There is no SOL payment waiting to be confirmed.")?;
            (sol_approval(prepared), (prepared.to(), prepared.lamports()))
        };
        if !self.ask(approver, &approval)? {
            return Err(SOL_NOT_APPROVED.into());
        }
        let rpc = lock(&self.sol)
            .as_ref()
            .map(|s| Arc::clone(&s.rpc))
            .ok_or("SOL opens when this wallet is unlocked.")?;
        // Fetched now: it expires in a minute or two.
        let blockhash = rpc.latest_blockhash().map_err(|e| {
            format!(
                "Couldn't reach Solana's servers to send it ({e}). It is still waiting: try again."
            )
        })?;
        // Signed under the session, then sent with no lock held.
        let (prepared, signed) = self.with_wallet(|active| {
            let mut sol = lock(&self.sol);
            let side = sol
                .as_mut()
                .ok_or("SOL opens when this wallet is unlocked.")?;
            let mut prepared = side
                .pending
                .take()
                .ok_or("There is no SOL payment waiting to be confirmed.")?;
            // Another payment took its place while the window was open:
            // given back, never signed (review of S3, M2).
            if (prepared.to(), prepared.lamports()) != shown {
                let _ = active.wallet.sol_not_sent(prepared);
                return Err(crate::NOT_SHOWN.into());
            }
            match active.wallet.sign_sol_send(&mut prepared, &blockhash) {
                Ok(signed) => Ok((prepared, signed)),
                Err(e) => Err(say(e)),
            }
        })?;
        // From here the payment may be out: the balance seen before can't
        // be spent again until the servers are asked anew (review of S3,
        // M1), and a reading already on its way is dropped.
        if let Some(side) = lock(&self.sol).as_mut() {
            side.payment_out();
        }
        let sent = rpc.send(&signed);
        self.with_wallet(|active| match sent {
            Ok(()) => {
                active.wallet.sol_sent(prepared).map_err(say)?;
                self.activity.push("A SOL payment was sent to the network");
                Ok(signed.id())
            }
            Err(e) => {
                // A server may have passed it on anyway: it stays counted,
                // and the user is told it may be out (review of S3, H1).
                active.wallet.sol_maybe_sent(prepared);
                self.activity
                    .push("A SOL payment's sending couldn't be confirmed");
                Err(format!(
                    "Solana's servers didn't confirm taking the payment ({e}). It may still go \
                     through: wait a minute and check your balance before sending again. It \
                     counts against today's limit either way. Its id: {}",
                    signed.id()
                ))
            }
        })
    }

    /// Drops the SOL payment shown, giving its count back.
    pub fn cancel_sol_send(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(side) = lock(&self.sol).as_mut() {
                if let Some(prepared) = side.pending.take() {
                    let _ = active.wallet.sol_not_sent(prepared);
                }
            }
            Ok(())
        });
    }

    /// Schedules a large SOL payment to a new address to wait 24 hours.
    pub fn schedule_sol_send(
        &self,
        to: &str,
        amount_text: &str,
    ) -> Result<BtcScheduledItem, UserError> {
        self.sol_gate()?;
        let lamports = parse_sol(amount_text)?;
        let to = to.trim().to_string();
        let (spendable, rent_min, rpc) = self.sol_spendable()?;
        Self::sol_check_recipient(&rpc, &to, lamports, rent_min)?;
        self.with_wallet(|active| {
            let note = Self::sol_price_note(&active.wallet);
            self.with_sol_and_others(|_, others| {
                let s = active
                    .wallet
                    .schedule_sol_send(&to, lamports, spendable, others)
                    .map_err(|e| say_priced(e, note.clone()))?;
                Ok(BtcScheduledItem {
                    id: s.id,
                    address: s.address,
                    amount: sol_text(s.amount_units),
                    ready_at: s.ready_at,
                    ready: false,
                    price_note: note,
                })
            })
        })
    }

    /// SOL payments waiting out their 24 hours.
    pub fn sol_scheduled(&self) -> Result<Vec<BtcScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .usd
                .scheduled
                .iter()
                .filter(|s| s.asset == SOL)
                .map(|s| BtcScheduledItem {
                    id: s.id,
                    address: s.address.clone(),
                    amount: sol_text(s.amount_units),
                    ready_at: s.ready_at,
                    ready: now >= s.ready_at && chain >= s.ready_at,
                    price_note: None,
                })
                .collect())
        })
    }

    /// Builds a scheduled SOL payment whose wait is over, to confirm with
    /// [`AppCore::confirm_sol_send`].
    pub fn prepare_scheduled_sol_send(&self, id: u64) -> Result<SolSendPreview, UserError> {
        self.sol_gate()?;
        let (spendable, _, _) = self.sol_spendable()?;
        self.with_wallet(|active| {
            let note = Self::sol_price_note(&active.wallet);
            self.with_sol_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.sol_not_sent(old);
                }
                let prepared = active
                    .wallet
                    .prepare_scheduled_sol_send(id, spendable, others)
                    .map_err(|e| say_priced(e, note))?;
                let to = prepared.to().to_string();
                let preview = sol_preview(&prepared, &to);
                side.pending = Some(prepared);
                Ok(preview)
            })
        })
    }

    /// Tests: SOL's servers faked.
    #[cfg(test)]
    pub(crate) fn use_sol_transport(&self, factory: SolTransportFactory) {
        *lock(&self.sol_transport) = factory;
    }

    /// Tests: the history is due again at the next tick.
    #[cfg(test)]
    pub(crate) fn sol_history_due(&self) {
        if let Some(side) = lock(&self.sol).as_mut() {
            side.history.asked_at = 0;
        }
    }

    /// Tests: as if `secs` had passed since the balance and the history
    /// were last asked for.
    #[cfg(test)]
    pub(crate) fn sol_age(&self, secs: u64) {
        if let Some(side) = lock(&self.sol).as_mut() {
            side.asked_at = side.asked_at.saturating_sub(secs);
            side.history.asked_at = side.history.asked_at.saturating_sub(secs);
        }
    }

    /// Tests: as `confirm_sol_send` does once a payment may be out.
    #[cfg(test)]
    pub(crate) fn sol_payment_out(&self) {
        if let Some(side) = lock(&self.sol).as_mut() {
            side.payment_out();
        }
    }

    /// Tests: a balance as if the servers had just agreed on it.
    #[cfg(test)]
    pub(crate) fn set_sol_reading(&self, reading: BalanceReading) {
        if let Some(side) = lock(&self.sol).as_mut() {
            side.reading = Some(reading);
            side.problem = None;
            side.asked_at = unix_now();
        }
    }
}

/// The address's warning, if any: another chain's lookalike, or not an
/// ordinary wallet's (a program's, or a typo that still decodes).
fn sol_warning(to: &str) -> Option<String> {
    if let Some(w) = address_warning(to) {
        return Some(w.to_string());
    }
    match parse_address(to) {
        Ok(a) if !a.is_on_curve() => Some(
            "This address isn't an ordinary wallet's: it may belong to a program, or have a \
             typo that still reads as an address. Check it: SOL sent to the wrong address can't \
             come back."
                .into(),
        ),
        _ => None,
    }
}

fn sol_preview(prepared: &PreparedSolSend, to: &str) -> SolSendPreview {
    let amount = prepared.lamports();
    let fee = prepared.fee();
    SolSendPreview {
        address: prepared.to().to_string(),
        amount: sol_text(amount),
        fee: sol_text(fee),
        total: sol_text(amount.saturating_add(fee)),
        new_recipient: prepared.new_recipient(),
        needs_wait: false,
        high_fee: fee.saturating_mul(10) > amount,
        price_note: prepared
            .counted_at()
            .and_then(price_note)
            .map(|n| n.replace("Bitcoin", "SOL")),
        warning: sol_warning(to),
    }
}

/// The approval dialog for a SOL payment, from the payment signed off.
fn sol_approval(prepared: &PreparedSolSend) -> Approval {
    let amount = sol_text(prepared.lamports());
    let fee = sol_text(prepared.fee());
    let total = sol_text(prepared.lamports().saturating_add(prepared.fee()));
    let to = prepared.to().to_string();
    let mut lines = vec![
        format!("Send {amount} SOL to\n{to}"),
        format!("Network fee: {fee} SOL. In all, {total} SOL leaves this wallet."),
    ];
    if prepared.new_recipient() {
        lines.push("This wallet has never paid this address before. Check it.".into());
    }
    if let Some(w) = sol_warning(&to) {
        lines.push(w);
    }
    if let Some(note) = prepared.counted_at().and_then(price_note) {
        lines.push(note.replace("Bitcoin", "SOL"));
    }
    lines.push("Payments can't be undone.".into());
    Approval {
        title: "Approve this SOL payment".into(),
        message: lines.join("\n\n"),
        accept: "Send".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Devnet's servers, by URL: every one lists `listed` (newest first,
    /// or the page before `before`), and describes each transaction as a
    /// 0.5 SOL receipt; each URL in `differ` describes transaction byte 6
    /// as an amount of its own; every server answers `null` (no longer
    /// kept) for the bytes in `gone`; the k-th URL in `lag` is k + 1
    /// transactions behind on the newest page.
    #[derive(Clone, Default)]
    struct Servers {
        ours: String,
        listed: Vec<u8>,
        differ: Vec<String>,
        gone: Vec<u8>,
        lag: Vec<String>,
    }

    impl Transport for Servers {
        fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, keystead_sol::RpcError> {
            let v: serde_json::Value = serde_json::from_slice(body).unwrap();
            let id = |b: u8| keystead_sol::rpc::base58_id(&[b; 64]);
            let key = |b: u8| keystead_sol::rpc::base58_id(&[b; 32]);
            let result = match v["method"].as_str().unwrap() {
                "getGenesisHash" => serde_json::json!(keystead_sol::rpc::DEVNET_GENESIS),
                "getSignaturesForAddress" => {
                    let before = v["params"][1]["before"].as_str().map(str::to_string);
                    let start = match before {
                        Some(b) => self.listed.iter().position(|s| id(*s) == b).unwrap() + 1,
                        None => self.lag.iter().position(|u| u == url).map_or(0, |k| k + 1),
                    };
                    serde_json::Value::Array(
                        self.listed[start.min(self.listed.len())..]
                            .iter()
                            .take(keystead_sol::history::MAX_PAGE)
                            .map(|s| serde_json::json!({ "signature": id(*s), "slot": u64::from(*s), "blockTime": null, "err": null }))
                            .collect(),
                    )
                }
                "getTransaction" => {
                    let sig = v["params"][0].as_str().unwrap();
                    if self.gone.iter().any(|b| id(*b) == sig) {
                        serde_json::Value::Null
                    } else {
                        let lamports: u64 = match self.differ.iter().position(|u| u == url) {
                            Some(i) if sig == id(6) => 400_000_000 - i as u64 * 1_000_000,
                            _ => 500_000_000,
                        };
                        let mut data = 2u32.to_le_bytes().to_vec();
                        data.extend_from_slice(&lamports.to_le_bytes());
                        serde_json::json!({
                            "slot": 1, "blockTime": null,
                            "meta": { "err": null, "fee": 5_000,
                                      "preBalances": [9_000_000_000u64, 0, 1],
                                      "postBalances": [8_999_995_000u64 - lamports, lamports, 1] },
                            "transaction": { "message": {
                                "accountKeys": [key(9), self.ours.clone(), "11111111111111111111111111111111"],
                                "instructions": [{ "programIdIndex": 2, "accounts": [0, 1], "data": keystead_sol::rpc::base58_id(&data) }]
                            } }
                        })
                    }
                }
                other => panic!("unexpected {other}"),
            };
            Ok(serde_json::to_vec(
                &serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": result }),
            )
            .unwrap())
        }
    }

    use crate::sol_history::NULLS_TO_GONE;

    fn devnet(servers: &Servers) -> Rpc {
        SolRpc::public(
            Cluster::Devnet,
            Box::new(servers.clone()) as Box<dyn Transport>,
        )
    }

    fn urls() -> Vec<String> {
        keystead_sol::rpc::default_providers(Cluster::Devnet)
            .into_iter()
            .map(|p| p.url)
            .collect()
    }

    fn slots(kept: &Kept) -> Vec<u64> {
        kept.seen.iter().map(|s| s.slot).collect()
    }

    /// Refreshes until nothing is left to read (at most `limit` times).
    fn refresh_all(servers: &Servers, ours: &SolAddress, mut kept: Kept, limit: usize) -> Kept {
        let rpc = devnet(servers);
        for day in 0..limit as u64 {
            // A day apart: every wait is over.
            let fetched = fetch_history(&rpc, ours, kept, (day + 1) * 86_400, Refresh::Full);
            assert!(fetched.problem.is_none() && !fetched.split);
            kept = fetched.kept;
            if !kept.incomplete() {
                return kept;
            }
        }
        panic!("still reading after {limit} refreshes");
    }

    #[test]
    fn a_disputed_transaction_is_left_out_said_and_asked_for_again() {
        let ours = SolAddress::from_bytes([1; 32]);
        // Each company says something different about transaction 6.
        let servers = Servers {
            ours: ours.to_string(),
            listed: vec![7, 6, 5],
            differ: urls()[2..].to_vec(),
            ..Servers::default()
        };
        let fetched = fetch_history(&devnet(&servers), &ours, Kept::default(), 0, Refresh::Full);
        assert!(fetched.problem.is_none());
        assert_eq!(slots(&fetched.kept), [7, 5]);
        assert!(fetched
            .kept
            .seen
            .iter()
            .all(|s| s.received == 500_000_000 && s.plain));
        assert!(fetched.kept.disputed() && fetched.kept.incomplete());

        // Still disputed while the list moves on past it.
        let servers = Servers {
            listed: (5..=40).rev().collect(),
            ..servers
        };
        let kept = fetch_history(&devnet(&servers), &ours, fetched.kept, 0, Refresh::Full).kept;
        assert!(kept.disputed(), "remembered, not dropped from view");

        // Once they agree, it is read.
        let servers = Servers {
            differ: Vec::new(),
            ..servers
        };
        let kept = refresh_all(&servers, &ours, kept, 10);
        assert!(!kept.disputed());
        assert_eq!(slots(&kept), (5..=40).rev().collect::<Vec<u64>>());
    }

    #[test]
    fn more_new_than_a_page_between_refreshes_skips_nothing() {
        let ours = SolAddress::from_bytes([1; 32]);
        let servers = Servers {
            ours: ours.to_string(),
            // 30 transactions, newest (slot 30) first.
            listed: (1..=30).rev().collect(),
            ..Servers::default()
        };
        // The newest page, then further back, 10 read a refresh.
        let first = fetch_history(&devnet(&servers), &ours, Kept::default(), 0, Refresh::Full);
        assert_eq!(first.kept.seen.len(), NEW_PER_REFRESH);
        assert!(first.kept.incomplete());
        let kept = refresh_all(&servers, &ours, first.kept, 10);
        assert_eq!(slots(&kept), (1..=30).rev().collect::<Vec<u64>>());

        // 60 arrive before the next refresh: more than a page.
        let servers = Servers {
            listed: (1..=90).rev().collect(),
            ..servers
        };
        let kept = refresh_all(&servers, &ours, kept, 10);
        assert_eq!(slots(&kept), (1..=90).rev().collect::<Vec<u64>>());
    }

    #[test]
    fn a_transaction_servers_no_longer_keep_is_passed_over_and_said() {
        let ours = SolAddress::from_bytes([1; 32]);
        let servers = Servers {
            ours: ours.to_string(),
            listed: vec![3, 2, 1],
            gone: vec![2],
            ..Servers::default()
        };
        // Said three times, an hour or more apart, before it is passed over.
        let kept = refresh_all(&servers, &ours, Kept::default(), NULLS_TO_GONE as usize);
        assert_eq!(slots(&kept), [3, 1]);
        assert_eq!(kept.unavailable.len(), 1);
    }

    #[test]
    fn a_newest_page_split_is_retried_and_the_rest_still_read() {
        let ours = SolAddress::from_bytes([1; 32]);
        let servers = Servers {
            ours: ours.to_string(),
            listed: (1..=30).rev().collect(),
            ..Servers::default()
        };
        let kept = fetch_history(&devnet(&servers), &ours, Kept::default(), 0, Refresh::Full).kept;
        // Every company a different moment behind: no newest page agreed.
        let split = Servers {
            lag: urls()[2..].to_vec(),
            listed: (1..=31).rev().collect(),
            ..servers
        };
        // A retry asks for the newest page alone, and nothing else.
        let retry = fetch_history(&devnet(&split), &ours, kept.clone(), 0, Refresh::SplitRetry);
        assert!(retry.split && retry.problem.is_none());
        assert_eq!(retry.kept, kept, "nothing further read or asked for");
        let fetched = fetch_history(&devnet(&split), &ours, kept, 0, Refresh::Full);
        assert!(fetched.split && fetched.problem.is_none() && !fetched.disputed_page);
        assert_eq!(
            fetched.kept.seen.len(),
            2 * NEW_PER_REFRESH,
            "what was listed is still read"
        );
        // Caught up: slot 31 comes in with the rest.
        let servers = Servers {
            lag: Vec::new(),
            ..split
        };
        let kept = refresh_all(&servers, &ours, fetched.kept, 10);
        assert_eq!(slots(&kept), (1..=31).rev().collect::<Vec<u64>>());
    }

    #[test]
    fn sol_is_never_on_mainnet_and_off_by_default() {
        let on = SolSettings { enabled: true };
        assert!(sol_allowed(Network::Mainnet, &on, true).is_err());
        assert!(sol_allowed(Network::Testnet, &SolSettings::default(), false).is_err());
        assert!(sol_allowed(Network::Testnet, &on, false).is_ok());
    }

    #[test]
    fn sol_text_reads_as_exact_lamports() {
        assert_eq!(parse_sol("1.5"), Ok(1_500_000_000));
        assert_eq!(parse_sol(" 0.000000001 "), Ok(1));
        assert_eq!(parse_sol(".5"), Ok(500_000_000));
        assert_eq!(parse_sol("2"), Ok(2_000_000_000));
        for bad in [
            "",
            "0",
            "0.0",
            "1.0000000001",
            "-1",
            "1e3",
            "abc",
            "1,5",
            ".",
            "18446744074",
        ] {
            assert!(parse_sol(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lamports_read_as_exact_sol() {
        assert_eq!(sol_text(0), "0");
        assert_eq!(sol_text(1_500_000_000), "1.5");
        assert_eq!(sol_text(650_240), "0.00065024");
        assert_eq!(sol_text(1), "0.000000001");
        assert_eq!(sol_text(u64::MAX), "18446744073.709551615");
    }
}
