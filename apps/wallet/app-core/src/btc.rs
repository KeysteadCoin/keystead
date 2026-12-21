//! Bitcoin in the wallet app (ADR 0090): the BTC wallet beside the KSTD
//! one, its light client, payments, and the dollar price.
//!
//! - **Off unless chosen, and never on mainnet** (ADR 0090 #2): BTC runs on
//!   regtest and signet only, and there only when turned on in Advanced
//!   settings (or `KEYSTEAD_BTC=1` for development). On mainnet it is
//!   refused whatever the setting says.
//! - **Keys:** the BTC wallet file holds public data only; every signature
//!   is made by `wallet-core`, after its spending-safety sign-off (review
//!   M3). Nothing here sees the seed.
//! - **Sync:** `bdk_kyoto` (compact block filters) on a small runtime owned
//!   here. The background loop gives it a short time budget per pass, so it
//!   never holds up the KSTD sync for long. Signet uses kyoto's peer
//!   discovery; regtest needs `KEYSTEAD_BTC_PEER=host:port` (a local
//!   `bitcoind -regtest -blockfilterindex -peerblockfilters`).
//! - **Price:** the median of several exchanges (`price.rs`), refreshed in
//!   the background while the price feed is on; `wallet-core` values sends
//!   at the highest of the last 7 days and the release's floor. Past an
//!   hour, and for a coin's first 3 days of prices here, it counts at twice
//!   that price and says so (ADR 0090 #12, Block 2 A1). Switching the feed off waits 24 hours and needs the
//!   password. With no price ever seen, BTC sends are refused.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use keystead_btc::bitcoin::{BlockHash, FeeRate, Network as BitcoinNetwork, Transaction, Txid};
use keystead_btc::{
    estimate_fee, next_bump, sync_once_watching, Bip84Account, BtcWallet, Coin, FeeEstimate, Htlc,
    HtlcSecret, HtlcWatchList, KyotoConfig, KyotoSource, MempoolReport, MempoolTarget,
    MempoolWatch, StartFrom, SyncHealth, SyncProgress, TrustedPeer, TxStatus, MIN_FEE_RATE,
};
use keystead_common::Amount;
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::at_rest::{AtRest, AtRestError, Loaded, SealedHistory};
use keystead_wallet_core::safety::{MicroUsd, SafetyError, UsdPrice};
use keystead_wallet_core::wallet::{PreparedBtcSend, BTC};
use keystead_wallet_core::WalletError;
use serde::{Deserialize, Serialize};

use crate::{qr_modules, say, AppCore, Approval, Approver, ReceiveInfo, UserError};

/// The BTC settings, beside the wallet. Not secret.
pub const BTC_SETTINGS_FILE: &str = "btc.json";
/// BDK's own SQLite store, beside the wallet: public descriptors and the
/// wallet's transactions, no private key (`btc-wallet.md`).
pub const BTC_DB_FILE: &str = "btc.db";

/// Where a wallet whose words were made in this app records its Bitcoin
/// birthday (BTC review B-2), sealed with the wallet's at-rest key.
pub const BTC_BIRTHDAY_FILE: &str = "btc-birthday.sealed";

/// How soon after the words were made Bitcoin's first sync may start at
/// the tip. Later, the words may have been typed into another wallet and
/// paid there, so the chain is scanned.
pub const NEW_WORDS_WINDOW: Duration = Duration::from_secs(10 * 60);

/// The birthday is recorded this many blocks below the first sync's tip,
/// so a reorg of the tip can't leave it on a block peers no longer have.
const BIRTHDAY_REORG_MARGIN: u32 = 6;

/// The Bitcoin block a wallet's words were made at: its first sync, headers
/// only, ended just above it, and no address was given out before that.
/// Kept beside the wallet, sealed with its at-rest key (so it is private,
/// and can't be planted or edited to hide coins), so a rebuilt store scans
/// from here rather than from the start of the chain. It is this device's
/// record only: the words carry no birthday, so a restore anywhere else
/// still scans from the start (or from a block the user names).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Birthday {
    /// The account's master fingerprint (public, unlike the xpub): a record
    /// left by other words is ignored.
    account: String,
    height: u32,
    hash: String,
}

fn read_birthday(file: &SealedHistory, account: &Bip84Account) -> Option<(u32, BlockHash)> {
    // Sealed from the start: a plain or damaged file is set aside, unread.
    let Ok(Loaded::Contents(bytes)) = file.load(true) else {
        return None;
    };
    let b: Birthday = serde_json::from_slice(&bytes).ok()?;
    if b.account != account.master_fingerprint().to_string() || b.height == 0 {
        return None;
    }
    Some((b.height, b.hash.parse().ok()?))
}
/// How long one background pass may wait on the light client.
pub const BTC_SYNC_BUDGET: Duration = Duration::from_millis(1_500);
/// A fee estimate is kept this long before it is asked for again.
const FEE_KEPT_SECS: u64 = 10 * 60;

/// How old the last estimate from real blocks may be and still be used,
/// said to be a guess, when a new one can't be made (review of B-3, M2).
const LAST_GOOD_FEE_SECS: u64 = 6 * 60 * 60;

/// How long a failed estimate is not asked again: each try can take a
/// minute, under the wallet's locks (review of B-3, L2).
const FEE_FAILED_SECS: u64 = 60;
/// How long an estimate may take (it fetches up to 6 blocks).
const FEE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a broadcast may wait for a peer to take it.
const BROADCAST_TIMEOUT: Duration = Duration::from_secs(30);

/// The Advanced settings for Bitcoin and the tray (ADR 0090 #2, #6). The
/// price feed is not here: switching it off is a loosening, so it lives in
/// the sealed safety state ([`AppCore::set_price_feed`], ADR 0090 #12).
/// Older files with a `price_feed` field load; the field is ignored.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BtcSettings {
    /// Bitcoin in this wallet (test networks only). Off by default.
    #[serde(default)]
    pub enabled: bool,
    /// Keep running in the tray when the window is closed, even with no
    /// swap open.
    #[serde(default)]
    pub keep_in_tray: bool,
}

impl BtcSettings {
    pub(crate) fn load(wallet_dir: &Path) -> Self {
        std::fs::read(wallet_dir.join(BTC_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, wallet_dir: &Path) -> Result<(), UserError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(say)?;
        std::fs::write(wallet_dir.join(BTC_SETTINGS_FILE), bytes)
            .map_err(|_| "Could not save the Bitcoin settings.".to_string())
    }
}

/// Whether Bitcoin may run (ADR 0090 #2): never on mainnet; on a test
/// network when the setting or `KEYSTEAD_BTC=1` turns it on.
pub fn btc_allowed(
    network: Network,
    settings: &BtcSettings,
    env_on: bool,
) -> Result<(), UserError> {
    if network == Network::Mainnet {
        return Err(
            "Bitcoin isn't available on the main network yet: it waits for a \
             separate review and a test-network run."
                .into(),
        );
    }
    if !(settings.enabled || env_on) {
        return Err("Bitcoin is off. You can turn it on in Settings, under Advanced.".into());
    }
    Ok(())
}

fn env_on() -> bool {
    std::env::var("KEYSTEAD_BTC").is_ok_and(|v| v == "1")
}

/// Satoshis as BTC text, exact ("0.00012345"; 8 decimals like KSTD).
pub fn btc_text(sats: u64) -> String {
    Amount::from_units(sats).to_kstd_string()
}

/// BTC text as satoshis, or the plain error.
pub fn parse_btc(text: &str) -> Result<u64, UserError> {
    parse_coin(text, "BTC")
}

/// An amount of a coin with 8 decimals (BTC, LTC) as base units, or the
/// plain error naming `ticker`.
pub fn parse_coin(text: &str, ticker: &str) -> Result<u64, UserError> {
    Amount::parse_kstd(text.trim())
        .filter(|a| !a.is_zero())
        .map(Amount::units)
        .ok_or_else(|| format!("Enter the amount in {ticker} as a number, for example 0.001"))
}

/// Where the BTC wallet's chain data comes from: the light client, or a
/// fake one in tests.
pub(crate) trait BtcNet: Send {
    /// (Re)builds the client for the wallet and the contracts watched.
    /// Whether it watches them (a wallet that never synced runs alone
    /// first).
    /// (Re)builds the light client, starting from `start` (chosen by the
    /// side: [`BtcSide::start_from`]).
    fn rebuild(
        &mut self,
        wallet: &BtcWallet,
        watch: &HtlcWatchList,
        start: StartFrom,
    ) -> Result<bool, UserError>;
    /// Takes one update if one comes within `budget`: `Ok(None)` if none.
    fn sync(
        &mut self,
        wallet: &mut BtcWallet,
        watch: &mut HtlcWatchList,
        budget: Duration,
    ) -> Result<Option<SyncHealth>, UserError>;
    fn broadcast(&mut self, tx: &Transaction) -> Result<(), UserError>;
    /// Offers `tx` to peers again without waiting for one to take it.
    fn offer(&mut self, _tx: &Transaction) {}
    /// Where to keep the light client's header chain between runs
    /// (Litecoin's, before its mainnet release). Bitcoin's client keeps its own.
    fn use_header_store(
        &mut self,
        _store: std::sync::Arc<dyn keystead_btc::ltc_sync::HeaderStore>,
    ) {
    }
    fn fee_estimate(&mut self) -> Result<FeeEstimate, UserError>;
    /// Where open swaps' own locks are looked for in mempools (ADR 0117, mempool watch).
    /// None by default (a fake network, or regtest with no node named).
    fn mempool(&self) -> &MempoolWatch {
        static NONE: MempoolWatch = MempoolWatch::empty();
        &NONE
    }

    /// How far the light client has got (none from a fake network).
    fn progress(&mut self) -> Option<SyncProgress> {
        None
    }
    /// While a restore checks the history before the release checkpoint
    /// (Litecoin's crossing; LTC review, M-4): the block its verified
    /// headers have reached, and the block it ends at.
    fn restoring(&self) -> Option<Restoring> {
        None
    }
    /// Whether the light client finds this computer's clock wrong: every
    /// peer's new headers are ahead of it (Litecoin's; LTC review, R-2).
    /// Bitcoin's client (Kyoto) reports no such thing.
    fn clock_wrong(&self) -> bool {
        false
    }
}

/// How far a restore that checks the coin's history from an older
/// checkpoint has got (Litecoin's, from its SegWit upgrade; LTC review,
/// M-4): shown as "block `block` of `of`", since it can take an hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Restoring {
    pub block: u32,
    pub of: u32,
}

/// Makes a [`BtcNet`] each time the BTC side opens.
pub(crate) type BtcNetFactory = Box<dyn Fn() -> Result<Box<dyn BtcNet>, UserError> + Send + Sync>;

/// A light client's own tokio runtime, safe to drop anywhere.
///
/// Dropping a plain `Runtime` inside async code (a Tauri async command, so
/// a tokio worker) panics: it waits for its threads, and blocking isn't
/// allowed there. Closing the wallet from such a command (Update and
/// restart, Lock, turning Bitcoin off) did exactly that in 0.1.1 whenever
/// Bitcoin or Litecoin was on. So it always shuts down in the background:
/// every task is dropped at its next yield and the threads end on their
/// own, and the caller never waits. That matters outside async code too:
/// the sync loop drops a Bitcoin client's runtime on every rebuild, and a
/// waiting drop there would sit out any blocking job still on the
/// runtime's pool (a DNS lookup of peers, say) while the whole wallet's
/// sync stood still.
pub(crate) struct OwnRuntime(Option<tokio::runtime::Runtime>);

impl OwnRuntime {
    pub(crate) fn new(thread_name: &str) -> std::io::Result<Self> {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name(thread_name)
            .enable_all()
            .build()
            .map(|rt| OwnRuntime(Some(rt)))
    }

    fn runtime(&self) -> &tokio::runtime::Runtime {
        // Can't fail: Some from `new` until `drop`, which alone takes it.
        self.0.as_ref().expect("runtime present until drop")
    }

    pub(crate) fn enter(&self) -> tokio::runtime::EnterGuard<'_> {
        self.runtime().enter()
    }

    pub(crate) fn handle(&self) -> &tokio::runtime::Handle {
        self.runtime().handle()
    }
}

impl Drop for OwnRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

/// One Bitcoin light client and the runtime it alone runs on.
///
/// bip157's peer tasks outlive a shut-down client: a peer task whose
/// channel has closed loops on it (`None => continue`) for as long as its
/// connection lasts, up to hours. On a runtime shared across rebuilds they
/// piled up, one set per rebuild, on its single worker. Dropping the
/// runtime with the client ends them all. Fields drop in order: the client
/// is told to stop first, then its runtime goes.
struct LiveClient {
    source: KyotoSource,
    runtime: OwnRuntime,
}

/// The real light client, each one on a runtime of its own (see
/// [`LiveClient`]).
pub(crate) struct KyotoNet {
    live: Option<LiveClient>,
    /// Built with the client, for the wallet's network (ADR 0117, mempool watch).
    mempool: MempoolWatch,
}

impl KyotoNet {
    pub(crate) fn new() -> Result<Self, UserError> {
        Ok(KyotoNet {
            live: None,
            mempool: MempoolWatch::empty(),
        })
    }

    fn live(&mut self) -> Result<&mut LiveClient, UserError> {
        self.live
            .as_mut()
            .ok_or_else(|| "The Bitcoin light client isn't running.".to_string())
    }

    /// Replaces the running client (and its runtime) with `source`, started
    /// on a new runtime.
    fn start(&mut self, mut source: KyotoSource) -> Result<(), UserError> {
        // The old client and every task it left go first.
        self.live = None;
        let runtime = OwnRuntime::new("keystead-btc")
            .map_err(|_| "The Bitcoin light client could not start.".to_string())?;
        {
            let _inside = runtime.enter();
            source.start();
        }
        self.live = Some(LiveClient { source, runtime });
        Ok(())
    }
}

#[cfg(test)]
impl KyotoNet {
    /// Runs `task` on the running client's runtime, as bip157 runs its
    /// peer tasks there.
    fn spawn_on_client(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        if let Some(live) = &self.live {
            live.runtime.handle().spawn(task);
        }
    }
}

impl Drop for LiveClient {
    fn drop(&mut self) {
        self.source.shutdown();
    }
}

/// `KEYSTEAD_BTC_PEER` (host:port), a Bitcoin node to use alone.
fn named_peer() -> Option<Result<TrustedPeer, UserError>> {
    let text = std::env::var("KEYSTEAD_BTC_PEER").ok()?;
    Some(
        text.trim()
            .parse::<std::net::SocketAddr>()
            .map(TrustedPeer::from_socket_addr)
            .map_err(|_| "KEYSTEAD_BTC_PEER must be an address like 127.0.0.1:18444".to_string()),
    )
}

/// Keystead's own signet node (seed2, `tools/seed-node/signet.sh`), serving
/// compact filters: few public signet nodes do, and with one found the
/// light client waits for a second. Tried first, beside discovered peers,
/// it is still only one of the two that must agree.
const SIGNET_SEED_PEERS: [&str; 1] = ["162.35.171.77:38333"];

fn signet_seed_peers() -> Vec<TrustedPeer> {
    SIGNET_SEED_PEERS
        .iter()
        .filter_map(|text| text.parse::<std::net::SocketAddr>().ok())
        .map(TrustedPeer::from_socket_addr)
        .collect()
}

impl BtcNet for KyotoNet {
    fn rebuild(
        &mut self,
        wallet: &BtcWallet,
        watch: &HtlcWatchList,
        start: StartFrom,
    ) -> Result<bool, UserError> {
        // Stopped before the new one is built, as before.
        self.live = None;
        let network = wallet.network();
        if self.mempool.is_empty() {
            self.mempool =
                crate::mempool_watch::sources(crate::mempool_watch::Chain::Bitcoin(network));
        }
        let mut config = KyotoConfig::for_network(network, start);
        match named_peer() {
            Some(peer) => {
                config.peers = vec![peer?];
                config.peers_only = true;
                config.required_peers = 1;
            }
            None if network == BitcoinNetwork::Regtest => {
                return Err("Bitcoin on regtest needs a local node: set \
                     KEYSTEAD_BTC_PEER=127.0.0.1:18444."
                    .into())
            }
            None if network == BitcoinNetwork::Signet => config.peers = signet_seed_peers(),
            None => {}
        }
        let watching = start == StartFrom::LastSync && !watch.is_empty();
        let source = if watching {
            KyotoSource::new_watching(wallet, watch, config)
        } else {
            KyotoSource::new(wallet, config)
        }
        .map_err(say)?;
        self.start(source)?;
        Ok(watching)
    }

    fn sync(
        &mut self,
        wallet: &mut BtcWallet,
        watch: &mut HtlcWatchList,
        budget: Duration,
    ) -> Result<Option<SyncHealth>, UserError> {
        let live = self.live()?;
        let runtime = live.runtime.handle().clone();
        let source = &mut live.source;
        // Only this wait is cut off at the budget, never the sync: the
        // light client and its update builder run on their own tasks, and
        // a finished update waits in a queue for the next pass (BTC review
        // B-2; bdk_kyoto's own `update()` is not cancel-safe, and cutting
        // it off stalled a restore for good).
        match runtime.block_on(async {
            tokio::time::timeout(budget, sync_once_watching(wallet, watch, source)).await
        }) {
            Ok(Ok(health)) => Ok(Some(health)),
            Ok(Err(e)) => Err(say(e)),
            Err(_) => Ok(None),
        }
    }

    fn broadcast(&mut self, tx: &Transaction) -> Result<(), UserError> {
        let live = self.live()?;
        let runtime = live.runtime.handle().clone();
        let source = &mut live.source;
        match runtime.block_on(async {
            tokio::time::timeout(
                BROADCAST_TIMEOUT,
                keystead_btc::ChainSource::broadcast(source, tx),
            )
            .await
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(say(e)),
            // Not "try again" (BTC review B-1): bip157 keeps it queued and
            // sends it when a peer asks, so it counts as sent.
            Err(_) => Err(format!(
                "No Bitcoin peer {BROADCAST_TIMED_OUT}; it is kept and offered to peers as they \
                 connect."
            )),
        }
    }

    fn offer(&mut self, tx: &Transaction) {
        if let Some(live) = &self.live {
            let _inside = live.runtime.enter();
            live.source.offer(tx);
        }
    }

    fn fee_estimate(&mut self) -> Result<FeeEstimate, UserError> {
        let live = self.live()?;
        let runtime = live.runtime.handle().clone();
        let source = &mut live.source;
        runtime
            .block_on(async { tokio::time::timeout(FEE_TIMEOUT, estimate_fee(source)).await })
            .map_err(|_| "The Bitcoin fee estimate took too long.".to_string())?
            .map_err(say)
    }

    fn mempool(&self) -> &MempoolWatch {
        &self.mempool
    }

    fn progress(&mut self) -> Option<SyncProgress> {
        self.live.as_mut()?.source.progress()
    }
}

/// Where a new wallet's first Bitcoin sync stands: the Receive screen shows
/// it in place of an address until it ends (BTC review B-2). A normal wait,
/// not an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GettingReady {
    /// Blocks checked so far, and about how many there are to check.
    pub checked: u32,
    pub of_about: u32,
    /// About how long is left, in seconds.
    pub secs_left: u32,
}

/// The block a new wallet's headers-only first sync starts from: bdk_kyoto's
/// own anchor (Taproot's activation on mainnet, genesis elsewhere).
fn new_wallet_headers_from(network: BitcoinNetwork) -> u32 {
    match network {
        BitcoinNetwork::Bitcoin => 709_631,
        _ => 0,
    }
}

/// About how many blocks `network` has at `now` (unix seconds), from a
/// recent tip and one block per 10 minutes. For "of about N" only: the
/// count shown never goes below what the client already holds.
fn about_tip(network: BitcoinNetwork, now: u64) -> Option<u32> {
    // Tips read on 2026-12-01 (mempool.space).
    let (height, time) = match network {
        BitcoinNetwork::Bitcoin => (978_418u64, 1_796_179_992u64),
        BitcoinNetwork::Signet => (333_356, 1_796_179_172),
        _ => return None,
    };
    u32::try_from(height + now.saturating_sub(time) / 600).ok()
}

/// How long a new wallet's first sync takes when there is nothing yet to
/// measure its pace by: measured on 2026-12-01 at the app's pace (BTC review).
fn first_sync_guess_secs(network: BitcoinNetwork) -> u32 {
    match network {
        BitcoinNetwork::Bitcoin => MAINNET_FIRST_SYNC_SECS,
        _ => 60,
    }
}

/// A new mainnet wallet's first sync, headers only: 134 s measured on
/// 2026-12-01 at the app's pace (BTC review, `crates/btc/tests/live_mainnet.rs`).
const MAINNET_FIRST_SYNC_SECS: u32 = 150;

/// How often the wallet's own payments not yet in a block are offered to
/// peers again.
const OFFER_EVERY_SECS: u64 = 10 * 60;

/// A fee estimate, and where it came from.
enum Estimate {
    /// From recent blocks.
    Fresh(FeeRate),
    /// The last one from real blocks, this many minutes old.
    Earlier(FeeRate, u64),
    /// None from blocks; the peers' relay minimum, if known.
    None(Option<FeeRate>),
}

/// The first of `known` that looks like `to` but isn't it. Bech32 is the
/// same address in either case, so both are compared in lower case (a QR
/// code often carries upper case; review of B-4, L4).
pub(crate) fn lookalike_among(to: &str, known: Vec<String>) -> Option<String> {
    let to = to.to_ascii_lowercase();
    known
        .into_iter()
        .find(|other| keystead_wallet_core::wallet::looks_alike(&to, &other.to_ascii_lowercase()))
}

/// "Bitcoin" or "Litecoin".
pub(crate) fn coin_name(coin: keystead_btc::Coin) -> &'static str {
    match coin {
        keystead_btc::Coin::Bitcoin => "Bitcoin",
        keystead_btc::Coin::Litecoin => "Litecoin",
    }
}

/// "a minute", "12 minutes", "3 hours".
fn plain_minutes(mins: u64) -> String {
    match mins {
        0 | 1 => "a minute".into(),
        2..=89 => format!("{mins} minutes"),
        _ => format!("{} hours", (mins + 30) / 60),
    }
}

/// The node named in `var` (`KEYSTEAD_BTC_PEER`, `KEYSTEAD_LTC_PEER`), said
/// beside the sync state (BTC review B-10): that one node alone decides what
/// this wallet sees, which is right only if it is the user's own.
pub(crate) fn named_peer_words(var: &str, coin: &str) -> Option<String> {
    let peer = std::env::var(var).ok()?;
    let peer = peer.trim();
    (!peer.is_empty()).then(|| {
        format!(
            " Using only the {coin} node at {peer} (set by {var}): it alone decides what this \
             wallet sees, so use only your own."
        )
    })
}

/// Whether a broadcast error is the light client's timeout (BTC review B-1):
/// the transaction stays queued and goes out when a peer asks for it, so the
/// payment counts as sent. Every other error means nothing left the wallet.
pub(crate) fn broadcast_timed_out(message: &str) -> bool {
    message.contains(BROADCAST_TIMED_OUT)
}

/// The words every light client's timeout carries, and only it: what
/// [`broadcast_timed_out`] looks for (review of the B-1 fix, L2).
pub(crate) const BROADCAST_TIMED_OUT: &str = "took the transaction in time";

/// The open BTC wallet, its watched swap contracts and its client.
pub(crate) struct BtcSide {
    pub(crate) wallet: BtcWallet,
    pub(crate) watch: HtlcWatchList,
    net: Box<dyn BtcNet>,
    needs_rebuild: bool,
    built_watching: bool,
    /// `None` until the first sync.
    pub(crate) health: Option<SyncHealth>,
    /// The last sync problem, in plain words.
    pub(crate) problem: Option<String>,
    fee: Option<(FeeRate, u64)>,
    /// A payment shown for confirming, not yet sent.
    pub(crate) pending: Option<PreparedBtcSend>,
    /// A replacement shown for confirming, not yet sent.
    pub(crate) pending_bump: Option<PreparedBtcSend>,
    /// Swap secrets read from mempool claims of our own locks, by hash
    /// (HTLC pinning, ADR 0117 mempool watch). Each checked against its lock before it
    /// was kept; in memory only (asked again after a restart).
    mempool_secrets: std::collections::BTreeMap<[u8; 32], HtlcSecret>,
    /// The last mempool check: sources answering, sources asked, when.
    pub(crate) mempool_last: Option<(usize, usize, u64)>,
    /// The last count of sources answering a probe, and when.
    mempool_alive: Option<(usize, u64)>,
    /// Swap locks re-sent this session (S-2: a lock that may have gone out
    /// is re-sent once after a restart, never built again).
    pub(crate) resent: BTreeSet<Txid>,
    /// The words were made in this session ([`BtcSide::plan_start`]).
    new_here: bool,
    /// When `new_here` lapses: a first sync not finished by then starts
    /// over as a scan.
    new_until: Option<std::time::Instant>,
    /// Where this wallet's birthday is recorded (none in memory).
    birthday_file: Option<SealedHistory>,
    /// The block the words were made at, once known.
    birthday: Option<(u32, BlockHash)>,
    /// How the light client was last started.
    started: Option<StartFrom>,
    /// When the Receive screen first asked how a new wallet's first sync
    /// stands, and how many headers it had then: its pace.
    ready_since: Option<(std::time::Instant, u32)>,
    /// The light client's latest progress, read every pass so the first
    /// reading Receive gets is current (its queue keeps only the oldest).
    progress: Option<SyncProgress>,
    /// When this client was last offered the wallet's own payments not yet
    /// in a block ([`BtcSide::offer_own_pending`]).
    offered_at: Option<u64>,
    /// Swap locks never to offer again by this side's own loop (merge
    /// review H-1): a taker's lock that may no longer be sent safely (swap
    /// review F-2). Only the swap tick, under `taker_lock_still_safe`, re-sends a
    /// taker's lock. `None` until the swap tick has run this session: until
    /// then nothing is offered, as a restart's first sync can run before
    /// any swap is looked at.
    pub(crate) hold_back: Option<BTreeSet<Txid>>,
    /// Payments sent whose record couldn't be saved (BTC review B-5): kept
    /// here and saved again each pass until it works.
    unsaved: Vec<Transaction>,
    /// The last fee estimate made from real blocks, and when (BTC review B-3).
    last_good_fee: Option<(FeeRate, u64)>,
    /// When a new estimate last failed, and the peers' relay minimum then.
    fee_failed: Option<(Option<FeeRate>, u64)>,
    /// How long an estimate is kept ([`FEE_KEPT_SECS`]; tests set 0).
    pub(crate) fee_kept_secs: u64,
    /// What the review and approval say about `pending` beyond the payment
    /// itself: a guessed fee, a look-alike address.
    pub(crate) pending_notes: SendNotes,
    /// When peers last disagreed about filter headers (BTC review B-6): the
    /// warning stays a day, not only for the life of one client.
    disagreed_at: Option<u64>,
    /// While `problem` is shown and a restore is checking old history: the
    /// block it had reached when first seen. Once it gets further, the
    /// problem is over and its progress is shown instead (LTC review,
    /// R-3).
    restore_mark: Option<u32>,
}

/// A swap claim's or refund's rate when no estimate was ever had (S-3):
/// well above the relay floor, and bumped from there.
pub(crate) const SWAP_FALLBACK_RATE: FeeRate = FeeRate::from_sat_per_vb_u32(10);

/// How often the mempools are asked about open locks, and how long a probe
/// of the sources is trusted.
const MEMPOOL_EVERY_SECS: u64 = 60;

/// Whether a mempool check (or probe) made at `at` is due again by `now`.
/// Every tick in tests.
fn mempool_due(at: u64, now: u64) -> bool {
    cfg!(test) || now.saturating_sub(at) >= MEMPOOL_EVERY_SECS
}

/// Said about a payment besides its amount, fee and address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SendNotes {
    /// The fee is a guess, and why (BTC review B-3).
    pub(crate) fee_guess: Option<String>,
    /// An address this wallet has paid or saved that starts and ends like
    /// the recipient but is a different one (BTC review B-4).
    pub(crate) lookalike_of: Option<String>,
}

/// How long a disagreement between peers stays shown (BTC review B-6).
const DISAGREEMENT_SHOWN_SECS: u64 = 24 * 60 * 60;

/// The Bitcoin or Litecoin store at `path`, opened encrypted at rest (BDK's
/// SQLite under SQLCipher, keyed before BDK reads it). A plain store where
/// the wallet file says history is encrypted isn't this wallet's: it is set
/// aside, beside it, and a new one is made (it holds only public data,
/// rebuilt from the chain).
pub(crate) fn open_encrypted(
    path: &Path,
    at_rest: &AtRest,
    sealed: bool,
    account: &Bip84Account,
) -> Result<BtcWallet, UserError> {
    let db = match at_rest.open_db(path, sealed) {
        // Plain where history is encrypted, another wallet's, or damaged:
        // public data only, so set aside (kept beside it) and rebuilt.
        Err(
            e @ (AtRestError::Plain(_)
            | AtRestError::WrongKeyOrDamaged(_)
            | AtRestError::Damaged(..)),
        ) => {
            let why = if matches!(e, AtRestError::Plain(_)) {
                "plain"
            } else {
                "damaged"
            };
            let mut aside = path.as_os_str().to_owned();
            aside.push(format!(".{why}-{}", unix_now()));
            std::fs::rename(path, &aside).map_err(say)?;
            for suffix in ["-wal", "-shm", "-journal"] {
                let mut journal = path.as_os_str().to_owned();
                journal.push(suffix);
                let _ = std::fs::remove_file(journal);
            }
            at_rest.open_db(path, sealed).map_err(say)?
        }
        other => other.map_err(say)?,
    };
    BtcWallet::from_connection(db, account).map_err(say)
}

impl BtcSide {
    /// The speed-up shown as `txid`, taken only if it is that one: another
    /// shown since stays, with its count (review of ADR 0117 #2, L-2).
    pub(crate) fn take_bump(&mut self, txid: Txid) -> Option<PreparedBtcSend> {
        if self.pending_bump.as_ref().map(PreparedBtcSend::txid) == Some(txid) {
            self.pending_bump.take()
        } else {
            None
        }
    }

    /// `store`: the file, its at-rest key, and whether the wallet file says
    /// history is encrypted (ADR 0122); `None` keeps it in memory.
    pub(crate) fn open(
        store: Option<(&Path, &AtRest, bool)>,
        account: &Bip84Account,
        net: Box<dyn BtcNet>,
    ) -> Result<Self, UserError> {
        let wallet = match store {
            Some((path, at_rest, sealed)) => open_encrypted(path, at_rest, sealed, account)?,
            None => BtcWallet::open_in_memory(account).map_err(say)?,
        };
        Ok(BtcSide {
            // Anchored to the chain the wallet follows (Litecoin's genesis for
            // a Litecoin side), so a watch starts only from one of its blocks.
            watch: HtlcWatchList::for_wallet(&wallet),
            wallet,
            net,
            needs_rebuild: true,
            built_watching: false,
            health: None,
            problem: None,
            fee: None,
            pending: None,
            pending_bump: None,
            mempool_secrets: Default::default(),
            mempool_last: None,
            mempool_alive: None,
            resent: BTreeSet::new(),
            new_here: false,
            new_until: None,
            birthday_file: None,
            birthday: None,
            started: None,
            ready_since: None,
            progress: None,
            offered_at: None,
            hold_back: None,
            unsaved: Vec::new(),
            last_good_fee: None,
            fee_failed: None,
            fee_kept_secs: FEE_KEPT_SECS,
            pending_notes: SendNotes::default(),
            disagreed_at: None,
            restore_mark: None,
        })
    }

    /// Sources configured for the mempool watch.
    pub(crate) fn mempool_sources(&self) -> usize {
        self.net.mempool().len()
    }

    /// Sources answering now (probed at most once a minute).
    pub(crate) fn mempool_alive(&mut self) -> usize {
        let now = unix_now();
        if let Some((alive, at)) = self.mempool_alive {
            if !mempool_due(at, now) {
                return alive;
            }
        }
        let alive = self.net.mempool().alive();
        self.mempool_alive = Some((alive, now));
        alive
    }

    /// Whether the mempools are due to be asked again.
    pub(crate) fn mempool_due(&self) -> bool {
        self.mempool_last
            .is_none_or(|(_, _, at)| mempool_due(at, unix_now()))
    }

    /// The watch's sources, to ask without holding the wallet's locks
    /// (review F-4).
    pub(crate) fn mempool_watch(&self) -> MempoolWatch {
        self.net.mempool().clone()
    }

    /// Keeps what a check of `targets` found: any secret (each already
    /// checked against its lock) and how many sources answered.
    pub(crate) fn store_mempool(&mut self, targets: &[MempoolTarget], report: MempoolReport) {
        let now = unix_now();
        for (i, secret) in report.secrets {
            if let Some(t) = targets.get(i) {
                self.mempool_secrets.insert(t.htlc.params().hash, secret);
            }
        }
        self.mempool_last = Some((report.answered, report.asked, now));
        self.mempool_alive = Some((report.answered, now));
    }

    /// A secret a mempool showed for the lock with `hash`.
    pub(crate) fn mempool_secret(&self, hash: &[u8; 32]) -> Option<[u8; 32]> {
        self.mempool_secrets.get(hash).map(|s| *s.expose())
    }

    /// BTC review B-2: how a wallet that has never synced starts. Words made
    /// in this session (`new_here`) can't have been paid yet, so the first
    /// sync takes headers only and starts watching at the tip; that tip is
    /// recorded in `birthday_file` as the wallet's birthday. Otherwise (a
    /// restore, or words made in an earlier session whose first sync never
    /// finished) the chain is scanned, from the recorded birthday if this
    /// device has one for these words.
    ///
    /// `made_at`: when the words were made, if in this session. Only within
    /// [`NEW_WORDS_WINDOW`] of then may the first sync start at the tip, and
    /// it must also finish within it: later, the words may have been typed
    /// into another wallet and paid there.
    pub(crate) fn plan_start(
        &mut self,
        made_at: Option<std::time::Instant>,
        birthday_file: Option<SealedHistory>,
    ) {
        self.new_until = made_at.and_then(|t| t.checked_add(NEW_WORDS_WINDOW));
        self.new_here = self
            .new_until
            .is_some_and(|until| std::time::Instant::now() < until);
        self.birthday = birthday_file
            .as_ref()
            .and_then(|f| read_birthday(f, self.wallet.account()));
        self.birthday_file = birthday_file;
    }

    /// Where the light client starts (see [`BtcSide::plan_start`]).
    pub(crate) fn start_from(&self) -> StartFrom {
        if self.wallet.tip_height() > 0 {
            StartFrom::LastSync
        } else if let Some((height, hash)) = self.birthday {
            StartFrom::RestoreFrom { height, hash }
        } else if self.new_here {
            StartFrom::JustCreated
        } else {
            StartFrom::Restore
        }
    }

    /// A new wallet whose first sync hasn't finished: it watches only from
    /// the tip that sync ends at, so no address is given out before then
    /// (a payment to it confirmed meanwhile would be missed).
    pub(crate) fn awaiting_first_sync(&self) -> bool {
        self.new_here && self.birthday.is_none() && self.health.is_none()
    }

    /// Where a new wallet's first sync stands, while it runs.
    pub(crate) fn getting_ready(&mut self) -> Option<GettingReady> {
        if !self.awaiting_first_sync() {
            return None;
        }
        let network = self.wallet.network();
        let from = new_wallet_headers_from(network);
        if let Some(p) = self.net.progress() {
            self.progress = Some(p);
        }
        let height = self.progress.map_or(from, |p| p.header_height.max(from));
        let tip = about_tip(network, unix_now()).unwrap_or(height).max(height);
        let now = std::time::Instant::now();
        let (since, at) = *self.ready_since.get_or_insert((now, height));
        let waited = now.duration_since(since).as_secs();
        let left = u64::from(tip - height);
        let secs_left = if waited >= 10 && height > at {
            // The pace so far; the headers-only sync ends at the tip.
            left.saturating_mul(waited) / u64::from(height - at)
        } else {
            u64::from(first_sync_guess_secs(network)).saturating_sub(waited)
        };
        Some(GettingReady {
            checked: height - from,
            of_about: tip - from,
            // Never "0 left" while it still runs.
            secs_left: u32::try_from(secs_left).unwrap_or(u32::MAX).max(5),
        })
    }

    /// This wallet's payments not yet in a block that pay into one of the
    /// watched swap contracts: its own swap locks, whether or not their
    /// swap record names them yet (review of the H-1 fix, M2: a lock sent
    /// before its record was saved).
    pub(crate) fn unconfirmed_contract_payments(&self) -> Vec<Txid> {
        let scripts: BTreeSet<_> = self
            .watch
            .iter()
            .map(|w| w.htlc().script_pubkey())
            .collect();
        if scripts.is_empty() {
            return Vec::new();
        }
        self.wallet
            .transactions()
            .into_iter()
            .filter(|t| matches!(t.status, TxStatus::Unconfirmed { .. }))
            .filter_map(|t| self.wallet.transaction(t.txid))
            .filter(|tx| tx.output.iter().any(|o| scripts.contains(&o.script_pubkey)))
            .map(|tx| tx.compute_txid())
            .collect()
    }

    /// Offers this wallet's own payments not yet in a block to the new
    /// client's peers (BTC review B-1): a payment kept after a timeout, or one
    /// no peer relayed, still reaches the network after a restart. Offering
    /// one peers already hold changes nothing.
    fn offer_own_pending(&mut self) {
        let Some(held) = &self.hold_back else {
            return;
        };
        let pending: Vec<Txid> = self
            .wallet
            .transactions()
            .into_iter()
            .filter(|t| matches!(t.status, TxStatus::Unconfirmed { .. }))
            .map(|t| t.txid)
            .filter(|txid| !held.contains(txid))
            .collect();
        for txid in pending {
            if let Some(tx) = self.wallet.transaction(txid) {
                if self.wallet.signed_by_this_wallet(&tx) {
                    self.net.offer(&tx);
                }
            }
        }
    }

    /// Saves again the payments whose record failed after they were sent
    /// (BTC review B-5), so they show, count as spent and are offered again.
    pub(crate) fn save_unsaved(&mut self) {
        let now = unix_now();
        let wallet = &mut self.wallet;
        self.unsaved
            .retain(|tx| wallet.record_broadcast(tx.clone(), now).is_err());
    }

    /// The refusal while [`BtcSide::awaiting_first_sync`].
    pub(crate) fn ready_for_addresses(&self) -> Result<(), UserError> {
        if self.awaiting_first_sync() {
            return Err(
                "Bitcoin is still getting ready for this new wallet. Your address \
                 appears when it is done, in a minute or two."
                    .into(),
            );
        }
        Ok(())
    }

    /// After a new wallet's first sync: its tip is the birthday. Kept in
    /// memory even if the record can't be written (the store then carries
    /// on from its last sync anyway).
    fn note_birthday(&mut self) {
        if self.started != Some(StartFrom::JustCreated) || self.birthday.is_some() {
            return;
        }
        let tip = self.wallet.tip_height();
        let cp = self
            .wallet
            .checkpoint_at_or_below(tip.saturating_sub(BIRTHDAY_REORG_MARGIN));
        if cp.height() == 0 {
            return;
        }
        self.birthday = Some((cp.height(), cp.hash()));
        if let Some(file) = &self.birthday_file {
            let record = Birthday {
                account: self.wallet.account().master_fingerprint().to_string(),
                height: cp.height(),
                hash: cp.hash().to_string(),
            };
            if let Ok(text) = serde_json::to_vec(&record) {
                let _ = file.save(&text);
            }
        }
    }

    /// Watches `htlc` from the block at or below `from` (the BTC height
    /// before the swap was set up). Idempotent.
    pub(crate) fn watch(&mut self, htlc: Htlc, from: u32) -> Result<(), UserError> {
        if self.watch.get(&htlc).is_some() {
            return Ok(());
        }
        let start = self.wallet.checkpoint_at_or_below(from);
        self.watch.watch(htlc, start).map_err(say)?;
        self.needs_rebuild = true;
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, htlc: &Htlc) {
        if self.watch.unwatch(htlc) {
            self.needs_rebuild = true;
        }
    }

    pub(crate) fn tip(&self) -> u32 {
        self.wallet.tip_height()
    }

    /// See [`BtcNet::restoring`].
    pub(crate) fn restoring(&self) -> Option<Restoring> {
        self.net.restoring()
    }

    /// See [`BtcNet::clock_wrong`].
    pub(crate) fn clock_wrong(&self) -> bool {
        self.net.clock_wrong()
    }

    /// A problem shown while a restore (re)starts checking old history is
    /// over once that restore gets further than where it was first seen
    /// (LTC review, R-3): its progress is shown instead.
    fn clear_problem_on_restore_progress(&mut self) {
        if self.problem.is_none() {
            self.restore_mark = None;
            return;
        }
        let Some(at) = self.net.restoring().map(|r| r.block) else {
            return;
        };
        match self.restore_mark {
            Some(mark) if at > mark => {
                self.problem = None;
                self.restore_mark = None;
            }
            Some(_) => {}
            None => self.restore_mark = Some(at),
        }
    }

    /// The light client watches the addresses handed out when it was
    /// built, plus a few: one handed out since (a KeyPay sale) needs a
    /// rebuild to be seen (review of KeyPay, H1).
    pub(crate) fn watch_new_address(&mut self) {
        self.needs_rebuild = true;
    }

    #[cfg(test)]
    pub(crate) fn rebuild_due(&self) -> bool {
        self.needs_rebuild
    }

    /// One sync pass within `budget`. Whether anything new came in.
    pub(crate) fn step(&mut self, budget: Duration) -> bool {
        // A new wallet's first sync that outlived the window starts over as
        // a scan (review of the B-2 fix).
        if self.new_here
            && self.health.is_none()
            && self
                .new_until
                .is_some_and(|until| std::time::Instant::now() >= until)
        {
            self.new_here = false;
            self.needs_rebuild = true;
        }
        if self.awaiting_first_sync() {
            if let Some(p) = self.net.progress() {
                self.progress = Some(p);
            }
        }
        if self.needs_rebuild {
            let start = self.start_from();
            match self.net.rebuild(&self.wallet, &self.watch, start) {
                Ok(watching) => {
                    self.needs_rebuild = false;
                    self.built_watching = watching;
                    self.started = Some(start);
                    self.offered_at = None;
                }
                Err(e) => {
                    self.problem = Some(e);
                    return false;
                }
            }
        }
        match self.net.sync(&mut self.wallet, &mut self.watch, budget) {
            Ok(Some(health)) => {
                self.health = Some(health);
                if health == SyncHealth::PeersDisagree {
                    self.disagreed_at = Some(unix_now());
                }
                self.problem = None;
                self.note_birthday();
                let now = unix_now();
                // On each new client, then every few minutes: bip157 tells
                // one peer at random, and only peers that connect later hear
                // of it again (review of the B-1 fix, M3).
                // Not before the swap tick has said which locks to hold
                // back (merge review H-1).
                if self.hold_back.is_some()
                    && self
                        .offered_at
                        .is_none_or(|at| now.saturating_sub(at) >= OFFER_EVERY_SECS)
                {
                    self.offered_at = Some(now);
                    self.offer_own_pending();
                }
                self.save_unsaved();
                // A wallet's first sync runs alone; then the contracts join
                // (bdk_kyoto watches several wallets only from where each
                // last stopped).
                if !self.built_watching && !self.watch.is_empty() && self.wallet.tip_height() > 0 {
                    self.needs_rebuild = true;
                }
                true
            }
            Ok(None) => {
                self.clear_problem_on_restore_progress();
                false
            }
            Err(e) => {
                self.problem = Some(e);
                self.restore_mark = None;
                self.needs_rebuild = true;
                false
            }
        }
    }

    /// The fee rate for a payment, claim or refund: the estimate (kept 10
    /// minutes), or the minimum when there is none (an underpriced claim or
    /// refund is bumped, ADR 0090 #10).
    pub(crate) fn fee_rate(&mut self) -> FeeRate {
        match self.estimate() {
            Estimate::Fresh(rate) | Estimate::Earlier(rate, _) => rate,
            // A claim or refund must still go out: the peers' relay minimum,
            // or the lowest rate, then bumped (ADR 0090 #10).
            Estimate::None(floor) => floor.unwrap_or(MIN_FEE_RATE),
        }
    }

    /// The fee rate for a payment the user makes (BTC review B-3): a fresh
    /// estimate; else the last one made from real blocks, said to be a
    /// guess; never a silent 1 sat/vB. With neither, nothing is made.
    pub(crate) fn send_fee(&mut self) -> Result<(FeeRate, Option<String>), UserError> {
        let coin = coin_name(self.wallet.coin());
        match self.estimate() {
            Estimate::Fresh(rate) => Ok((rate, None)),
            // Both coins can be sped up from History (ADR 0117 #2).
            Estimate::Earlier(rate, mins) => Ok((
                rate,
                Some(format!(
                    "The network fee is a guess: no recent {coin} blocks could be read, so it \
                     uses the estimate from {} ago. If it is slow, you can speed it up from \
                     History.",
                    plain_minutes(mins)
                )),
            )),
            Estimate::None(_) => Err(format!(
                "The network fee can't be estimated yet: no recent {coin} blocks could be read. \
                 Try again in a minute, or set the fee yourself in Advanced mode."
            )),
        }
    }

    /// The fee estimate: kept 10 minutes; the last one from real blocks
    /// when a new one can't be made (an estimate from no blocks is only the
    /// peers' relay minimum, not the market's rate).
    fn estimate(&mut self) -> Estimate {
        let now = unix_now();
        if let Some((rate, at)) = self.fee {
            if now.saturating_sub(at) < self.fee_kept_secs {
                return Estimate::Fresh(rate);
            }
        }
        let floor = match self.fee_failed {
            // Failed a moment ago: not asked again yet.
            Some((floor, at))
                if self.fee_kept_secs > 0 && now.saturating_sub(at) < FEE_FAILED_SECS =>
            {
                floor
            }
            _ => match self.net.fee_estimate() {
                Ok(estimate) if estimate.blocks > 0 => {
                    self.fee = Some((estimate.rate, now));
                    self.last_good_fee = Some((estimate.rate, now));
                    self.fee_failed = None;
                    return Estimate::Fresh(estimate.rate);
                }
                Ok(estimate) => {
                    self.fee_failed = Some((Some(estimate.rate), now));
                    Some(estimate.rate)
                }
                Err(_) => {
                    self.fee_failed = Some((None, now));
                    None
                }
            },
        };
        match self.last_good_fee {
            // Never below what peers relay now (review of B-3, M1).
            Some((rate, at)) if now.saturating_sub(at) < LAST_GOOD_FEE_SECS => Estimate::Earlier(
                floor.map_or(rate, |f| rate.max(f)),
                now.saturating_sub(at) / 60,
            ),
            _ => Estimate::None(floor),
        }
    }

    /// The sync state to show: a disagreement between peers stays shown
    /// for a day, through rebuilds of the client (BTC review B-6).
    pub(crate) fn shown_health(&self) -> Option<SyncHealth> {
        let recent = self
            .disagreed_at
            .is_some_and(|at| unix_now().saturating_sub(at) < DISAGREEMENT_SHOWN_SECS);
        if recent {
            Some(SyncHealth::PeersDisagree)
        } else {
            self.health
        }
    }

    /// The fee rate for a swap claim or refund (swap review S-3): as
    /// [`Self::fee_rate`], but when the estimate fails, the last good one
    /// however old, or [`SWAP_FALLBACK_RATE`]; never the 1 sat/vB minimum,
    /// which a deadline spend can't afford to sit on.
    pub(crate) fn swap_fee_rate(&mut self) -> FeeRate {
        match self.estimate() {
            Estimate::Fresh(rate) | Estimate::Earlier(rate, _) => rate,
            // No estimate from blocks within the hour (BTC review B-3): the
            // last one ever made from blocks, else the fallback, and never
            // below what peers relay now.
            Estimate::None(floor) => {
                let fallback = self
                    .last_good_fee
                    .map_or(SWAP_FALLBACK_RATE, |(rate, _)| rate.max(MIN_FEE_RATE));
                floor.map_or(fallback, |f| fallback.max(f))
            }
        }
    }

    /// Hands `tx` to the network, then records it with the wallet and the
    /// watched contracts, so it shows before it is mined.
    pub(crate) fn broadcast(&mut self, tx: &Transaction) -> Result<(), UserError> {
        self.net.broadcast(tx)?;
        let now = unix_now();
        self.watch.record_broadcast(tx, now);
        // Ours to record whatever it pays (a claim or refund pays our own
        // change address); a failure here only delays the balance.
        let _ = self.wallet.record_broadcast(tx.clone(), now);
        Ok(())
    }
}

/// The BTC wallet for the Home and Bitcoin screens. Amounts are BTC text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BtcStatus {
    /// Bitcoin can be turned on here (a test network).
    pub available: bool,
    pub enabled: bool,
    /// The BTC wallet is open (enabled, and this wallet unlocked).
    pub running: bool,
    /// The headline: confirmed coins, what can be sent now.
    pub spendable: String,
    /// Owned but not usable yet, shown apart ("Not spendable yet").
    pub not_spendable_yet: String,
    /// Payments to this wallet not yet in a block.
    pub incoming: String,
    /// Change from this wallet's own payments not yet in a block.
    pub change: String,
    /// Mining rewards still maturing.
    pub maturing: String,
    /// Payments from others in a block, not yet deep enough to spend.
    pub confirming: String,
    /// Why, and how long, beside that amount under "Not spendable yet".
    pub confirming_words: String,
    /// How deep a payment from others must be before it can be spent.
    pub confirmations_needed: u32,
    pub tip_height: u32,
    /// "off", "starting", "ok", "peers_disagree" or "problem".
    pub sync: &'static str,
    /// The sync state in plain words.
    pub sync_words: String,
    /// While a restore checks the coin's history before this release's
    /// checkpoint (Litecoin only): how far it has got. The screens show it
    /// in the user's language in place of `sync_words` while `sync` is
    /// "starting".
    pub restoring: Option<Restoring>,
    /// The latest agreed dollar price of one BTC ("67123.45"), if any.
    pub price_usd: Option<String>,
    /// It is at most an hour old. Sends are valued at it either way; when
    /// it is older, they say so.
    pub price_fresh: bool,
    /// The Bitcoin network: "signet" or "regtest".
    pub network: String,
}

/// A BTC payment shown for confirming. Amounts are BTC text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BtcSendPreview {
    pub address: String,
    pub amount: String,
    pub fee: String,
    pub total: String,
    pub new_recipient: bool,
    /// Large and to a new address: nothing was signed; it can only be
    /// scheduled.
    pub needs_wait: bool,
    pub fee_per_vbyte: u64,
    /// The fee is more than a tenth of the amount.
    pub high_fee: bool,
    /// Set while the price is over an hour old: the payment was counted
    /// against the sending limit at the last known price (ADR 0090 #12).
    pub price_note: Option<String>,
    /// The fee is a guess, and why (BTC review B-3).
    pub fee_note: Option<String>,
    /// An address this wallet has paid or saved that looks like this one
    /// but isn't (BTC review B-4): the address-poisoning trick.
    pub lookalike_of: Option<String>,
}

/// A BTC payment waiting out its 24 hours.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BtcScheduledItem {
    pub id: u64,
    pub address: String,
    pub amount: String,
    pub ready_at: u64,
    pub ready: bool,
    /// When scheduling at a price over an hour old: its value is held
    /// against the limit at the last known price (ADR 0090 #12).
    pub price_note: Option<String>,
}

/// One BTC transaction for History.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct BtcHistoryItem {
    pub txid: String,
    pub sent: String,
    pub received: String,
    pub fee: Option<String>,
    /// 0 while unconfirmed.
    pub confirmations: u32,
    /// Block time once confirmed; when first seen before that.
    pub time: Option<u64>,
    /// A payment of this wallet's that can still be sped up (RBF).
    pub can_speed_up: bool,
    /// In a block, but not yet deep enough to spend: "Confirming", not
    /// "Confirmed" (review of the depth rule, M2).
    pub confirming: bool,
}

/// The line beside a payment still too shallow to spend: the reason and
/// how long (ux-guide.md: "Not spendable yet", with the reason and how long).
/// About 10 minutes a block on Bitcoin, 2.5 on Litecoin.
pub(crate) fn confirming_words(coin: keystead_btc::Coin, blocks_left: u32) -> String {
    let minutes = match coin {
        keystead_btc::Coin::Bitcoin => blocks_left.saturating_mul(10),
        keystead_btc::Coin::Litecoin => blocks_left.saturating_mul(5).div_ceil(2),
    };
    let blocks = if blocks_left == 1 {
        "1 more block".to_string()
    } else {
        format!("{blocks_left} more blocks")
    };
    format!(
        "received; it can be sent on after {blocks} (about {minutes} minutes), once it is very \
         unlikely to be reversed"
    )
}

/// Refusing to switch Bitcoin off mid-swap (ADR 0093).
pub const BTC_OFF_MID_SWAP: &str =
    "Bitcoin can't be turned off while a swap is open: Keystead needs it to collect or refund \
     your coins. Turn it off once every swap says Done.";

/// A missing or wrong password for switching a coin (Bitcoin, Litecoin)
/// off, in plain words.
pub(crate) fn off_password_error(coin: &str, e: WalletError, given: bool) -> UserError {
    use keystead_wallet_core::keystore::KeystoreError::WrongPasswordOrCorrupt;
    match e {
        WalletError::Keystore(WrongPasswordOrCorrupt) if !given => {
            format!("Turning {coin} off needs your password.")
        }
        WalletError::Keystore(WrongPasswordOrCorrupt) => {
            format!("Turning {coin} off needs your password, and that password is not right.")
        }
        other => say(other),
    }
}

const BTC_NOT_APPROVED: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";

impl AppCore {
    /// The saved Bitcoin settings.
    pub fn btc_settings(&self) -> BtcSettings {
        BtcSettings::load(&self.wallet_dir)
    }

    /// Saves the Bitcoin settings. Turning Bitcoin on is refused on
    /// mainnet; it opens (or closes) the BTC wallet at once if this wallet
    /// is unlocked. Turning it off needs the password and is refused while
    /// a swap is open (ADR 0093, pentest P-2): a page, or a slip, could
    /// otherwise stop the watcher claiming coins it is owed.
    pub fn set_btc_settings(
        &self,
        settings: BtcSettings,
        password: Option<&str>,
    ) -> Result<BtcSettings, UserError> {
        if settings.enabled && self.network == Network::Mainnet {
            btc_allowed(self.network, &settings, false)?;
        }
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        if self.btc_settings().enabled && !settings.enabled {
            // Unlocked first: a locked wallet's swap records aren't loaded.
            self.with_wallet(|_| Ok(()))?;
            // Argon2 runs outside the session lock, so guesses can't hold
            // up the swap watcher (review of #42). Nothing is kept: the
            // phrase is wiped on drop.
            keystead_wallet_core::Wallet::recovery_phrase(
                &self.wallet_dir,
                self.network,
                password.unwrap_or(""),
            )
            .map_err(|e| off_password_error("Bitcoin", e, password.is_some()))?;
            if self.open_swap_count_of(crate::swaps::Asset::Btc) > 0 {
                return Err(BTC_OFF_MID_SWAP.into());
            }
        }
        settings.save(&self.wallet_dir)?;
        if self.btc_gate().is_ok() {
            self.open_btc();
        } else {
            *lock(&self.btc) = None;
        }
        Ok(settings)
    }

    /// Bitcoin may run now, or the plain reason it can't. An open Bitcoin
    /// swap keeps it running on a test network whatever the setting says:
    /// the watcher follows the swap records, not the switch (ADR 0093).
    /// A Litecoin swap doesn't (`ltc_gate` keeps Litecoin running for it).
    pub(crate) fn btc_gate(&self) -> Result<(), UserError> {
        match btc_allowed(self.network, &self.btc_settings(), env_on()) {
            Err(_)
                if self.network != Network::Mainnet
                    && self.open_swap_count_of(crate::swaps::Asset::Btc) > 0 =>
            {
                Ok(())
            }
            gate => gate,
        }
    }

    /// Opens the BTC wallet for the unlocked wallet, if Bitcoin is on.
    /// Logged, never fatal: the KSTD wallet works without it.
    pub(crate) fn open_btc(&self) {
        if self.btc_gate().is_err() || lock(&self.btc).is_some() {
            return;
        }
        let opened = self.with_wallet(|active| {
            Ok((
                active.wallet.btc_account().map_err(say)?,
                active.wallet.at_rest().clone(),
                active.wallet.history_sealed(),
                active.made_at,
            ))
        });
        let Ok((account, at_rest, sealed, made_at)) = opened else {
            return;
        };
        let net = match (lock(&self.btc_net))() {
            Ok(net) => net,
            Err(e) => {
                self.activity.push(format!("Bitcoin could not start: {e}"));
                return;
            }
        };
        let in_memory = self
            .btc_in_memory
            .load(std::sync::atomic::Ordering::Relaxed);
        let path = (!in_memory).then(|| self.wallet_dir.join(BTC_DB_FILE));
        let store = path.as_deref().map(|p| (p, &at_rest, sealed));
        match BtcSide::open(store, &account, net) {
            Ok(mut side) => {
                // Words made minutes ago can't have been used elsewhere yet;
                // later in the session they might have been (review of the
                // B-2 fix): then the chain is scanned.
                let birthday = if in_memory {
                    None
                } else {
                    at_rest
                        .history_file(&self.wallet_dir, BTC_BIRTHDAY_FILE)
                        .ok()
                };
                side.plan_start(made_at, birthday);
                // KeyPay's sale addresses stay out of Receive's turn.
                self.keypay_keep_apart(crate::keypay::PayCoin::Btc, &mut side);
                *lock(&self.btc) = Some(side);
                self.activity.push("Bitcoin wallet opened");
                // A fresh side watches nothing: every open swap's Bitcoin
                // contracts go back on its list (pentest P-2).
                self.register_open_swaps();
            }
            Err(e) => self.activity.push(format!("Bitcoin could not start: {e}")),
        }
    }

    /// Tests: a fake Bitcoin network, and the BTC wallet in memory.
    #[cfg(test)]
    pub(crate) fn use_btc_net(&self, factory: BtcNetFactory) {
        *lock(&self.btc_net) = factory;
        self.btc_in_memory
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Tests: the BTC wallet in its file, as in use, so it survives a lock.
    #[cfg(test)]
    pub(crate) fn use_btc_file(&self) {
        self.btc_in_memory
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Runs `action` on the open BTC side, or the plain reason it can't.
    pub(crate) fn with_btc<T>(
        &self,
        action: impl FnOnce(&mut BtcSide) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        self.btc_gate()?;
        let mut btc = lock(&self.btc);
        let side = btc
            .as_mut()
            .ok_or_else(|| "The Bitcoin wallet opens when this wallet is unlocked.".to_string())?;
        action(side)
    }

    /// One background pass of the Bitcoin light client, within its time
    /// budget. Called from the sync loop after the KSTD sync.
    pub fn btc_sync(&self) {
        if self.btc_gate().is_err() {
            return;
        }
        if let Some(side) = lock(&self.btc).as_mut() {
            side.step(BTC_SYNC_BUDGET);
        }
    }

    /// A new wallet's first Bitcoin sync, while it runs: the Receive screen
    /// shows it until the address can be given (BTC review B-2).
    pub fn btc_getting_ready(&self) -> Option<GettingReady> {
        self.btc_gate().ok()?;
        lock(&self.btc).as_mut()?.getting_ready()
    }

    pub fn btc_status(&self) -> BtcStatus {
        let settings = self.btc_settings();
        let available = self.network != Network::Mainnet;
        let network = match keystead_btc::bitcoin_network(self.network) {
            BitcoinNetwork::Regtest => "regtest",
            BitcoinNetwork::Signet => "signet",
            BitcoinNetwork::Testnet | BitcoinNetwork::Testnet4 => "testnet",
            _ => "bitcoin",
        }
        .to_string();
        let (price_usd, price_fresh) =
            crate::price::shown_price(self.network, *lock(&self.btc_price), unix_now());
        let mut status = BtcStatus {
            available,
            enabled: self.btc_gate().is_ok(),
            running: false,
            spendable: "0".into(),
            not_spendable_yet: "0".into(),
            incoming: "0".into(),
            change: "0".into(),
            maturing: "0".into(),
            confirming: "0".into(),
            confirming_words: String::new(),
            confirmations_needed: 0,
            tip_height: 0,
            sync: "off",
            sync_words: "Bitcoin is off.".into(),
            restoring: None,
            price_usd,
            price_fresh,
            network,
        };
        if status.enabled && !settings.enabled && !env_on() {
            status.sync_words = "Bitcoin stays on while a swap is open.".into();
        }
        if !status.enabled {
            return status;
        }
        let btc = lock(&self.btc);
        let Some(side) = btc.as_ref() else {
            status.sync_words = "The Bitcoin wallet opens when this wallet is unlocked.".into();
            return status;
        };
        let balance = side.wallet.balance();
        status.running = true;
        status.spendable = btc_text(balance.spendable.to_sat());
        status.not_spendable_yet = btc_text(balance.not_spendable_yet().to_sat());
        status.incoming = btc_text(balance.unconfirmed_incoming.to_sat());
        status.change = btc_text(balance.unconfirmed_change.to_sat());
        status.maturing = btc_text(balance.immature.to_sat());
        status.confirming = btc_text(balance.confirming.to_sat());
        if balance.confirming_blocks_left > 0 {
            status.confirming_words =
                crate::btc::confirming_words(side.wallet.coin(), balance.confirming_blocks_left);
        }
        status.confirmations_needed = keystead_btc::confirmations_needed(side.wallet.coin());
        status.tip_height = side.tip();
        (status.sync, status.sync_words) = match (side.shown_health(), &side.problem) {
            (Some(SyncHealth::PeersDisagree), _) => (
                "peers_disagree",
                "Bitcoin peers disagree: your BTC balance may be incomplete. Using your own \
                 Bitcoin node is safest."
                    .to_string(),
            ),
            (_, Some(problem)) => ("problem", format!("Bitcoin isn't syncing: {problem}")),
            (None, None) => ("starting", "Connecting to the Bitcoin network…".to_string()),
            (Some(SyncHealth::Ok), None) => ("ok", "Up to date with the Bitcoin network.".into()),
        };
        if let Some(words) = named_peer_words("KEYSTEAD_BTC_PEER", "Bitcoin") {
            status.sync_words.push_str(&words);
        }
        status
    }

    /// An address to receive BTC at, with its QR code.
    pub fn btc_receive(&self) -> Result<ReceiveInfo, UserError> {
        // Same rule as KSTD: the phrase is confirmed before receiving.
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        let address = self.with_btc(|side| {
            side.ready_for_addresses()?;
            side.wallet
                .receive_address()
                .map(|a| a.to_string())
                .map_err(say)
        })?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    /// The fee rate to use: the user's (sat/vB, Advanced mode) or the
    /// estimate.
    fn btc_rate(
        side: &mut BtcSide,
        chosen: Option<u64>,
    ) -> Result<(FeeRate, Option<String>), UserError> {
        match chosen {
            Some(rate) => u32::try_from(rate)
                .ok()
                .filter(|r| (1..=1_000).contains(r))
                .map(|r| (FeeRate::from_sat_per_vb_u32(r), None))
                .ok_or_else(|| "The fee must be between 1 and 1000 sat/vB.".to_string()),
            None => side.send_fee(),
        }
    }

    /// Builds a BTC payment under the spending-safety rules and shows what
    /// it costs. Nothing is sent until [`AppCore::confirm_btc_send`].
    pub fn prepare_btc_send(
        &self,
        to: &str,
        amount_text: &str,
        fee_per_vbyte: Option<u64>,
    ) -> Result<BtcSendPreview, UserError> {
        let sats = parse_btc(amount_text)?;
        let to = to.trim();
        self.with_wallet(|active| {
            self.with_btc(|side| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                side.pending_notes = SendNotes::default();
                let (rate, fee_guess) = Self::btc_rate(side, fee_per_vbyte)?;
                let lookalike_of = self.btc_lookalike(active, to);
                // Only for the refusal below: a prepared payment carries the
                // price it was counted at.
                let price_note = stale_price_note(&active.wallet);
                match self.with_ltc_wallet(|others| {
                    active.wallet.prepare_btc_send(
                        &mut side.wallet,
                        others,
                        to,
                        keystead_btc::bitcoin::Amount::from_sat(sats),
                        rate,
                    )
                }) {
                    Ok(prepared) => {
                        let mut preview = btc_preview(&prepared);
                        preview.fee_note = fee_guess.clone();
                        preview.lookalike_of = lookalike_of.clone();
                        side.pending_notes = SendNotes {
                            fee_guess,
                            lookalike_of,
                        };
                        side.pending = Some(prepared);
                        Ok(preview)
                    }
                    Err(WalletError::Safety(SafetyError::NeedsWait)) => Ok(BtcSendPreview {
                        address: to.to_string(),
                        amount: btc_text(sats),
                        fee: String::new(),
                        total: String::new(),
                        new_recipient: true,
                        needs_wait: true,
                        fee_per_vbyte: 0,
                        high_fee: false,
                        price_note,
                        fee_note: None,
                        // Said before the 24-hour wait is set too.
                        lookalike_of,
                    }),
                    Err(e) => Err(say_priced(e, price_note)),
                }
            })
        })
    }

    /// Sends the BTC payment last shown, once the user approves it through
    /// `approver` (the dialog is written from the signed payment itself).
    pub fn confirm_btc_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, txid) = self.with_btc(|side| {
            let prepared = side
                .pending
                .as_ref()
                .ok_or("There is no Bitcoin payment waiting to be confirmed.")?;
            Ok((btc_approval(prepared, &side.pending_notes), prepared.txid()))
        })?;
        if !self.ask(approver, &approval)? {
            return Err(BTC_NOT_APPROVED.into());
        }
        self.with_wallet(|active| {
            self.with_btc(|side| {
                if side.pending.as_ref().map(PreparedBtcSend::txid) != Some(txid) {
                    return Err(crate::NOT_SHOWN.into());
                }
                let prepared = side
                    .pending
                    .take()
                    .ok_or("There is no Bitcoin payment waiting to be confirmed.")?;
                let record = (prepared.to().to_string(), prepared.amount().to_sat());
                let txid = prepared.txid();
                let waiting = match side.broadcast(prepared.tx()) {
                    Ok(()) => false,
                    // Kept and sent when a peer asks: counted as sent, never
                    // "try again", or a retry with other coins pays twice
                    // (BTC review B-1).
                    Err(e) if broadcast_timed_out(&e) => true,
                    Err(e) => {
                        let _ = active.wallet.btc_not_sent(prepared);
                        self.activity
                            .push("A Bitcoin payment was refused by the network");
                        return Err(e);
                    }
                };
                self.after_btc_broadcast(active, side, prepared, waiting, "Bitcoin");
                // Kept sealed, for checking a later speed-up (review M5).
                self.record_btc_send(Coin::Bitcoin, &active.wallet, txid, record.0, record.1);
                Ok(txid.to_string())
            })
        })
    }

    /// After a payment of `coin` went out (or is kept for a peer): recorded
    /// as sent, with its limit count kept. A failure to save that record
    /// never turns into an error for the user (BTC review B-5): the payment
    /// is out, and a retry would pay twice.
    pub(crate) fn after_btc_broadcast(
        &self,
        active: &mut crate::Active,
        side: &mut BtcSide,
        prepared: PreparedBtcSend,
        waiting: bool,
        coin: &str,
    ) {
        #[cfg(test)]
        let failed = if self
            .fail_send_record_for_tests
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            Some("a test failure".to_string())
        } else {
            None
        };
        #[cfg(not(test))]
        let failed: Option<String> = None;
        let tx = prepared.tx().clone();
        let saved = match failed {
            Some(e) => Err(e),
            None => active
                .wallet
                .btc_sent(prepared, &mut side.wallet)
                .map(|_| ())
                .map_err(say),
        };
        if let Err(e) = saved {
            // Saved again each pass until it works, so the payment shows,
            // counts as spent and is offered again (review of the fix, M1).
            side.unsaved.push(tx);
            side.save_unsaved();
            let words = format!(
                "A {coin} payment was sent, but this wallet couldn't save its record ({e}). \
                 Don't send it again: check History once it confirms."
            );
            self.activity.push(words.clone());
            // A notice, not only a log line: Simple mode shows notices.
            self.add_notices(vec![(
                crate::NoticeKind::Security,
                format!("{coin} payment sent, record not saved"),
                words,
            )]);
        }
        // "Handed to a peer", not "sent to the network" (BTC review B-8): one
        // peer took it, which doesn't yet mean the network relays it.
        self.activity.push(if waiting {
            format!(
                "No {coin} peer has taken a payment yet. It is kept and offered to peers as \
                 they connect: don't send it again."
            )
        } else {
            format!("A {coin} payment was handed to a {coin} peer")
        });
    }

    /// An address this wallet has paid in BTC, or saved in its address book,
    /// that looks like `to` but isn't it (BTC review B-4; KSTD's rule,
    /// `looks_alike`).
    fn btc_lookalike(&self, active: &crate::Active, to: &str) -> Option<String> {
        let mut known: Vec<String> = lock(&self.swaps)
            .as_ref()
            .map(|book| book.btc_sends.iter().map(|s| s.to.clone()).collect())
            .unwrap_or_default();
        if let Ok(book) = active.wallet.address_book() {
            known.extend(book.into_iter().map(|c| c.address));
        }
        lookalike_among(to, known)
    }

    /// Gives back the count of the speed-up shown as `txid`, if it is
    /// still the one in `coin`'s slot (review of ADR 0117 #2, L-2): one
    /// prepared since keeps its own count, and the Send review its payment.
    pub(crate) fn drop_bump(&self, coin: &std::sync::Mutex<Option<BtcSide>>, txid: Txid) {
        let _ = self.with_wallet(|active| {
            if let Some(prepared) = lock(coin).as_mut().and_then(|side| side.take_bump(txid)) {
                let _ = active.wallet.btc_not_sent(prepared);
            }
            Ok(())
        });
    }

    /// Drops the BTC payment shown, giving its count back.
    pub fn cancel_btc_send(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(side) = lock(&self.btc).as_mut() {
                for prepared in [side.pending.take(), side.pending_bump.take()]
                    .into_iter()
                    .flatten()
                {
                    let _ = active.wallet.btc_not_sent(prepared);
                }
            }
            Ok(())
        });
    }

    /// Schedules a large BTC payment to a new address to wait 24 hours.
    /// Nothing is signed until the wait ends and the user confirms again.
    pub fn schedule_btc_send(
        &self,
        to: &str,
        amount_text: &str,
    ) -> Result<BtcScheduledItem, UserError> {
        let sats = parse_btc(amount_text)?;
        self.with_wallet(|active| {
            self.with_btc(|side| {
                // Counted at a real rate, never a silent minimum (review of
                // B-3, L3); the send itself asks again when the wait ends.
                let (rate, _) = side.send_fee()?;
                // The price the schedule below holds its value at.
                let price_note = stale_price_note(&active.wallet);
                let s = self
                    .with_ltc_wallet(|others| {
                        active.wallet.schedule_btc_send(
                            &mut side.wallet,
                            others,
                            to.trim(),
                            keystead_btc::bitcoin::Amount::from_sat(sats),
                            rate,
                        )
                    })
                    .map_err(|e| say_priced(e, price_note.clone()))?;
                Ok(BtcScheduledItem {
                    id: s.id,
                    address: s.address,
                    amount: btc_text(s.amount_units),
                    ready_at: s.ready_at,
                    ready: false,
                    price_note,
                })
            })
        })
    }

    /// BTC payments waiting out their 24 hours.
    pub fn btc_scheduled(&self) -> Result<Vec<BtcScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .usd
                .scheduled
                .iter()
                .filter(|s| s.asset == BTC)
                .map(|s| BtcScheduledItem {
                    id: s.id,
                    address: s.address.clone(),
                    amount: btc_text(s.amount_units),
                    ready_at: s.ready_at,
                    ready: now >= s.ready_at && chain >= s.ready_at,
                    price_note: None,
                })
                .collect())
        })
    }

    /// Cancels a scheduled BTC payment.
    pub fn cancel_btc_scheduled(&self, id: u64) -> Result<(), UserError> {
        self.with_wallet(|active| active.wallet.usd_cancel_scheduled(id).map_err(say))
    }

    /// Builds a scheduled BTC payment whose wait is over (at most the
    /// amount scheduled), to confirm once more with
    /// [`AppCore::confirm_btc_send`].
    pub fn prepare_scheduled_btc_send(&self, id: u64) -> Result<BtcSendPreview, UserError> {
        self.with_wallet(|active| {
            self.with_btc(|side| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                side.pending_notes = SendNotes::default();
                let (rate, fee_guess) = side.send_fee()?;
                let note = stale_price_note(&active.wallet);
                let prepared = self
                    .with_ltc_wallet(|others| {
                        active
                            .wallet
                            .prepare_scheduled_btc_send(&mut side.wallet, others, id, rate)
                    })
                    .map_err(|e| say_priced(e, note))?;
                let lookalike_of = self.btc_lookalike(active, prepared.to());
                let mut preview = btc_preview(&prepared);
                preview.fee_note = fee_guess.clone();
                preview.lookalike_of = lookalike_of.clone();
                side.pending_notes = SendNotes {
                    fee_guess,
                    lookalike_of,
                };
                side.pending = Some(prepared);
                Ok(preview)
            })
        })
    }

    /// Speeds up an unconfirmed BTC payment of this wallet (RBF), at least
    /// a quarter more per vbyte, after the user approves the new fee. The
    /// payment must match this wallet's sealed record of it (review M5);
    /// the extra fee counts against the dollar limit.
    pub fn speed_up_btc_send(
        &self,
        approver: &dyn Approver,
        txid_text: &str,
    ) -> Result<String, UserError> {
        let txid: Txid = txid_text
            .trim()
            .parse()
            .map_err(|_| "That isn't a Bitcoin transaction id.".to_string())?;
        let (to, amount) = self
            .btc_send_record(Coin::Bitcoin, &txid)
            .ok_or("This wallet has no record of sending that payment, so it can't speed it up.")?;
        let (approval, bumped_txid) = self.with_wallet(|active| {
            self.with_btc(|side| {
                if let Some(old) = side.pending_bump.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                let tx = side
                    .wallet
                    .transaction(txid)
                    .ok_or("That payment isn't in this wallet.")?;
                let old_rate = old_fee_rate(&side.wallet, &tx);
                let rate = next_bump(old_rate).max(side.fee_rate());
                let note = stale_price_note(&active.wallet);
                let prepared = self
                    .with_ltc_wallet(|others| {
                        active.wallet.bump_btc_send(
                            &mut side.wallet,
                            others,
                            txid,
                            &to,
                            keystead_btc::bitcoin::Amount::from_sat(amount),
                            rate,
                        )
                    })
                    .map_err(|e| say_priced(e, note))?;
                let mut message = format!(
                    "Pay a higher network fee so {} BTC to\n{}\nconfirms sooner.\n\nNew \
                     network fee: {} BTC.\n\nThe payment itself doesn't change.",
                    btc_text(prepared.amount().to_sat()),
                    prepared.to(),
                    btc_text(prepared.fee().to_sat())
                );
                // The extra fee counts against the limit, at this price.
                if let Some(note) = prepared.counted_at().and_then(price_note) {
                    message.push_str("\n\n");
                    message.push_str(&note);
                }
                let approval = Approval {
                    title: "Speed up this payment".into(),
                    message,
                    accept: "Speed up".into(),
                };
                let id = prepared.txid();
                side.pending_bump = Some(prepared);
                Ok((approval, id))
            })
        })?;
        match self.ask(approver, &approval) {
            Ok(true) => {}
            // Turned down, or no dialog could be shown (another is open):
            // this speed-up's count back, and only this one's (L-2).
            answer => {
                self.drop_bump(&self.btc, bumped_txid);
                return Err(answer.err().unwrap_or_else(|| BTC_NOT_APPROVED.into()));
            }
        }
        self.with_wallet(|active| {
            self.with_btc(|side| {
                // Only the speed-up approved: another shown since stays,
                // counted, for its own answer (L-2).
                let prepared = side.take_bump(bumped_txid).ok_or(crate::NOT_SHOWN)?;
                let new_txid = prepared.txid();
                let waiting = match side.broadcast(prepared.tx()) {
                    Ok(()) => false,
                    Err(e) if broadcast_timed_out(&e) => true,
                    Err(e) => {
                        let _ = active.wallet.btc_not_sent(prepared);
                        return Err(e);
                    }
                };
                self.after_btc_broadcast(active, side, prepared, waiting, "Bitcoin");
                self.record_btc_send(Coin::Bitcoin, &active.wallet, new_txid, to.clone(), amount);
                Ok(new_txid.to_string())
            })
        })
    }

    /// BTC History: unconfirmed first, then newest.
    pub fn btc_history(&self, limit: u32) -> Result<Vec<BtcHistoryItem>, UserError> {
        self.with_btc(|side| {
            let ours: Vec<Txid> = self.btc_sent_txids(Coin::Bitcoin);
            Ok(side
                .wallet
                .transactions()
                .into_iter()
                .take(limit as usize)
                .map(|t| {
                    let (confirmations, time) = match t.status {
                        TxStatus::Confirmed {
                            block_time,
                            confirmations,
                            ..
                        } => (confirmations, Some(block_time)),
                        TxStatus::Unconfirmed { last_seen } => (0, last_seen),
                    };
                    BtcHistoryItem {
                        txid: t.txid.to_string(),
                        sent: btc_text(t.sent.to_sat()),
                        received: btc_text(t.received.to_sat()),
                        fee: t.fee.map(|f| btc_text(f.to_sat())),
                        confirmations,
                        time,
                        can_speed_up: confirmations == 0 && ours.contains(&t.txid),
                        confirming: t.confirming,
                    }
                })
                .collect())
        })
    }

    /// One background price refresh, at most every `REFRESH_SECS`, while
    /// Bitcoin and the price feed are on and the wallet is unlocked.
    /// Blocking (it asks exchanges over the internet): call it from a
    /// thread of its own. No lock is held while it asks.
    pub fn price_tick(&self) {
        let (btc_on, ltc_on, sol_on, eth_on, xmr_on) = (
            self.btc_gate().is_ok(),
            self.ltc_gate().is_ok(),
            self.sol_gate().is_ok(),
            self.eth_gate().is_ok(),
            self.xmr_gate().is_ok(),
        );
        if !btc_on && !ltc_on && !sol_on && !eth_on && !xmr_on {
            return;
        }
        // Not due yet: checked first, so the sealed safety file is read
        // once a refresh, not on every pass of the loop.
        let now = unix_now();
        let last = self.price_tried.load(std::sync::atomic::Ordering::Relaxed);
        if last != 0 && now.saturating_sub(last) < crate::price::REFRESH_SECS {
            return;
        }
        // Locked: no session, so `Err`; the feed switched off: `false`.
        let feed_on = self.with_wallet(|active| active.wallet.price_feed_on().map_err(say));
        if feed_on != Ok(true) {
            return;
        }
        self.price_tried
            .store(now, std::sync::atomic::Ordering::Relaxed);
        if btc_on {
            let (price, failed) = crate::price::fetch_usd(crate::price::SOURCES);
            self.note_failed_sources(&failed);
            match price {
                crate::price::Reading::Agreed(price) => self.observe_btc_price(price, now),
                crate::price::Reading::Disagree => {
                    self.activity
                        .push("Price sources disagree: no new Bitcoin price taken".to_string());
                    self.observe_btc_disagreement();
                }
                crate::price::Reading::TooFew => {}
            }
        }
        if ltc_on {
            let (price, failed) = crate::price::fetch_usd(crate::price::LTC_SOURCES);
            self.note_failed_sources(&failed);
            match price {
                crate::price::Reading::Agreed(price) => self.observe_ltc_price(price, now),
                crate::price::Reading::Disagree => {
                    self.activity
                        .push("Price sources disagree: no new Litecoin price taken".to_string());
                    self.observe_ltc_disagreement();
                }
                crate::price::Reading::TooFew => {}
            }
        }
        if sol_on {
            let (price, failed) = crate::price::fetch_usd(crate::price::SOL_SOURCES);
            self.note_failed_sources(&failed);
            match price {
                crate::price::Reading::Agreed(price) => self.observe_sol_price(price, now),
                crate::price::Reading::Disagree => {
                    self.activity
                        .push("Price sources disagree: no new SOL price taken".to_string());
                    self.observe_sol_disagreement();
                }
                crate::price::Reading::TooFew => {}
            }
        }
        if eth_on {
            let (price, failed) = crate::price::fetch_usd(crate::price::ETH_SOURCES);
            self.note_failed_sources(&failed);
            match price {
                crate::price::Reading::Agreed(price) => self.observe_eth_price(price, now),
                crate::price::Reading::Disagree => {
                    self.activity
                        .push("Price sources disagree: no new ETH price taken".to_string());
                    self.observe_eth_disagreement(keystead_wallet_core::wallet::ETH);
                }
                crate::price::Reading::TooFew => {}
            }
            let (price, failed) = crate::price::fetch_usd(crate::price::USDC_SOURCES);
            self.note_failed_sources(&failed);
            match price {
                crate::price::Reading::Agreed(price) => self.observe_usdc_price(price),
                crate::price::Reading::Disagree => {
                    self.activity
                        .push("Price sources disagree: no new USDC price taken".to_string());
                    self.observe_eth_disagreement(keystead_wallet_core::wallet::USDC);
                }
                crate::price::Reading::TooFew => {}
            }
        }
        if xmr_on {
            self.xmr_price_tick(now);
        }
    }

    /// XMR's price: Kraken, Bitfinex and KuCoin (ADR 0098 #14).
    fn xmr_price_tick(&self, now: u64) {
        let (price, failed) = crate::price::fetch_usd(crate::price::XMR_SOURCES);
        self.note_failed_sources(&failed);
        match price {
            crate::price::Reading::Agreed(price) => self.observe_xmr_price(price, now),
            crate::price::Reading::Disagree => {
                self.activity
                    .push("Price sources disagree: no new XMR price taken".to_string());
                self.observe_xmr_disagreement();
            }
            crate::price::Reading::TooFew => {}
        }
    }

    fn note_failed_sources(&self, failed: &[&'static str]) {
        if !failed.is_empty() {
            // Exchange names only: nothing about the wallet.
            self.activity.push(format!(
                "Price sources not answering: {}",
                failed.join(", ")
            ));
        }
    }

    /// The sources answered but disagreed: sends count at twice the highest
    /// recent price until they agree (ADR 0093).
    pub(crate) fn observe_btc_disagreement(&self) {
        let _ = self.with_wallet(|active| active.wallet.observe_usd_disagreement(BTC).map_err(say));
    }

    /// Takes an agreed BTC price (micro-dollars per coin) seen at `now`.
    pub(crate) fn observe_btc_price(&self, price: crate::price::MicroUsd, now: u64) {
        *lock(&self.btc_price) = Some((price, now));
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self
                .with_wallet(|active| active.wallet.observe_usd_price(BTC, per_coin).map_err(say));
        }
    }

    /// What can still be sent in BTC today, in dollars ("950.00"), or
    /// `None` without a limit.
    pub fn btc_left_today(&self) -> Result<Option<String>, UserError> {
        self.with_wallet(|active| {
            Ok(self
                .usd_left(&active.wallet)
                .map_err(say)?
                .map(|m| format!("{}.{:02}", m.0 / 1_000_000, (m.0 % 1_000_000) / 10_000)))
        })
    }

    /// The dollars left today as a send would see them: with the open
    /// Bitcoin and Litecoin wallets' histories (`btc`, then `ltc`; called
    /// with the session held). When a coin's spending can't be valued yet
    /// (no price), the figure falls back to this wallet's own record: a
    /// send then is refused anyway, and says why.
    pub(crate) fn usd_left(
        &self,
        wallet: &keystead_wallet_core::Wallet,
    ) -> Result<Option<MicroUsd>, WalletError> {
        let btc = lock(&self.btc);
        let ltc = lock(&self.ltc);
        let wallets: Vec<&BtcWallet> = btc
            .iter()
            .chain(ltc.iter())
            .map(|side| &side.wallet)
            .collect();
        wallet
            .usd_left_today_across(&wallets)
            .or_else(|_| wallet.usd_left_today(MicroUsd::ZERO))
    }

    /// [`AppCore::usd_left`] for a screen: `None` when a coin's light
    /// client is busy (its sync step holds the lock), instead of waiting
    /// for it with the session held, which kept every other screen waiting
    /// too (owner report on 0.2.2). Display only: a send counts through
    /// [`AppCore::usd_left`]'s locks, never this.
    pub(crate) fn usd_left_if_free(
        &self,
        wallet: &keystead_wallet_core::Wallet,
    ) -> Option<Result<Option<MicroUsd>, WalletError>> {
        fn free<T>(mutex: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
            match mutex.try_lock() {
                Ok(guard) => Some(guard),
                Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            }
        }
        // The same order as `usd_left`: `btc`, then `ltc`.
        let btc = free(&self.btc)?;
        let ltc = free(&self.ltc)?;
        let wallets: Vec<&BtcWallet> = btc
            .iter()
            .chain(ltc.iter())
            .map(|side| &side.wallet)
            .collect();
        Some(
            wallet
                .usd_left_today_across(&wallets)
                .or_else(|_| wallet.usd_left_today(MicroUsd::ZERO)),
        )
    }
}

/// The fee rate `tx` paid (sat per kwu), or the minimum when unknown.
pub(crate) fn old_fee_rate(wallet: &BtcWallet, tx: &Transaction) -> FeeRate {
    wallet
        .transactions()
        .iter()
        .find(|t| t.txid == tx.compute_txid())
        .and_then(|t| t.fee)
        .and_then(|fee| fee.div_by_weight_ceil(tx.weight()))
        .unwrap_or(MIN_FEE_RATE)
}

fn btc_preview(prepared: &PreparedBtcSend) -> BtcSendPreview {
    let amount = prepared.amount().to_sat();
    let fee = prepared.fee().to_sat();
    let vsize = prepared.tx().vsize() as u64;
    BtcSendPreview {
        address: prepared.to().to_string(),
        amount: btc_text(amount),
        fee: btc_text(fee),
        total: btc_text(amount.saturating_add(fee)),
        new_recipient: prepared.new_recipient(),
        needs_wait: false,
        fee_per_vbyte: shown_fee_rate(fee, vsize),
        high_fee: fee.saturating_mul(10) > amount,
        price_note: prepared.counted_at().and_then(price_note),
        fee_note: None,
        lookalike_of: None,
    }
}

/// A payment's fee rate in whole sat/vB, to the nearest. The fee is
/// charged on the weight estimated before signing, and a signature a byte
/// shorter rounds the vsize up across a boundary: at 2 sat/vB, 305 sats on
/// 153 vB. Rounding down said 1 for nearly every 2 sat/vB payment.
pub(crate) fn shown_fee_rate(fee: u64, vsize: u64) -> u64 {
    let vsize = vsize.max(1);
    fee.saturating_add(vsize / 2) / vsize
}

/// While the BTC price counts double (over an hour old, sources
/// disagreeing, or too little history), the plain words saying so (ADR
/// 0090 #12); `None` otherwise or when it was never seen.
pub(crate) fn stale_price_note(wallet: &keystead_wallet_core::Wallet) -> Option<String> {
    price_note(wallet.safety_state().ok()?.usd_price(BTC, unix_now())?)
}

/// A refusal in plain words. One over the daily limit also says when the
/// payment was counted at an old or doubled price, which may be why.
pub(crate) fn say_priced(e: WalletError, note: Option<String>) -> UserError {
    match (&e, note) {
        (WalletError::Safety(SafetyError::OverUsdLimit { .. }), Some(note)) => {
            format!("{e} {note}")
        }
        _ => say(e),
    }
}

/// Said wherever a send counted at twice an out-of-date price (ADR 0090
/// #12).
pub const OUT_OF_DATE_NOTE: &str =
    "Prices are out of date, so your daily limit counts at a safer rate until they update.";

/// Said wherever a send counted at twice the price because the sources
/// disagree (ADR 0093).
pub const DISAGREE_NOTE: &str =
    "Price sources disagree, so your daily limit counts at a safer rate until they agree.";

/// Said wherever a send counted at twice the price because the wallet has
/// had the coin's price for under 3 days (Block 2 A1-a).
pub const SHORT_HISTORY_NOTE: &str =
    "This wallet has only just started tracking this coin's price, so your daily limit counts at a safer rate for its first 3 days.";

/// [`stale_price_note`] for the price a payment was counted at.
pub(crate) fn price_note(price: UsdPrice) -> Option<String> {
    // Over an hour old (Block 2 A1-b; it was a day): counted at twice the
    // price (the owner's words).
    if price.is_out_of_date() {
        return Some(OUT_OF_DATE_NOTE.into());
    }
    if price.disputed {
        return Some(DISAGREE_NOTE.into());
    }
    if price.short_history {
        return Some(SHORT_HISTORY_NOTE.into());
    }
    None
}

/// `n` with a comma every three digits: 67123 → "67,123".
pub(crate) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The approval dialog for a BTC payment, from the signed payment itself.
fn btc_approval(prepared: &PreparedBtcSend, notes: &SendNotes) -> Approval {
    let amount = btc_text(prepared.amount().to_sat());
    let fee = btc_text(prepared.fee().to_sat());
    let total = btc_text(
        prepared
            .amount()
            .to_sat()
            .saturating_add(prepared.fee().to_sat()),
    );
    let mut lines = vec![
        format!("Send {amount} BTC to\n{}", prepared.to()),
        format!("Network fee: {fee} BTC. In all, {total} BTC leaves this wallet."),
    ];
    if let Some(guess) = &notes.fee_guess {
        lines.push(guess.clone());
    }
    if let Some(other) = &notes.lookalike_of {
        lines.push(format!(
            "Warning: this address looks like {other}, which this wallet has paid or saved, but \
             it is a different address. Check every character."
        ));
    } else if prepared.new_recipient() {
        lines.push("This wallet has never paid this address before. Check it.".into());
    }
    if let Some(note) = prepared.counted_at().and_then(price_note) {
        lines.push(note);
    }
    lines.push("Payments can't be undone.".into());
    Approval {
        title: "Approve this Bitcoin payment".into(),
        message: lines.join("\n\n"),
        accept: "Send".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.1.1's Update and restart panicked ("Cannot drop a runtime in a
    /// context where blocking is not allowed") closing Bitcoin from an
    /// async command. Both light clients now close inside async code, and
    /// still close normally outside it.
    #[test]
    fn light_clients_close_inside_async_code() {
        let outer = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        outer.block_on(async {
            tokio::spawn(async {
                drop(KyotoNet::new().unwrap());
                drop(crate::ltc::LtcNet::new().unwrap());
            })
            .await
            .unwrap();
        });
        drop(KyotoNet::new().unwrap());
        drop(crate::ltc::LtcNet::new().unwrap());
    }

    /// A task that never ends on its own (bip157's peer loop on a closed
    /// channel), counting its turns.
    fn spinner(
        turns: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let turns = std::sync::Arc::clone(turns);
        async move {
            loop {
                turns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tokio::task::yield_now().await;
            }
        }
    }

    /// Whether `turns` still moves, over a quarter of a second.
    fn still_turning(turns: &std::sync::atomic::AtomicU64) -> bool {
        use std::sync::atomic::Ordering;
        // Time for a shutdown in the background to reach the task.
        std::thread::sleep(Duration::from_millis(250));
        let before = turns.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(250));
        turns.load(Ordering::Relaxed) != before
    }

    /// The hang of 0.2.0: a dropped runtime takes its spinning tasks with
    /// it, and the drop never waits for them, inside async code or out.
    #[test]
    fn a_dropped_runtime_stops_its_tasks_without_waiting() {
        let turns = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let rt = OwnRuntime::new("test-own").unwrap();
        rt.handle().spawn(spinner(&turns));
        assert!(still_turning(&turns));
        let began = std::time::Instant::now();
        drop(rt);
        assert!(began.elapsed() < Duration::from_millis(200));
        assert!(!still_turning(&turns), "a task outlived its runtime");
    }

    /// Each rebuild of the Bitcoin light client starts it on a runtime of
    /// its own and drops the last one, so tasks the old client left behind
    /// (bip157's peer loops) end with it. Offline: the client's only peer
    /// is a local port nothing listens on.
    #[test]
    fn a_rebuilt_bitcoin_client_leaves_no_tasks_running() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let account = Bip84Account::from_seed(&[0x5a; 64], Network::Regtest).unwrap();
        let wallet = BtcWallet::open_in_memory(&account).unwrap();
        let source = || {
            let config = KyotoConfig {
                start: StartFrom::JustCreated,
                peers: vec![TrustedPeer::from_socket_addr(dead)],
                peers_only: true,
                required_peers: 1,
            };
            KyotoSource::new(&wallet, config).unwrap()
        };
        let mut net = KyotoNet::new().unwrap();
        net.start(source()).unwrap();
        let turns = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        net.spawn_on_client(spinner(&turns));
        assert!(still_turning(&turns));
        net.start(source()).unwrap();
        assert!(!still_turning(&turns), "the old client's task still runs");
        // And on drop, the last client's.
        let last = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        net.spawn_on_client(spinner(&last));
        assert!(still_turning(&last));
        drop(net);
        assert!(!still_turning(&last), "the last client's task still runs");
    }

    /// BTC review B-2, measured through the app's own code rather than the
    /// btc crate's harness: `BtcSide::step` over `KyotoNet` (its start
    /// choice, signet seed peers, required peers and 1.5 s budget), paced
    /// as the Tauri sync loop paces it (a step, then 2 s). A wallet that has
    /// never synced, from a throwaway, never-funded seed. Reports the time
    /// to the first wallet update. Ignored: it needs the internet.
    ///
    ///   cargo test -p keystead-wallet-app-core --lib live_signet_app_ -- --ignored --nocapture
    #[test]
    #[ignore = "needs the internet and signet peers"]
    fn live_signet_app_restore_first_update() {
        let account = Bip84Account::from_seed(&[0x6c; 64], Network::Testnet).unwrap();
        let mut side = BtcSide::open(None, &account, Box::new(KyotoNet::new().unwrap())).unwrap();
        let began = std::time::Instant::now();
        let limit = Duration::from_secs(40 * 60);
        let mut steps = 0u32;
        let mut delivered = None;
        while began.elapsed() < limit {
            steps += 1;
            if side.step(BTC_SYNC_BUDGET) {
                delivered = Some(began.elapsed());
                break;
            }
            if let Some(problem) = &side.problem {
                eprintln!("step {steps}: {problem}");
            }
            if steps.is_multiple_of(100) {
                eprintln!("{:?}: {steps} steps, no update yet", began.elapsed());
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        eprintln!(
            "app path: first update {delivered:?} after {steps} steps; tip {}; health {:?}",
            side.wallet.tip_height(),
            side.health
        );
        assert!(delivered.is_some(), "no wallet update within {limit:?}");
    }

    /// A network that records how each light client was started, and
    /// whose every sync delivers `tip` empty fake blocks.
    struct StartNet {
        starts: std::sync::Arc<std::sync::Mutex<Vec<StartFrom>>>,
        /// 0: a sync that never finishes.
        tip: u32,
        /// The headers it reports holding, if any.
        headers: std::sync::Arc<std::sync::Mutex<Option<u32>>>,
    }

    impl BtcNet for StartNet {
        fn rebuild(
            &mut self,
            _: &BtcWallet,
            _: &HtlcWatchList,
            start: StartFrom,
        ) -> Result<bool, UserError> {
            self.starts.lock().unwrap().push(start);
            Ok(false)
        }

        fn sync(
            &mut self,
            wallet: &mut BtcWallet,
            _: &mut HtlcWatchList,
            _: Duration,
        ) -> Result<Option<SyncHealth>, UserError> {
            if self.tip == 0 {
                return Ok(None);
            }
            let cp = wallet.checkpoint_at_or_below(wallet.tip_height());
            let update = keystead_btc::testing::chain(cp, self.tip, Vec::new(), Vec::new());
            wallet.apply_update(update).map_err(say)?;
            Ok(Some(SyncHealth::Ok))
        }

        fn broadcast(&mut self, _: &Transaction) -> Result<(), UserError> {
            Err("not in this test".into())
        }

        fn fee_estimate(&mut self) -> Result<FeeEstimate, UserError> {
            Err("not in this test".into())
        }

        fn progress(&mut self) -> Option<SyncProgress> {
            self.headers
                .lock()
                .unwrap()
                .map(|header_height| SyncProgress {
                    header_height,
                    filters_permille: 0,
                })
        }
    }

    fn side_for(seed: u8, tip: u32) -> (BtcSide, std::sync::Arc<std::sync::Mutex<Vec<StartFrom>>>) {
        let account = Bip84Account::from_seed(&[seed; 64], Network::Regtest).unwrap();
        let starts = std::sync::Arc::default();
        let net = StartNet {
            starts: std::sync::Arc::clone(&starts),
            tip,
            headers: std::sync::Arc::default(),
        };
        (
            BtcSide::open(None, &account, Box::new(net)).unwrap(),
            starts,
        )
    }

    fn sealed_in(dir: &Path, key: u8) -> SealedHistory {
        AtRest::from_seed(&[key; 64], "regtest")
            .history_file(dir, BTC_BIRTHDAY_FILE)
            .unwrap()
    }

    /// BTC review B-2 (b): words made in this session start at the tip
    /// (headers only), not as a restore; no address is given out until that
    /// first sync ends; a block 6 below its tip is recorded, sealed, as the
    /// birthday, which a later store for the same words scans from. Other
    /// words ignore the record.
    #[test]
    fn a_new_wallet_starts_at_the_tip_and_records_its_birthday() {
        let dir = tempfile::tempdir().unwrap();
        let (mut side, starts) = side_for(7, 50);
        side.plan_start(
            Some(std::time::Instant::now()),
            Some(sealed_in(dir.path(), 1)),
        );
        assert!(
            side.ready_for_addresses().is_err(),
            "no address before the first sync"
        );
        assert!(side.step(BTC_SYNC_BUDGET));
        assert_eq!(*starts.lock().unwrap(), vec![StartFrom::JustCreated]);
        assert!(side.ready_for_addresses().is_ok());
        let on_disk = std::fs::read(dir.path().join(BTC_BIRTHDAY_FILE)).unwrap();
        assert!(
            !String::from_utf8_lossy(&on_disk).contains("height"),
            "the record is sealed, not plain JSON"
        );

        // The same words, their store rebuilt (or set aside): from the birthday.
        let (mut again, starts) = side_for(7, 60);
        again.plan_start(None, Some(sealed_in(dir.path(), 1)));
        let at = keystead_btc::testing::block(44);
        assert_eq!(
            again.start_from(),
            StartFrom::RestoreFrom {
                height: 44,
                hash: at.hash
            }
        );
        assert!(again.ready_for_addresses().is_ok());
        assert!(again.step(BTC_SYNC_BUDGET));
        assert!(matches!(
            starts.lock().unwrap()[0],
            StartFrom::RestoreFrom { height: 44, .. }
        ));

        // Other words in the same folder: the record isn't theirs.
        let (mut other, _) = side_for(8, 50);
        other.plan_start(None, Some(sealed_in(dir.path(), 1)));
        assert_eq!(other.start_from(), StartFrom::Restore);
    }

    /// A planted or edited record can't move the scan past a payment: a
    /// plain file, or one sealed under another key, is set aside unread.
    #[test]
    fn a_planted_birthday_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (side, _) = side_for(7, 50);
        let planted = Birthday {
            account: side.wallet.account().master_fingerprint().to_string(),
            height: 40,
            hash: keystead_btc::testing::block(40).hash.to_string(),
        };
        std::fs::write(
            dir.path().join(BTC_BIRTHDAY_FILE),
            serde_json::to_vec(&planted).unwrap(),
        )
        .unwrap();
        let (mut side, _) = side_for(7, 50);
        side.plan_start(None, Some(sealed_in(dir.path(), 1)));
        assert_eq!(side.start_from(), StartFrom::Restore, "plain: not trusted");

        sealed_in(dir.path(), 2)
            .save(&serde_json::to_vec(&planted).unwrap())
            .unwrap();
        let (mut side, _) = side_for(7, 50);
        side.plan_start(None, Some(sealed_in(dir.path(), 1)));
        assert_eq!(
            side.start_from(),
            StartFrom::Restore,
            "another key: not trusted"
        );
    }

    /// A restore still scans the chain from the start, and gives an address
    /// at once (a restore watches every block from the start, so a payment
    /// to it meanwhile is found).
    #[test]
    fn a_restored_wallet_scans_from_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let (mut side, starts) = side_for(9, 50);
        side.plan_start(None, Some(sealed_in(dir.path(), 1)));
        assert!(side.ready_for_addresses().is_ok());
        assert!(side.step(BTC_SYNC_BUDGET));
        assert_eq!(*starts.lock().unwrap(), vec![StartFrom::Restore]);
        assert!(
            !dir.path().join(BTC_BIRTHDAY_FILE).exists(),
            "a restore records no birthday"
        );
    }

    /// Words made in an earlier session whose first sync never finished:
    /// nothing says they are unused now, so the chain is scanned.
    #[test]
    fn new_words_never_synced_scan_in_a_later_session() {
        let dir = tempfile::tempdir().unwrap();
        let (mut first, starts) = side_for(10, 50);
        first.plan_start(
            Some(std::time::Instant::now()),
            Some(sealed_in(dir.path(), 1)),
        );
        assert_eq!(first.start_from(), StartFrom::JustCreated);
        drop(first);
        assert!(starts.lock().unwrap().is_empty());
        let (mut later, _) = side_for(10, 50);
        later.plan_start(None, Some(sealed_in(dir.path(), 1)));
        assert_eq!(later.start_from(), StartFrom::Restore);
    }

    /// Words made more than [`NEW_WORDS_WINDOW`] ago are scanned for; and a
    /// new wallet's first sync still unfinished when the window ends starts
    /// over as a scan, giving addresses as a restore does.
    #[test]
    fn the_new_wallet_start_holds_only_within_its_window() {
        let now = std::time::Instant::now();
        let (mut late, _) = side_for(11, 50);
        late.plan_start(
            now.checked_sub(NEW_WORDS_WINDOW + Duration::from_secs(1)),
            None,
        );
        assert_eq!(late.start_from(), StartFrom::Restore);

        let (mut slow, starts) = side_for(12, 0);
        slow.plan_start(
            now.checked_sub(NEW_WORDS_WINDOW - Duration::from_millis(300)),
            None,
        );
        assert!(!slow.step(BTC_SYNC_BUDGET));
        assert!(slow.ready_for_addresses().is_err());
        std::thread::sleep(Duration::from_millis(400));
        assert!(!slow.step(BTC_SYNC_BUDGET));
        assert_eq!(
            *starts.lock().unwrap(),
            vec![StartFrom::JustCreated, StartFrom::Restore]
        );
        assert!(slow.ready_for_addresses().is_ok());
    }

    /// Receive's "getting ready" note: shown only while a new wallet's
    /// first sync runs, never for a restore, gone once it ends.
    #[test]
    fn getting_ready_shows_only_during_a_new_wallets_first_sync() {
        let (mut restored, _) = side_for(13, 50);
        restored.plan_start(None, None);
        assert_eq!(restored.getting_ready(), None);

        let (mut new, _) = side_for(14, 50);
        new.plan_start(Some(std::time::Instant::now()), None);
        let ready = new.getting_ready().expect("shown before the first sync");
        // Regtest: no tip to estimate; the measured guess for the time.
        assert_eq!((ready.checked, ready.of_about), (0, 0));
        assert!(ready.secs_left >= 5 && ready.secs_left <= 60, "{ready:?}");
        assert!(new.step(BTC_SYNC_BUDGET));
        assert_eq!(new.getting_ready(), None);
    }

    /// The time left follows the pace measured since Receive first asked,
    /// counted on signet from genesis to about its tip, and never reads 0.
    #[test]
    fn getting_ready_paces_by_the_headers_it_sees() {
        let account = Bip84Account::from_seed(&[15; 64], Network::Testnet).unwrap();
        let headers = std::sync::Arc::new(std::sync::Mutex::new(Some(100_000)));
        let net = StartNet {
            starts: std::sync::Arc::default(),
            tip: 0,
            headers: std::sync::Arc::clone(&headers),
        };
        let mut side = BtcSide::open(None, &account, Box::new(net)).unwrap();
        side.plan_start(Some(std::time::Instant::now()), None);
        let first = side.getting_ready().unwrap();
        assert_eq!(first.checked, 100_000);
        assert!(first.of_about >= 333_356, "{first:?}");
        assert_eq!(first.secs_left, 60, "no pace yet: the measured guess");
        // 10 s later, 100,000 more headers: about the rest at that pace.
        side.ready_since = Some((std::time::Instant::now() - Duration::from_secs(10), 100_000));
        *headers.lock().unwrap() = Some(200_000);
        let paced = side.getting_ready().unwrap();
        assert_eq!(paced.checked, 200_000);
        let expect = u64::from(paced.of_about - 200_000) * 10 / 100_000;
        assert!(
            u64::from(paced.secs_left).abs_diff(expect.max(5)) <= 1,
            "{paced:?} vs {expect}"
        );
        // Nearly done: never "0 left" while it runs.
        *headers.lock().unwrap() = Some(paced.of_about);
        assert_eq!(side.getting_ready().unwrap().secs_left, 5);
    }

    #[test]
    fn about_tip_counts_ten_minute_blocks_from_a_known_tip() {
        assert_eq!(
            about_tip(BitcoinNetwork::Signet, 1_796_179_172),
            Some(333_356)
        );
        assert_eq!(
            about_tip(BitcoinNetwork::Signet, 1_796_179_172 + 6_000),
            Some(333_366)
        );
        assert_eq!(
            about_tip(BitcoinNetwork::Bitcoin, 1_796_179_992 + 600),
            Some(978_419)
        );
        assert_eq!(about_tip(BitcoinNetwork::Regtest, 1_796_179_992), None);
    }

    /// Review of B-4, L4: an upper-case payee (as QR codes often carry)
    /// still matches a lower-case address paid before; the payee itself
    /// never does.
    #[test]
    fn look_alikes_match_in_either_case() {
        let paid = "bcrt1qlff7tuuwffzd0jl8zg7nmhah4j0sje7az4qpqa".to_string();
        let near = "BCRT1QLFF7TUUWFFZD0JL8ZG7NXHAH4J0SJE7AZ4QPQA";
        assert_eq!(
            lookalike_among(near, vec![paid.clone()]),
            Some(paid.clone())
        );
        assert_eq!(lookalike_among(&paid.to_uppercase(), vec![paid]), None);
    }

    /// BTC review B-10: a named node is said beside the sync state.
    #[test]
    fn a_named_node_is_said() {
        let var = "KEYSTEAD_TEST_B10_PEER";
        std::env::remove_var(var);
        assert_eq!(named_peer_words(var, "Bitcoin"), None);
        std::env::set_var(var, " 1.2.3.4:8333 ");
        let words = named_peer_words(var, "Bitcoin").unwrap();
        assert!(
            words.contains("Using only the Bitcoin node at 1.2.3.4:8333"),
            "{words}"
        );
        std::env::remove_var(var);
    }

    /// A typo would drop the seed silently: every one parses.
    #[test]
    fn every_signet_seed_peer_parses() {
        assert_eq!(signet_seed_peers().len(), SIGNET_SEED_PEERS.len());
    }

    /// Settings files from before the switch moved to the sealed safety
    /// file still load; their `price_feed` is ignored (ADR 0090 #12).
    #[test]
    fn an_old_settings_file_with_the_price_feed_loads() {
        let old: BtcSettings =
            serde_json::from_str(r#"{"enabled":true,"price_feed":false,"keep_in_tray":true}"#)
                .unwrap();
        assert_eq!(
            old,
            BtcSettings {
                enabled: true,
                keep_in_tray: true
            }
        );
    }

    /// ADR 0090 #12, Block 2 A1: a price over an hour old, disputed, or
    /// with too little history is said; a fresh, agreed one isn't.
    #[test]
    fn a_stale_price_is_said_in_plain_words() {
        let per_coin = 67_123_450_000;
        let at = |age_secs| UsdPrice {
            per_coin,
            age_secs,
            highest: per_coin,
            disputed: false,
            floor: 0,
            short_history: false,
        };
        assert_eq!(price_note(at(3_600)), None);
        // Over an hour old: the out-of-date words (it was a day).
        assert_eq!(price_note(at(3_601)).as_deref(), Some(OUT_OF_DATE_NOTE));
        // Sources disagreeing (ADR 0093): said even while fresh.
        let disputed = UsdPrice {
            disputed: true,
            ..at(60)
        };
        assert_eq!(price_note(disputed).as_deref(), Some(DISAGREE_NOTE));
        let new = UsdPrice {
            short_history: true,
            ..at(60)
        };
        assert_eq!(price_note(new).as_deref(), Some(SHORT_HISTORY_NOTE));
        // A refusal over the daily limit carries the note; others don't.
        let over = say_priced(
            WalletError::Safety(SafetyError::OverUsdLimit {
                left: MicroUsd::dollars(300),
            }),
            Some(OUT_OF_DATE_NOTE.into()),
        );
        assert!(
            over.contains("about $300") && over.ends_with(OUT_OF_DATE_NOTE),
            "{over}"
        );
        assert_eq!(
            say_priced(
                WalletError::Safety(SafetyError::NotSynced),
                Some(OUT_OF_DATE_NOTE.into())
            ),
            SafetyError::NotSynced.to_string()
        );
    }
}
