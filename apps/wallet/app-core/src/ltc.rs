//! Litecoin in the wallet app (phase 8 L4; ADR 0092): the Litecoin wallet
//! beside the KSTD one, on the same footing as Bitcoin's (`btc.rs`).
//!
//! - **Off unless chosen, and not on mainnet until its switch is on**
//!   (`keystead_btc::LTC_MAINNET_ENABLED`, a mainnet gate: after the owner's
//!   mainnet dust tests): it runs on Litecoin's testnet or regtest, when
//!   turned on in Advanced settings or with `KEYSTEAD_LTC=1`.
//! - **Keys:** the Litecoin wallet file (`ltc.db`) holds public data only;
//!   every signature is made by `wallet-core` after its spending-safety
//!   sign-off, counted as litecoin at litecoin's own price.
//! - **Sync:** Keystead's own compact-filter light client
//!   (`keystead_btc::ltc_sync`), from a checkpoint shipped with each
//!   release; a restore looks back to SegWit's activation (2017). Its
//!   header chain is kept between runs in `ltc-headers.sealed`, sealed with
//!   the wallet's at-rest key ([`SealedHeaders`]). Regtest needs
//!   `KEYSTEAD_LTC_PEER=host:port` (a local
//!   `litecoind -regtest -blockfilterindex -peerblockfilters`).
//! - **Swaps:** KSTD<->LTC, run by `swaps.rs` as KSTD<->BTC is: the light
//!   client follows each open swap's Litecoin contracts with the wallet,
//!   and an open Litecoin swap keeps Litecoin running whatever the setting
//!   says (as Bitcoin's does).
//! - **Speed-ups** (ADR 0117 #2): an unconfirmed payment of this wallet's
//!   is replaced at a higher fee (RBF), by Bitcoin's rules and code: only
//!   a payment matching this wallet's sealed record of it (kept apart from
//!   Bitcoin's), the extra fee counted at litecoin's price.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use keystead_btc::bitcoin::Txid;
use keystead_btc::bitcoin::{FeeRate, Transaction};
use keystead_btc::ltc_sync::{release_checkpoint, HeaderStore, LitecoinSource, LtcConfig};
use keystead_btc::{
    estimate_fee, next_bump, sync_once_watching, BtcWallet, Coin, FeeEstimate, HtlcWatchList,
    LitecoinNetwork, MempoolWatch, StartFrom, SyncError, SyncHealth, TxStatus,
};
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::at_rest::{Loaded, SealedHistory};
use keystead_wallet_core::safety::SafetyError;
use keystead_wallet_core::wallet::{PreparedBtcSend, LTC};
use keystead_wallet_core::WalletError;
use serde::{Deserialize, Serialize};

use crate::btc::{
    btc_text, old_fee_rate, parse_coin, price_note, say_priced, BtcHistoryItem, BtcNet,
    BtcScheduledItem, BtcSendPreview, BtcSide, BtcStatus, SendNotes,
};
use crate::{qr_modules, say, AppCore, Approval, Approver, ReceiveInfo, UserError};

/// The Litecoin setting, beside the wallet. Not secret.
pub const LTC_SETTINGS_FILE: &str = "ltc.json";
/// BDK's own store for the Litecoin wallet: public data only.
pub const LTC_DB_FILE: &str = "ltc.db";
/// The light client's header chain, kept between runs (before mainnet).
pub const LTC_HEADERS_FILE: &str = "ltc-headers.sealed";
/// How long one background pass may wait on the light client.
pub const LTC_SYNC_BUDGET: Duration = Duration::from_millis(1_500);
const FEE_TIMEOUT: Duration = Duration::from_secs(60);
const BROADCAST_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a restore that stopped as stuck waits before a new client
/// tries again: 1, 5, then 30 minutes each time after (LTC review,
/// R-1), so peers that keep leading it off can't keep it busy.
const STUCK_PAUSES: [Duration; 3] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(30 * 60),
];
/// Said while Litecoin can't sync because this computer's clock looks
/// wrong (LTC review, R-2).
pub const LTC_CLOCK_WRONG: &str = "Your computer's clock looks wrong, so Litecoin can't sync \
     until it's right. Check this computer's date and time.";

/// The Advanced setting for Litecoin.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LtcSettings {
    /// Litecoin in this wallet (test networks only). Off by default.
    #[serde(default)]
    pub enabled: bool,
}

impl LtcSettings {
    pub(crate) fn load(wallet_dir: &Path) -> Self {
        std::fs::read(wallet_dir.join(LTC_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, wallet_dir: &Path) -> Result<(), UserError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(say)?;
        std::fs::write(wallet_dir.join(LTC_SETTINGS_FILE), bytes)
            .map_err(|_| "Could not save the Litecoin setting.".to_string())
    }
}

/// Whether Litecoin may run: on mainnet only once its switch is on
/// (`keystead_btc::LTC_MAINNET_ENABLED`); then, or on a test network, when
/// the setting or `KEYSTEAD_LTC=1` turns it on.
pub fn ltc_allowed(
    network: Network,
    settings: &LtcSettings,
    env_on: bool,
) -> Result<(), UserError> {
    if keystead_btc::ltc_network_for(network).is_err() {
        return Err(
            "Litecoin isn't available on the main network yet: it waits for a separate \
             review and a test-network run."
                .into(),
        );
    }
    if !(settings.enabled || env_on) {
        return Err("Litecoin is off. You can turn it on in Settings, under Advanced.".into());
    }
    Ok(())
}

fn env_on() -> bool {
    std::env::var("KEYSTEAD_LTC").is_ok_and(|v| v == "1")
}

/// `keystead-btc` speaks of Bitcoin; for a Litecoin wallet, say Litecoin.
/// A message that already names Litecoin (an address check telling the
/// two coins apart) is left as it is.
pub(crate) fn as_litecoin(text: impl ToString) -> UserError {
    let text = text.to_string();
    if text.contains("Litecoin") || text.contains("litecoin") {
        return text;
    }
    text.replace("Bitcoin", "Litecoin")
        .replace("bitcoin", "litecoin")
        .replace(" BTC", " LTC")
        .replace("sat/vB", "lit/vB")
}

/// `KEYSTEAD_LTC_PEER` (host:port), a Litecoin node to use alone.
fn named_peer() -> Option<Result<SocketAddr, UserError>> {
    let text = std::env::var("KEYSTEAD_LTC_PEER").ok()?;
    Some(
        text.trim()
            .parse::<SocketAddr>()
            .map_err(|_| "KEYSTEAD_LTC_PEER must be an address like 127.0.0.1:19444".to_string()),
    )
}

/// The light client's header chain kept in a file sealed with the wallet's
/// at-rest key. The headers are public; it is sealed so a
/// planted file can't be read as ours (`keystead_btc::ltc_sync::store`
/// explains why that matters), as Bitcoin's birthday record is (BTC review
/// B-2). Sealed from the start: a plain or damaged file is set aside.
pub(crate) struct SealedHeaders(SealedHistory);

impl std::fmt::Debug for SealedHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SealedHeaders")
    }
}

impl HeaderStore for SealedHeaders {
    fn load(&self) -> Option<Vec<u8>> {
        match self.0.load(true) {
            Ok(Loaded::Contents(bytes)) => Some(bytes.to_vec()),
            _ => None,
        }
    }

    fn save(&self, bytes: &[u8]) {
        // A failed save costs only the next start's time.
        let _ = self.0.save(bytes);
    }

    fn set_aside(&self) {
        let _ = self.0.set_aside_damaged();
    }
}

/// The Litecoin light client, on a runtime of its own.
pub(crate) struct LtcNet {
    runtime: crate::btc::OwnRuntime,
    source: Option<LitecoinSource>,
    /// Where its header chain is kept (none in memory).
    headers: Option<Arc<dyn HeaderStore>>,
    /// A restore that kept starting over (LTC review, R-1): how many
    /// clients in a row stopped as stuck, and when the next may start.
    /// Kept here, across the app's rebuilds of the client, so each stop
    /// pauses longer instead of starting again at once.
    stuck: Stuck,
    /// Built with the client, for the wallet's network (ADR 0117, mempool watch).
    mempool: MempoolWatch,
}

/// Restores stopped as stuck in a row, and the pause they bring.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Stuck {
    times: u32,
    until: Option<std::time::Instant>,
}

impl Stuck {
    /// A client stopped as stuck at `now`: the next waits longer.
    pub(crate) fn note(&mut self, now: std::time::Instant) {
        let pause = STUCK_PAUSES[(self.times as usize).min(STUCK_PAUSES.len() - 1)];
        self.times = self.times.saturating_add(1);
        self.until = now.checked_add(pause);
    }

    /// Synced: the next stop starts from the shortest pause again.
    fn clear(&mut self) {
        *self = Stuck::default();
    }

    /// How long until a new client may start, if it must still wait.
    fn left(&self, now: std::time::Instant) -> Option<Duration> {
        let until = self.until?;
        (until > now).then(|| until - now)
    }
}

impl LtcNet {
    pub(crate) fn new() -> Result<Self, UserError> {
        let runtime = crate::btc::OwnRuntime::new("keystead-ltc")
            .map_err(|_| "The Litecoin light client could not start.".to_string())?;
        Ok(LtcNet {
            runtime,
            source: None,
            headers: None,
            stuck: Stuck::default(),
            mempool: MempoolWatch::empty(),
        })
    }

    fn source(&mut self) -> Result<&mut LitecoinSource, UserError> {
        self.source
            .as_mut()
            .ok_or_else(|| "The Litecoin light client isn't running.".to_string())
    }
}

impl BtcNet for LtcNet {
    fn rebuild(
        &mut self,
        wallet: &BtcWallet,
        watch: &HtlcWatchList,
        start: StartFrom,
    ) -> Result<bool, UserError> {
        // A restore that stopped as stuck waits out its pause (R-1),
        // unless the user named their own node.
        if named_peer().is_none() {
            if let Some(left) = self.stuck.left(std::time::Instant::now()) {
                let minutes = left.as_secs().div_ceil(60).max(1);
                return Err(format!(
                    "Litecoin peers kept sending history that doesn't check out, so the restore \
                     is paused. Keystead tries again in {minutes} minute{}; using your own \
                     Litecoin node (Advanced mode) is safest.",
                    if minutes == 1 { "" } else { "s" }
                ));
            }
        }
        if let Some(mut old) = self.source.take() {
            old.shutdown();
        }
        let network = LitecoinNetwork::for_keystead(wallet.account().network());
        if self.mempool.is_empty() {
            self.mempool =
                crate::mempool_watch::sources(crate::mempool_watch::Chain::Litecoin(network));
        }
        let mut config = LtcConfig::for_network(network, start);
        config.header_store = self.headers.clone();
        match named_peer() {
            Some(peer) => {
                config.peers = vec![peer?];
                config.peers_only = true;
                config.required_peers = 1;
            }
            None if network == LitecoinNetwork::Regtest => {
                return Err("Litecoin on regtest needs a local node: set \
                     KEYSTEAD_LTC_PEER=127.0.0.1:19444."
                    .into())
            }
            None => {}
        }
        // As Bitcoin's: the swap contracts join once the wallet has synced
        // (a restore or a new wallet's first sync runs alone).
        let watching = start == StartFrom::LastSync && !watch.is_empty();
        let mut source = if watching {
            LitecoinSource::new_watching(wallet, watch, config)
        } else {
            LitecoinSource::new(wallet, config)
        }
        .map_err(as_litecoin)?;
        {
            let _inside = self.runtime.enter();
            source.start();
        }
        self.source = Some(source);
        Ok(watching)
    }

    fn sync(
        &mut self,
        wallet: &mut BtcWallet,
        watch: &mut HtlcWatchList,
        budget: Duration,
    ) -> Result<Option<SyncHealth>, UserError> {
        let runtime = self.runtime.handle().clone();
        let source = self.source()?;
        // Cancelling on the budget loses nothing: the client keeps what it
        // found and hands it over at the next call.
        match runtime.block_on(async {
            tokio::time::timeout(budget, sync_once_watching(wallet, watch, source)).await
        }) {
            Ok(Ok(health)) => {
                self.stuck.clear();
                Ok(Some(health))
            }
            Ok(Err(e)) => {
                if matches!(e, SyncError::RestoreStuck) {
                    self.stuck.note(std::time::Instant::now());
                }
                Err(as_litecoin(e))
            }
            Err(_) => Ok(None),
        }
    }

    fn broadcast(&mut self, tx: &Transaction) -> Result<(), UserError> {
        let runtime = self.runtime.handle().clone();
        let source = self.source()?;
        match runtime.block_on(async {
            tokio::time::timeout(
                BROADCAST_TIMEOUT,
                keystead_btc::ChainSource::broadcast(source, tx),
            )
            .await
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(as_litecoin(e)),
            // Not "try again" (BTC review B-1): the client sends it anyway.
            Err(_) => Err(format!(
                "No Litecoin peer {}; it is kept and offered to peers as they connect.",
                crate::btc::BROADCAST_TIMED_OUT
            )),
        }
    }

    fn offer(&mut self, tx: &Transaction) {
        if let Some(source) = &self.source {
            source.offer(tx);
        }
    }

    fn use_header_store(&mut self, store: Arc<dyn HeaderStore>) {
        self.headers = Some(store);
    }

    fn fee_estimate(&mut self) -> Result<FeeEstimate, UserError> {
        let runtime = self.runtime.handle().clone();
        let source = self.source()?;
        runtime
            .block_on(async { tokio::time::timeout(FEE_TIMEOUT, estimate_fee(source)).await })
            .map_err(|_| "The Litecoin fee estimate took too long.".to_string())?
            .map_err(as_litecoin)
    }

    fn restoring(&self) -> Option<crate::btc::Restoring> {
        let (block, of) = self.source.as_ref()?.restoring()?;
        Some(crate::btc::Restoring { block, of })
    }

    fn clock_wrong(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(LitecoinSource::clock_wrong)
    }

    fn mempool(&self) -> &MempoolWatch {
        &self.mempool
    }
}

impl Drop for LtcNet {
    fn drop(&mut self) {
        if let Some(mut source) = self.source.take() {
            source.shutdown();
        }
    }
}

/// Refusing to switch Litecoin off mid-swap.
pub const LTC_OFF_MID_SWAP: &str =
    "Litecoin can't be turned off while a Litecoin swap is open: Keystead needs it to collect or \
     refund your coins. Turn it off once every swap says Done.";

const LTC_NOT_APPROVED: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";

impl AppCore {
    pub fn ltc_settings(&self) -> LtcSettings {
        LtcSettings::load(&self.wallet_dir)
    }

    /// Saves the Litecoin setting, opening or closing the Litecoin wallet
    /// at once if this wallet is unlocked. Turning it on is refused on
    /// mainnet. Turning it off needs the password, as for Bitcoin (owner,
    /// 2026-11-26: a page or a slip mustn't switch off a coin swaps use),
    /// and is refused while a Litecoin swap is open (Keystead needs
    /// Litecoin to collect or refund it); an open Litecoin swap keeps it
    /// running whatever the setting says ([`Self::ltc_gate`]).
    pub fn set_ltc_settings(
        &self,
        settings: LtcSettings,
        password: Option<&str>,
    ) -> Result<LtcSettings, UserError> {
        if settings.enabled {
            ltc_allowed(self.network, &settings, false)?;
        }
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        if self.ltc_settings().enabled && !settings.enabled {
            // Unlocked first: a locked wallet's swap records aren't loaded.
            self.with_wallet(|_| Ok(()))?;
            // Argon2 outside the session lock, as for Bitcoin; the phrase
            // is wiped on drop.
            keystead_wallet_core::Wallet::recovery_phrase(
                &self.wallet_dir,
                self.network,
                password.unwrap_or(""),
            )
            .map_err(|e| crate::btc::off_password_error("Litecoin", e, password.is_some()))?;
            if self.open_swap_count_of(crate::swaps::Asset::Ltc) > 0 {
                return Err(LTC_OFF_MID_SWAP.into());
            }
        }
        settings.save(&self.wallet_dir)?;
        if self.ltc_gate().is_ok() {
            self.open_ltc();
        } else {
            *lock(&self.ltc) = None;
        }
        Ok(settings)
    }

    /// Litecoin may run now, or the plain reason it can't. An open Litecoin
    /// swap keeps it running on a test network whatever the setting says,
    /// as for Bitcoin: the watcher follows the swap records, not the
    /// switch. Never call it holding `swaps` (it counts the open ones).
    pub(crate) fn ltc_gate(&self) -> Result<(), UserError> {
        match ltc_allowed(self.network, &self.ltc_settings(), env_on()) {
            Err(_)
                if keystead_btc::ltc_network_for(self.network).is_ok()
                    && self.open_swap_count_of(crate::swaps::Asset::Ltc) > 0 =>
            {
                Ok(())
            }
            gate => gate,
        }
    }

    /// Opens the Litecoin wallet for the unlocked wallet, if Litecoin is
    /// on. Logged, never fatal.
    pub(crate) fn open_ltc(&self) {
        if self.ltc_gate().is_err() || lock(&self.ltc).is_some() {
            return;
        }
        let opened = self.with_wallet(|active| {
            Ok((
                active.wallet.ltc_account().map_err(say)?,
                active.wallet.at_rest().clone(),
                active.wallet.history_sealed(),
            ))
        });
        let Ok((account, at_rest, sealed)) = opened else {
            return;
        };
        let mut net = match (lock(&self.ltc_net))() {
            Ok(net) => net,
            Err(e) => {
                self.activity.push(format!("Litecoin could not start: {e}"));
                return;
            }
        };
        let in_memory = self
            .btc_in_memory
            .load(std::sync::atomic::Ordering::Relaxed);
        if !in_memory {
            // Without it, headers are fetched again from the checkpoint.
            if let Ok(file) = at_rest.history_file(&self.wallet_dir, LTC_HEADERS_FILE) {
                net.use_header_store(Arc::new(SealedHeaders(file)));
            }
        }
        let path = (!in_memory).then(|| self.wallet_dir.join(LTC_DB_FILE));
        let store = path.as_deref().map(|p| (p, &at_rest, sealed));
        match BtcSide::open(store, &account, net) {
            Ok(mut side) => {
                self.keypay_keep_apart(crate::keypay::PayCoin::Ltc, &mut side);
                *lock(&self.ltc) = Some(side);
                self.activity.push("Litecoin wallet opened");
                // A fresh side watches nothing: every open Litecoin swap's
                // contracts go back on its list.
                self.register_open_swaps();
            }
            Err(e) => self
                .activity
                .push(format!("Litecoin could not start: {}", as_litecoin(e))),
        }
    }

    /// Tests: a fake Litecoin network, and the wallet in memory.
    #[cfg(test)]
    pub(crate) fn use_ltc_net(&self, factory: crate::btc::BtcNetFactory) {
        *lock(&self.ltc_net) = factory;
        self.btc_in_memory
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Runs `f` with the user's Litecoin wallet (if open) as the other
    /// coins' wallets, for a Bitcoin sign-off's history floor (review of
    /// L4, M1). Called with `btc` held: the lock order is `btc`, then `ltc`.
    pub(crate) fn with_ltc_wallet<T>(&self, f: impl FnOnce(&[&BtcWallet]) -> T) -> T {
        let ltc = lock(&self.ltc);
        let others: Vec<&BtcWallet> = ltc.as_ref().map(|s| &s.wallet).into_iter().collect();
        f(&others)
    }

    /// [`AppCore::with_ltc`], with the Bitcoin wallet (if open) as the
    /// other coins' wallets for the sign-off's history floor. `btc` is
    /// taken first, keeping the lock order.
    fn with_ltc_and_btc<T>(
        &self,
        action: impl FnOnce(&mut BtcSide, &[&BtcWallet]) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let btc = lock(&self.btc);
        let others: Vec<&BtcWallet> = btc.as_ref().map(|s| &s.wallet).into_iter().collect();
        self.with_ltc(|side| action(side, &others))
    }

    pub(crate) fn with_ltc<T>(
        &self,
        action: impl FnOnce(&mut BtcSide) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        self.ltc_gate()?;
        let mut ltc = lock(&self.ltc);
        let side = ltc
            .as_mut()
            .ok_or_else(|| "The Litecoin wallet opens when this wallet is unlocked.".to_string())?;
        action(side)
    }

    /// One background pass of the Litecoin light client.
    pub fn ltc_sync(&self) {
        if self.ltc_gate().is_err() {
            return;
        }
        if let Some(side) = lock(&self.ltc).as_mut() {
            side.step(LTC_SYNC_BUDGET);
        }
    }

    pub fn ltc_status(&self) -> BtcStatus {
        let network = match LitecoinNetwork::for_keystead(self.network) {
            LitecoinNetwork::Mainnet => "litecoin",
            LitecoinNetwork::Testnet => "testnet",
            LitecoinNetwork::Regtest => "regtest",
        }
        .to_string();
        let (price_usd, price_fresh) =
            crate::price::shown_price(self.network, *lock(&self.ltc_price), unix_now());
        let mut status = BtcStatus {
            available: keystead_btc::ltc_network_for(self.network).is_ok(),
            enabled: self.ltc_gate().is_ok(),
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
            sync_words: "Litecoin is off.".into(),
            restoring: None,
            price_usd,
            price_fresh,
            network,
        };
        if !status.enabled {
            return status;
        }
        let ltc = lock(&self.ltc);
        let Some(side) = ltc.as_ref() else {
            status.sync_words = "The Litecoin wallet opens when this wallet is unlocked.".into();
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
        status.restoring = side.restoring();
        (status.sync, status.sync_words) = match (side.shown_health(), &side.problem) {
            // Nothing syncs until the clock is right (LTC review, R-2).
            _ if side.clock_wrong() => ("problem", LTC_CLOCK_WRONG.to_string()),
            (Some(SyncHealth::PeersDisagree), _) => (
                "peers_disagree",
                "Litecoin peers disagree: your LTC balance may be incomplete. Using your own \
                 Litecoin node is safest."
                    .to_string(),
            ),
            (_, Some(problem)) => ("problem", format!("Litecoin isn't syncing: {problem}")),
            // A restore from before the release checkpoint: it can take an
            // hour, so it says how far it has got (LTC review, M-4).
            (None, None) => match status.restoring {
                Some(r) => ("starting", restoring_words(r)),
                None => (
                    "starting",
                    "Connecting to the Litecoin network…".to_string(),
                ),
            },
            (Some(SyncHealth::Ok), None) => ("ok", ltc_ok_words(self.network)),
        };
        if let Some(words) = crate::btc::named_peer_words("KEYSTEAD_LTC_PEER", "Litecoin") {
            status.sync_words.push_str(&words);
        }
        status
    }

    /// An address to receive LTC at, with its QR code.
    pub fn ltc_receive(&self) -> Result<ReceiveInfo, UserError> {
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        let address =
            self.with_ltc(|side| side.wallet.receive_address_text().map_err(as_litecoin))?;
        let qr = qr_modules(&address)?;
        Ok(ReceiveInfo { address, qr })
    }

    fn ltc_rate(
        side: &mut BtcSide,
        chosen: Option<u64>,
    ) -> Result<(FeeRate, Option<String>), UserError> {
        match chosen {
            Some(rate) => u32::try_from(rate)
                .ok()
                .filter(|r| (1..=1_000).contains(r))
                .map(|r| (FeeRate::from_sat_per_vb_u32(r), None))
                .ok_or_else(|| "The fee must be between 1 and 1000 lit/vB.".to_string()),
            // Never a silent minimum (BTC review B-3), as Bitcoin's.
            None => side.send_fee(),
        }
    }

    /// Builds an LTC payment under the spending-safety rules. Nothing is
    /// sent until [`AppCore::confirm_ltc_send`].
    pub fn prepare_ltc_send(
        &self,
        to: &str,
        amount_text: &str,
        fee_per_vbyte: Option<u64>,
    ) -> Result<BtcSendPreview, UserError> {
        let lits = parse_coin(amount_text, "LTC")?;
        let to = to.trim();
        self.with_wallet(|active| {
            self.with_ltc_and_btc(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                side.pending_notes = SendNotes::default();
                let (rate, fee_guess) = Self::ltc_rate(side, fee_per_vbyte)?;
                let note = ltc_price_note(&active.wallet);
                match active.wallet.prepare_btc_send(
                    &mut side.wallet,
                    others,
                    to,
                    keystead_btc::bitcoin::Amount::from_sat(lits),
                    rate,
                ) {
                    Ok(prepared) => {
                        let mut preview = ltc_preview(&prepared);
                        // Address poisoning works on Litecoin too (review
                        // of B-4, L4): against the address book.
                        let lookalike_of = crate::btc::lookalike_among(
                            to,
                            active
                                .wallet
                                .address_book()
                                .map(|b| b.into_iter().map(|c| c.address).collect())
                                .unwrap_or_default(),
                        );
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
                        amount: btc_text(lits),
                        fee: String::new(),
                        total: String::new(),
                        new_recipient: true,
                        needs_wait: true,
                        fee_per_vbyte: 0,
                        high_fee: false,
                        price_note: note,
                        fee_note: None,
                        lookalike_of: None,
                    }),
                    Err(e) => Err(as_litecoin(say_priced(e, note))),
                }
            })
        })
    }

    /// Sends the LTC payment last shown, once approved through `approver`.
    pub fn confirm_ltc_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, txid) = self.with_ltc(|side| {
            let prepared = side
                .pending
                .as_ref()
                .ok_or("There is no Litecoin payment waiting to be confirmed.")?;
            Ok((ltc_approval(prepared, &side.pending_notes), prepared.txid()))
        })?;
        if !self.ask(approver, &approval)? {
            return Err(LTC_NOT_APPROVED.into());
        }
        self.with_wallet(|active| {
            let (txid, to, amount) = self.with_ltc(|side| {
                if side.pending.as_ref().map(PreparedBtcSend::txid) != Some(txid) {
                    return Err(crate::NOT_SHOWN.into());
                }
                let prepared = side
                    .pending
                    .take()
                    .ok_or("There is no Litecoin payment waiting to be confirmed.")?;
                let to = prepared.to().to_string();
                let amount = prepared.amount().to_sat();
                let txid = prepared.txid();
                let waiting = match side.broadcast(prepared.tx()) {
                    Ok(()) => false,
                    // As Bitcoin's (BTC review B-1): kept and sent, so counted.
                    Err(e) if crate::btc::broadcast_timed_out(&e) => true,
                    Err(e) => {
                        let _ = active.wallet.btc_not_sent(prepared);
                        self.activity
                            .push("A Litecoin payment was refused by the network");
                        return Err(as_litecoin(e));
                    }
                };
                self.after_btc_broadcast(active, side, prepared, waiting, "Litecoin");
                Ok((txid, to, amount))
            })?;
            // Kept sealed, for checking a later speed-up (ADR 0117 #2). Taken
            // after `ltc` is let go: the lock order is `swaps`, then `ltc`.
            self.record_btc_send(Coin::Litecoin, &active.wallet, txid, to, amount);
            Ok(txid.to_string())
        })
    }

    /// Drops the LTC payment shown (or speed-up), giving its count back.
    pub fn cancel_ltc_send(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(side) = lock(&self.ltc).as_mut() {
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

    /// Speeds up an unconfirmed LTC payment of this wallet (RBF; ADR 0117
    /// #2), as [`AppCore::speed_up_btc_send`] does Bitcoin's:
    /// at least a quarter more per vbyte, after the user approves the new
    /// fee; only a payment matching this wallet's sealed record of it; the
    /// extra fee counted against the dollar limit at litecoin's price.
    pub fn speed_up_ltc_send(
        &self,
        approver: &dyn Approver,
        txid_text: &str,
    ) -> Result<String, UserError> {
        let txid: Txid = txid_text
            .trim()
            .parse()
            .map_err(|_| "That isn't a Litecoin transaction id.".to_string())?;
        // Read before any coin's lock: the order is `btc`, `swaps`, `ltc`.
        let (to, amount) = self.btc_send_record(Coin::Litecoin, &txid).ok_or(
            "This wallet has no record of sending that Litecoin payment, so it can't speed it up.",
        )?;
        let (approval, bumped_txid) = self.with_wallet(|active| {
            self.with_ltc_and_btc(|side, others| {
                if let Some(old) = side.pending_bump.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                let tx = side
                    .wallet
                    .transaction(txid)
                    .ok_or("That payment isn't in this wallet.")?;
                let rate = next_bump(old_fee_rate(&side.wallet, &tx)).max(side.fee_rate());
                let note = ltc_price_note(&active.wallet);
                let prepared = active
                    .wallet
                    .bump_btc_send(
                        &mut side.wallet,
                        others,
                        txid,
                        &to,
                        keystead_btc::bitcoin::Amount::from_sat(amount),
                        rate,
                    )
                    .map_err(|e| as_litecoin(say_priced(e, note)))?;
                let approval = ltc_bump_approval(&prepared);
                let id = prepared.txid();
                side.pending_bump = Some(prepared);
                Ok((approval, id))
            })
        })?;
        match self.ask(approver, &approval) {
            Ok(true) => {}
            // As Bitcoin's: this speed-up's count back, and only this one's
            // (review of ADR 0117 #2, L-2).
            answer => {
                self.drop_bump(&self.ltc, bumped_txid);
                return Err(answer.err().unwrap_or_else(|| LTC_NOT_APPROVED.into()));
            }
        }
        self.with_wallet(|active| {
            let new_txid = self.with_ltc(|side| {
                let prepared = side.take_bump(bumped_txid).ok_or(crate::NOT_SHOWN)?;
                let new_txid = prepared.txid();
                let waiting = match side.broadcast(prepared.tx()) {
                    Ok(()) => false,
                    // As a first send (BTC review B-1): kept and counted.
                    Err(e) if crate::btc::broadcast_timed_out(&e) => true,
                    Err(e) => {
                        let _ = active.wallet.btc_not_sent(prepared);
                        return Err(as_litecoin(e));
                    }
                };
                self.after_btc_broadcast(active, side, prepared, waiting, "Litecoin");
                Ok(new_txid)
            })?;
            self.record_btc_send(Coin::Litecoin, &active.wallet, new_txid, to.clone(), amount);
            Ok(new_txid.to_string())
        })
    }

    /// Schedules a large LTC payment to a new address to wait 24 hours.
    pub fn schedule_ltc_send(
        &self,
        to: &str,
        amount_text: &str,
    ) -> Result<BtcScheduledItem, UserError> {
        let lits = parse_coin(amount_text, "LTC")?;
        self.with_wallet(|active| {
            self.with_ltc_and_btc(|side, others| {
                // Never a silent minimum (review of B-3, L3).
                let (rate, _) = side.send_fee()?;
                let note = ltc_price_note(&active.wallet);
                let s = active
                    .wallet
                    .schedule_btc_send(
                        &mut side.wallet,
                        others,
                        to.trim(),
                        keystead_btc::bitcoin::Amount::from_sat(lits),
                        rate,
                    )
                    .map_err(|e| as_litecoin(say_priced(e, note.clone())))?;
                Ok(BtcScheduledItem {
                    id: s.id,
                    address: s.address,
                    amount: btc_text(s.amount_units),
                    ready_at: s.ready_at,
                    ready: false,
                    price_note: note,
                })
            })
        })
    }

    /// LTC payments waiting out their 24 hours.
    pub fn ltc_scheduled(&self) -> Result<Vec<BtcScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .usd
                .scheduled
                .iter()
                .filter(|s| s.asset == LTC)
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

    /// Builds a scheduled LTC payment whose wait is over, to confirm with
    /// [`AppCore::confirm_ltc_send`].
    pub fn prepare_scheduled_ltc_send(&self, id: u64) -> Result<BtcSendPreview, UserError> {
        self.with_wallet(|active| {
            self.with_ltc_and_btc(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.btc_not_sent(old);
                }
                side.pending_notes = SendNotes::default();
                let (rate, fee_guess) = side.send_fee()?;
                let note = ltc_price_note(&active.wallet);
                let prepared = active
                    .wallet
                    .prepare_scheduled_btc_send(&mut side.wallet, others, id, rate)
                    .map_err(|e| as_litecoin(say_priced(e, note)))?;
                let mut preview = ltc_preview(&prepared);
                preview.fee_note = fee_guess.clone();
                side.pending_notes = SendNotes {
                    fee_guess,
                    lookalike_of: None,
                };
                side.pending = Some(prepared);
                Ok(preview)
            })
        })
    }

    /// LTC History: unconfirmed first, then newest.
    pub fn ltc_history(&self, limit: u32) -> Result<Vec<BtcHistoryItem>, UserError> {
        // Read before `ltc` is taken: the lock order is `swaps`, then `ltc`.
        let ours: Vec<Txid> = self.btc_sent_txids(Coin::Litecoin);
        self.with_ltc(|side| {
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

    /// Takes an agreed LTC price (micro-dollars per coin) seen at `now`.
    pub(crate) fn observe_ltc_price(&self, price: crate::price::MicroUsd, now: u64) {
        *lock(&self.ltc_price) = Some((price, now));
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self
                .with_wallet(|active| active.wallet.observe_usd_price(LTC, per_coin).map_err(say));
        }
    }

    pub(crate) fn observe_ltc_disagreement(&self) {
        let _ = self.with_wallet(|active| active.wallet.observe_usd_disagreement(LTC).map_err(say));
    }
}

/// "Up to date", and on testnet which blocks are looked at: mainnet
/// restores look back to SegWit's activation (before mainnet), but testnet
/// keeps the fast start at the release checkpoint (owner, 2026-12-06), so
/// payments before it aren't found (review of L3).
fn ltc_ok_words(network: Network) -> String {
    let net = LitecoinNetwork::for_keystead(network);
    if net == LitecoinNetwork::Testnet {
        format!(
            "Up to date with the Litecoin network. Payments from before block {} (28 October              2026) aren't looked for.",
            release_checkpoint(net).height
        )
    } else {
        "Up to date with the Litecoin network.".into()
    }
}

/// A restore's progress in plain words (English; the screens show it in
/// the user's language from [`BtcStatus::restoring`]).
fn restoring_words(r: crate::btc::Restoring) -> String {
    format!(
        "Restoring Litecoin history: block {} of {}. This can take an hour; your balance shows when it is done.",
        crate::btc::thousands(u64::from(r.block)),
        crate::btc::thousands(u64::from(r.of))
    )
}

pub(crate) fn ltc_price_note(wallet: &keystead_wallet_core::Wallet) -> Option<String> {
    price_note(wallet.safety_state().ok()?.usd_price(LTC, unix_now())?).map(as_litecoin)
}

fn ltc_preview(prepared: &PreparedBtcSend) -> BtcSendPreview {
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
        fee_per_vbyte: crate::btc::shown_fee_rate(fee, vsize),
        high_fee: fee.saturating_mul(10) > amount,
        price_note: prepared.counted_at().and_then(price_note).map(as_litecoin),
        fee_note: None,
        lookalike_of: None,
    }
}

/// The approval dialog for an LTC payment, from the signed payment itself.
fn ltc_approval(prepared: &PreparedBtcSend, notes: &SendNotes) -> Approval {
    let amount = btc_text(prepared.amount().to_sat());
    let fee = btc_text(prepared.fee().to_sat());
    let total = btc_text(
        prepared
            .amount()
            .to_sat()
            .saturating_add(prepared.fee().to_sat()),
    );
    let mut lines = vec![
        format!("Send {amount} LTC to\n{}", prepared.to()),
        format!("Network fee: {fee} LTC. In all, {total} LTC leaves this wallet."),
    ];
    if let Some(guess) = &notes.fee_guess {
        lines.push(guess.clone());
    }
    if let Some(other) = &notes.lookalike_of {
        lines.push(format!(
            "Warning: this address looks like {other}, which this wallet has saved, but it is a \
             different address. Check every character."
        ));
    }
    if prepared.new_recipient() {
        lines.push("This wallet has never paid this address before. Check it.".into());
    }
    if let Some(note) = prepared.counted_at().and_then(price_note) {
        lines.push(as_litecoin(note));
    }
    lines.push("Payments can't be undone.".into());
    Approval {
        title: "Approve this Litecoin payment".into(),
        message: lines.join("\n\n"),
        accept: "Send".into(),
    }
}

/// The approval dialog for speeding up an LTC payment.
fn ltc_bump_approval(prepared: &PreparedBtcSend) -> Approval {
    let mut message = format!(
        "Pay a higher network fee so {} LTC to\n{}\nconfirms sooner.\n\nNew network fee: {} \
         LTC.\n\nThe payment itself doesn't change.",
        btc_text(prepared.amount().to_sat()),
        prepared.to(),
        btc_text(prepared.fee().to_sat())
    );
    // The extra fee counts against the limit, at litecoin's price.
    if let Some(note) = prepared.counted_at().and_then(price_note) {
        message.push_str("\n\n");
        message.push_str(&as_litecoin(note));
    }
    Approval {
        title: "Speed up this Litecoin payment".into(),
        message,
        accept: "Speed up".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn litecoin_is_never_on_mainnet_and_off_by_default() {
        let on = LtcSettings { enabled: true };
        assert_eq!(
            ltc_allowed(Network::Mainnet, &on, true).is_ok(),
            keystead_btc::LTC_MAINNET_ENABLED
        );
        assert!(ltc_allowed(Network::Testnet, &LtcSettings::default(), false).is_err());
        assert!(ltc_allowed(Network::Testnet, &on, false).is_ok());
        assert!(ltc_allowed(Network::Regtest, &LtcSettings::default(), true).is_ok());
    }

    #[test]
    fn bitcoin_words_become_litecoin_ones() {
        assert_eq!(
            as_litecoin("not enough spendable bitcoin: 6 BTC needed"),
            "not enough spendable litecoin: 6 LTC needed"
        );
        assert_eq!(
            as_litecoin("The fee must be between 1 and 1000 sat/vB."),
            "The fee must be between 1 and 1000 lit/vB."
        );
        assert_eq!(
            as_litecoin("this is a Bitcoin address, not a Litecoin address"),
            "this is a Bitcoin address, not a Litecoin address"
        );
        assert!(ltc_ok_words(Network::Testnet).contains("aren't looked for"));
        assert!(!ltc_ok_words(Network::Mainnet).contains("aren't looked for"));
    }

    /// LTC review R-7: no stray spaces in the restore's progress line.
    #[test]
    fn litecoin_restore_words_read_cleanly() {
        let words = restoring_words(crate::btc::Restoring {
            block: 1_500_000,
            of: 3_201_407,
        });
        assert!(!words.contains("  "), "{words}");
        assert!(words.ends_with("your balance shows when it is done."));
    }

    /// LTC review R-1: a restore that stops as stuck pauses 1, then
    /// 5, then 30 minutes before a new client tries; syncing resets it.
    #[test]
    fn a_stuck_litecoin_restore_pauses_longer_each_time() {
        let now = std::time::Instant::now();
        let mut stuck = Stuck::default();
        assert_eq!(stuck.left(now), None);
        for minutes in [1, 5, 30, 30] {
            stuck.note(now);
            assert_eq!(stuck.left(now), Some(Duration::from_secs(minutes * 60)));
        }
        let later = now + Duration::from_secs(30 * 60);
        assert_eq!(stuck.left(later), None);
        stuck.clear();
        stuck.note(now);
        assert_eq!(stuck.left(now), Some(Duration::from_secs(60)));
    }

    /// LTC review R-1: the pause lives with the client's owner, so the
    /// app's rebuild after `RestoreStuck` (and every one after it) waits it
    /// out instead of starting a new client at once, and says why.
    #[test]
    fn a_stuck_litecoin_restore_pause_survives_the_rebuilds() {
        if std::env::var("KEYSTEAD_LTC_PEER").is_ok() {
            return; // The user's own node isn't paused.
        }
        let account = keystead_btc::Bip84Account::from_seed_for(
            &[0x4c; 64],
            Network::Testnet,
            Coin::Litecoin,
        )
        .unwrap();
        let mut net = LtcNet::new().unwrap();
        net.stuck.note(std::time::Instant::now());
        let mut side = BtcSide::open(None, &account, Box::new(net)).unwrap();
        for _ in 0..3 {
            assert!(!side.step(Duration::from_millis(10)));
            let problem = side.problem.clone().unwrap_or_default();
            assert!(problem.contains("restore is paused"), "{problem}");
            assert!(problem.contains("tries again in 1 minute;"), "{problem}");
            assert!(side.rebuild_due());
        }
    }
}
