//! ETH and USDC in the wallet app (phase 8, stage 4; ADR 0098): the
//! balances, checked by independent servers, receiving, and sending.
//!
//! - **Off unless chosen, and never on mainnet** (ADR 0098 #3): Sepolia on
//!   testnet and regtest. Turned on in Advanced settings or with
//!   `KEYSTEAD_ETH=1`; `KEYSTEAD_ETH_RPC` names the user's own node.
//! - **No key here:** the address comes from `wallet-core`; nothing in the
//!   app sees the seed.
//! - **Balances:** two of the default providers must agree on the finalized
//!   block and on each balance there (`keystead_eth::rpc`); only finalized
//!   money is spendable, newer money shows as confirming. Refreshed from
//!   the price thread at most every 30 seconds, with no lock held while
//!   servers are asked. The account's own code is read too: one handed to
//!   a contract (EIP-7702) is warned about plainly. ETH to any address
//!   holding code is refused for now; whether to allow it (gas estimated
//!   by two servers) before mainnet is still an open decision (#48).
//! - **Sending:** `wallet-core` signs off a payment against the dollar
//!   limit before anything is signed (large ones to a new address wait 24
//!   hours). The app's own window is then asked, the balances and the
//!   recipient read again, and only then is it signed (and kept in the
//!   safety file) and handed to the servers. Payments not yet final are
//!   handed out again every few minutes until they are. Lock order:
//!   session, `btc`, `ltc`, `sol`, then `eth`; no lock is held while
//!   servers are asked.

use std::path::Path;
use std::sync::Arc;

use keystead_btc::BtcWallet;
use keystead_consensus::Network;
use keystead_eth::{
    chain_for, parse_address, AddressWarning, Asset, Balances, Code, EthAddress, EthChain, EthRpc,
    Https, LogError, Speed, Transport,
};
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::safety::EthPending;
use keystead_wallet_core::safety::SafetyError;
use keystead_wallet_core::wallet::{
    EthAccount, EthReplace, EthSendRequest, PreparedEthReplace, PreparedEthSend, ETH, USDC,
};
use keystead_wallet_core::WalletError;
use serde::{Deserialize, Serialize};

use crate::btc::{price_note, say_priced, BtcScheduledItem};
use crate::eth_history::{
    items as history_items, EthHistory, Kept, DISPUTED as HISTORY_DISPUTED, RECEIPTS_PER_TICK,
    WINDOWS_PER_TICK,
};
use crate::{qr_modules, say, AppCore, Approval, Approver, ReceiveInfo, UserError};

/// Makes the transport Ethereum's servers are asked over (a fake in tests).
pub(crate) type EthTransportFactory = Box<dyn Fn() -> Box<dyn Transport> + Send + Sync>;

/// The real one: HTTPS.
pub(crate) fn https() -> EthTransportFactory {
    Box::new(|| Box::new(Https::default()) as Box<dyn Transport>)
}

type Rpc = EthRpc<Box<dyn Transport>>;

/// The ETH setting, beside the wallet. Not secret.
pub const ETH_SETTINGS_FILE: &str = "eth.json";
/// How often the balances are asked for.
const REFRESH_SECS: u64 = 30;
/// How often payments not yet final are handed to the servers again.
const RESEND_SECS: u64 = 120;
/// A payment no server has, waiting or in a block, this long after it was
/// signed is dropped (review of stage 4, H1 and M1): its nonce and amount
/// count again. Long enough that one a server only just passed on has
/// been seen by others.
const DROP_AFTER_SECS: u64 = 15 * 60;
/// A payment waiting this long is said on the ETH screen.
const SAY_WAITING_SECS: u64 = 10 * 60;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EthSettings {
    /// ETH and USDC in this wallet (Sepolia only for now). Off by default.
    #[serde(default)]
    pub enabled: bool,
}

impl EthSettings {
    pub(crate) fn load(wallet_dir: &Path) -> Self {
        std::fs::read(wallet_dir.join(ETH_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, wallet_dir: &Path) -> Result<(), UserError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(say)?;
        std::fs::write(wallet_dir.join(ETH_SETTINGS_FILE), bytes)
            .map_err(|_| "Could not save the ETH setting.".to_string())
    }
}

/// Whether ETH may run: never on mainnet; on a test network when the
/// setting or `KEYSTEAD_ETH=1` turns it on.
pub fn eth_allowed(
    network: Network,
    settings: &EthSettings,
    env_on: bool,
) -> Result<(), UserError> {
    chain_for(network).map_err(|_| {
        "ETH and USDC aren't available on the main network yet: they wait for a separate \
         review and a test-network run."
            .to_string()
    })?;
    if !(settings.enabled || env_on) {
        return Err("ETH is off. You can turn it on in Settings, under Advanced.".into());
    }
    Ok(())
}

fn env_on() -> bool {
    std::env::var("KEYSTEAD_ETH").is_ok_and(|v| v == "1")
}

/// Wei as ETH text, exact ("1.5", "0.000021").
pub fn eth_text(wei: u128) -> String {
    decimal_text(wei, 18)
}

/// USDC units as USDC text, exact ("2.5").
pub fn usdc_text(units: u128) -> String {
    decimal_text(units, 6)
}

pub(crate) fn decimal_text(n: u128, decimals: u32) -> String {
    let scale = 10u128.pow(decimals);
    let (whole, frac) = (n / scale, n % scale);
    if frac == 0 {
        return whole.to_string();
    }
    let digits = format!("{frac:0width$}", width = decimals as usize);
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// Decimal text as base units with at most `decimals` places, above zero.
pub(crate) fn parse_decimal(text: &str, decimals: u32, refused: &str) -> Result<u128, UserError> {
    let text = text.trim();
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty() && frac.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > decimals as usize
        || whole.len() > 20
    {
        return Err(refused.to_string());
    }
    let whole: u128 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| refused.to_string())?
    };
    let width = decimals as usize;
    let frac: u128 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<width$}")
            .parse()
            .map_err(|_| refused.to_string())?
    };
    whole
        .checked_mul(10u128.pow(decimals))
        .and_then(|w| w.checked_add(frac))
        .filter(|n| *n > 0)
        .ok_or_else(|| refused.to_string())
}

/// ETH text as wei: at most 9 decimal places (whole gwei), as payments go.
pub fn parse_eth(text: &str) -> Result<u128, UserError> {
    let gwei = parse_decimal(
        text,
        9,
        "Enter the amount in ETH as a number with at most 9 decimal places, for example 0.05",
    )?;
    gwei.checked_mul(1_000_000_000).ok_or_else(|| {
        "Enter the amount in ETH as a number with at most 9 decimal places, for example 0.05"
            .to_string()
    })
}

/// USDC text as units (6 decimal places).
pub fn parse_usdc(text: &str) -> Result<u128, UserError> {
    parse_decimal(
        text,
        6,
        "Enter the amount in USDC as a number with at most 6 decimal places, for example 2.5",
    )
}

fn parse_asset(text: &str) -> Result<Asset, UserError> {
    match text.trim().to_ascii_uppercase().as_str() {
        "ETH" => Ok(Asset::Eth),
        "USDC" => Ok(Asset::Usdc),
        _ => Err("Choose ETH or USDC.".into()),
    }
}

fn parse_speed(text: &str) -> Result<Speed, UserError> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "medium" | "normal" => Ok(Speed::Medium),
        "low" | "slow" => Ok(Speed::Low),
        "high" | "fast" => Ok(Speed::High),
        _ => Err("Choose a low, medium or high fee.".into()),
    }
}

pub(crate) fn in_asset(asset: Asset, amount: u128) -> String {
    match asset {
        Asset::Eth => eth_text(amount),
        Asset::Usdc => usdc_text(amount),
    }
}

/// The open ETH side: its address, and the latest reading.
pub(crate) struct EthSide {
    address: EthAddress,
    rpc: Arc<Rpc>,
    /// A payment shown for confirming, not yet sent, and the warning shown
    /// with it (said again in the approval dialog).
    pending: Option<PreparedEthSend>,
    pending_warning: Option<String>,
    /// A speed-up or cancel shown for confirming, and what was shown.
    pending_replace: Option<(PreparedEthReplace, EthReplacePreview)>,
    reading: Option<Balances>,
    /// The account's own code: a delegation is warned about.
    own_code: Option<Code>,
    /// The last failure, in plain words (servers disagreeing, or too few).
    problem: Option<String>,
    /// When the balances were last asked for.
    asked_at: u64,
    /// When waiting payments were last handed out again.
    resent_at: u64,
    /// Payments signed here so far: a reading asked for before one is
    /// dropped when it comes back.
    sends: u64,
    history: HistoryState,
}

/// The ETH and USDC history kept, and how its last refresh went.
struct HistoryState {
    /// Where it is kept, sealed at rest (ADR 0122).
    file: crate::history_file::HistoryFile,
    kept: Kept,
    /// A refresh has run since ETH opened.
    asked: bool,
    /// Too few servers answered about USDC's events: in plain words.
    problem: Option<String>,
    /// Two agreed on USDC's events, but another said something else.
    dissent: bool,
}

impl EthSide {
    /// A payment may be out: the balances seen before can't be spent from
    /// again until the servers are asked anew, and a reading already on its
    /// way is dropped.
    fn payment_out(&mut self) {
        self.reading = None;
        self.asked_at = 0;
        self.sends = self.sends.wrapping_add(1);
    }
}

/// ETH and USDC for the Home and ETH screens. Amounts are ETH and USDC
/// text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthStatus {
    /// ETH can be turned on here (a test network).
    pub available: bool,
    pub enabled: bool,
    /// The ETH side is open (enabled, and this wallet unlocked).
    pub running: bool,
    /// What can be sent now: finalized, less this wallet's own payments not
    /// final yet.
    pub eth_spendable: String,
    /// Received but not final yet (about 13 minutes).
    pub eth_confirming: String,
    pub usdc_spendable: String,
    pub usdc_confirming: String,
    /// The USDC balance couldn't be read (ETH still is).
    pub usdc_problem: Option<String>,
    /// This wallet's payments on their way, not final yet.
    pub waiting: usize,
    /// Said while one has been on its way a long time.
    pub waiting_words: Option<String>,
    /// "off", "starting", "ok", "disagree" or "problem".
    pub sync: &'static str,
    pub sync_words: String,
    /// Set when this account has handed control to a contract (EIP-7702).
    pub delegation_warning: Option<String>,
    /// The latest agreed dollar price of one ETH, if any.
    pub price_usd: Option<String>,
    pub price_fresh: bool,
    /// "sepolia".
    pub network: String,
}

/// The warning for an account of this wallet's that holds code.
fn delegation_words(code: &Code) -> Option<String> {
    match code {
        Code::None => None,
        Code::Delegated(to) => Some(format!(
            "This Ethereum account has handed control to a contract ({to}). That contract can \
             move its money. If you didn't do this, your recovery phrase may be known to someone \
             else: move your money to a new wallet."
        )),
        Code::Contract => Some(
            "This Ethereum account holds contract code, which can move its money. If you didn't \
             expect this, move your money to a new wallet."
                .into(),
        ),
    }
}

impl AppCore {
    pub fn eth_settings(&self) -> EthSettings {
        EthSettings::load(&self.wallet_dir)
    }

    /// Saves the ETH setting, opening or closing ETH at once if this wallet
    /// is unlocked. Turning it on is refused on mainnet.
    pub fn set_eth_settings(&self, settings: EthSettings) -> Result<EthSettings, UserError> {
        if settings.enabled {
            eth_allowed(self.network, &settings, false)?;
        }
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        settings.save(&self.wallet_dir)?;
        if self.eth_gate().is_ok() {
            self.open_eth();
        } else {
            // A payment shown and not sent gives its count back.
            self.cancel_eth_send();
            self.cancel_eth_replace();
            *lock(&self.eth) = None;
        }
        Ok(settings)
    }

    pub(crate) fn eth_gate(&self) -> Result<(), UserError> {
        eth_allowed(self.network, &self.eth_settings(), env_on())
    }

    /// Opens ETH for the unlocked wallet, if it is on. Logged, never fatal.
    pub(crate) fn open_eth(&self) {
        if self.eth_gate().is_err() || lock(&self.eth).is_some() {
            return;
        }
        let Ok(chain) = chain_for(self.network) else {
            return;
        };
        let transport = (lock(&self.eth_transport))();
        let rpc = match std::env::var("KEYSTEAD_ETH_RPC").ok() {
            // Still checked to be on this chain.
            Some(url) => EthRpc::own_node(url.trim(), chain, transport),
            None => EthRpc::public(chain, transport),
        };
        let rpc = Arc::new(rpc);
        // Stored while the session is held, so a lock can't leave this
        // behind. Lock order: session, then `eth`.
        let opened = self.with_wallet(|active| {
            let address = active.wallet.eth_address().map_err(say)?;
            let file = crate::history_file::HistoryFile::new(
                &self.wallet_dir,
                active.wallet.at_rest(),
                active.wallet.history_sealed(),
            );
            let mut eth = lock(&self.eth);
            if eth.is_none() {
                *eth = Some(EthSide {
                    address,
                    rpc,
                    pending: None,
                    pending_warning: None,
                    pending_replace: None,
                    reading: None,
                    own_code: None,
                    problem: None,
                    asked_at: 0,
                    resent_at: 0,
                    sends: 0,
                    history: HistoryState {
                        kept: Kept::load(&file, &address.to_string()),
                        file,
                        asked: false,
                        problem: None,
                        dissent: false,
                    },
                });
            }
            Ok(())
        });
        if opened.is_ok() {
            self.activity.push("ETH opened");
        }
    }

    /// Asks the servers for the balances and the account's code, at most
    /// every 30 seconds; forgets this wallet's payments the finalized block
    /// counts, and hands the rest out again every few minutes. Blocking (it
    /// asks servers over the internet): called from the price thread. No
    /// lock is held while they are asked.
    pub fn eth_tick(&self) {
        if self.eth_gate().is_err() {
            return;
        }
        let now = unix_now();
        let (rpc, address, sends, resend) = {
            let mut eth = lock(&self.eth);
            let Some(side) = eth.as_mut() else {
                return;
            };
            if side.asked_at != 0 && now.saturating_sub(side.asked_at) < REFRESH_SECS {
                return;
            }
            side.asked_at = now;
            let resend = now.saturating_sub(side.resent_at) >= RESEND_SECS;
            if resend {
                side.resent_at = now;
            }
            (Arc::clone(&side.rpc), side.address, side.sends, resend)
        };
        let result = rpc.balances(&address);
        let code = rpc.code(&address).ok();
        if let Ok(balances) = &result {
            let _ =
                self.with_wallet(|active| active.wallet.eth_forget_final(balances).map_err(say));
        }
        if resend {
            let waiting = self
                .with_wallet(|active| active.wallet.eth_pending_list().map_err(say))
                .unwrap_or_default();
            for p in &waiting {
                // A refusal here is usually "already known" or "already in
                // a block": nothing to do either way.
                let _ = rpc.send(&keystead_eth::SignedTx {
                    bytes: p.raw.clone(),
                    hash: p.hash,
                    nonce: p.nonce,
                });
                // Long waiting: dropped only when two servers say they have
                // never seen any version of it (a speed-up's original may
                // still be in the pools; review of 4b, M1), none has, and
                // the account hasn't used its nonce (H1): never because one
                // sending failed.
                let Ok(b) = &result else {
                    continue;
                };
                if may_drop(p.nonce, p.signed_at, now, b)
                    && p.versions().all(|h| rpc.knows_tx(h) == Ok(false))
                {
                    let dropped = self.with_wallet(|active| {
                        active.wallet.eth_forget_unsent(&p.hash).map_err(say)
                    });
                    if dropped.is_ok() {
                        self.activity.push(
                            "An Ethereum payment no server had was dropped; its money counts again",
                        );
                    }
                }
            }
        }
        // The history, from the same finalized reading (nothing newer is
        // listed from servers), with no lock held.
        if let Ok(b) = &result {
            self.eth_history_tick(&rpc, &address, b, now);
        }
        if let Some(side) = lock(&self.eth).as_mut() {
            // Still the same wallet (it may have been locked meanwhile).
            if side.address != address {
                return;
            }
            if code.is_some() {
                side.own_code = code;
            }
            // A payment went out while the servers were asked: this
            // reading may not count it.
            if side.sends != sends {
                return;
            }
            match result {
                Ok(balances) => {
                    side.reading = Some(balances);
                    side.problem = None;
                }
                Err(e) => side.problem = Some(e.to_string()),
            }
        }
    }

    pub fn eth_status(&self) -> EthStatus {
        let network = match chain_for(self.network) {
            Ok(EthChain::Sepolia) => "sepolia",
            Err(_) => "mainnet",
        }
        .to_string();
        let (price_usd, price_fresh) =
            crate::price::shown_price(self.network, *lock(&self.eth_price), unix_now());
        let mut status = EthStatus {
            available: self.network != Network::Mainnet,
            enabled: self.eth_gate().is_ok(),
            running: false,
            eth_spendable: "0".into(),
            eth_confirming: "0".into(),
            usdc_spendable: "0".into(),
            usdc_confirming: "0".into(),
            usdc_problem: None,
            waiting: 0,
            waiting_words: None,
            sync: "off",
            sync_words: "ETH is off.".into(),
            delegation_warning: None,
            price_usd,
            price_fresh,
            network,
        };
        if !status.enabled {
            return status;
        }
        // Read before `eth` is locked: the lock order is session, then eth.
        let own = self
            .with_wallet(|active| active.wallet.eth_own_sends().map_err(say))
            .unwrap_or_default();
        let oldest = self
            .with_wallet(|active| active.wallet.eth_waiting().map_err(say))
            .unwrap_or_default()
            .iter()
            .map(|(_, at)| *at)
            .min();
        if let Some(at) = oldest {
            let minutes = unix_now().saturating_sub(at) / 60;
            if minutes * 60 >= SAY_WAITING_SECS {
                status.waiting_words = Some(format!(
                    "A payment has been on its way for {minutes} minutes. It is handed to \
                     Ethereum's servers again every 2 minutes. If none of them has it after \
                     15 minutes, it is dropped and its money counts as yours again."
                ));
            }
        }
        let eth = lock(&self.eth);
        let Some(side) = eth.as_ref() else {
            status.sync_words = "ETH opens when this wallet is unlocked.".into();
            return status;
        };
        status.running = true;
        status.delegation_warning = side.own_code.as_ref().and_then(delegation_words);
        if let (Some(b), None) = (&side.reading, &side.problem) {
            let own: Vec<_> = own.into_iter().filter(|s| !s.is_final(b)).collect();
            status.waiting = own.len();
            status.eth_spendable = eth_text(b.spendable_eth_after(&own).0);
            status.eth_confirming = eth_text(b.confirming_eth().0);
            match (b.spendable_usdc_after(&own), b.confirming_usdc()) {
                (Some(s), Some(c)) => {
                    status.usdc_spendable = usdc_text(s.0.into());
                    status.usdc_confirming = usdc_text(c.0.into());
                }
                _ => {
                    status.usdc_problem = b
                        .usdc
                        .as_ref()
                        .err()
                        .map(|e| format!("Your USDC balance couldn't be checked: {e}."));
                }
            }
        }
        (status.sync, status.sync_words) = match (&side.reading, &side.problem) {
            (_, Some(problem)) => (
                "problem",
                format!("Your ETH balance couldn't be checked: {problem}. It will be tried again."),
            ),
            (None, None) => (
                "starting",
                "Asking Ethereum servers for your balance…".into(),
            ),
            (Some(b), None) if b.disagreement => (
                "disagree",
                format!(
                    "{} Ethereum servers run by different companies agree, but another said \
                     something else. Using your own Ethereum node is safest.",
                    b.agreeing
                ),
            ),
            (Some(_), None) if side.rpc.is_own_node() => {
                ("ok", "Checked by your own Ethereum node.".into())
            }
            (Some(b), None) => (
                "ok",
                format!(
                    "Checked by {} Ethereum servers run by different companies.",
                    b.agreeing
                ),
            ),
        };
        status
    }

    /// One refresh of the history, from the finalized reading `b` just
    /// agreed (see `eth_history`): receipts of this wallet's payments made
    /// final, a few windows of USDC's events, and ETH received worked out
    /// from the balance. At most [`RECEIPTS_PER_TICK`] payments and
    /// [`WINDOWS_PER_TICK`] windows; no lock is held while servers are
    /// asked.
    fn eth_history_tick(&self, rpc: &Rpc, address: &EthAddress, b: &Balances, now: u64) {
        let sends = self
            .with_wallet(|active| active.wallet.eth_sent_payments().map_err(say))
            .unwrap_or_default();
        // Payments whose nonce is final: which version was mined, and its
        // fee. A receipt from after the finalized block can't be the one
        // that made it final, so it isn't believed.
        let due = sends
            .iter()
            .filter(|s| s.nonce < b.nonce && s.mined.is_none() && !s.taken_over)
            .take(RECEIPTS_PER_TICK);
        let mut learnt = false;
        for s in due {
            let mut found = None;
            let mut not_mined = 0;
            for v in &s.versions {
                match rpc.receipt(&v.hash) {
                    Ok(Some(r)) if r.block <= b.block.number => {
                        found = Some((v.hash, r));
                        break;
                    }
                    Ok(None) => not_mined += 1,
                    _ => {}
                }
            }
            let done = match found {
                Some((hash, r)) => self.with_wallet(|active| {
                    active
                        .wallet
                        .eth_sent_mined(&hash, r.block, r.fee().0, r.success)
                        .map_err(say)
                        .map(|_| ())
                }),
                // Every version agreed not mined, its nonce final: another
                // payment from this account took its place.
                None if not_mined == s.versions.len() && not_mined > 0 => {
                    self.with_wallet(|active| {
                        active
                            .wallet
                            .eth_sent_taken_over(&s.versions[0].hash)
                            .map_err(say)
                    })
                }
                None => Err(String::new()),
            };
            learnt |= done.is_ok();
        }
        let sends = if learnt {
            self.with_wallet(|active| active.wallet.eth_sent_payments().map_err(say))
                .unwrap_or(sends)
        } else {
            sends
        };

        let Some(before) = lock(&self.eth)
            .as_ref()
            .filter(|side| side.address == *address)
            .map(|side| side.history.kept.clone())
        else {
            return;
        };
        let mut kept = before.clone();
        kept.start(b.block.number, now);
        let mut problem = None;
        let mut dissent = None;
        for range in kept.next_windows(b.block.number, WINDOWS_PER_TICK) {
            match rpc.usdc_transfers(address, range.from, range.to) {
                Ok(logs) => {
                    *dissent.get_or_insert(false) |= logs.dissent;
                    kept.took(range, &logs, address);
                }
                Err(LogError::RangeTooLong) => {
                    kept.too_long(range);
                    break;
                }
                Err(e) => {
                    problem = Some(e.to_string());
                    break;
                }
            }
        }
        kept.observe_balance(b, &sends, now);
        if let Some(side) = lock(&self.eth).as_mut() {
            if side.address != *address {
                return;
            }
            let h = &mut side.history;
            h.asked = true;
            h.problem = problem;
            // A refresh that read no events leaves the last word standing.
            if let Some(d) = dissent {
                h.dissent = d;
            }
            if kept != before {
                kept.save(&h.file);
                h.kept = kept;
            }
        }
    }

    /// The ETH and USDC history, newest first, at most `limit` rows, read
    /// from what the wallet keeps (opening it asks no server): this
    /// wallet's own payments, every USDC payment in or out, and ETH
    /// received worked out from the balance; with what isn't listed and
    /// why, and the servers' agreement worded as the balance's is.
    pub fn eth_history(&self, limit: u32) -> EthHistory {
        let mut history = EthHistory {
            items: Vec::new(),
            sync: "off",
            sync_words: "ETH is off.".into(),
            incomplete: false,
            notes: Vec::new(),
        };
        if self.eth_gate().is_err() {
            return history;
        }
        // Read before `eth` is locked: the lock order is session, then eth.
        let sends = self
            .with_wallet(|active| active.wallet.eth_sent_payments().map_err(say))
            .unwrap_or_default();
        let eth = lock(&self.eth);
        let Some(side) = eth.as_ref() else {
            history.sync_words = ETH_NOT_OPEN.into();
            return history;
        };
        let h = &side.history;
        let reading = side.reading.as_ref();
        history.items = history_items(&h.kept, &sends, reading, limit as usize);
        history.notes = h.kept.notes();
        let unread = sends.iter().any(|s| {
            s.mined.is_none() && !s.taken_over && reading.is_some_and(|b| s.nonce < b.nonce)
        });
        history.incomplete = h.kept.behind(reading.map(|b| b.block.number)) || unread;
        (history.sync, history.sync_words) =
            if let Some(p) = h.problem.as_ref().or(side.problem.as_ref()) {
                (
                    "problem",
                    format!(
                    "Your ETH and USDC history couldn't be checked: {p}. It will be tried again."
                ),
                )
            } else if !h.asked {
                (
                    "starting",
                    "Asking Ethereum servers for your history…".into(),
                )
            } else if !h.kept.disputed.is_empty() {
                ("disagree", HISTORY_DISPUTED.into())
            } else if h.dissent {
                (
                "disagree",
                "Ethereum servers run by different companies agree on your history, but another \
                 said something else. Using your own Ethereum node is safest."
                    .into(),
            )
            } else if side.rpc.is_own_node() {
                ("ok", "Checked by your own Ethereum node.".into())
            } else {
                (
                    "ok",
                    "Checked by Ethereum servers run by different companies.".into(),
                )
            };
        history
    }

    /// The address to receive ETH and USDC at, with its QR code.
    pub fn eth_receive(&self) -> Result<ReceiveInfo, UserError> {
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        self.eth_gate()?;
        let address = lock(&self.eth)
            .as_ref()
            .map(|side| side.address.to_string())
            .ok_or_else(|| "ETH opens when this wallet is unlocked.".to_string())?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    /// Takes an agreed ETH price (micro-dollars per coin) seen at `now`.
    pub(crate) fn observe_eth_price(&self, price: crate::price::MicroUsd, now: u64) {
        *lock(&self.eth_price) = Some((price, now));
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self
                .with_wallet(|active| active.wallet.observe_usd_price(ETH, per_coin).map_err(say));
        }
    }

    /// Takes an agreed USDC price; `wallet-core` counts it at $1 or more.
    pub(crate) fn observe_usdc_price(&self, price: crate::price::MicroUsd) {
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self
                .with_wallet(|active| active.wallet.observe_usd_price(USDC, per_coin).map_err(say));
        }
    }

    pub(crate) fn observe_eth_disagreement(&self, asset: &str) {
        let _ =
            self.with_wallet(|active| active.wallet.observe_usd_disagreement(asset).map_err(say));
    }
}

/// An ETH or USDC payment shown for confirming. Amounts are text in the
/// payment's own asset; the fee is always ETH.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthSendPreview {
    /// "ETH" or "USDC".
    pub asset: String,
    pub address: String,
    pub amount: String,
    /// The most the network fee can be, in ETH (usually less is paid).
    pub fee: String,
    /// For ETH: amount and fee together; for USDC, empty (two assets).
    pub total: String,
    pub new_recipient: bool,
    /// Large and to a new address: nothing was signed; it can only be
    /// scheduled.
    pub needs_wait: bool,
    /// For ETH: the fee could be more than a tenth of the amount.
    pub high_fee: bool,
    /// Set while the price is over an hour old (ADR 0090 #12).
    pub price_note: Option<String>,
    /// The address has no checksum, or this account is handed to a
    /// contract: check before approving.
    pub warning: Option<String>,
}

const ETH_NOT_APPROVED: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";
const ETH_NOT_OPEN: &str = "ETH opens when this wallet is unlocked.";
const NO_ETH_PAYMENT: &str = "There is no ETH or USDC payment waiting to be confirmed.";

impl AppCore {
    /// The balances the servers last agreed on, the servers, and the
    /// account's own code. No figure while the last check failed or none
    /// has come yet.
    fn eth_reading(&self) -> Result<(Balances, Arc<Rpc>, Option<Code>), UserError> {
        let eth = lock(&self.eth);
        let side = eth.as_ref().ok_or_else(|| ETH_NOT_OPEN.to_string())?;
        match (&side.reading, &side.problem) {
            (Some(b), None) => Ok((b.clone(), Arc::clone(&side.rpc), side.own_code)),
            _ => Err(
                "Your ETH balance hasn't been checked by the servers yet, so nothing can be \
                 sent. Try again in a moment."
                    .into(),
            ),
        }
    }

    /// Whether `to` holds code, as the servers say (any one saying so is
    /// believed). Asked with no lock held.
    fn eth_recipient_is_contract(rpc: &Rpc, to: &EthAddress) -> Result<bool, UserError> {
        rpc.is_contract(to).map_err(|e| {
            format!("Couldn't check the address with Ethereum's servers ({e}). Try again.")
        })
    }

    /// Runs `f` with the open Bitcoin and Litecoin wallets (for the dollar
    /// limit's history floor), then holding `eth`. Called with the session
    /// held: the lock order is session, `btc`, `ltc`, `eth`.
    fn with_eth_and_others<T>(
        &self,
        f: impl FnOnce(&mut EthSide, &[&BtcWallet]) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let btc = lock(&self.btc);
        let ltc = lock(&self.ltc);
        let others: Vec<&BtcWallet> = btc
            .iter()
            .chain(ltc.iter())
            .map(|side| &side.wallet)
            .collect();
        let mut eth = lock(&self.eth);
        let side = eth.as_mut().ok_or_else(|| ETH_NOT_OPEN.to_string())?;
        f(side, &others)
    }

    fn eth_price_note(wallet: &keystead_wallet_core::Wallet, asset: Asset) -> Option<String> {
        let ticker = asset.ticker();
        price_note(wallet.safety_state().ok()?.usd_price(ticker, unix_now())?)
            .map(|n| n.replace("Bitcoin", ticker))
    }

    /// Builds an ETH or USDC payment under the spending-safety rules and
    /// shows what it costs. Nothing is signed until
    /// [`AppCore::confirm_eth_send`]. `speed`: "low", "medium" (Simple
    /// mode) or "high".
    pub fn prepare_eth_send(
        &self,
        asset: &str,
        to: &str,
        amount_text: &str,
        speed: &str,
    ) -> Result<EthSendPreview, UserError> {
        self.eth_gate()?;
        let asset = parse_asset(asset)?;
        let amount = match asset {
            Asset::Eth => parse_eth(amount_text)?,
            Asset::Usdc => parse_usdc(amount_text)?,
        };
        let speed = parse_speed(speed)?;
        let to = to.trim().to_string();
        let parsed = parse_address(&to).map_err(say)?;
        let (balances, rpc, own_code) = self.eth_reading()?;
        let fees = rpc
            .fee_quote()
            .map_err(|e| format!("Couldn't get the network fee from Ethereum's servers ({e})."))?
            .fees(speed)
            .map_err(say)?;
        let contract = Self::eth_recipient_is_contract(&rpc, &parsed.address)?;
        let warning = eth_warning(parsed.warning, own_code.as_ref());
        self.with_wallet(|active| {
            let note = Self::eth_price_note(&active.wallet, asset);
            self.with_eth_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.eth_not_sent(old);
                }
                let request = EthSendRequest {
                    asset,
                    to: &to,
                    amount,
                    fees,
                    high_fee: keystead_btc::HighFee::Refuse,
                };
                let account = EthAccount {
                    balances: &balances,
                    recipient_is_contract: contract,
                };
                match active.wallet.prepare_eth_send(&request, &account, others) {
                    Ok(prepared) => {
                        let preview = eth_preview(&prepared, warning.clone());
                        side.pending = Some(prepared);
                        side.pending_warning = warning.clone();
                        Ok(preview)
                    }
                    Err(WalletError::Safety(SafetyError::NeedsWait)) => Ok(EthSendPreview {
                        asset: asset.ticker().into(),
                        address: parsed.address.to_string(),
                        amount: in_asset(asset, amount),
                        fee: String::new(),
                        total: String::new(),
                        new_recipient: true,
                        needs_wait: true,
                        high_fee: false,
                        price_note: note,
                        warning: warning.clone(),
                    }),
                    Err(e) => Err(say_priced(e, note)),
                }
            })
        })
    }

    /// Sends the payment last shown, once the user approves it through
    /// `approver`: the balances and the recipient are read again, the
    /// payment is signed in `wallet-core` (and kept there until final), and
    /// handed to the servers.
    pub fn confirm_eth_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, shown) = {
            let eth = lock(&self.eth);
            let side = eth.as_ref().ok_or(ETH_NOT_OPEN)?;
            let prepared = side.pending.as_ref().ok_or(NO_ETH_PAYMENT)?;
            (
                eth_approval(prepared, side.pending_warning.as_deref()),
                shown_terms(prepared, side.pending_warning.as_ref()),
            )
        };
        if !self.ask(approver, &approval)? {
            return Err(ETH_NOT_APPROVED.into());
        }
        let (rpc, address) = lock(&self.eth)
            .as_ref()
            .map(|s| (Arc::clone(&s.rpc), s.address))
            .ok_or(ETH_NOT_OPEN)?;
        // Read now, with no lock held: what can be spent, and whether the
        // recipient became a contract since it was shown.
        let still_waiting = |e: &dyn std::fmt::Display| {
            format!(
                "Couldn't reach Ethereum's servers to send it ({e}). It is still waiting: try \
                 again."
            )
        };
        let balances = rpc.balances(&address).map_err(|e| still_waiting(&e))?;
        // Never on top of a payment of this wallet's no server has: if that
        // one never goes out, this would wait behind its nonce for ever.
        let waiting = self.with_wallet(|active| active.wallet.eth_pending_list().map_err(say))?;
        for p in waiting.iter().filter(|p| p.nonce >= balances.nonce) {
            // Any version of it a server has will fill its nonce.
            if !p.versions().any(|h| rpc.knows_tx(h) == Ok(true)) {
                return Err(
                    "Your earlier Ethereum payment hasn't reached Ethereum's servers \
                            yet. The wallet keeps handing it to them; this one is still waiting: \
                            try again in a few minutes."
                        .into(),
                );
            }
        }
        let contract = match shown.0 {
            Asset::Eth => Self::eth_recipient_is_contract(&rpc, &shown.1)?,
            Asset::Usdc => false,
        };
        // Signed under the session, then sent with no lock held.
        let (prepared, signed) = self.with_wallet(|active| {
            let mut eth = lock(&self.eth);
            let side = eth.as_mut().ok_or(ETH_NOT_OPEN)?;
            let mut prepared = side.pending.take().ok_or(NO_ETH_PAYMENT)?;
            // Another payment took its place while the window was open:
            // given back, never signed.
            if shown_terms(&prepared, side.pending_warning.as_ref()) != shown {
                let _ = active.wallet.eth_not_sent(prepared);
                return Err(crate::NOT_SHOWN.into());
            }
            let account = EthAccount {
                balances: &balances,
                recipient_is_contract: contract,
            };
            match active.wallet.sign_eth_send(&mut prepared, &account) {
                Ok(signed) => Ok((prepared, signed)),
                Err(e) => {
                    // Not signed: its count is given back.
                    let _ = active.wallet.eth_not_sent(prepared);
                    Err(say(e))
                }
            }
        })?;
        if let Some(side) = lock(&self.eth).as_mut() {
            side.payment_out();
        }
        let id = hex_id(&signed.hash);
        let sent = rpc.send(&signed);
        self.with_wallet(|active| match sent {
            Ok(()) => {
                active.wallet.eth_sent(prepared).map_err(say)?;
                self.activity
                    .push("An Ethereum payment was sent to the network");
                Ok(id.clone())
            }
            Err(e) => {
                // A server that timed out may have passed it on, whatever
                // another answered: it stays counted and kept, and is
                // handed out again until it is final, or dropped once the
                // servers agree they've never seen it (review, H1).
                active.wallet.eth_maybe_sent(prepared);
                self.activity
                    .push("An Ethereum payment's sending couldn't be confirmed");
                Err(format!(
                    "Ethereum's servers didn't confirm taking the payment ({e}). It may still \
                     go through, so don't send it again yet: the wallet keeps handing it to \
                     them, and if none of them has it after 15 minutes it is dropped and its \
                     money counts as yours again. It counts against today's limit either way. \
                     Its id: {id}"
                ))
            }
        })
    }

    /// Drops the payment shown, giving its count back.
    pub fn cancel_eth_send(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(side) = lock(&self.eth).as_mut() {
                side.pending_warning = None;
                if let Some(prepared) = side.pending.take() {
                    let _ = active.wallet.eth_not_sent(prepared);
                }
            }
            Ok(())
        });
    }

    /// Schedules a large payment to a new address to wait 24 hours.
    pub fn schedule_eth_send(
        &self,
        asset: &str,
        to: &str,
        amount_text: &str,
    ) -> Result<BtcScheduledItem, UserError> {
        self.eth_gate()?;
        let asset = parse_asset(asset)?;
        let amount = match asset {
            Asset::Eth => parse_eth(amount_text)?,
            Asset::Usdc => parse_usdc(amount_text)?,
        };
        let to = to.trim().to_string();
        let parsed = parse_address(&to).map_err(say)?;
        let (balances, rpc, _) = self.eth_reading()?;
        let fees = rpc
            .fee_quote()
            .map_err(|e| format!("Couldn't get the network fee from Ethereum's servers ({e})."))?
            .fees(Speed::Medium)
            .map_err(say)?;
        let contract = Self::eth_recipient_is_contract(&rpc, &parsed.address)?;
        self.with_wallet(|active| {
            let note = Self::eth_price_note(&active.wallet, asset);
            self.with_eth_and_others(|_, others| {
                let request = EthSendRequest {
                    asset,
                    to: &to,
                    amount,
                    fees,
                    high_fee: keystead_btc::HighFee::Refuse,
                };
                let account = EthAccount {
                    balances: &balances,
                    recipient_is_contract: contract,
                };
                let s = active
                    .wallet
                    .schedule_eth_send(&request, &account, others)
                    .map_err(|e| say_priced(e, note.clone()))?;
                Ok(scheduled_item(
                    &s.asset,
                    s.id,
                    s.address,
                    s.amount_units,
                    s.ready_at,
                    false,
                    note,
                ))
            })
        })
    }

    /// ETH and USDC payments waiting out their 24 hours.
    pub fn eth_scheduled(&self) -> Result<Vec<BtcScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .usd
                .scheduled
                .iter()
                .filter(|s| s.asset == ETH || s.asset == USDC)
                .map(|s| {
                    scheduled_item(
                        &s.asset,
                        s.id,
                        s.address.clone(),
                        s.amount_units,
                        s.ready_at,
                        now >= s.ready_at && chain >= s.ready_at,
                        None,
                    )
                })
                .collect())
        })
    }

    /// Builds a scheduled payment whose wait is over, at today's fees, to
    /// confirm with [`AppCore::confirm_eth_send`].
    pub fn prepare_scheduled_eth_send(&self, id: u64) -> Result<EthSendPreview, UserError> {
        self.eth_gate()?;
        let (balances, rpc, own_code) = self.eth_reading()?;
        let scheduled = self.with_wallet(|active| {
            active
                .wallet
                .safety_state()
                .map_err(say)?
                .usd
                .scheduled
                .iter()
                .find(|s| s.id == id && (s.asset == ETH || s.asset == USDC))
                .cloned()
                .ok_or_else(|| "That scheduled payment isn't waiting any more.".to_string())
        })?;
        let to = parse_address(&scheduled.address).map_err(say)?;
        let fees = rpc
            .fee_quote()
            .map_err(|e| format!("Couldn't get the network fee from Ethereum's servers ({e})."))?
            .fees(Speed::Medium)
            .map_err(say)?;
        let contract = Self::eth_recipient_is_contract(&rpc, &to.address)?;
        let warning = eth_warning(to.warning, own_code.as_ref());
        self.with_wallet(|active| {
            let asset = if scheduled.asset == ETH {
                Asset::Eth
            } else {
                Asset::Usdc
            };
            let note = Self::eth_price_note(&active.wallet, asset);
            self.with_eth_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.eth_not_sent(old);
                }
                let account = EthAccount {
                    balances: &balances,
                    recipient_is_contract: contract,
                };
                let prepared = active
                    .wallet
                    .prepare_scheduled_eth_send(
                        id,
                        fees,
                        keystead_btc::HighFee::Refuse,
                        &account,
                        others,
                    )
                    .map_err(|e| say_priced(e, note))?;
                let preview = eth_preview(&prepared, warning.clone());
                side.pending = Some(prepared);
                side.pending_warning = warning;
                Ok(preview)
            })
        })
    }

    /// Tests: Ethereum's servers faked.
    #[cfg(test)]
    pub(crate) fn use_eth_transport(&self, factory: EthTransportFactory) {
        *lock(&self.eth_transport) = factory;
    }

    /// Tests: as if `secs` had passed since the balances were last asked
    /// for.
    #[cfg(test)]
    pub(crate) fn eth_age(&self, secs: u64) {
        if let Some(side) = lock(&self.eth).as_mut() {
            side.asked_at = side.asked_at.saturating_sub(secs);
            side.resent_at = side.resent_at.saturating_sub(secs);
        }
    }
}

/// A scheduled payment for the list: ETH ones are kept in gwei.
fn scheduled_item(
    asset: &str,
    id: u64,
    address: String,
    units: u64,
    ready_at: u64,
    ready: bool,
    price_note: Option<String>,
) -> BtcScheduledItem {
    let amount = if asset == ETH {
        format!("{} ETH", eth_text(u128::from(units) * 1_000_000_000))
    } else {
        format!("{} USDC", usdc_text(u128::from(units)))
    };
    BtcScheduledItem {
        id,
        address,
        amount,
        ready_at,
        ready,
        price_note,
    }
}

/// `0x` and the transaction id in hex, as explorers show it.
pub(crate) fn hex_id(hash: &[u8; 32]) -> String {
    let mut s = String::with_capacity(66);
    s.push_str("0x");
    for b in hash {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// What the review says about the address and this account, if anything.
fn eth_warning(address: Option<AddressWarning>, own_code: Option<&Code>) -> Option<String> {
    let lines: Vec<String> = address
        .map(|w| w.to_string())
        .into_iter()
        .chain(own_code.and_then(delegation_words))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

fn eth_preview(prepared: &PreparedEthSend, warning: Option<String>) -> EthSendPreview {
    let asset = prepared.asset();
    let fee = prepared.max_fee().0;
    let amount = prepared.amount();
    EthSendPreview {
        asset: asset.ticker().into(),
        address: prepared.to().to_string(),
        amount: in_asset(asset, amount),
        fee: eth_text(fee),
        total: match asset {
            Asset::Eth => eth_text(amount.saturating_add(fee)),
            Asset::Usdc => String::new(),
        },
        new_recipient: prepared.new_recipient(),
        needs_wait: false,
        high_fee: asset == Asset::Eth && fee.saturating_mul(10) > amount,
        price_note: prepared
            .counted_at()
            .and_then(price_note)
            .map(|n| n.replace("Bitcoin", asset.ticker())),
        warning,
    }
}

/// The approval dialog for a payment, from the payment signed off.
/// Whether a payment of this wallet's not yet final may be dropped, if the
/// servers also agree they've never seen it: signed long ago, and its
/// nonce still unused at the finalized block and the newest heads.
/// A time of signing after `now` (the clock set back since) can't be
/// judged: nothing is dropped until the clock passes it (review, L-b).
fn may_drop(nonce: u64, signed_at: u64, now: u64, b: &Balances) -> bool {
    signed_at <= now
        && now - signed_at >= DROP_AFTER_SECS
        && nonce >= b.nonce
        && b.nonce_high.is_none_or(|n| n <= nonce)
}

/// What was approved: a payment replaced while the dialog was open, by
/// another or by the same at a new fee, is never signed (review, M2).
type ShownTerms = (
    Asset,
    EthAddress,
    u128,
    keystead_eth::Fees,
    Option<u64>,
    bool,
    Option<String>,
);

fn shown_terms(p: &PreparedEthSend, warning: Option<&String>) -> ShownTerms {
    (
        p.asset(),
        p.to(),
        p.amount(),
        p.fees(),
        p.scheduled_id(),
        p.new_recipient(),
        warning.cloned(),
    )
}

fn eth_approval(prepared: &PreparedEthSend, warning: Option<&str>) -> Approval {
    let asset = prepared.asset();
    let ticker = asset.ticker();
    let amount = in_asset(asset, prepared.amount());
    let fee = eth_text(prepared.max_fee().0);
    let to = prepared.to().to_string();
    let mut lines = vec![format!("Send {amount} {ticker} to\n{to}")];
    lines.push(match asset {
        Asset::Eth => format!(
            "Network fee: at most {fee} ETH. In all, at most {} ETH leaves this wallet.",
            eth_text(prepared.amount().saturating_add(prepared.max_fee().0))
        ),
        Asset::Usdc => format!("Network fee: at most {fee} ETH, paid in ETH."),
    });
    if asset == Asset::Usdc {
        lines.push("USDC's issuer, Circle, can freeze any address's USDC.".into());
    }
    if prepared.new_recipient() {
        lines.push("This wallet has never paid this address before. Check it.".into());
    }
    if let Some(w) = warning {
        lines.push(w.to_string());
    }
    if let Some(note) = prepared.counted_at().and_then(price_note) {
        lines.push(note.replace("Bitcoin", ticker));
    }
    lines.push("Payments can't be undone.".into());
    Approval {
        title: format!("Approve this {ticker} payment"),
        message: lines.join("\n\n"),
        accept: "Send".into(),
    }
}

/// One of this wallet's payments on its way, for the ETH screen.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthWaitingItem {
    /// Its id (`0x` and the transaction hash): what to speed up or cancel.
    pub id: String,
    pub nonce: u64,
    /// "ETH" or "USDC".
    pub asset: String,
    pub amount: String,
    pub to: String,
    /// Minutes since it was signed.
    pub minutes: u64,
    /// Replaced by a cancel; the payment may still be the one mined.
    pub cancelled: bool,
    /// The most its fee can be, in ETH.
    pub max_fee: String,
}

/// A speed-up or cancel shown for confirming.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct EthReplacePreview {
    pub id: String,
    /// "speed_up" or "cancel".
    pub kind: String,
    pub asset: String,
    pub amount: String,
    pub to: String,
    /// The most the new fee can be, in ETH.
    pub new_fee: String,
    /// What it adds against today's limit, in ETH.
    pub extra_fee: String,
}

/// `0x` and 64 hex digits as a transaction hash.
fn parse_id(text: &str) -> Result<[u8; 32], UserError> {
    let refused = || "That isn't a payment's id.".to_string();
    let digits = text.trim().strip_prefix("0x").ok_or_else(refused)?;
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(refused());
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| refused())?;
    }
    Ok(out)
}

fn waiting_item(p: &EthPending, now: u64) -> EthWaitingItem {
    let asset = if p.asset == USDC {
        Asset::Usdc
    } else {
        Asset::Eth
    };
    EthWaitingItem {
        id: hex_id(&p.hash),
        nonce: p.nonce,
        asset: asset.ticker().into(),
        amount: in_asset(asset, p.amount),
        to: EthAddress::from_bytes(p.recipient).to_string(),
        minutes: now.saturating_sub(p.signed_at) / 60,
        cancelled: p.cancelled,
        max_fee: eth_text(u128::from(p.gas_limit).saturating_mul(p.max_fee_per_gas)),
    }
}

const NO_REPLACE: &str = "There is no speed-up or cancel waiting to be confirmed.";

impl AppCore {
    /// This wallet's payments on their way, oldest first.
    pub fn eth_waiting(&self) -> Result<Vec<EthWaitingItem>, UserError> {
        self.eth_gate()?;
        let now = unix_now();
        self.with_wallet(|active| {
            Ok(active
                .wallet
                .eth_pending_list()
                .map_err(say)?
                .iter()
                .map(|p| waiting_item(p, now))
                .collect())
        })
    }

    /// Plans speeding up (`kind` "speed_up") or cancelling ("cancel") the
    /// waiting payment `id`, at the network's high rate or 25% more than
    /// before, and counts its extra fee. A fee over the usual limit is
    /// refused unless `confirm_high_fee` (the user confirmed it, shown in
    /// large type). Nothing is signed until [`AppCore::confirm_eth_replace`].
    pub fn prepare_eth_replace(
        &self,
        id: &str,
        kind: &str,
        confirm_high_fee: bool,
    ) -> Result<EthReplacePreview, UserError> {
        self.eth_gate()?;
        let hash = parse_id(id)?;
        let kind = match kind.trim() {
            "speed_up" => EthReplace::SpeedUp,
            "cancel" => EthReplace::Cancel,
            _ => return Err("Choose to speed it up or cancel it.".into()),
        };
        let (balances, rpc, _) = self.eth_reading()?;
        let going = rpc
            .fee_quote()
            .map_err(|e| format!("Couldn't get the network fee from Ethereum's servers ({e})."))?
            .fees(Speed::High)
            .map_err(say)?;
        self.with_wallet(|active| {
            let note = Self::eth_price_note(&active.wallet, Asset::Eth);
            let shown = active
                .wallet
                .eth_pending_list()
                .map_err(say)?
                .into_iter()
                .find(|p| p.hash == hash)
                .ok_or_else(|| "That payment isn't waiting any more.".to_string())?;
            self.with_eth_and_others(|side, others| {
                if let Some((old, _)) = side.pending_replace.take() {
                    let _ = active.wallet.eth_replace_not_sent(old);
                }
                let account = EthAccount {
                    balances: &balances,
                    recipient_is_contract: false,
                };
                let prepared = active
                    .wallet
                    .prepare_eth_replace(
                        &hash,
                        kind,
                        going,
                        if confirm_high_fee {
                            keystead_btc::HighFee::Allow
                        } else {
                            keystead_btc::HighFee::Refuse
                        },
                        &account,
                        others,
                    )
                    .map_err(|e| say_priced(e, note))?;
                let item = waiting_item(&shown, unix_now());
                let preview = EthReplacePreview {
                    id: item.id,
                    kind: match prepared.kind() {
                        EthReplace::SpeedUp => "speed_up",
                        EthReplace::Cancel => "cancel",
                    }
                    .into(),
                    asset: item.asset,
                    amount: item.amount,
                    to: item.to,
                    new_fee: eth_text(prepared.max_fee().0),
                    extra_fee: eth_text(prepared.extra_fee().0),
                };
                side.pending_replace = Some((prepared, preview.clone()));
                Ok(preview)
            })
        })
    }

    /// Signs and sends the speed-up or cancel last shown, once the user
    /// approves it through `approver`.
    pub fn confirm_eth_replace(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, shown) = {
            let eth = lock(&self.eth);
            let side = eth.as_ref().ok_or(ETH_NOT_OPEN)?;
            let (prepared, preview) = side.pending_replace.as_ref().ok_or(NO_REPLACE)?;
            (replace_approval(preview), replace_terms(prepared))
        };
        if !self.ask(approver, &approval)? {
            return Err(ETH_NOT_APPROVED.into());
        }
        let (rpc, address) = lock(&self.eth)
            .as_ref()
            .map(|s| (Arc::clone(&s.rpc), s.address))
            .ok_or(ETH_NOT_OPEN)?;
        // Read now, with no lock held: the room is checked again when
        // signing (review of 4b, M1).
        let balances = rpc.balances(&address).map_err(|e| {
            format!(
                "Couldn't reach Ethereum's servers to send it ({e}). It is still waiting: try \
                 again."
            )
        })?;
        let account = EthAccount {
            balances: &balances,
            recipient_is_contract: false,
        };
        let (prepared, signed) = self.with_wallet(|active| {
            let mut eth = lock(&self.eth);
            let side = eth.as_mut().ok_or(ETH_NOT_OPEN)?;
            let (mut prepared, _) = side.pending_replace.take().ok_or(NO_REPLACE)?;
            // Another took its place while the window was open.
            if replace_terms(&prepared) != shown {
                let _ = active.wallet.eth_replace_not_sent(prepared);
                return Err(crate::NOT_SHOWN.into());
            }
            match active.wallet.sign_eth_replace(&mut prepared, &account) {
                Ok(signed) => Ok((prepared, signed)),
                Err(e) => {
                    let _ = active.wallet.eth_replace_not_sent(prepared);
                    Err(say(e))
                }
            }
        })?;
        if let Some(side) = lock(&self.eth).as_mut() {
            side.payment_out();
        }
        let id = hex_id(&signed.hash);
        let sent = rpc.send(&signed);
        self.with_wallet(|active| match sent {
            Ok(()) => {
                active.wallet.eth_replace_sent(prepared).map_err(say)?;
                self.activity
                    .push("An Ethereum payment's replacement was sent to the network");
                Ok(id.clone())
            }
            Err(e) => {
                // Kept in the payment's place and handed out again; its
                // extra fee stays counted.
                drop(prepared);
                self.activity
                    .push("An Ethereum payment's replacement couldn't be confirmed");
                Err(format!(
                    "Ethereum's servers didn't confirm taking it ({e}). The wallet keeps handing \
                     it to them. Its id: {id}"
                ))
            }
        })
    }

    /// Drops the speed-up or cancel shown, giving its count back.
    pub fn cancel_eth_replace(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(side) = lock(&self.eth).as_mut() {
                if let Some((prepared, _)) = side.pending_replace.take() {
                    let _ = active.wallet.eth_replace_not_sent(prepared);
                }
            }
            Ok(())
        });
    }
}

/// What a replacement's approval covered.
fn replace_terms(p: &PreparedEthReplace) -> ([u8; 32], EthReplace, u64, (u128, u128)) {
    (p.replaces(), p.kind(), p.nonce(), p.fees())
}

fn replace_approval(p: &EthReplacePreview) -> Approval {
    let (title, first) = if p.kind == "cancel" {
        (
            "Approve cancelling this payment",
            format!(
                "Cancel the payment of {} {} to\n{}\n\nIn its place, this wallet pays itself \
                 nothing. If the cancel is in a block first, the payment never happens; if the \
                 payment is first, the cancel does nothing.",
                p.amount, p.asset, p.to
            ),
        )
    } else {
        (
            "Approve a higher fee",
            format!(
                "Speed up the payment of {} {} to\n{}\nwith a higher fee.",
                p.amount, p.asset, p.to
            ),
        )
    };
    Approval {
        title: title.into(),
        message: format!(
            "{first}\n\nNew network fee: at most {} ETH ({} ETH more counts against today's limit).",
            p.new_fee, p.extra_fee
        ),
        accept: if p.kind == "cancel" { "Cancel payment" } else { "Speed up" }.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_read_and_print_exactly() {
        assert_eq!(parse_eth("0.05").unwrap(), 50_000_000_000_000_000);
        assert_eq!(parse_eth("1").unwrap(), 1_000_000_000_000_000_000);
        assert_eq!(parse_eth(".000000001").unwrap(), 1_000_000_000);
        assert!(parse_eth("0.0000000001").is_err(), "finer than gwei");
        assert_eq!(parse_usdc("2.5").unwrap(), 2_500_000);
        assert!(parse_usdc("0.0000001").is_err());
        for bad in ["", ".", "0", "-1", "1e3", "1,5", "abc", "0.000"] {
            assert!(parse_eth(bad).is_err(), "{bad}");
            assert!(parse_usdc(bad).is_err(), "{bad}");
        }
        assert!(parse_eth(&"9".repeat(40)).is_err());
        assert_eq!(eth_text(21_000 * 1_000_000_000), "0.000021");
        assert_eq!(eth_text(1_500_000_000_000_000_000), "1.5");
        assert_eq!(eth_text(0), "0");
        assert_eq!(usdc_text(2_500_000), "2.5");
        assert_eq!(usdc_text(6_000_000), "6");
    }

    #[test]
    fn only_an_old_payment_whose_nonce_is_unused_may_be_dropped() {
        let b = |nonce, nonce_now| Balances {
            block: keystead_eth::Block {
                number: 1,
                hash: [1; 32],
            },
            eth: keystead_eth::Wei(0),
            usdc: Ok(keystead_eth::UsdcUnits(0)),
            eth_now: None,
            usdc_now: None,
            nonce,
            nonce_now,
            nonce_high: nonce_now,
            sent_since_final: false,
            agreeing: 2,
            disagreement: false,
        };
        let now = 10_000;
        let old = now - DROP_AFTER_SECS;
        assert!(may_drop(5, old, now, &b(5, Some(5))));
        assert!(may_drop(5, old, now, &b(5, None)));
        // Too recent, or signed "after" now (the clock set back).
        assert!(!may_drop(5, old + 1, now, &b(5, Some(5))));
        assert!(!may_drop(5, now + 60, now, &b(5, Some(5))));
        // Its nonce used at the newest heads (it, or another, is in a
        // block), or already final.
        assert!(!may_drop(5, old, now, &b(5, Some(6))));
        assert!(!may_drop(5, old, now, &b(6, Some(6))));
    }

    #[test]
    fn a_delegated_account_is_warned_about() {
        let to = parse_address("0x386fd05a0e6a8c51f2abf3d6af4a86b1e2f1972a")
            .unwrap()
            .address;
        let words = delegation_words(&Code::Delegated(to)).unwrap();
        assert!(words.contains("handed control to a contract"), "{words}");
        assert!(delegation_words(&Code::None).is_none());
        let both =
            eth_warning(Some(AddressWarning::NoChecksum), Some(&Code::Delegated(to))).unwrap();
        assert!(
            both.contains("no checksum") && both.contains("handed control"),
            "{both}"
        );
        assert_eq!(eth_warning(None, Some(&Code::None)), None);
    }
}
