//! Keystead desktop wallet: the Tauri shell around [`core::AppCore`].
//!
//! By default the app runs a full node inside itself, so there is nothing
//! for the user to set up; light mode (ADR 0034) uses other people's nodes
//! instead. Every command below is a thin pass-through; the logic and its
//! tests live in the `keystead-wallet-app-core` crate.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use keystead_consensus::Network;
use keystead_light::{HeaderChain, LightSource};
use keystead_node::node::Node;
use keystead_wallet_core::keystore::KdfParams;
use tauri::{Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_notification::NotificationExt;

use keystead_wallet_app_core::{
    keypay::KeypaySale,
    open_chain,
    trade::{
        Book, CoinBalance, MarketInfo, MarketRow, OpenOrderRow, OpeningWindow, OrderPreview,
        TradeDone, TradePreview,
    },
    AddressCheck, AppCore, Approval, ApprovalDialog, Approver, BtcHistoryItem, BtcScheduledItem,
    BtcSendPreview, BtcSettings, BtcStatus, Channel, ChannelMessage, ChatAccepted, ChatContact,
    ChatGroup, ChatGroupMessage, ChatInvite, ChatMessage, ChatRestored, ChatStatus, CoinItem,
    ConnectionSettings, ContactItem, EthReplacePreview, EthSendPreview, EthSettings, EthStatus,
    EthWaitingItem, FamilyInfo, GettingReady, HistoryItem, ImportedHistory, InheritanceInfo,
    LinkRequest, LogLine, LtcSettings, MinerInfo, MiningLane, Mode, MyOffer, NodeInfo, Notice,
    OfferDraft, Overview, OwnAddressItem, Preferences, RawTx, ReceiveInfo, SafetyInfo,
    ScheduledItem, Secret, SecretWords, SendPreview, SolSendPreview, SolSettings, SolStatus,
    StakingInfo, StakingPreview, Status, SwapBoardView, SwapHold, SwapItem, SwapKeys, SwapTerms,
    SwapsDue, TxDetails, UserError, XmrExportView, XmrHistoryItem, XmrPriority, XmrSendPreview,
    XmrSettings, XmrStatus,
};

mod updates;

// Every sync `#[tauri::command(async)]` body below runs through this: Tauri
// would otherwise run it inline on a shared async worker, and a few calls
// waiting on a lock or the network could take every worker (the 0.2.0
// hang). Slow ones are noted in `diag.log`.
use keystead_wallet_app_core::diag::{self, off_workers};

type Core<'a> = State<'a, Arc<AppCore>>;

/// Asks the user to approve a payment or a signature in a native dialog,
/// shown by Rust over the wallet window (pentest F-17). The page has no
/// way to open, read or answer it: it can request a payment, but only the
/// user can approve one. Blocking: call it off the async runtime.
///
/// The approving button is the dialog's default, and the dialog plugin
/// can't focus another one (reordering the buttons would make Escape
/// approve, since the plugin maps a cancel to the second button's label).
/// So the rules in [`keystead_wallet_app_core::careful_approval`] apply:
/// the dialog waits for Enter and Space to be let go, an approval within a
/// second of it opening isn't taken, and a second quick one is a cancel
/// (review M3, ADR 0086).
struct NativeApprover(tauri::AppHandle);

impl Approver for NativeApprover {
    fn approve(&self, approval: &Approval) -> Result<bool, UserError> {
        keystead_wallet_app_core::careful_approval(&NativeDialog(&self.0), approval)
    }
}

/// The native dialog behind [`NativeApprover`].
struct NativeDialog<'a>(&'a tauri::AppHandle);

impl ApprovalDialog for NativeDialog<'_> {
    /// Windows reads the keys' physical state, which the page can't fake.
    #[cfg(windows)]
    fn confirm_key_down(&self) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_RETURN, VK_SPACE,
        };
        // SAFETY: GetAsyncKeyState only reads the key's state; any virtual
        // key code is valid input.
        let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        down(VK_RETURN) || down(VK_SPACE)
    }

    /// macOS and Linux: no key-state call without a new dependency (and
    /// none at all under Wayland), so only the timing guard applies there.
    #[cfg(not(windows))]
    fn confirm_key_down(&self) -> bool {
        false
    }

    fn wait(&self, how_long: Duration) {
        thread::sleep(how_long);
    }

    fn show(&self, approval: &Approval, again: bool) -> (bool, Duration) {
        let message = if again {
            format!(
                "{}\n\n{}",
                keystead_wallet_app_core::ASKED_AGAIN,
                approval.message
            )
        } else {
            approval.message.clone()
        };
        let mut dialog = self
            .0
            .dialog()
            .message(message)
            .title(approval.title.as_str())
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                approval.accept.clone(),
                "Cancel".into(),
            ));
        // Over the wallet window, so it can't open unnoticed behind it.
        if let Some(window) = self.0.get_webview_window("main") {
            dialog = dialog.parent(&window);
        }
        // The plugin gives no word of when the dialog is on screen, and it
        // hands the dialog to the window's thread, which a page flooding
        // the app with requests could hold up. So on Windows a watcher
        // notes when the dialog's own window actually becomes visible, and
        // the guard is timed from then. If it isn't seen (elsewhere, or if
        // the watcher missed it), the guard is timed from the call, so a
        // delayed dialog shortens the guard by that delay: a known limit.
        let called = std::time::Instant::now();
        let watch = ShownWatch::start(&approval.title);
        let approved = dialog.blocking_show();
        let on_screen = watch.finish();
        (approved, on_screen.unwrap_or(called).elapsed())
    }
}

/// Notes when the approval dialog's window first becomes visible.
#[cfg(windows)]
struct ShownWatch {
    done: Arc<std::sync::atomic::AtomicBool>,
    seen: thread::JoinHandle<Option<std::time::Instant>>,
}

#[cfg(windows)]
impl ShownWatch {
    /// Looks for a visible dialog-class window of this process with this
    /// title (both kinds of native message dialog are that class), every
    /// 5 ms, for at most a minute.
    fn start(title: &str) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowW, GetWindowThreadProcessId, IsWindowVisible,
        };
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let class: Vec<u16> = "#32770".encode_utf16().chain(Some(0)).collect();
        let seen = thread::spawn(move || {
            let started = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) && started.elapsed() < Duration::from_secs(60) {
                // SAFETY: both strings are NUL-terminated UTF-16 that live
                // for the call; the handle is only passed back to Windows,
                // which checks it, and a null one is never used.
                let found = unsafe {
                    let window = FindWindowW(class.as_ptr(), title.as_ptr());
                    let mut pid = 0u32;
                    !window.is_null()
                        && IsWindowVisible(window) != 0
                        && GetWindowThreadProcessId(window, &mut pid) != 0
                        && pid == GetCurrentProcessId()
                };
                if found {
                    return Some(std::time::Instant::now());
                }
                thread::sleep(Duration::from_millis(5));
            }
            None
        });
        ShownWatch { done, seen }
    }

    /// Stops looking; when the dialog was first seen, if it was.
    fn finish(self) -> Option<std::time::Instant> {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
        self.seen.join().ok().flatten()
    }
}

/// Elsewhere there is no cheap way to see the dialog's window: the guard
/// is timed from the call (the known limit above).
#[cfg(not(windows))]
struct ShownWatch;

#[cfg(not(windows))]
impl ShownWatch {
    fn start(_title: &str) -> Self {
        ShownWatch
    }

    fn finish(self) -> Option<std::time::Instant> {
        None
    }
}

#[tauri::command(async)]
fn status(core: Core<'_>) -> Result<Status, UserError> {
    off_workers("status", || core.status())
}

// ---- Bitcoin and swaps (ADR 0090). Keys and secrets never cross here:
// these return display data and public keys only. ----

/// Runs `body` on the blocking pool, listed under `command` in diag.log's
/// record of running commands, so one that never returns is named there.
pub(crate) fn spawn_counted<T: Send + 'static>(
    command: &'static str,
    body: impl FnOnce() -> T + Send + 'static,
) -> tauri::async_runtime::JoinHandle<T> {
    tauri::async_runtime::spawn_blocking(move || diag::counted(command, body))
}

/// Runs a call that may ask the user in a native dialog on the blocking
/// pool, off the async workers.
async fn blocking<T: Send + 'static>(
    command: &'static str,
    core: Core<'_>,
    call: impl FnOnce(&AppCore) -> Result<T, UserError> + Send + 'static,
) -> Result<T, UserError> {
    let core = Arc::clone(&core);
    spawn_counted(command, move || call(&core))
        .await
        .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn btc_settings(core: Core<'_>) -> BtcSettings {
    off_workers("btc_settings", || core.btc_settings())
}

/// Switching Bitcoin off needs the password and no open swap (ADR 0093).
#[tauri::command(async)]
fn set_btc_settings(
    core: Core<'_>,
    settings: BtcSettings,
    password: Option<String>,
) -> Result<BtcSettings, UserError> {
    off_workers("set_btc_settings", || {
        core.set_btc_settings(settings, password.as_deref())
    })
}

#[tauri::command(async)]
fn btc_status(core: Core<'_>) -> BtcStatus {
    off_workers("btc_status", || core.btc_status())
}

#[tauri::command(async)]
fn btc_receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("btc_receive", || core.btc_receive())
}

/// A new wallet's first Bitcoin sync, while it runs (the Receive screen
/// shows it in place of the address). Off the main thread: the BTC side's
/// lock can be held for a whole sync pass.
#[tauri::command(async)]
fn btc_getting_ready(core: Core<'_>) -> Option<GettingReady> {
    off_workers("btc_getting_ready", || core.btc_getting_ready())
}

#[tauri::command]
async fn prepare_btc_send(
    core: Core<'_>,
    address: String,
    amount: String,
    fee_per_vbyte: Option<u64>,
) -> Result<BtcSendPreview, UserError> {
    blocking("prepare_btc_send", core, move |core| {
        core.prepare_btc_send(&address, &amount, fee_per_vbyte)
    })
    .await
}

/// Sends the BTC payment last shown, once the user approves it in a
/// native dialog.
#[tauri::command]
async fn confirm_btc_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_btc_send", core, move |core| {
        core.confirm_btc_send(&NativeApprover(app))
    })
    .await
}

#[tauri::command(async)]
fn cancel_btc_send(core: Core<'_>) {
    off_workers("cancel_btc_send", || {
        core.cancel_btc_send();
    })
}

#[tauri::command]
async fn schedule_btc_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<BtcScheduledItem, UserError> {
    blocking("schedule_btc_send", core, move |core| {
        core.schedule_btc_send(&address, &amount)
    })
    .await
}

#[tauri::command(async)]
fn btc_scheduled(core: Core<'_>) -> Result<Vec<BtcScheduledItem>, UserError> {
    off_workers("btc_scheduled", || core.btc_scheduled())
}

#[tauri::command(async)]
fn cancel_btc_scheduled(core: Core<'_>, id: u64) -> Result<(), UserError> {
    off_workers("cancel_btc_scheduled", || core.cancel_btc_scheduled(id))
}

#[tauri::command]
async fn prepare_scheduled_btc_send(core: Core<'_>, id: u64) -> Result<BtcSendPreview, UserError> {
    blocking("prepare_scheduled_btc_send", core, move |core| {
        core.prepare_scheduled_btc_send(id)
    })
    .await
}

/// Speeds up an unconfirmed BTC payment (RBF), once the user approves the
/// new fee in a native dialog.
#[tauri::command]
async fn speed_up_btc_send(
    app: tauri::AppHandle,
    core: Core<'_>,
    txid: String,
) -> Result<String, UserError> {
    blocking("speed_up_btc_send", core, move |core| {
        core.speed_up_btc_send(&NativeApprover(app), &txid)
    })
    .await
}

#[tauri::command(async)]
fn btc_history(core: Core<'_>, limit: u32) -> Result<Vec<BtcHistoryItem>, UserError> {
    off_workers("btc_history", || core.btc_history(limit))
}

#[tauri::command(async)]
fn btc_left_today(core: Core<'_>) -> Result<Option<String>, UserError> {
    off_workers("btc_left_today", || core.btc_left_today())
}

// ---- Litecoin (phase 8 L4): Bitcoin's screens and types, its own wallet --

#[tauri::command(async)]
fn ltc_settings(core: Core<'_>) -> LtcSettings {
    off_workers("ltc_settings", || core.ltc_settings())
}

/// Switching Litecoin off needs the password and no open Litecoin swap, as
/// for Bitcoin.
#[tauri::command(async)]
fn set_ltc_settings(
    core: Core<'_>,
    settings: LtcSettings,
    password: Option<String>,
) -> Result<LtcSettings, UserError> {
    off_workers("set_ltc_settings", || {
        core.set_ltc_settings(settings, password.as_deref())
    })
}

#[tauri::command(async)]
fn ltc_status(core: Core<'_>) -> BtcStatus {
    off_workers("ltc_status", || core.ltc_status())
}

#[tauri::command(async)]
fn ltc_receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("ltc_receive", || core.ltc_receive())
}

#[tauri::command]
async fn prepare_ltc_send(
    core: Core<'_>,
    address: String,
    amount: String,
    fee_per_vbyte: Option<u64>,
) -> Result<BtcSendPreview, UserError> {
    blocking("prepare_ltc_send", core, move |core| {
        core.prepare_ltc_send(&address, &amount, fee_per_vbyte)
    })
    .await
}

/// Sends the LTC payment last shown, once the user approves it in a
/// native dialog.
#[tauri::command]
async fn confirm_ltc_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_ltc_send", core, move |core| {
        core.confirm_ltc_send(&NativeApprover(app))
    })
    .await
}

/// Speeds up an unconfirmed LTC payment (RBF, ADR 0117 #2), once the user
/// approves the new fee in a native dialog.
#[tauri::command]
async fn speed_up_ltc_send(
    app: tauri::AppHandle,
    core: Core<'_>,
    txid: String,
) -> Result<String, UserError> {
    blocking("speed_up_ltc_send", core, move |core| {
        core.speed_up_ltc_send(&NativeApprover(app), &txid)
    })
    .await
}

#[tauri::command(async)]
fn cancel_ltc_send(core: Core<'_>) {
    off_workers("cancel_ltc_send", || {
        core.cancel_ltc_send();
    })
}

#[tauri::command]
async fn schedule_ltc_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<BtcScheduledItem, UserError> {
    blocking("schedule_ltc_send", core, move |core| {
        core.schedule_ltc_send(&address, &amount)
    })
    .await
}

#[tauri::command(async)]
fn ltc_scheduled(core: Core<'_>) -> Result<Vec<BtcScheduledItem>, UserError> {
    off_workers("ltc_scheduled", || core.ltc_scheduled())
}

#[tauri::command]
async fn prepare_scheduled_ltc_send(core: Core<'_>, id: u64) -> Result<BtcSendPreview, UserError> {
    blocking("prepare_scheduled_ltc_send", core, move |core| {
        core.prepare_scheduled_ltc_send(id)
    })
    .await
}

#[tauri::command(async)]
fn ltc_history(core: Core<'_>, limit: u32) -> Result<Vec<BtcHistoryItem>, UserError> {
    off_workers("ltc_history", || core.ltc_history(limit))
}

// ---- SOL (phase 8 S2): balance checked by servers, and receiving ----

#[tauri::command(async)]
fn sol_settings(core: Core<'_>) -> SolSettings {
    off_workers("sol_settings", || core.sol_settings())
}

#[tauri::command(async)]
fn set_sol_settings(core: Core<'_>, settings: SolSettings) -> Result<SolSettings, UserError> {
    off_workers("set_sol_settings", || core.set_sol_settings(settings))
}

#[tauri::command(async)]
fn sol_status(core: Core<'_>) -> SolStatus {
    off_workers("sol_status", || core.sol_status())
}

/// The SOL history as two servers agreed on it (kept; refreshed in the
/// background), worded as the balance is.
#[tauri::command(async)]
fn sol_history(core: Core<'_>, limit: u32) -> keystead_wallet_app_core::sol_history::SolHistory {
    off_workers("sol_history", || core.sol_history(limit))
}

/// The ETH and USDC history: this wallet's own payments, USDC in and out as
/// servers agreed on it, and ETH received worked out from the balance
/// (kept; refreshed in the background with the balances).
#[tauri::command(async)]
fn eth_history(core: Core<'_>, limit: u32) -> keystead_wallet_app_core::eth_history::EthHistory {
    off_workers("eth_history", || core.eth_history(limit))
}

#[tauri::command(async)]
fn sol_receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("sol_receive", || core.sol_receive())
}

#[tauri::command]
async fn prepare_sol_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<SolSendPreview, UserError> {
    blocking("prepare_sol_send", core, move |core| {
        core.prepare_sol_send(&address, &amount)
    })
    .await
}

/// Sends the SOL payment last shown, once the user approves it in a
/// native dialog.
#[tauri::command]
async fn confirm_sol_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_sol_send", core, move |core| {
        core.confirm_sol_send(&NativeApprover(app))
    })
    .await
}

#[tauri::command(async)]
fn cancel_sol_send(core: Core<'_>) {
    off_workers("cancel_sol_send", || {
        core.cancel_sol_send();
    })
}

#[tauri::command]
async fn schedule_sol_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<BtcScheduledItem, UserError> {
    blocking("schedule_sol_send", core, move |core| {
        core.schedule_sol_send(&address, &amount)
    })
    .await
}

#[tauri::command(async)]
fn sol_scheduled(core: Core<'_>) -> Result<Vec<BtcScheduledItem>, UserError> {
    off_workers("sol_scheduled", || core.sol_scheduled())
}

#[tauri::command]
async fn prepare_scheduled_sol_send(core: Core<'_>, id: u64) -> Result<SolSendPreview, UserError> {
    blocking("prepare_scheduled_sol_send", core, move |core| {
        core.prepare_scheduled_sol_send(id)
    })
    .await
}

// ---- ETH and USDC (phase 8, ADR 0098): balances checked by servers,
// receiving and sending ----

#[tauri::command(async)]
fn eth_settings(core: Core<'_>) -> EthSettings {
    off_workers("eth_settings", || core.eth_settings())
}

#[tauri::command(async)]
fn set_eth_settings(core: Core<'_>, settings: EthSettings) -> Result<EthSettings, UserError> {
    off_workers("set_eth_settings", || core.set_eth_settings(settings))
}

#[tauri::command(async)]
fn eth_status(core: Core<'_>) -> EthStatus {
    off_workers("eth_status", || core.eth_status())
}

#[tauri::command(async)]
fn eth_receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("eth_receive", || core.eth_receive())
}

/// `asset`: "ETH" or "USDC"; `speed`: "low", "medium" or "high".
#[tauri::command]
async fn prepare_eth_send(
    core: Core<'_>,
    asset: String,
    address: String,
    amount: String,
    speed: String,
) -> Result<EthSendPreview, UserError> {
    blocking("prepare_eth_send", core, move |core| {
        core.prepare_eth_send(&asset, &address, &amount, &speed)
    })
    .await
}

/// Sends the ETH or USDC payment last shown, once the user approves it in
/// a native dialog.
#[tauri::command]
async fn confirm_eth_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_eth_send", core, move |core| {
        core.confirm_eth_send(&NativeApprover(app))
    })
    .await
}

#[tauri::command(async)]
fn cancel_eth_send(core: Core<'_>) {
    off_workers("cancel_eth_send", || {
        core.cancel_eth_send();
    })
}

#[tauri::command]
async fn schedule_eth_send(
    core: Core<'_>,
    asset: String,
    address: String,
    amount: String,
) -> Result<BtcScheduledItem, UserError> {
    blocking("schedule_eth_send", core, move |core| {
        core.schedule_eth_send(&asset, &address, &amount)
    })
    .await
}

#[tauri::command(async)]
fn eth_scheduled(core: Core<'_>) -> Result<Vec<BtcScheduledItem>, UserError> {
    off_workers("eth_scheduled", || core.eth_scheduled())
}

#[tauri::command]
async fn prepare_scheduled_eth_send(core: Core<'_>, id: u64) -> Result<EthSendPreview, UserError> {
    blocking("prepare_scheduled_eth_send", core, move |core| {
        core.prepare_scheduled_eth_send(id)
    })
    .await
}

/// This wallet's ETH and USDC payments on their way.
#[tauri::command(async)]
fn eth_waiting(core: Core<'_>) -> Result<Vec<EthWaitingItem>, UserError> {
    off_workers("eth_waiting", || core.eth_waiting())
}

/// `kind`: "speed_up" or "cancel"; `confirm_high_fee`: the user confirmed
/// a fee over the usual limit, shown in large type.
#[tauri::command]
async fn prepare_eth_replace(
    core: Core<'_>,
    id: String,
    kind: String,
    confirm_high_fee: bool,
) -> Result<EthReplacePreview, UserError> {
    blocking("prepare_eth_replace", core, move |core| {
        core.prepare_eth_replace(&id, &kind, confirm_high_fee)
    })
    .await
}

/// Sends the speed-up or cancel last shown, once the user approves it in a
/// native dialog.
#[tauri::command]
async fn confirm_eth_replace(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_eth_replace", core, move |core| {
        core.confirm_eth_replace(&NativeApprover(app))
    })
    .await
}

#[tauri::command(async)]
fn cancel_eth_replace(core: Core<'_>) {
    off_workers("cancel_eth_replace", || {
        core.cancel_eth_replace();
    })
}

// ---- XMR (phase 8, ADR 0059, ADR 0098): scanning with the view key on a
// thread of its own, receiving and sending; no key crosses into the UI ----

#[tauri::command(async)]
fn xmr_settings(core: Core<'_>) -> XmrSettings {
    off_workers("xmr_settings", || core.xmr_settings_shown())
}

#[tauri::command(async)]
fn set_xmr_enabled(core: Core<'_>, enabled: bool) -> Result<XmrSettings, UserError> {
    off_workers("set_xmr_enabled", || core.set_xmr_enabled(enabled))
}

/// The user's own Monero node (Advanced mode, open decision #87): an http(s)
/// address, or none (or blank) for the public nodes again. A node not in
/// use needs the password and takes effect 24 hours later (XMR review #3).
#[tauri::command(async)]
fn set_xmr_own_node(
    core: Core<'_>,
    url: Option<String>,
    password: Option<Secret>,
) -> Result<XmrSettings, UserError> {
    core.set_xmr_own_node(url, password.as_deref())
}

/// The Monero block to scan from (a restored wallet, or "search earlier").
#[tauri::command(async)]
fn set_xmr_scan_from(core: Core<'_>, height: u64) -> Result<XmrSettings, UserError> {
    off_workers("set_xmr_scan_from", || core.set_xmr_scan_from(height))
}

/// "About when did you make this wallet?" as Unix seconds; 0 scans
/// everything.
#[tauri::command(async)]
fn set_xmr_scan_from_date(core: Core<'_>, time: u64) -> Result<XmrSettings, UserError> {
    off_workers("set_xmr_scan_from_date", || {
        core.set_xmr_scan_from_date(time)
    })
}

#[tauri::command(async)]
fn xmr_status(core: Core<'_>) -> XmrStatus {
    off_workers("xmr_status", || core.xmr_status())
}

#[tauri::command(async)]
fn xmr_history(core: Core<'_>, limit: u32) -> Result<Vec<XmrHistoryItem>, UserError> {
    off_workers("xmr_history", || core.xmr_history(limit))
}

#[tauri::command(async)]
fn xmr_receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("xmr_receive", || core.xmr_receive())
}

/// The primary address, for Advanced mode (never offered for receiving in
/// Simple mode).
#[tauri::command(async)]
fn xmr_primary_address(core: Core<'_>) -> Result<String, UserError> {
    off_workers("xmr_primary_address", || core.xmr_primary_address())
}

#[tauri::command(async)]
fn xmr_allow_heavy_block(core: Core<'_>) -> Result<(), UserError> {
    off_workers("xmr_allow_heavy_block", || core.xmr_allow_heavy_block())
}

#[tauri::command(async)]
fn xmr_allow_ring_retry(core: Core<'_>) -> Result<usize, UserError> {
    off_workers("xmr_allow_ring_retry", || core.xmr_allow_ring_retry())
}

/// Advanced mode's "Export Monero keys" (ADR 0059): after the password,
/// every time; `full` adds the 25 words and the spend key. The one command
/// that sends Monero private keys to the page, as the recovery phrase's
/// screens do (the same approved exception, no wider).
#[tauri::command]
async fn xmr_export(
    core: Core<'_>,
    password: Secret,
    full: bool,
) -> Result<XmrExportView, UserError> {
    blocking("xmr_export", core, move |core| {
        core.xmr_export(&password, full)
    })
    .await
}

/// "Save encrypted": Rust opens the save dialog (the page never sees or
/// gets to write the path), then writes the export sealed under
/// `file_password`. `Ok(None)` when the dialog was closed. A folder that
/// looks synced to the cloud is refused unless `allow_cloud`.
#[tauri::command]
async fn save_xmr_export(
    app: tauri::AppHandle,
    core: Core<'_>,
    password: Secret,
    full: bool,
    file_password: Secret,
    allow_cloud: bool,
) -> Result<Option<keystead_wallet_app_core::SavedXmrExport>, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("save_xmr_export", move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_title("Save your Monero keys, encrypted")
            .set_file_name(if full {
                "keystead-monero-keys.json"
            } else {
                "keystead-monero-view-only.json"
            })
            .add_filter("Keystead Monero export", &["json"])
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
        else {
            return Ok(None);
        };
        core.save_xmr_export(&password, full, &file_password, &path, allow_cloud)
            .map(Some)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Blocks screenshots and screen recording of the window while a secret is
/// shown (ADR 0059: Windows display affinity, macOS content protection).
/// Returns whether the window is protected now, as the system says: Linux
/// can't, and on Windows the setting can fail silently (before Windows 10
/// 2004, or in some remote sessions; tao doesn't report it), so it is read
/// back (review of the export, M2). Not `async`: run on the main thread, in
/// the order asked, so a quick on-then-off can't land the other way round
/// (L2).
#[tauri::command]
fn set_screen_protected(window: tauri::WebviewWindow, on: bool) -> bool {
    if window.set_content_protected(on).is_err() {
        return false;
    }
    on && screen_protected(&window)
}

#[cfg(windows)]
fn screen_protected(window: &tauri::WebviewWindow) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR,
    };
    let Ok(hwnd) = window.hwnd() else {
        return false;
    };
    let mut affinity = 0u32;
    // SAFETY: `hwnd` is this window's own handle, alive while `window` is;
    // the out pointer is to a local.
    let ok = unsafe { GetWindowDisplayAffinity(hwnd.0 as _, &mut affinity) };
    ok != 0 && (affinity == WDA_EXCLUDEFROMCAPTURE || affinity == WDA_MONITOR)
}

/// macOS sets the window's sharing type, which takes effect.
#[cfg(target_os = "macos")]
fn screen_protected(_: &tauri::WebviewWindow) -> bool {
    true
}

#[cfg(not(any(windows, target_os = "macos")))]
fn screen_protected(_: &tauri::WebviewWindow) -> bool {
    false
}

#[tauri::command]
async fn prepare_xmr_send(
    core: Core<'_>,
    address: String,
    amount: String,
    // Advanced mode's fee priority; absent (Simple mode) is Normal.
    priority: Option<XmrPriority>,
) -> Result<XmrSendPreview, UserError> {
    let priority = priority.unwrap_or_default();
    blocking("prepare_xmr_send", core, move |core| {
        core.prepare_xmr_send(&address, &amount, priority)
    })
    .await
}

/// Sends the XMR payment last shown, once the user approves it in a native
/// dialog.
#[tauri::command]
async fn confirm_xmr_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    blocking("confirm_xmr_send", core, move |core| {
        core.confirm_xmr_send(&NativeApprover(app))
    })
    .await
}

#[tauri::command(async)]
fn cancel_xmr_send(core: Core<'_>) {
    off_workers("cancel_xmr_send", || {
        core.cancel_xmr_send();
    })
}

#[tauri::command]
async fn schedule_xmr_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<BtcScheduledItem, UserError> {
    blocking("schedule_xmr_send", core, move |core| {
        core.schedule_xmr_send(&address, &amount)
    })
    .await
}

#[tauri::command(async)]
fn xmr_scheduled(core: Core<'_>) -> Result<Vec<BtcScheduledItem>, UserError> {
    off_workers("xmr_scheduled", || core.xmr_scheduled())
}

#[tauri::command]
async fn prepare_scheduled_xmr_send(core: Core<'_>, id: u64) -> Result<XmrSendPreview, UserError> {
    blocking("prepare_scheduled_xmr_send", core, move |core| {
        core.prepare_scheduled_xmr_send(id)
    })
    .await
}

#[tauri::command(async)]
fn reserve_swap_keys(core: Core<'_>) -> Result<SwapKeys, UserError> {
    off_workers("reserve_swap_keys", || core.reserve_swap_keys())
}

/// Starts a swap on agreed terms, once the user approves it in a native
/// dialog (a maker's lock is sent at once).
#[tauri::command]
async fn start_swap(
    app: tauri::AppHandle,
    core: Core<'_>,
    terms: SwapTerms,
) -> Result<SwapItem, UserError> {
    blocking("start_swap", core, move |core| {
        core.start_swap(&NativeApprover(app), terms)
    })
    .await
}

#[tauri::command(async)]
fn swaps(core: Core<'_>) -> Result<Vec<SwapItem>, UserError> {
    off_workers("swaps", || core.swaps())
}

// ---- The self-custody swap board (0.1.8) ----

/// The board: live offers whose posting fee checks out, and this wallet's
/// own offer. Reads the relays when due (off the UI thread).
#[tauri::command(async)]
fn swap_board(core: Core<'_>) -> Result<SwapBoardView, UserError> {
    off_workers("swap_board", || core.swap_board())
}

/// Posts an offer: pays the posting fee once the user approves it in a
/// native dialog. Locks nothing.
#[tauri::command]
async fn post_swap_offer(
    app: tauri::AppHandle,
    core: Core<'_>,
    draft: OfferDraft,
) -> Result<MyOffer, UserError> {
    blocking("post_swap_offer", core, move |core| {
        core.post_swap_offer(&NativeApprover(app), draft)
    })
    .await
}

#[tauri::command(async)]
fn withdraw_swap_offer(core: Core<'_>) -> Result<(), UserError> {
    off_workers("withdraw_swap_offer", || core.withdraw_swap_offer())
}

/// Accepts a board offer: starts the swap as taker once the user approves
/// it in a native dialog, and tells the maker.
#[tauri::command]
async fn accept_swap_offer(
    app: tauri::AppHandle,
    core: Core<'_>,
    id: String,
) -> Result<SwapItem, UserError> {
    blocking("accept_swap_offer", core, move |core| {
        core.accept_swap_offer(&NativeApprover(app), &id)
    })
    .await
}

/// Confirms an accept of this wallet's offer: starts the swap as maker
/// (the maker's lock is sent at once) once the user approves it.
#[tauri::command]
async fn confirm_swap_accept(
    app: tauri::AppHandle,
    core: Core<'_>,
    accept: String,
) -> Result<SwapItem, UserError> {
    blocking("confirm_swap_accept", core, move |core| {
        core.confirm_swap_accept(&NativeApprover(app), &accept)
    })
    .await
}

#[tauri::command(async)]
fn swap_detail(core: Core<'_>, counter: u32) -> Result<Option<SwapItem>, UserError> {
    off_workers("swap_detail", || core.swap_detail(counter))
}

#[tauri::command(async)]
fn swap_hold(core: Core<'_>) -> Option<SwapHold> {
    off_workers("swap_hold", || core.swap_hold())
}

/// Readable while locked: how many swaps are open and when they need the
/// app ("Unlock Keystead to finish your swap").
#[tauri::command(async)]
fn swaps_due(core: Core<'_>) -> Option<SwapsDue> {
    off_workers("swaps_due", || core.swaps_due())
}

/// The page's time zone (minutes east of UTC), so deadlines read in local
/// clock time.
#[tauri::command(async)]
fn set_utc_offset(core: Core<'_>, minutes: i32) {
    off_workers("set_utc_offset", || {
        core.set_utc_offset(minutes);
    })
}

// ---- The tray, closing and quitting (ADR 0090 #6) ----

/// Set once the user confirmed quitting with swaps open (or none were).
static QUIT_CONFIRMED: AtomicBool = AtomicBool::new(false);
/// The "Keystead keeps running in the tray" notice is given once a run.
static TRAY_TOLD: AtomicBool = AtomicBool::new(false);
/// Whether this run has a tray icon. Without one, a hidden window could
/// never be opened again, so closing quits instead (`on_close`).
static TRAY_SHOWN: AtomicBool = AtomicBool::new(false);
/// The router port mapping, released when the app closes (ADR 0113).
static PORT_MAP: OnceLock<keystead_node::portmap::PortMap> = OnceLock::new();

/// `crash.log` in the network's data folder, once `start` knows where that
/// is. A release build on Windows has no console, so without it a panic that
/// ends the app leaves nothing a tester can send.
static CRASH_LOG: OnceLock<std::path::PathBuf> = OnceLock::new();

/// Appends one line to `CRASH_LOG`, stamped with the time and version.
/// Capped at 64 KiB so a panicking loop can't fill the disk. Fixed text and
/// source locations only: never wallet data.
fn crash_note(line: &str) {
    let Some(path) = CRASH_LOG.get() else { return };
    use std::io::Write;
    let small = std::fs::metadata(path).map_or(true, |m| m.len() < 64 * 1024);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path);
    if let (true, Ok(mut file)) = (small, file) {
        let secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{secs} {} {line}", env!("CARGO_PKG_VERSION"));
    }
}

/// Writes each panic's thread and source location (never its message: a
/// formatted message could carry wallet data), then runs the usual hook.
fn log_panics() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let at = info
            .location()
            .map_or_else(|| "an unknown place".to_string(), |l| l.to_string());
        let name = thread::current()
            .name()
            .unwrap_or("unnamed thread")
            .to_string();
        crash_note(&format!("{name}: panicked at {at}"));
        previous(info);
    }));
}

/// Marks this run as started, first noting if the last run never reached
/// `RunEvent::Exit`. A run that ends without a panic line and without
/// "closed" was ended from outside the app (antivirus, an installer, the
/// system), not by its own code; that is what tells the cases apart.
fn note_started(path: &std::path::Path) {
    let last = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.lines().last().map(str::to_string));
    if last.is_some_and(|l| l.ends_with(" started")) {
        crash_note("the last run ended without closing (no panic recorded)");
    }
    crash_note("started");
}

fn notify(handle: &tauri::AppHandle, notice: &Notice) {
    // Best effort: the operating system may have them turned off; the
    // in-app list still has them.
    let _ = handle
        .notification()
        .builder()
        .title(&notice.title)
        .body(&notice.body)
        .show();
}

fn notify_text(handle: &tauri::AppHandle, title: &str, body: &str) {
    let _ = handle
        .notification()
        .builder()
        .title(title)
        .body(body)
        .show();
}

fn show_main(handle: &tauri::AppHandle) {
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Quits, asking first in a native dialog when a swap is open: which swap
/// needs the app, and by when. Off the main thread (the dialog blocks).
fn request_quit(handle: &tauri::AppHandle) {
    let handle = handle.clone();
    thread::spawn(move || {
        let hold = handle
            .try_state::<Arc<AppCore>>()
            .and_then(|core| core.swap_hold());
        if let Some(hold) = hold {
            let swaps = if hold.open == 1 {
                "A swap is open".to_string()
            } else {
                format!("{} swaps are open", hold.open)
            };
            let message = format!(
                "{swaps}. Keystead must be running to finish it, {}. If it isn't running then, you can lose the coins you locked.\n\nQuit anyway?",
                if hold.until.starts_with("about") || hold.until.starts_with("in") {
                    format!("until {}", hold.until)
                } else {
                    hold.until.clone()
                }
            );
            let mut dialog = handle
                .dialog()
                .message(message)
                .title("Quit Keystead?")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Quit anyway".into(),
                    "Keep running".into(),
                ));
            if let Some(window) = handle.get_webview_window("main") {
                dialog = dialog.parent(&window);
            }
            if !dialog.blocking_show() {
                return;
            }
        }
        QUIT_CONFIRMED.store(true, Ordering::SeqCst);
        if let Some(core) = handle.try_state::<Arc<AppCore>>() {
            core.lock_wallet();
        }
        handle.exit(0);
    });
}

/// The tray menu's mining line and its Stop, and the two icons, kept to
/// relabel as mining starts and stops (`watch_tray_mining`).
struct TrayMining {
    status: tauri::menu::MenuItem<tauri::Wry>,
    stop: tauri::menu::MenuItem<tauri::Wry>,
    /// The app's icon, and the same with a mining badge.
    icons: Option<(tauri::image::Image<'static>, tauri::image::Image<'static>)>,
}

static TRAY_MINING: OnceLock<TrayMining> = OnceLock::new();

/// The tray's words for the mining state: its tooltip and the menu's
/// status line. Mining is never unlabelled in the tray (engineering-rules.md,
/// Mining is always opt-in: mining never runs hidden; option (b) of the
/// still-open decision on mining with the window closed).
/// A lane paused (battery, heat, lane cap, by the user) is on, never
/// "running", matching the Mine screen's "Paused" headline.
fn tray_mining_words(lanes: &[MiningLane]) -> (String, String) {
    if lanes.is_empty() {
        return ("Keystead".into(), "Not mining".into());
    }
    let named = lanes
        .iter()
        .map(|l| {
            if l.paused {
                format!("{} (paused)", l.name)
            } else {
                l.name.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
    if lanes.iter().all(|l| l.paused) {
        (
            format!("Keystead: mining is on, paused ({named})"),
            format!("Mining is on, paused: {named}"),
        )
    } else {
        (
            format!("Keystead: mining is running ({named})"),
            format!("Mining is running: {named}"),
        )
    }
}

/// The app's icon with a round amber badge in its lower right corner: the
/// tray's at-a-glance "mining" (its tooltip doesn't show on Linux, and is a
/// hover away elsewhere). Drawn from the icon itself, so no second asset.
fn mining_badge(icon: &tauri::image::Image<'_>) -> tauri::image::Image<'static> {
    let (w, h) = (icon.width(), icon.height());
    let mut rgba = icon.rgba().to_vec();
    let size = w.min(h);
    // A badge a little under half the icon, with a dark ring so it reads
    // on light and dark taskbars.
    let r = i64::from(size) * 22 / 100;
    let ring = (i64::from(size) / 24).max(1);
    let cx = i64::from(w) - r - 1;
    let cy = i64::from(h) - r - 1;
    for y in 0..i64::from(h) {
        for x in 0..i64::from(w) {
            let d2 = (x - cx) * (x - cx) + (y - cy) * (y - cy);
            let colour = if d2 <= (r - ring) * (r - ring) {
                [0xF5, 0xA6, 0x23, 0xFF]
            } else if d2 <= r * r {
                [0x1A, 0x1A, 0x1A, 0xFF]
            } else {
                continue;
            };
            // x and y are in range and non-negative; `get_mut` checks anyway.
            let at = usize::try_from((y * i64::from(w) + x) * 4).unwrap_or(usize::MAX);
            if let Some(px) = rgba.get_mut(at..at.saturating_add(4)) {
                px.copy_from_slice(&colour);
            }
        }
    }
    tauri::image::Image::new_owned(rgba, w, h)
}

/// The tray icon: the mining state and Stop mining, then Open Keystead and
/// Quit Keystead.
fn build_tray(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::TrayIconBuilder;
    let (tooltip, line) = tray_mining_words(&[]);
    // A line of text, not a button: it says, Stop acts.
    let status = MenuItem::with_id(app, "mining", line, false, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop_mining", "Stop mining", false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open Keystead", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Keystead", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&status, &stop, &separator, &open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("keystead")
        .menu(&menu)
        .tooltip(tooltip)
        .on_menu_event(|handle, event| match event.id().as_ref() {
            "open" => show_main(handle),
            "quit" => request_quit(handle),
            "stop_mining" => {
                // Off the main thread: stopping waits for the miner's
                // threads to wind down.
                let handle = handle.clone();
                thread::spawn(move || {
                    if let Some(core) = handle.try_state::<Arc<AppCore>>() {
                        core.miner_stop();
                    }
                });
            }
            _ => {}
        });
    let icons = app
        .default_window_icon()
        .map(|icon| (icon.clone().to_owned(), mining_badge(icon)));
    if let Some((plain, _)) = &icons {
        tray = tray.icon(plain.clone());
    }
    tray.build(app)?;
    let _ = TRAY_MINING.set(TrayMining {
        status,
        stop,
        icons,
    });
    Ok(())
}

/// Keeps the tray's tooltip and mining line true to the miner, every two
/// seconds, however mining was started or stopped (the Mine screen, the
/// tray's Stop, a lock).
fn watch_tray_mining(handle: tauri::AppHandle) {
    thread::spawn(move || {
        let mut shown: Option<(Vec<MiningLane>, bool)> = None;
        loop {
            let lanes = handle
                .try_state::<Arc<AppCore>>()
                .map_or(Some(Vec::new()), |core| core.mining_lanes());
            // A helper node running here is said too (owner, 2026-12-09):
            // it stops voting when the app closes.
            let helper = handle
                .try_state::<Arc<AppCore>>()
                .is_some_and(|core| core.helper_running_here());
            // None: a lane's lock was busy this moment; the next tick asks
            // again rather than guess.
            if let Some(lanes) =
                lanes.filter(|l| shown.as_ref().map(|(lanes, h)| (lanes, *h)) != Some((l, helper)))
            {
                let (mut tooltip, mut line) = tray_mining_words(&lanes);
                if helper {
                    tooltip.push_str(" · helper node running: keep the app open to keep voting");
                    line.push_str(" · Helper node running");
                }
                let items = TRAY_MINING.get();
                if let Some(tray) = handle.tray_by_id("keystead") {
                    let _ = tray.set_tooltip(Some(tooltip));
                    if let Some((plain, badged)) = items.and_then(|i| i.icons.as_ref()) {
                        let icon = if lanes.is_empty() { plain } else { badged };
                        let _ = tray.set_icon(Some(icon.clone()));
                    }
                    // Beside the icon on Linux and macOS (Windows has no
                    // tray title), where the tooltip may not show at all.
                    #[cfg(not(windows))]
                    let _ = tray.set_title(if lanes.is_empty() {
                        None
                    } else {
                        Some("Mining")
                    });
                }
                if let Some(items) = items {
                    let _ = items.status.set_text(line);
                    let _ = items.stop.set_enabled(!lanes.is_empty());
                }
                shown = Some((lanes, helper));
            }
            thread::sleep(Duration::from_secs(2));
        }
    });
}

/// Why there can be no tray icon, or None when there can be one.
///
/// Linux's tray needs libayatana-appindicator3 (or the older
/// libappindicator3), which Tauri loads at run time and panics without.
/// Having the library isn't enough, either: the icon only shows where the
/// desktop runs a tray host (the StatusNotifierWatcher on the session bus;
/// stock GNOME on Debian or Fedora has none). Without one, closing the
/// window would hide the app behind an icon no one can see, still running,
/// with no way back to it. So the app looks first and runs without a tray
/// rather than not at all, and closing then quits.
#[cfg(target_os = "linux")]
fn tray_missing() -> Option<&'static str> {
    let has_library = ["libayatana-appindicator3.so.1", "libappindicator3.so.1"]
        .iter()
        // SAFETY: loads the same system library Tauri's tray loads next
        // (its initialisers run either way); the handle is dropped at once.
        .any(|name| unsafe { libloading::Library::new(name) }.is_ok());
    if !has_library {
        return Some("libayatana-appindicator3 is not installed");
    }
    if !tray_host_running() {
        return Some("this desktop shows no tray icons (no StatusNotifierWatcher)");
    }
    None
}

/// Whether a tray host owns `org.kde.StatusNotifierWatcher` on the session
/// bus, asked through GIO (already in the build, under GTK). Any failure
/// counts as no host: closing then quits, which loses nothing.
#[cfg(target_os = "linux")]
fn tray_host_running() -> bool {
    use gio::glib::{ToVariant, VariantTy};
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) else {
        return false;
    };
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "NameHasOwner",
        Some(&("org.kde.StatusNotifierWatcher",).to_variant()),
        Some(VariantTy::new("(b)").unwrap_or(VariantTy::ANY)),
        gio::DBusCallFlags::NONE,
        2000,
        None::<&gio::Cancellable>,
    )
    .ok()
    .and_then(|reply| reply.get::<(bool,)>())
    .is_some_and(|(owned,)| owned)
}

#[cfg(not(target_os = "linux"))]
fn tray_missing() -> Option<&'static str> {
    None
}

/// Closing the window while a swap is open (or with "keep running in the
/// tray" on) hides it instead: the watcher must keep running, and the
/// wallet stays unlocked so it can sign claims and refunds (ADR 0090 #6).
fn on_close(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    if window.label() != "main" {
        return;
    }
    let Some(core) = window.try_state::<Arc<AppCore>>() else {
        return;
    };
    let hold = core.swap_hold();
    if hold.is_none() && !core.btc_settings().keep_in_tray {
        return;
    }
    if !TRAY_SHOWN.load(Ordering::SeqCst) {
        // No tray to come back from: closing quits, after the same warning
        // the tray's Quit gives while a swap is open.
        if hold.is_some() && !QUIT_CONFIRMED.load(Ordering::SeqCst) {
            api.prevent_close();
            request_quit(window.app_handle());
        }
        return;
    }
    api.prevent_close();
    let _ = window.hide();
    // Mining on with the window closed is said every time, never hidden
    // (engineering-rules.md, Mining is always opt-in); the tray says it
    // too, with Stop.
    let mining = core.mining_lanes_settled();
    if !mining.is_empty() {
        TRAY_TOLD.store(true, Ordering::SeqCst);
        let swap = hold.map_or(String::new(), |hold| {
            format!(" It also keeps your swap going ({}).", hold.until)
        });
        let body = format!(
            "Mining is still on ({}). Stop it, or quit Keystead, from the tray icon.{swap}",
            mining
                .iter()
                .map(|l| l.name)
                .collect::<Vec<_>>()
                .join(" · ")
        );
        notify_text(window.app_handle(), "Keystead is still mining", &body);
        return;
    }
    if !TRAY_TOLD.swap(true, Ordering::SeqCst) {
        let body = match hold {
            Some(hold) => format!(
                "Keystead keeps running in the tray to finish your swap ({}). Quit it from the tray icon.",
                hold.until
            ),
            None => "Keystead keeps running in the tray. Quit it from the tray icon.".into(),
        };
        notify_text(window.app_handle(), "Keystead is still running", &body);
    }
}

#[tauri::command(async)]
fn create_wallet(core: Core<'_>, password: Secret) -> Result<(), UserError> {
    off_workers("create_wallet", || {
        // The words stay in Rust: the backup screen asks for them itself
        // (`backup_words`), so they cross to the UI only where they're shown.
        core.create_wallet(&password).map(|_| ())
    })
}

#[tauri::command(async)]
fn restore_wallet(core: Core<'_>, phrase: Secret, password: Secret) -> Result<(), UserError> {
    off_workers("restore_wallet", || core.restore_wallet(&phrase, &password))
}

#[tauri::command(async)]
fn check_recovery_words(phrase: Secret) -> Result<usize, UserError> {
    off_workers("check_recovery_words", || {
        AppCore::check_recovery_words(&phrase)
    })
}

#[tauri::command(async)]
fn recovery_word_list() -> Vec<String> {
    off_workers("recovery_word_list", AppCore::recovery_word_list)
}

#[tauri::command(async)]
fn set_preferences(core: Core<'_>, preferences: Preferences) -> Result<(), UserError> {
    off_workers("set_preferences", || core.set_preferences(preferences))
}

#[tauri::command(async)]
fn safety_info(core: Core<'_>) -> Result<SafetyInfo, UserError> {
    off_workers("safety_info", || core.safety_info())
}

#[tauri::command(async)]
fn change_safety(
    core: Core<'_>,
    daily_limit: Option<String>,
    large_send: Option<String>,
    password: Option<Secret>,
) -> Result<Option<u64>, UserError> {
    off_workers("change_safety", || {
        core.change_safety(
            daily_limit.as_deref(),
            large_send.as_deref(),
            password.as_deref(),
        )
    })
}

#[tauri::command(async)]
fn cancel_safety_change(core: Core<'_>) -> Result<(), UserError> {
    off_workers("cancel_safety_change", || core.cancel_safety_change())
}

#[tauri::command(async)]
fn change_usd_safety(
    core: Core<'_>,
    daily_limit: Option<String>,
    large_send: Option<String>,
    password: Option<Secret>,
) -> Result<Option<u64>, UserError> {
    off_workers("change_usd_safety", || {
        core.change_usd_safety(
            daily_limit.as_deref(),
            large_send.as_deref(),
            password.as_deref(),
        )
    })
}

#[tauri::command(async)]
fn cancel_usd_safety_change(core: Core<'_>) -> Result<(), UserError> {
    off_workers("cancel_usd_safety_change", || {
        core.cancel_usd_safety_change()
    })
}

#[tauri::command(async)]
fn set_price_feed(
    core: Core<'_>,
    on: bool,
    password: Option<Secret>,
) -> Result<Option<u64>, UserError> {
    off_workers("set_price_feed", || {
        core.set_price_feed(on, password.as_deref())
    })
}

#[tauri::command(async)]
fn start_checkup(core: Core<'_>, password: Secret) -> Result<Vec<usize>, UserError> {
    off_workers("start_checkup", || core.start_checkup(&password))
}

#[tauri::command(async)]
fn change_password(core: Core<'_>, current: Secret, new: Secret) -> Result<(), UserError> {
    off_workers("change_password", || core.change_password(&current, &new))
}

#[tauri::command(async)]
fn finish_checkup(core: Core<'_>, answers: Vec<Secret>) -> Result<bool, UserError> {
    off_workers("finish_checkup", || core.finish_checkup(answers))
}

#[tauri::command(async)]
fn cancel_checkup(core: Core<'_>) {
    off_workers("cancel_checkup", || {
        core.cancel_checkup();
    })
}

/// Signs only once the user approves the text in a native dialog (pentest
/// F-17). Off the async runtime: the dialog waits for the user.
#[tauri::command]
async fn sign_message(
    app: tauri::AppHandle,
    core: Core<'_>,
    address: String,
    message: String,
) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("sign_message", move || {
        core.sign_message(&NativeApprover(app), &address, &message)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn verify_message(
    core: Core<'_>,
    address: String,
    message: String,
    signature: String,
) -> Result<bool, UserError> {
    off_workers("verify_message", || {
        core.verify_message(&address, &message, &signature)
    })
}

#[tauri::command(async)]
fn notices(core: Core<'_>) -> Vec<Notice> {
    off_workers("notices", || core.notices())
}

#[tauri::command(async)]
fn mark_notices_read(core: Core<'_>) {
    off_workers("mark_notices_read", || {
        core.mark_notices_read();
    })
}

#[tauri::command(async)]
fn payment_link(
    core: Core<'_>,
    amount: Option<String>,
    message: Option<String>,
) -> Result<ReceiveInfo, UserError> {
    off_workers("payment_link", || {
        core.payment_link(amount.as_deref(), message.as_deref())
    })
}

#[tauri::command(async)]
fn read_payment_link(core: Core<'_>, link: String) -> Result<LinkRequest, UserError> {
    off_workers("read_payment_link", || core.read_payment_link(&link))
}

/// KeyPay: the order's total, added up in Rust.
#[tauri::command(async)]
fn keypay_total(core: Core<'_>, lines: Vec<String>) -> Result<String, UserError> {
    off_workers("keypay_total", || core.keypay_total(&lines))
}

/// KeyPay: prices a sale and gives it an address of its own. Nothing is
/// signed or sent.
#[tauri::command(async)]
fn keypay_charge(core: Core<'_>, total: String, coin: String) -> Result<KeypaySale, UserError> {
    off_workers("keypay_charge", || core.keypay_charge(&total, &coin))
}

#[tauri::command(async)]
fn keypay_sale(core: Core<'_>, id: u64) -> Result<KeypaySale, UserError> {
    off_workers("keypay_sale", || core.keypay_sale(id))
}

#[tauri::command(async)]
fn keypay_cancel(core: Core<'_>, id: u64) -> Result<KeypaySale, UserError> {
    off_workers("keypay_cancel", || core.keypay_cancel(id))
}

/// Trade, on the in-process test market (test networks only; app-core's
/// `trade.rs`): fee rates.
#[tauri::command(async)]
fn market_info(core: Core<'_>) -> Result<MarketInfo, UserError> {
    off_workers("market_info", || core.market_info())
}

#[tauri::command(async)]
fn markets(core: Core<'_>) -> Result<Vec<MarketRow>, UserError> {
    off_workers("markets", || core.markets())
}

#[tauri::command(async)]
fn market_balances(core: Core<'_>) -> Result<Vec<CoinBalance>, UserError> {
    off_workers("market_balances", || core.market_balances())
}

/// The exact quote, computed in Rust; held for `confirm_trade`.
#[tauri::command(async)]
fn preview_trade(
    core: Core<'_>,
    from: String,
    to: String,
    amount: String,
    max_slippage_bps: u32,
) -> Result<TradePreview, UserError> {
    off_workers("preview_trade", || {
        core.preview_trade(&from, &to, &amount, max_slippage_bps)
    })
}

/// Does the trade last previewed once the user approves it in a native
/// dialog (pentest F-17).
#[tauri::command]
async fn confirm_trade(
    app: tauri::AppHandle,
    core: Core<'_>,
    id: u64,
) -> Result<TradeDone, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_trade", move || {
        core.confirm_trade(&NativeApprover(app), id)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
fn preview_order(
    core: Core<'_>,
    market: String,
    side: String,
    kind: String,
    amount: String,
    price: String,
    trigger: Option<String>,
    expires_days: u64,
) -> Result<OrderPreview, UserError> {
    off_workers("preview_order", || {
        core.preview_order(
            &market,
            &side,
            &kind,
            &amount,
            &price,
            trigger.as_deref(),
            expires_days,
        )
    })
}

/// Places the order last previewed once the user approves it in a native
/// dialog.
#[tauri::command]
async fn confirm_order(
    app: tauri::AppHandle,
    core: Core<'_>,
    id: u64,
) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_order", move || {
        core.confirm_order(&NativeApprover(app), id)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn cancel_order(core: Core<'_>, id: String) -> Result<String, UserError> {
    off_workers("cancel_order", || core.cancel_order(&id))
}

#[tauri::command(async)]
fn my_orders(core: Core<'_>) -> Result<Vec<OpenOrderRow>, UserError> {
    off_workers("my_orders", || core.my_orders())
}

#[tauri::command(async)]
fn market_book(core: Core<'_>, market: String) -> Result<Book, UserError> {
    off_workers("market_book", || core.market_book(&market))
}

#[tauri::command(async)]
fn market_opening(core: Core<'_>) -> Result<Vec<OpeningWindow>, UserError> {
    off_workers("market_opening", || core.market_opening())
}

#[tauri::command(async)]
fn family_info(core: Core<'_>) -> Result<Option<FamilyInfo>, UserError> {
    off_workers("family_info", || core.family_info())
}

/// Asks for a folder (from Rust), then writes the pages there. Runs off the
/// UI thread: it stretches the password and the pieces.
#[tauri::command]
async fn make_family_pieces(
    app: tauri::AppHandle,
    core: Core<'_>,
    password: Secret,
    threshold: u8,
    count: u8,
    names: Vec<String>,
) -> Result<Vec<String>, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("make_family_pieces", move || {
        let folder = app
            .dialog()
            .file()
            .set_title("Choose where to save the pages to print")
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
            .ok_or("No folder was chosen, so nothing was saved.")?;
        core.make_family_pieces(&password, threshold, count, &names, &folder)
    })
    .await
    // A crashed background task: say so plainly, without its details.
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn mark_piece_given(core: Core<'_>, index: usize, given: bool) -> Result<(), UserError> {
    off_workers("mark_piece_given", || core.mark_piece_given(index, given))
}

#[tauri::command(async)]
fn delete_family_files(core: Core<'_>) -> Result<usize, UserError> {
    off_workers("delete_family_files", || core.delete_family_files())
}

#[tauri::command]
async fn practice_family(core: Core<'_>, pieces: Vec<Secret>) -> Result<bool, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("practice_family", move || core.practice_family(&pieces))
        .await
        .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command]
async fn recover_from_family(
    core: Core<'_>,
    pieces: Vec<Secret>,
) -> Result<SecretWords, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("recover_from_family", move || {
        core.recover_from_family(&pieces)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn piece_word_list() -> Vec<String> {
    off_workers("piece_word_list", AppCore::piece_word_list)
}

#[tauri::command(async)]
fn miner_config(core: Core<'_>, threads: Option<usize>) -> Result<String, UserError> {
    off_workers("miner_config", || core.miner_config(threads))
}

/// Reads a QR code from a greyscale frame. The pixels come as raw bytes
/// (not JSON), with the size in `x-width` / `x-height` headers. Off the UI
/// thread: an async command.
#[tauri::command]
async fn scan_qr(
    core: Core<'_>,
    request: tauri::ipc::Request<'_>,
) -> Result<Option<LinkRequest>, UserError> {
    let (width, height, pixels) = frame(&request)?;
    // Reading can take a moment on a hard picture: never on the UI thread.
    let core = Arc::clone(&core);
    spawn_counted("scan_qr", move || core.scan_qr(width, height, &pixels))
        .await
        .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Reads a chat invite's QR code from a frame, sent as for `scan_qr`.
#[tauri::command]
async fn scan_chat_invite(
    core: Core<'_>,
    request: tauri::ipc::Request<'_>,
) -> Result<Option<String>, UserError> {
    let (width, height, pixels) = frame(&request)?;
    let core = Arc::clone(&core);
    spawn_counted("scan_chat_invite", move || {
        core.scan_chat_invite(width, height, &pixels)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// A camera frame's size and greyscale pixels.
fn frame(request: &tauri::ipc::Request<'_>) -> Result<(usize, usize, Vec<u8>), UserError> {
    let tauri::ipc::InvokeBody::Raw(pixels) = request.body() else {
        return Err("the picture was not sent as raw bytes".into());
    };
    let size = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .ok_or_else(|| "the picture size is missing".to_string())
    };
    Ok((size("x-width")?, size("x-height")?, pixels.clone()))
}

#[tauri::command(async)]
fn unlock(core: Core<'_>, password: Secret) -> Result<(), UserError> {
    off_workers("unlock", || core.unlock(&password))
}

#[tauri::command(async)]
fn lock_wallet(core: Core<'_>) {
    off_workers("lock_wallet", || {
        core.lock_wallet();
    })
}

// ---- Chat (ADR 0037, 0038, 0039) ----

/// Runs a chat call on the blocking pool. Chat calls wait for chat's lock,
/// which a sync round holds for seconds: they must never sit on the async
/// workers every other command (and the QR reader) needs meanwhile.
async fn on_chat<T: Send + 'static>(
    command: &'static str,
    core: Core<'_>,
    call: impl FnOnce(&AppCore) -> Result<T, UserError> + Send + 'static,
) -> Result<T, UserError> {
    let core = Arc::clone(&core);
    spawn_counted(command, move || call(&core))
        .await
        .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command]
async fn chat_status(core: Core<'_>) -> Result<ChatStatus, UserError> {
    on_chat("chat_status", core, |core| Ok(core.chat_status())).await
}

#[tauri::command]
async fn chat_set_name(core: Core<'_>, name: String) -> Result<(), UserError> {
    on_chat("chat_set_name", core, move |core| core.chat_set_name(&name)).await
}

#[tauri::command]
async fn chat_set_relays(core: Core<'_>, relays: Vec<String>) -> Result<(), UserError> {
    on_chat("chat_set_relays", core, move |core| {
        core.chat_set_relays(relays)
    })
    .await
}

#[tauri::command]
async fn chat_contacts(core: Core<'_>) -> Result<Vec<ChatContact>, UserError> {
    on_chat("chat_contacts", core, |core| core.chat_contacts()).await
}

#[tauri::command]
async fn chat_messages(
    core: Core<'_>,
    contact: i64,
    limit: u32,
) -> Result<Vec<ChatMessage>, UserError> {
    on_chat("chat_messages", core, move |core| {
        core.chat_messages(contact, limit)
    })
    .await
}

#[tauri::command]
async fn chat_mark_read(core: Core<'_>, contact: i64) -> Result<(), UserError> {
    on_chat("chat_mark_read", core, move |core| {
        core.chat_mark_read(contact)
    })
    .await
}

#[tauri::command]
async fn chat_send_text(core: Core<'_>, contact: i64, text: String) -> Result<(), UserError> {
    on_chat("chat_send_text", core, move |core| {
        core.chat_send_text(contact, &text)
    })
    .await
}

#[tauri::command]
async fn chat_request_payment(
    core: Core<'_>,
    contact: i64,
    amount: String,
    note: String,
) -> Result<(), UserError> {
    on_chat("chat_request_payment", core, move |core| {
        core.chat_request_payment(contact, &amount, &note)
    })
    .await
}

/// Tells a contact their request is paid, once the payment checks out.
#[tauri::command]
async fn chat_tell_paid(
    core: Core<'_>,
    contact: i64,
    message: String,
    txid: String,
) -> Result<(), UserError> {
    on_chat("chat_tell_paid", core, move |core| {
        core.chat_tell_paid(contact, &message, &txid)
    })
    .await
}

#[tauri::command]
async fn chat_new_invite(core: Core<'_>) -> Result<ChatInvite, UserError> {
    on_chat("chat_new_invite", core, |core| core.chat_new_invite()).await
}

#[tauri::command]
async fn chat_accept_invite(core: Core<'_>, link: String) -> Result<ChatAccepted, UserError> {
    on_chat("chat_accept_invite", core, move |core| {
        core.chat_accept_invite(&link)
    })
    .await
}

#[tauri::command]
async fn chat_cancel_pending(core: Core<'_>, contact: i64) -> Result<usize, UserError> {
    on_chat("chat_cancel_pending", core, move |core| {
        core.chat_cancel_pending(contact)
    })
    .await
}

// Groups (ADR 0044, 0045).

#[tauri::command]
async fn chat_groups(core: Core<'_>) -> Result<Vec<ChatGroup>, UserError> {
    on_chat("chat_groups", core, move |core| core.chat_groups()).await
}

#[tauri::command]
async fn chat_group_messages(
    core: Core<'_>,
    group: i64,
    limit: u32,
) -> Result<Vec<ChatGroupMessage>, UserError> {
    on_chat("chat_group_messages", core, move |core| {
        core.chat_group_messages(group, limit)
    })
    .await
}

#[tauri::command]
async fn chat_group_mark_read(core: Core<'_>, group: i64) -> Result<(), UserError> {
    on_chat("chat_group_mark_read", core, move |core| {
        core.chat_group_mark_read(group)
    })
    .await
}

#[tauri::command]
async fn chat_create_group(
    core: Core<'_>,
    name: String,
    contacts: Vec<i64>,
) -> Result<i64, UserError> {
    on_chat("chat_create_group", core, move |core| {
        core.chat_create_group(&name, contacts)
    })
    .await
}

#[tauri::command]
async fn chat_group_add(core: Core<'_>, group: i64, contacts: Vec<i64>) -> Result<(), UserError> {
    on_chat("chat_group_add", core, move |core| {
        core.chat_group_add(group, contacts)
    })
    .await
}

#[tauri::command]
async fn chat_group_remove(core: Core<'_>, group: i64, member: String) -> Result<(), UserError> {
    on_chat("chat_group_remove", core, move |core| {
        core.chat_group_remove(group, &member)
    })
    .await
}

#[tauri::command]
async fn chat_group_confirm(core: Core<'_>, group: i64) -> Result<(), UserError> {
    on_chat("chat_group_confirm", core, move |core| {
        core.chat_group_confirm(group)
    })
    .await
}

#[tauri::command]
async fn chat_group_join(core: Core<'_>, group: i64) -> Result<(), UserError> {
    on_chat("chat_group_join", core, move |core| {
        core.chat_group_join(group)
    })
    .await
}

#[tauri::command]
async fn chat_group_leave(core: Core<'_>, group: i64) -> Result<(), UserError> {
    on_chat("chat_group_leave", core, move |core| {
        core.chat_group_leave(group)
    })
    .await
}

#[tauri::command]
async fn chat_group_send_text(core: Core<'_>, group: i64, text: String) -> Result<(), UserError> {
    on_chat("chat_group_send_text", core, move |core| {
        core.chat_group_send_text(group, &text)
    })
    .await
}

// ---- Official channels (WIRING.md, "Chat: official channels") ----
// Network work (reading and posting to relays): run off the async workers,
// as chat calls are.

#[tauri::command]
async fn channels(core: Core<'_>) -> Result<Vec<Channel>, UserError> {
    on_chat("channels", core, |core| Ok(core.channels())).await
}

#[tauri::command]
async fn channel_messages(core: Core<'_>, id: String) -> Result<Vec<ChannelMessage>, UserError> {
    on_chat("channel_messages", core, move |core| {
        core.channel_messages(&id)
    })
    .await
}

/// Open rooms only; Rust refuses the team channel.
#[tauri::command]
async fn channel_post(core: Core<'_>, id: String, text: String) -> Result<(), UserError> {
    on_chat("channel_post", core, move |core| {
        core.channel_post(&id, &text)
    })
    .await
}

#[tauri::command]
async fn channel_vote(core: Core<'_>, id: String, post: String) -> Result<(), UserError> {
    on_chat("channel_vote", core, move |core| {
        core.channel_vote(&id, &post)
    })
    .await
}

/// Looks for the chat backup on the relays named (network work).
#[tauri::command]
async fn chat_restore(core: Core<'_>, relays: Vec<String>) -> Result<ChatRestored, UserError> {
    on_chat("chat_restore", core, move |core| core.chat_restore(relays)).await
}

#[tauri::command]
async fn chat_keep_this_chat(core: Core<'_>) -> Result<(), UserError> {
    on_chat("chat_keep_this_chat", core, |core| {
        core.chat_keep_this_chat()
    })
    .await
}

/// Checks the relays named for older backups first (network work).
#[tauri::command]
async fn chat_start_fresh(core: Core<'_>, relays: Vec<String>) -> Result<(), UserError> {
    on_chat("chat_start_fresh", core, move |core| {
        core.chat_start_fresh(relays)
    })
    .await
}

#[tauri::command(async)]
fn backup_words(core: Core<'_>) -> Result<SecretWords, UserError> {
    off_workers("backup_words", || core.backup_words())
}

#[tauri::command(async)]
fn backup_quiz(core: Core<'_>) -> Result<Vec<usize>, UserError> {
    off_workers("backup_quiz", || core.backup_quiz())
}

#[tauri::command(async)]
fn confirm_backup(core: Core<'_>, answers: Vec<Secret>) -> Result<bool, UserError> {
    off_workers("confirm_backup", || core.confirm_backup(answers))
}

#[tauri::command(async)]
fn overview(core: Core<'_>) -> Result<Overview, UserError> {
    off_workers("overview", || core.overview())
}

#[tauri::command]
fn try_again(core: Core<'_>) -> bool {
    core.try_again()
}

#[tauri::command(async)]
fn address_book(core: Core<'_>) -> Result<Vec<ContactItem>, UserError> {
    off_workers("address_book", || core.address_book())
}

#[tauri::command(async)]
fn save_contact(core: Core<'_>, address: String, name: String) -> Result<ContactItem, UserError> {
    off_workers("save_contact", || core.save_contact(&address, &name))
}

#[tauri::command(async)]
fn remove_contact(core: Core<'_>, address: String) -> Result<(), UserError> {
    off_workers("remove_contact", || core.remove_contact(&address))
}

#[tauri::command(async)]
fn own_addresses(core: Core<'_>) -> Result<Vec<OwnAddressItem>, UserError> {
    off_workers("own_addresses", || core.own_addresses())
}

#[tauri::command(async)]
fn new_address(core: Core<'_>, label: String) -> Result<ReceiveInfo, UserError> {
    off_workers("new_address", || core.new_address(&label))
}

#[tauri::command(async)]
fn own_address_info(core: Core<'_>, address: String) -> Result<ReceiveInfo, UserError> {
    off_workers("own_address_info", || core.own_address_info(&address))
}

#[tauri::command(async)]
fn set_address_label(core: Core<'_>, address: String, label: String) -> Result<(), UserError> {
    off_workers("set_address_label", || {
        core.set_address_label(&address, &label)
    })
}

#[tauri::command(async)]
fn set_stake_name(core: Core<'_>, id: String, name: String) -> Result<(), UserError> {
    off_workers("set_stake_name", || core.set_stake_name(&id, &name))
}

#[tauri::command(async)]
fn receive(core: Core<'_>) -> Result<ReceiveInfo, UserError> {
    off_workers("receive", || core.receive())
}

#[tauri::command(async)]
fn check_address(core: Core<'_>, address: String) -> AddressCheck {
    off_workers("check_address", || core.check_address(&address))
}

#[tauri::command(async)]
fn prepare_send(
    core: Core<'_>,
    address: String,
    amount: String,
    fee_per_byte: Option<u64>,
    coins: Option<Vec<String>>,
) -> Result<SendPreview, UserError> {
    off_workers("prepare_send", || {
        core.prepare_send_with(&address, &amount, fee_per_byte, &coins.unwrap_or_default())
    })
}

#[tauri::command(async)]
fn coins(core: Core<'_>) -> Result<Vec<CoinItem>, UserError> {
    off_workers("coins", || core.coins())
}

// The Node tab's commands (ADR 0032) run off the window's thread: the tab
// polls every 2 seconds, and a console read can wait on the chain lock
// while a block is being connected.
#[tauri::command(async)]
fn node_info(core: Core<'_>) -> Result<NodeInfo, UserError> {
    off_workers("node_info", || core.node_info())
}

// The Explorer (read-only, app-core's `explorer.rs`): async, since reading
// blocks can wait on the chain lock while one is being connected.
#[tauri::command(async)]
fn explorer_summary(
    core: Core<'_>,
) -> Result<keystead_wallet_app_core::explorer::Summary, UserError> {
    off_workers("explorer_summary", || core.explorer_summary())
}

// Whether other nodes can reach this computer (owner, 2026-12-09): what a
// seed found by connecting back, and whether the Windows Firewall rule the
// button below adds is there.
#[tauri::command(async)]
fn reachability(core: Core<'_>) -> keystead_wallet_app_core::Reachability {
    off_workers("reachability", || {
        let mut reach = core.reachability();
        reach.firewall_rule = firewall::rule_present();
        reach
    })
}

/// "Allow Keystead through Windows Firewall": opt-in, one UAC prompt, only
/// when clicked. True once the rule is there.
#[tauri::command(async)]
fn allow_through_firewall(core: Core<'_>) -> Result<bool, UserError> {
    off_workers("allow_through_firewall", || {
        let added = firewall::add_rule(core.reachability().port)?;
        // Whether the seeds can now connect is asked afresh: the rule
        // does nothing on a network Windows calls Public, or under a Block
        // rule from an earlier prompt, and only the seeds can tell.
        core.recheck_reach();
        Ok(added)
    })
}

/// The Windows Firewall rule (owner, 2026-12-09): inbound TCP to this
/// program on the network's P2P port, on Private networks only, never
/// Public. Added only by the user's click, with Windows' own permission
/// prompt; the uninstaller removes it (windows/hooks.nsh, same name).
mod firewall {
    use keystead_wallet_app_core::UserError;

    pub const RULE: &str = "Keystead wallet (P2P)";

    #[cfg(windows)]
    fn quiet(cmd: &mut std::process::Command) -> &mut std::process::Command {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        cmd.creation_flags(0x0800_0000)
    }

    /// Whether a rule of ours exists for this very program (review L1: a
    /// rule left by an older install elsewhere doesn't count).
    #[cfg(windows)]
    pub fn rule_present() -> Option<bool> {
        let exe = std::env::current_exe().ok()?;
        let exe = exe.to_str()?.to_lowercase();
        let out = quiet(std::process::Command::new("netsh").args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={RULE}"),
            "verbose",
        ]))
        .output()
        .ok()?;
        if !out.status.success() {
            return Some(false);
        }
        Some(
            String::from_utf8_lossy(&out.stdout)
                .to_lowercase()
                .contains(&exe),
        )
    }

    #[cfg(not(windows))]
    pub fn rule_present() -> Option<bool> {
        None
    }

    #[cfg(windows)]
    pub fn add_rule(port: u16) -> Result<bool, UserError> {
        if rule_present() == Some(true) {
            return Ok(true);
        }
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_string))
            .ok_or_else(|| "Couldn't tell where Keystead is installed.".to_string())?;
        // Quoted below: a path with quotes in it is refused rather than
        // passed on.
        // PowerShell also takes the typographic quotes (U+2018 to U+201E)
        // as quotes (review L1); a backtick, `$` or control character is
        // refused too.
        let unsafe_char = |c: char| {
            matches!(c, '"' | '\'' | '`' | '$' | '\u{2018}'..='\u{201E}') || c.is_control()
        };
        if exe.chars().any(unsafe_char) {
            return Err("Keystead's folder has a quote in its name; add the rule by hand.".into());
        }
        let args = format!(
            "advfirewall firewall add rule name=\"{RULE}\" dir=in action=allow protocol=TCP              localport={port} profile=private program=\"{exe}\" enable=yes"
        );
        // One elevated `netsh`, through Windows' own permission prompt.
        let script = format!(
            "Start-Process -FilePath netsh -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '{args}'"
        );
        let _ = quiet(std::process::Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]))
        .status();
        match rule_present() {
            Some(true) => Ok(true),
            _ => Err(
                "Windows didn't add the rule (permission wasn't given). Nothing was changed."
                    .into(),
            ),
        }
    }

    #[cfg(not(windows))]
    pub fn add_rule(_port: u16) -> Result<bool, UserError> {
        Err("This button is for Windows. Open the port in this computer's firewall instead.".into())
    }
}

// The Explorer's Network panel: the public API's node counts, asked over
// HTTPS in Rust (`network_page.rs`); can wait up to 10 s, so off the workers.
#[tauri::command(async)]
fn network_stats(core: Core<'_>) -> Option<keystead_wallet_app_core::network_page::NetworkStats> {
    off_workers("network_stats", || core.network_stats())
}

#[tauri::command(async)]
fn explorer_blocks(
    core: Core<'_>,
    before: Option<u64>,
    limit: u32,
) -> Result<keystead_wallet_app_core::explorer::Blocks, UserError> {
    off_workers("explorer_blocks", || core.explorer_blocks(before, limit))
}

#[tauri::command(async)]
fn explorer_lookup(
    core: Core<'_>,
    query: String,
) -> Result<keystead_wallet_app_core::explorer::Lookup, UserError> {
    off_workers("explorer_lookup", || core.explorer_lookup(&query))
}

/// Light mode: trusts a node's new key (ADR 0043), once the user approves
/// it in a native dialog (review M4).
#[tauri::command]
async fn trust_node_key(
    app: tauri::AppHandle,
    core: Core<'_>,
    node: String,
    key: String,
) -> Result<(), UserError> {
    let core = Arc::clone(&core);
    spawn_counted("trust_node_key", move || {
        core.trust_node_key(&NativeApprover(app), &node, &key)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Light mode: follows a deep reorganisation (header-v4 §4.5), once the
/// user approves it in a native dialog (review M4).
#[tauri::command]
async fn approve_light_fork(
    app: tauri::AppHandle,
    core: Core<'_>,
    fork: String,
    tip: String,
) -> Result<(), UserError> {
    let core = Arc::clone(&core);
    spawn_counted("approve_light_fork", move || {
        core.approve_light_fork(&NativeApprover(app), &fork, &tip)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn logs(core: Core<'_>) -> Result<Vec<LogLine>, UserError> {
    off_workers("logs", || core.logs())
}

#[tauri::command(async)]
fn rpc_console(core: Core<'_>, line: String) -> Result<String, UserError> {
    off_workers("rpc_console", || core.rpc_console(&line))
}

/// One of the wallet's transactions, decoded (ADR 0033). Reads a block, so
/// off the window's thread.
#[tauri::command(async)]
fn raw_transaction(core: Core<'_>, txid: String) -> Result<Option<RawTx>, UserError> {
    off_workers("raw_transaction", || core.raw_transaction(&txid))
}

/// Asks where to save (from Rust), then writes the transaction's hex there.
/// `Ok(false)` when the user closed the dialog.
#[tauri::command]
async fn save_raw_transaction(
    app: tauri::AppHandle,
    core: Core<'_>,
    txid: String,
) -> Result<bool, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("save_raw_transaction", move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_title("Save the transaction")
            .set_file_name(format!("{txid}.hex"))
            .add_filter("Transaction (hex)", &["hex", "txt"])
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
        else {
            return Ok(false);
        };
        core.save_raw_transaction(&txid, &path).map(|()| true)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn prepare_combine(core: Core<'_>) -> Result<SendPreview, UserError> {
    off_workers("prepare_combine", || core.prepare_combine())
}

// Inheritance plans (ADR 0051). Moves are shown like a payment and
// confirmed with `confirm_move` (or dropped with `cancel_send`).

#[tauri::command(async)]
fn inheritance_info(core: Core<'_>) -> Result<InheritanceInfo, UserError> {
    off_workers("inheritance_info", || core.inheritance_info())
}

#[tauri::command(async)]
fn heir_code(core: Core<'_>) -> Result<String, UserError> {
    off_workers("heir_code", || core.heir_code())
}

#[tauri::command(async)]
fn add_claim(core: Core<'_>, code: String) -> Result<(), UserError> {
    off_workers("add_claim", || core.add_claim(&code))
}

#[tauri::command(async)]
fn prepare_plan(
    core: Core<'_>,
    heir_code: String,
    wait_blocks: u32,
) -> Result<SendPreview, UserError> {
    off_workers("prepare_plan", || {
        core.prepare_plan(&heir_code, wait_blocks)
    })
}

#[tauri::command(async)]
fn prepare_plan_refresh(core: Core<'_>) -> Result<SendPreview, UserError> {
    off_workers("prepare_plan_refresh", || core.prepare_plan_refresh())
}

#[tauri::command(async)]
fn prepare_end_plan(core: Core<'_>) -> Result<SendPreview, UserError> {
    off_workers("prepare_end_plan", || core.prepare_end_plan())
}

#[tauri::command(async)]
fn prepare_move_leftovers(core: Core<'_>) -> Result<SendPreview, UserError> {
    off_workers("prepare_move_leftovers", || core.prepare_move_leftovers())
}

#[tauri::command(async)]
fn prepare_claim(core: Core<'_>, index: usize) -> Result<SendPreview, UserError> {
    off_workers("prepare_claim", || core.prepare_claim(index))
}

// Confirmed with `confirm_move("unstake")` (or dropped with `cancel_staking`).
#[tauri::command(async)]
fn prepare_claim_unstake(core: Core<'_>, index: usize) -> Result<StakingPreview, UserError> {
    off_workers("prepare_claim_unstake", || {
        core.prepare_claim_unstake(index)
    })
}

/// Asks for a folder and writes the heir's letter there (Rust side).
#[tauri::command]
async fn write_inheritance_letter(
    app: tauri::AppHandle,
    core: Core<'_>,
    heir_name: String,
) -> Result<String, UserError> {
    // Refused before the folder is asked for, not after.
    core.check_letter(&heir_name)?;
    let core = Arc::clone(&core);
    spawn_counted("write_inheritance_letter", move || {
        let folder = app
            .dialog()
            .file()
            .set_title("Choose where to save the letter to print")
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
            .ok_or("No folder was chosen, so nothing was saved.")?;
        core.write_inheritance_letter(&heir_name, &folder)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Sends the payment last shown, once the user approves it in a native
/// dialog (pentest F-17): the page asks, but can't approve.
#[tauri::command]
async fn confirm_send(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_send", move || {
        core.confirm_send(&NativeApprover(app))
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Sends the inheritance move last shown, only if it is `kind`, once the
/// user approves it in a native dialog.
#[tauri::command]
async fn confirm_move(
    app: tauri::AppHandle,
    core: Core<'_>,
    kind: String,
) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_move", move || {
        core.confirm_move(&NativeApprover(app), &kind)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn cancel_send(core: Core<'_>) {
    off_workers("cancel_send", || {
        core.cancel_send();
    })
}

#[tauri::command(async)]
fn schedule_send(
    core: Core<'_>,
    address: String,
    amount: String,
) -> Result<ScheduledItem, UserError> {
    off_workers("schedule_send", || core.schedule_send(&address, &amount))
}

#[tauri::command(async)]
fn scheduled(core: Core<'_>) -> Result<Vec<ScheduledItem>, UserError> {
    off_workers("scheduled", || core.scheduled())
}

#[tauri::command(async)]
fn cancel_scheduled(core: Core<'_>, id: u64) -> Result<(), UserError> {
    off_workers("cancel_scheduled", || core.cancel_scheduled(id))
}

#[tauri::command(async)]
fn prepare_scheduled(core: Core<'_>, id: u64) -> Result<SendPreview, UserError> {
    off_workers("prepare_scheduled", || core.prepare_scheduled(id))
}
#[tauri::command(async)]
fn history(core: Core<'_>, limit: u32) -> Result<Vec<HistoryItem>, UserError> {
    off_workers("history", || core.history(limit))
}

#[tauri::command(async)]
fn transaction_details(core: Core<'_>, txid: String) -> Result<Option<TxDetails>, UserError> {
    off_workers("transaction_details", || core.transaction_details(&txid))
}

#[tauri::command(async)]
fn dev_mine(core: Core<'_>, count: u32) -> Result<u64, UserError> {
    off_workers("dev_mine", || core.dev_mine(count))
}

#[tauri::command(async)]
fn staking_info(core: Core<'_>) -> Result<StakingInfo, UserError> {
    off_workers("staking_info", || core.staking_info())
}

/// Turning it on waits for the user's approval in a native dialog (review
/// M4); turning it off doesn't.
#[tauri::command]
async fn set_finality_signing(
    app: tauri::AppHandle,
    core: Core<'_>,
    on: bool,
) -> Result<(), UserError> {
    let core = Arc::clone(&core);
    spawn_counted("set_finality_signing", move || {
        core.set_finality_signing(&NativeApprover(app), on)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Asks where to save, then writes the finality signing history (EIP-3076,
/// ADR 0079). `Ok(false)` when the user closed the dialog.
#[tauri::command]
async fn export_signing_history(app: tauri::AppHandle, core: Core<'_>) -> Result<bool, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("export_signing_history", move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_title("Save the signing history")
            .set_file_name("keystead-signing-history.json")
            .add_filter("Signing history (JSON)", &["json"])
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
        else {
            return Ok(false);
        };
        core.export_signing_history(&path).map(|()| true)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Asks where to save, then writes every coin's payments as CSV (Taxes and
/// reports), built here and never uploaded. `Ok(None)` when the user closed
/// the dialog.
#[tauri::command]
async fn export_history_csv(
    app: tauri::AppHandle,
    core: Core<'_>,
) -> Result<Option<keystead_wallet_app_core::HistoryExport>, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("export_history_csv", move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_title("Save your full history")
            .set_file_name("keystead-history.csv")
            .add_filter("Spreadsheet (CSV)", &["csv"])
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
        else {
            return Ok(None);
        };
        core.export_history_csv(&path).map(Some)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Asks for a signing history file and takes it in (EIP-3076, ADR 0079).
/// `Ok(None)` when the user closed the dialog.
#[tauri::command]
async fn import_signing_history(
    app: tauri::AppHandle,
    core: Core<'_>,
) -> Result<Option<ImportedHistory>, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("import_signing_history", move || {
        let Some(path) = app
            .dialog()
            .file()
            .set_title("Choose a signing history")
            .add_filter("Signing history (JSON)", &["json"])
            .blocking_pick_file()
            .and_then(|f| f.into_path().ok())
        else {
            return Ok(None);
        };
        core.import_signing_history(&path).map(Some)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn prepare_stake(core: Core<'_>, amount: String) -> Result<StakingPreview, UserError> {
    off_workers("prepare_stake", || core.prepare_stake(&amount))
}

#[tauri::command(async)]
fn prepare_unstake(core: Core<'_>, id: String) -> Result<StakingPreview, UserError> {
    off_workers("prepare_unstake", || core.prepare_unstake(&id))
}

/// Sends the stake or unstake last shown, once the user approves it in a
/// native dialog (review M4).
#[tauri::command]
async fn confirm_staking(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_staking", move || {
        core.confirm_staking(&NativeApprover(app))
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn cancel_staking(core: Core<'_>) {
    off_workers("cancel_staking", || {
        core.cancel_staking();
    })
}

/// The registered helper nodes, and who signs each of this wallet's
/// stakes' block votes (ADR 0075; test networks).
#[tauri::command(async)]
fn helper_nodes(core: Core<'_>) -> Result<keystead_wallet_app_core::HelperView, UserError> {
    off_workers("helper_nodes", || core.helper_nodes())
}

/// Builds handing stakes' votes to a helper (`helper`, its key), or with
/// none taking them back. Nothing is sent until `confirm_delegation`.
#[tauri::command(async)]
fn prepare_delegation(
    core: Core<'_>,
    stakes: Vec<String>,
    helper: Option<String>,
) -> Result<keystead_wallet_app_core::DelegationPreview, UserError> {
    off_workers("prepare_delegation", || {
        core.prepare_delegation(&stakes, helper.as_deref())
    })
}

// Running a helper node from the wallet (owner, 2026-12-09; app-core's
// `helper_run.rs`). The node key never reaches the page: only its public
// half, as hex.
#[tauri::command(async)]
fn helper_setup(
    core: Core<'_>,
) -> Result<keystead_wallet_app_core::helper_run::HelperSetup, UserError> {
    off_workers("helper_setup", || core.helper_setup())
}

/// Step 1, the self-stake. On a server, asks first where to save the
/// helper's sealed key file (`Ok(None)` when the dialog is closed); its
/// `password` seals it, and is never kept.
#[tauri::command]
async fn prepare_helper_stake(
    app: tauri::AppHandle,
    core: Core<'_>,
    amount: String,
    runs_on: keystead_wallet_app_core::helper_run::RunsOn,
    password: Option<Secret>,
) -> Result<Option<keystead_wallet_app_core::StakingPreview>, UserError> {
    use keystead_wallet_app_core::helper_run::RunsOn;
    let core = Arc::clone(&core);
    spawn_counted("prepare_helper_stake", move || {
        let path = match runs_on {
            RunsOn::ThisComputer => None,
            RunsOn::Server => {
                let Some(path) = app
                    .dialog()
                    .file()
                    .set_title("Save your helper's key file (encrypted)")
                    .set_file_name("keystead-helper.key")
                    .blocking_save_file()
                    .and_then(|f| f.into_path().ok())
                else {
                    return Ok(None);
                };
                Some(path)
            }
        };
        core.prepare_helper_stake(&amount, runs_on, path.as_deref(), password.as_deref())
            .map(Some)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Step 2 and later changes: register, update or retire.
#[tauri::command(async)]
fn prepare_helper_record(
    core: Core<'_>,
    action: String,
    name: Option<String>,
    commission: Option<String>,
    payout: Option<String>,
    password: Option<Secret>,
) -> Result<keystead_wallet_app_core::helper_run::HelperRecordPreview, UserError> {
    off_workers("prepare_helper_record", || {
        core.prepare_helper_record(
            &action,
            name.as_deref(),
            commission.as_deref(),
            payout.as_deref(),
            password.as_deref(),
        )
    })
}

/// Sends the helper record last prepared, once approved in the native dialog.
#[tauri::command]
async fn confirm_helper_record(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_helper_record", move || {
        core.confirm_helper_record(&NativeApprover(app))
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn helper_server_steps(core: Core<'_>) -> Option<String> {
    off_workers("helper_server_steps", || core.helper_server_steps())
}

#[tauri::command(async)]
fn helper_payout_address(core: Core<'_>) -> Option<String> {
    off_workers("helper_payout_address", || core.helper_payout_address())
}

/// Sends the delegation last prepared, once approved in the native dialog.
#[tauri::command]
async fn confirm_delegation(app: tauri::AppHandle, core: Core<'_>) -> Result<String, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("confirm_delegation", move || {
        core.confirm_delegation(&NativeApprover(app))
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

#[tauri::command(async)]
fn cancel_delegation(core: Core<'_>) {
    off_workers("cancel_delegation", || {
        core.cancel_delegation();
    })
}

#[tauri::command(async)]
fn miner_start(
    core: Core<'_>,
    threads: Option<usize>,
    with_gpu: bool,
    cpu_pool: Option<String>,
    gpu_pool: Option<String>,
) -> Result<MinerInfo, UserError> {
    off_workers("miner_start", || {
        // With a pool address the lanes mine for that pool (test networks
        // only; app-core checks the address), otherwise solo.
        match cpu_pool {
            Some(cpu) => core.miner_start_pool(
                threads,
                with_gpu,
                &cpu,
                gpu_pool.as_deref().unwrap_or_default(),
            ),
            None => core.miner_start(threads, with_gpu),
        }
    })
}

#[tauri::command(async)]
fn miner_stop(core: Core<'_>) {
    off_workers("miner_stop", || {
        core.miner_stop();
    })
}

#[tauri::command(async)]
fn miner_start_gpu(
    core: Core<'_>,
    index: usize,
    intensity: Option<String>,
    pool: Option<String>,
) -> Result<MinerInfo, UserError> {
    off_workers("miner_start_gpu", || match pool {
        Some(pool) => core.miner_start_gpu_pool(index, intensity.as_deref(), &pool),
        None => core.miner_start_gpu(index, intensity.as_deref()),
    })
}

/// The pools Mine lists: the official pool from its own stats on test
/// networks, none on mainnet. Asks the pool over the network: async.
#[tauri::command(async)]
fn mining_pools(core: Core<'_>) -> Vec<keystead_wallet_app_core::pool_mining::MiningPoolInfo> {
    off_workers("mining_pools", || core.mining_pools())
}

/// The address mining machines put in their pool settings (an address,
/// never a key). Off the main thread: it waits for the wallet's lock,
/// which a long background pass can hold, and the window must not freeze.
#[tauri::command(async)]
fn mining_address(core: Core<'_>) -> Result<String, UserError> {
    off_workers("mining_address", || core.mining_address())
}

/// Whether the mining address is linked to the official pool.
#[tauri::command(async)]
fn pool_link(
    core: Core<'_>,
) -> Result<keystead_wallet_app_core::pool_mining::PoolLinkInfo, UserError> {
    off_workers("pool_link", || core.pool_link())
}

/// Links the mining address's Bitcoin and Litecoin payout addresses to the
/// official pool: signed only once the user approves the text in a native
/// dialog. Off the async runtime: the dialog waits for the user.
#[tauri::command]
async fn link_pool_addresses(
    app: tauri::AppHandle,
    core: Core<'_>,
) -> Result<keystead_wallet_app_core::pool_mining::PoolLinkInfo, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("link_pool_addresses", move || {
        core.link_pool_addresses(&NativeApprover(app))
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// What the official pool holds for this wallet, as the pool says.
#[tauri::command(async)]
fn pool_holdings(core: Core<'_>) -> Option<keystead_wallet_app_core::pool_mining::PoolHoldings> {
    off_workers("pool_holdings", || core.pool_holdings())
}

#[tauri::command(async)]
fn miner_stop_cpu(core: Core<'_>) {
    off_workers("miner_stop_cpu", || {
        core.miner_stop_cpu();
    })
}

#[tauri::command(async)]
fn miner_stop_gpu(core: Core<'_>) {
    off_workers("miner_stop_gpu", || {
        core.miner_stop_gpu();
    })
}

#[tauri::command(async)]
fn miner_status(core: Core<'_>) -> MinerInfo {
    off_workers("miner_status", || core.miner_status())
}

#[tauri::command(async)]
fn connection_settings(core: Core<'_>) -> ConnectionSettings {
    off_workers("connection_settings", || core.connection_settings())
}

/// Saves connection settings once the user approves them in a native
/// dialog (review M4); the defaults, or no change, need no approval.
#[tauri::command]
async fn set_connection_settings(
    app: tauri::AppHandle,
    core: Core<'_>,
    settings: ConnectionSettings,
) -> Result<ConnectionSettings, UserError> {
    let core = Arc::clone(&core);
    spawn_counted("set_connection_settings", move || {
        core.set_connection_settings(&NativeApprover(app), settings)
    })
    .await
    .map_err(|_| "Something went wrong. Please try again.".to_string())?
}

/// Restarts the app, so saved connection settings take effect. The open
/// wallet is locked first, as on quit.
#[tauri::command(async)]
fn restart_app(app: tauri::AppHandle, core: Core<'_>) {
    off_workers("restart_app", || {
        core.lock_wallet();
        app.restart();
    })
}

/// Which network to run, chosen once per start:
/// [`keystead_wallet_app_core::network_choice::network_choice`] over
/// the command line and `KEYSTEAD_NETWORK`.
fn chosen_network() -> Network {
    static CHOSEN: std::sync::OnceLock<Network> = std::sync::OnceLock::new();
    *CHOSEN.get_or_init(|| {
        let args: Vec<String> = std::env::args().skip(1).collect();
        keystead_wallet_app_core::network_choice::network_choice(
            &args,
            std::env::var("KEYSTEAD_NETWORK").ok().as_deref(),
            cfg!(debug_assertions),
        )
    })
}

/// The network's built-in seed nodes (ADR 0083), offered as light mode's
/// first nodes.
#[tauri::command]
fn seed_nodes() -> Vec<String> {
    keystead_node::seed_nodes::seed_nodes(chosen_network())
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn start(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let network = chosen_network();
    // `KEYSTEAD_DATA_DIR` moves everything (chain and wallet) elsewhere. It
    // also lets a second copy of the app run beside the first for testing.
    let base_dir = match std::env::var_os("KEYSTEAD_DATA_DIR") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => app.path().app_data_dir()?,
    };
    let data_dir = base_dir.join(network.name());
    std::fs::create_dir_all(&data_dir)?;
    let _ = CRASH_LOG.set(data_dir.join("crash.log"));
    note_started(&data_dir.join("crash.log"));
    // Beside it, what a hang report needs (fixed text only).
    diag::start(&data_dir);
    let settings = ConnectionSettings::load(&data_dir);

    let core = Arc::new(match settings.mode {
        Mode::Full => {
            let node = start_node(
                &data_dir,
                network,
                settings.accept_connections,
                !settings.upnp_off,
            )?;
            // The network page's count (docs/design/network-stats.md).
            node.set_stats_enabled(settings.count_in_stats);
            // Peers found from the address book and, when there is no one
            // else, the network's seed nodes (ADRs 0083, 0084).
            node.start_discovery(Some(data_dir.join("peers.dat")), true);
            let dial = Arc::clone(&node);
            resolve_in_background(settings, move |nodes| {
                for (_, addr) in nodes {
                    if let Err(e) = dial.connect(addr) {
                        eprintln!("could not connect to {addr}: {e}");
                    }
                }
            });
            AppCore::new(node, data_dir.join("wallet"), KdfParams::default())
        }
        // No chain database is opened in light mode: the built-in node's
        // copy stays as it was, ready for switching back.
        Mode::Light => {
            let headers = open_headers(&data_dir.join("light"), network)?;
            let source = Arc::new(LightSource::new(headers, Vec::new()));
            // Pins of nodes no longer in Settings go (ADR 0043); a name that
            // fails to resolve keeps its pin. Best effort: a pin left behind
            // is only checked again if the node comes back.
            let _ = source.keep_pins_for(&settings.nodes);
            let nodes = Arc::clone(&source);
            // Until a node resolves, light mode shows as offline.
            resolve_in_background(settings, move |found| nodes.set_nodes(found));
            AppCore::light(
                source,
                network.params(),
                data_dir.join("wallet"),
                KdfParams::default(),
            )
        }
    });
    app.manage(Arc::clone(&core));

    // Keep the open wallet in step with the chain, and raise notifications
    // for what changed. Errors here are routine (most often: the wallet is
    // locked) and the next pass retries. Notifications come only from here:
    // the web page has no permission to send any.
    //
    // Swaps (ADR 0090 #8): after each sync, the Bitcoin light client gets a
    // short turn and every open swap is checked, before anything else is
    // told. A wall-clock jump (sleep) marks the next pass as a wake, and
    // chat waits until swaps were checked.
    let handle = app.handle().clone();
    let watch = diag::watch_loop("sync loop");
    thread::spawn(move || {
        let mut last_wall = SystemTime::now();
        let mut last_mono = Instant::now();
        let mut reminder = Reminder::default();
        loop {
            watch.stage("wake_check");
            let (wall, mono) = (SystemTime::now(), Instant::now());
            let wall_gap = wall.duration_since(last_wall).unwrap_or_default();
            let mono_gap = mono.duration_since(last_mono);
            // Asleep: the wall clock ran on while this thread didn't. (On
            // some systems the monotonic clock runs during sleep too: a
            // pass over 5 minutes counts as a wake either way.)
            if wall_gap > mono_gap + Duration::from_secs(60) || wall_gap > Duration::from_secs(300)
            {
                core.note_wake();
            }
            (last_wall, last_mono) = (wall, mono);
            watch.stage("sync");
            let _ = core.sync_step();
            watch.stage("btc_sync");
            core.btc_sync();
            watch.stage("ltc_sync");
            core.ltc_sync();
            watch.stage("swap_tick");
            for notice in core.swap_tick() {
                notify(&handle, &notice);
            }
            // The swap board after the watcher: posts this wallet's offer
            // once its fee is in a block, says it is still there, and ends
            // accepts the maker didn't take.
            watch.stage("offer_tick");
            core.offer_tick();
            // A record naming this wallet's stakes that it didn't send.
            // This wallet's helper on this computer: on while registered
            // and the wallet is unlocked, off otherwise.
            watch.stage("helper_tick");
            core.helper_tick();
            watch.stage("delegation_tick");
            for notice in core.delegation_tick() {
                notify(&handle, &notice);
            }
            watch.stage("check_events");
            for notice in core.check_events().unwrap_or_default() {
                notify(&handle, &notice);
            }
            watch.stage("swap_reminder");
            reminder.check(&core, &handle);
            watch.idle();
            thread::sleep(Duration::from_secs(2));
        }
    });

    // The dollar price for Bitcoin's spending limit, when Bitcoin and the
    // price setting are on (it asks exchanges; at most every 5 minutes).
    let price_core = Arc::clone(app.state::<Arc<AppCore>>().inner());
    let watch = diag::watch_loop("price thread");
    thread::spawn(move || loop {
        watch.stage("price_tick");
        price_core.price_tick();
        // SOL's balance from its servers, on this thread for the same
        // reason: it waits on the internet.
        watch.stage("sol_tick");
        price_core.sol_tick();
        // ETH and USDC likewise.
        watch.stage("eth_tick");
        price_core.eth_tick();
        watch.idle();
        thread::sleep(Duration::from_secs(5));
    });

    // XMR on a thread of its own: a scan downloads whole Monero blocks for
    // up to 20 seconds a tick, and must hold up neither the prices nor the
    // wallet's own sync.
    let xmr_core = Arc::clone(app.state::<Arc<AppCore>>().inner());
    let watch = diag::watch_loop("xmr thread");
    thread::spawn(move || loop {
        watch.stage("xmr_tick");
        xmr_core.xmr_tick();
        watch.idle();
        thread::sleep(Duration::from_secs(5));
    });
    match tray_missing() {
        None => {
            build_tray(app)?;
            TRAY_SHOWN.store(true, Ordering::SeqCst);
            watch_tray_mining(app.handle().clone());
        }
        Some(why) => eprintln!("no tray icon: {why}; closing the window quits"),
    }

    // Updates and announcements: on start, then every 12 hours while
    // "Check for updates automatically" is on. Downloads, never installs.
    updates::start_schedule(app.handle().clone());

    // Chat on a thread of its own: a round does network work (relays), and
    // must not hold up the wallet's sync. Each second it checks whether a
    // round is due (every 30 seconds, or sooner when a message waits).
    let chat_core = Arc::clone(app.state::<Arc<AppCore>>().inner());
    let chat_handle = app.handle().clone();
    let watch = diag::watch_loop("chat thread");
    thread::spawn(move || loop {
        // Swaps first after unlocking or waking (ADR 0090 #8).
        watch.stage("swaps_checked");
        if chat_core.swaps_checked() {
            watch.stage("chat_tick");
            for notice in chat_core.chat_tick(false) {
                notify(&chat_handle, &notice);
            }
        }
        watch.idle();
        thread::sleep(Duration::from_secs(1));
    });
    Ok(())
}

/// Reminds the user, while the wallet is locked, that a swap needs it
/// unlocked (the password is never stored, so nothing can be signed until
/// then): at once, then when the earliest deadline is an hour off, then
/// when it is due.
#[derive(Default)]
struct Reminder {
    /// 0 nothing said, 1 told, 2 told an hour before, 3 told it's due.
    stage: u8,
}

impl Reminder {
    fn check(&mut self, core: &AppCore, handle: &tauri::AppHandle) {
        if core.status().is_ok_and(|s| s.unlocked) {
            self.stage = 0;
            return;
        }
        let Some(due) = core.swaps_due() else {
            self.stage = 0;
            return;
        };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let next = due.act_by.iter().copied().min();
        let stage = match next {
            Some(at) if at <= now => 3,
            Some(at) if at <= now + 3_600 => 2,
            _ => 1,
        };
        if stage <= self.stage {
            return;
        }
        self.stage = stage;
        let when = core
            .swap_hold()
            .map(|h| h.until)
            .unwrap_or_else(|| "soon".into());
        let body = match stage {
            3 => "Unlock Keystead now to finish your swap: it is due.".to_string(),
            _ => format!("Unlock Keystead to finish your swap: it needs acting on by {when}."),
        };
        notify_text(handle, "A swap needs Keystead unlocked", &body);
        show_main(handle);
    }
}

/// Looks up the saved nodes off the window's thread, handing the addresses
/// found to `apply`. Names that fail are tried again every minute (each
/// time, `apply` gets every address found so far).
fn resolve_in_background(
    settings: ConnectionSettings,
    apply: impl Fn(Vec<(String, SocketAddr)>) + Send + 'static,
) {
    if settings.nodes.is_empty() {
        return;
    }
    thread::spawn(move || {
        let mut applied: Vec<(String, SocketAddr)> = Vec::new();
        loop {
            let (found, failed) = settings.resolve();
            if found != applied {
                apply(found.clone());
                applied = found;
            }
            if failed.is_empty() {
                return;
            }
            eprintln!(
                "could not look up {} node(s); trying again in a minute",
                failed.len()
            );
            thread::sleep(Duration::from_secs(60));
        }
    });
}

/// Opens light mode's header store. One that cannot be opened (damaged,
/// or from an older layout) is set aside, renamed rather than deleted, and
/// a new one started: it holds only what the nodes can send again.
fn open_headers(
    light_dir: &std::path::Path,
    network: Network,
) -> Result<HeaderChain, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(light_dir)?;
    let path = light_dir.join("headers.db");
    match HeaderChain::open(&path, network.params()) {
        Ok(headers) => Ok(headers),
        Err(e) => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let aside = light_dir.join(format!("headers.db.unreadable-{stamp}"));
            eprintln!(
                "light mode's header store could not be opened ({e}); moved it to {}",
                aside.display()
            );
            std::fs::rename(&path, &aside)?;
            // SQLite's side files belong to the old store.
            for side in ["headers.db-wal", "headers.db-shm"] {
                let _ = std::fs::rename(
                    light_dir.join(side),
                    light_dir.join(format!("{side}.unreadable-{stamp}")),
                );
            }
            Ok(HeaderChain::open(&path, network.params())?)
        }
    }
}

/// Opens the chain and starts the built-in node, dialling any peers in
/// `KEYSTEAD_CONNECT` (the saved list is dialled by the caller). It accepts
/// connections from other computers, and says where it can be reached,
/// only when `accept` (ADR 0084); otherwise from this computer only.
fn start_node(
    data_dir: &std::path::Path,
    network: Network,
    accept: bool,
    upnp: bool,
) -> Result<Arc<Node>, Box<dyn std::error::Error>> {
    let (chain, set_aside) = open_chain(data_dir, network)?;
    if let Some(stale) = set_aside {
        eprintln!(
            "the saved chain is from an older version; it is kept at {}, and the chain was rebuilt or started again",
            stale.display()
        );
    }
    // The built-in node keeps one identity on encrypted connections (ADR
    // 0040), like any other node.
    let key = keystead_node::key::load_or_create(data_dir)?;
    let node = Node::with_key(chain, key)?;
    // Regtest stays on this machine, and so does a node not set to accept
    // connections (a second copy of the app can still reach it). A busy
    // port (a second copy, or a standalone node) is not fatal: the wallet
    // still works.
    let public = accept && network != Network::Regtest;
    let ip = if public {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    let listen = SocketAddr::new(IpAddr::V4(ip), network.params().default_p2p_port);
    match node.listen(listen) {
        Ok(bound) if public => {
            // Over IPv6 too, on the same port (ADR 0121): a computer behind
            // carrier-grade NAT can often be reached only that way. Without
            // IPv6 here, IPv4 carries on alone.
            let v6 = SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), bound.port());
            if let Err(e) = node.listen_v6(v6) {
                eprintln!("not accepting peers over IPv6: {e}");
            }
            node.set_advertise(Some(bound.port()));
            // Behind a home router: ask it for a port, on a thread of its
            // own, so startup never waits (ADR 0113).
            use keystead_node::portmap;
            if let Some(internal) =
                portmap::mapping_target(bound, network, true, upnp, portmap::lan_ip())
            {
                let _ = PORT_MAP.set(portmap::start(Arc::clone(&node), internal));
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!("not accepting peers on {listen}: {e}"),
    }
    node.start_keepalive();
    node.start_launch_beacon();
    // `KEYSTEAD_CONNECT` (development): comma-separated peers to dial at
    // startup, as well as the saved list and those discovery finds.
    for peer in std::env::var("KEYSTEAD_CONNECT")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match peer.parse::<SocketAddr>() {
            Ok(addr) => {
                if let Err(e) = node.connect(addr) {
                    eprintln!("could not connect to {addr}: {e}");
                }
            }
            Err(_) => {
                eprintln!("KEYSTEAD_CONNECT: `{peer}` is not an address like 127.0.0.1:39333")
            }
        }
    }
    Ok(node)
}

pub fn run() {
    log_panics();
    let mut context = tauri::generate_context!();
    // The updater only when this build has its release key (DECISION #60).
    let builder = updates::register(tauri::Builder::default(), &mut context);
    let result = builder
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(updates::Downloaded::default())
        .setup(|app| start(app))
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                on_close(window, api);
            }
        })
        .invoke_handler(tauri::generate_handler![
            status,
            try_again,
            address_book,
            save_contact,
            remove_contact,
            own_addresses,
            new_address,
            own_address_info,
            set_address_label,
            set_stake_name,
            chat_status,
            chat_set_name,
            chat_set_relays,
            chat_contacts,
            chat_messages,
            chat_send_text,
            chat_new_invite,
            chat_accept_invite,
            chat_cancel_pending,
            chat_groups,
            chat_group_messages,
            chat_group_mark_read,
            chat_create_group,
            chat_group_add,
            chat_group_remove,
            chat_group_confirm,
            chat_group_join,
            chat_group_leave,
            chat_group_send_text,
            channels,
            channel_messages,
            channel_post,
            channel_vote,
            chat_restore,
            chat_start_fresh,
            chat_keep_this_chat,
            chat_mark_read,
            chat_request_payment,
            chat_tell_paid,
            scan_chat_invite,
            create_wallet,
            restore_wallet,
            check_recovery_words,
            recovery_word_list,
            set_preferences,
            safety_info,
            change_safety,
            cancel_safety_change,
            change_usd_safety,
            cancel_usd_safety_change,
            set_price_feed,
            start_checkup,
            finish_checkup,
            cancel_checkup,
            sign_message,
            verify_message,
            notices,
            miner_config,
            family_info,
            make_family_pieces,
            mark_piece_given,
            delete_family_files,
            practice_family,
            recover_from_family,
            piece_word_list,
            payment_link,
            scan_qr,
            read_payment_link,
            keypay_total,
            keypay_charge,
            keypay_sale,
            keypay_cancel,
            market_info,
            markets,
            market_balances,
            preview_trade,
            confirm_trade,
            preview_order,
            confirm_order,
            cancel_order,
            my_orders,
            market_book,
            market_opening,
            mark_notices_read,
            unlock,
            lock_wallet,
            backup_words,
            backup_quiz,
            confirm_backup,
            overview,
            receive,
            check_address,
            prepare_send,
            coins,
            node_info,
            explorer_summary,
            network_stats,
            reachability,
            allow_through_firewall,
            explorer_blocks,
            explorer_lookup,
            export_history_csv,
            trust_node_key,
            approve_light_fork,
            logs,
            rpc_console,
            raw_transaction,
            save_raw_transaction,
            prepare_combine,
            inheritance_info,
            heir_code,
            add_claim,
            prepare_plan,
            prepare_plan_refresh,
            prepare_end_plan,
            prepare_move_leftovers,
            prepare_claim,
            prepare_claim_unstake,
            write_inheritance_letter,
            confirm_send,
            confirm_move,
            cancel_send,
            schedule_send,
            scheduled,
            cancel_scheduled,
            prepare_scheduled,
            history,
            transaction_details,
            dev_mine,
            miner_start,
            miner_stop,
            miner_start_gpu,
            mining_pools,
            mining_address,
            pool_link,
            link_pool_addresses,
            pool_holdings,
            miner_stop_gpu,
            miner_stop_cpu,
            change_password,
            miner_status,
            connection_settings,
            set_connection_settings,
            seed_nodes,
            restart_app,
            staking_info,
            set_finality_signing,
            export_signing_history,
            import_signing_history,
            prepare_stake,
            prepare_unstake,
            confirm_staking,
            cancel_staking,
            helper_nodes,
            prepare_delegation,
            confirm_delegation,
            helper_setup,
            prepare_helper_stake,
            prepare_helper_record,
            confirm_helper_record,
            helper_server_steps,
            helper_payout_address,
            cancel_delegation,
            btc_settings,
            set_btc_settings,
            btc_status,
            btc_receive,
            btc_getting_ready,
            prepare_btc_send,
            confirm_btc_send,
            cancel_btc_send,
            schedule_btc_send,
            btc_scheduled,
            cancel_btc_scheduled,
            prepare_scheduled_btc_send,
            speed_up_btc_send,
            btc_history,
            btc_left_today,
            ltc_settings,
            set_ltc_settings,
            ltc_status,
            ltc_receive,
            prepare_ltc_send,
            confirm_ltc_send,
            speed_up_ltc_send,
            cancel_ltc_send,
            schedule_ltc_send,
            ltc_scheduled,
            prepare_scheduled_ltc_send,
            ltc_history,
            sol_settings,
            set_sol_settings,
            sol_status,
            sol_history,
            eth_history,
            sol_receive,
            prepare_sol_send,
            confirm_sol_send,
            cancel_sol_send,
            schedule_sol_send,
            sol_scheduled,
            prepare_scheduled_sol_send,
            eth_settings,
            set_eth_settings,
            eth_status,
            eth_receive,
            prepare_eth_send,
            confirm_eth_send,
            cancel_eth_send,
            schedule_eth_send,
            eth_scheduled,
            prepare_scheduled_eth_send,
            eth_waiting,
            prepare_eth_replace,
            confirm_eth_replace,
            cancel_eth_replace,
            xmr_settings,
            set_xmr_enabled,
            set_xmr_own_node,
            set_xmr_scan_from,
            set_xmr_scan_from_date,
            xmr_status,
            xmr_history,
            xmr_receive,
            xmr_primary_address,
            xmr_allow_heavy_block,
            xmr_allow_ring_retry,
            prepare_xmr_send,
            xmr_export,
            save_xmr_export,
            set_screen_protected,
            confirm_xmr_send,
            cancel_xmr_send,
            schedule_xmr_send,
            xmr_scheduled,
            prepare_scheduled_xmr_send,
            reserve_swap_keys,
            start_swap,
            swaps,
            swap_detail,
            swap_board,
            post_swap_offer,
            withdraw_swap_offer,
            accept_swap_offer,
            confirm_swap_accept,
            swap_hold,
            swaps_due,
            set_utc_offset,
            updates::app_version,
            updates::update_status,
            updates::update_check,
            updates::set_update_auto_check,
            updates::update_install,
            updates::announcements,
            updates::dismiss_announcement,
            updates::network_version_warning,
        ])
        .build(context);
    let app = match result {
        Ok(app) => app,
        Err(e) => {
            eprintln!("Keystead could not start: {e}");
            std::process::exit(1);
        }
    };
    app.run(|handle, event| match event {
        // Quitting with a swap open asks first (ADR 0090 #6); the dialog
        // quits for real when the user confirms.
        tauri::RunEvent::ExitRequested { api, .. } => {
            let open = handle
                .try_state::<Arc<AppCore>>()
                .is_some_and(|core| core.swap_hold().is_some());
            if open && !QUIT_CONFIRMED.load(Ordering::SeqCst) {
                api.prevent_exit();
                request_quit(handle);
            }
        }
        // Closing the app closes the wallet and chat cleanly: chat's open
        // count rises, so a copy of its file taken while open is refused if
        // it is ever put back (ADR 0039).
        tauri::RunEvent::Exit => {
            if let Some(core) = handle.try_state::<Arc<AppCore>>() {
                core.lock_wallet();
            }
            // The router's port goes with the app (best effort, a few
            // seconds at most).
            if let Some(map) = PORT_MAP.get() {
                map.release();
            }
            crash_note("closed");
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_says_whenever_mining_runs() {
        let cpu = MiningLane {
            name: "CPU mining",
            paused: false,
        };
        let gpu = MiningLane {
            name: "GPU mining",
            paused: false,
        };
        let paused = |l: MiningLane| MiningLane { paused: true, ..l };
        assert_eq!(
            tray_mining_words(&[]),
            ("Keystead".to_string(), "Not mining".to_string())
        );
        let (tooltip, line) = tray_mining_words(&[cpu, gpu]);
        assert_eq!(
            tooltip,
            "Keystead: mining is running (CPU mining · GPU mining)"
        );
        assert_eq!(line, "Mining is running: CPU mining · GPU mining");
        // One lane paused: still running, the paused one said.
        let (_, line) = tray_mining_words(&[paused(cpu), gpu]);
        assert_eq!(line, "Mining is running: CPU mining (paused) · GPU mining");
        // All paused: on, never "running".
        let (tooltip, line) = tray_mining_words(&[paused(gpu)]);
        assert_eq!(
            tooltip,
            "Keystead: mining is on, paused (GPU mining (paused))"
        );
        assert!(!line.contains("running"));
    }

    #[test]
    fn the_mining_badge_marks_only_the_lower_right_corner() {
        let (w, h) = (32u32, 32u32);
        let plain = tauri::image::Image::new_owned(vec![0u8; (w * h * 4) as usize], w, h);
        let badged = mining_badge(&plain);
        assert_eq!((badged.width(), badged.height()), (w, h));
        let px = |x: u32, y: u32| {
            let at = ((y * w + x) * 4) as usize;
            badged.rgba()[at..at + 4].to_vec()
        };
        assert_eq!(px(0, 0), vec![0, 0, 0, 0]);
        assert_eq!(px(w - 8, h - 8), vec![0xF5, 0xA6, 0x23, 0xFF]);
        assert_eq!(px(w - 1, 0), vec![0, 0, 0, 0]);
    }

    // One test owns CRASH_LOG: it is set once per process.
    #[test]
    fn crash_log_tells_an_outside_kill_from_a_clean_close() {
        let dir = std::env::temp_dir().join(format!("keystead-crashlog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crash.log");
        let _ = std::fs::remove_file(&path);
        CRASH_LOG.set(path.clone()).unwrap();
        let lines = || {
            std::fs::read_to_string(&path)
                .unwrap()
                .lines()
                .map(|l| {
                    l.split_once(' ')
                        .unwrap()
                        .1
                        .split_once(' ')
                        .unwrap()
                        .1
                        .to_string()
                })
                .collect::<Vec<_>>()
        };

        // A run that closes normally, then one that is killed, then a restart.
        note_started(&path);
        crash_note("closed");
        note_started(&path);
        note_started(&path);
        assert_eq!(
            lines(),
            [
                "started",
                "closed",
                "started",
                "the last run ended without closing (no panic recorded)",
                "started"
            ]
        );

        // A recorded panic isn't reported again as an outside kill.
        crash_note("main: panicked at src/lib.rs:1:1");
        note_started(&path);
        assert_eq!(lines().last().map(String::as_str), Some("started"));
        assert_eq!(lines().len(), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
