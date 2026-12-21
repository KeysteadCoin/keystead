//! XMR in the wallet app (phase 8, XMR stage 4; ADR 0059, ADR 0098):
//! following the Monero chain, receiving, and sending.
//!
//! - **Off unless chosen, and not on mainnet yet:** stagenet on Keystead's
//!   test networks. Turned on in Advanced settings or with `KEYSTEAD_XMR=1`.
//!   Mainnet stays refused while `keystead_xmr::XMR_MAINNET_ENABLED` is off
//!   (DECISION #87); with it on, mainnet's public nodes are reached over
//!   pinned HTTPS only.
//! - **The user's own node** (Advanced mode, open decision #87 option (c)): when
//!   set, it is the only node asked, and its word is taken alone
//!   (`keystead_xmr::Trust::Own`); public nodes are never asked beside it.
//! - **Keys stay in `wallet-core`:** the app holds an opaque
//!   [`XmrSession`] while the wallet is unlocked (ADR 0059 #6), which can
//!   only scan; it is dropped, wiping the keys, when the wallet locks (a
//!   scan step in progress lets go of it when it ends). Signing derives the
//!   spend key in `wallet-core` for the signing only.
//! - **Scanning** runs on a thread of its own ([`AppCore::xmr_tick`]): it
//!   asks the public stagenet nodes, at least two operators agreeing on
//!   everything (`keystead_xmr::scan`). The scan state is saved beside the
//!   wallet after every few batches (`xmr_scan.json`; plain, as the other
//!   local history is until ADR 0122 encrypts them all together). A
//!   damaged file is kept aside, never silently replaced.
//! - **Where scanning starts** (ADR 0059 #5), kept in `xmr.json` with the
//!   address it is for: a new wallet from today's estimate, clamped to the
//!   nodes' agreed tip less a week; a restored one waits until the user
//!   says when it was made ([`AppCore::set_xmr_scan_from`]).
//! - **Sending:** `wallet-core` signs a payment off against the dollar
//!   limit first (a large one to a new address waits 24 hours); the app's
//!   own window is then asked; the network work (fee rate, decoys) is done
//!   with no wallet lock held; then it is signed, its outputs marked
//!   pending and saved, and only then handed to the nodes, one of each
//!   operator. A node's "accepted" is never taken as sent: the scan seeing
//!   the payment's key images in a block is. Payments not seen yet are
//!   handed out again every two minutes and kept until they are 10 blocks
//!   deep; one two operators don't have is given up after `wallet-core`'s
//!   [`XMR_GIVE_UP_SECS`] (on mainnet [`XMR_MAINNET_GIVE_UP_SECS`], handed
//!   out again only for its first day, so it can never be paid twice), and
//!   its money counts again.
//! - **Lock order:** `xmr_store` first (it is held while nodes are asked),
//!   then the session, `btc`, `ltc`, then `xmr`. Nothing holding any of
//!   those takes `xmr_store`; `xmr` is never held while nodes are asked. A
//!   store is put back only if XMR hasn't closed meanwhile (`xmr_epoch`),
//!   and is used only for the address it was made for.

use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use keystead_btc::BtcWallet;
use keystead_consensus::Network;
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::safety::SafetyError;
use keystead_wallet_core::wallet::{
    xmr_give_up_due, xmr_resend_due, PreparedXmrSend, XmrSession, XMR, XMR_GIVE_UP_SECS,
    XMR_MAINNET_GIVE_UP_SECS,
};
use keystead_wallet_core::WalletError;
use keystead_xmr::{
    check_own_node_url, default_nodes, fee_rate_capped, give_up, gone, network_for, parse_address,
    plan_payment, publish, release_pending, start, trust_of, Balance, ChainSource, Lock,
    MoneroNetwork, Node, Priority, ScanState, SendError, Step, SyncError, CONFIRMATIONS, MAX_FEE,
    MINER_CONFIRMATIONS, TIME_LOCK_LEEWAY,
};
use serde::{Deserialize, Serialize};

use crate::btc::{price_note, say_priced, BtcScheduledItem};
use crate::eth::{decimal_text, parse_decimal};
use crate::{qr_modules, say, AppCore, Approval, Approver, ReceiveInfo, SecretText, UserError};

/// One Monero node as the app holds it: shared with the scan thread.
pub(crate) type XmrSource = Arc<dyn ChainSource + Send + Sync>;

/// Makes the nodes asked for a network (fakes in tests).
pub(crate) type XmrSourcesFactory = Box<dyn Fn(MoneroNetwork) -> Vec<XmrSource> + Send + Sync>;

/// The real ones: the public nodes chosen for the network (ADR 0098 #15),
/// on mainnet over pinned HTTPS only (open decision #87): an entry that can't be
/// set up so is left out, never reached another way.
pub(crate) fn public_nodes() -> XmrSourcesFactory {
    Box::new(|network| {
        default_nodes(network)
            .iter()
            .filter_map(|n| Node::public(n, network).ok())
            .map(|n| Arc::new(n) as XmrSource)
            .collect()
    })
}

/// The nodes XMR asks: the user's own node alone when one is set (an
/// address that no longer checks out gives none, never the public nodes
/// in its place: the user chose not to use them), else `public`'s.
fn xmr_sources_for(
    network: MoneroNetwork,
    own_node: Option<&str>,
    public: &XmrSourcesFactory,
) -> Vec<XmrSource> {
    match own_node {
        Some(url) => Node::own(url)
            .map(|n| vec![Arc::new(n) as XmrSource])
            .unwrap_or_default(),
        None => public(network),
    }
}

/// The XMR setting, beside the wallet. Not secret.
pub const XMR_SETTINGS_FILE: &str = "xmr.json";
/// What scanning found, beside the wallet (ADR 0122).
pub const XMR_SCAN_FILE: &str = "xmr_scan.json";
/// The most one tick scans before letting go of the scan state.
const TICK_BUDGET: Duration = Duration::from_secs(20);
/// Saved after this many batches, and at the end of each tick.
const SAVE_EVERY: u32 = 10;
/// How often payments not seen in a block are handed out again.
const RESEND_SECS: u64 = 120;

/// Where scanning starts, and for which wallet: another wallet made or
/// restored in this folder never inherits it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct XmrStart {
    pub address: String,
    pub height: u64,
    /// The user chose it (a restored wallet, or "search earlier"), rather
    /// than the new wallet's estimate.
    pub chosen: bool,
    /// The scan's records were lost (a damaged file) and are being rebuilt.
    #[serde(default)]
    pub reset: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct XmrSettings {
    /// XMR in this wallet (stagenet only for now). Off by default.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub start: Option<XmrStart>,
    /// The user's own `monerod` in use (Advanced mode, open decision #87
    /// option (c)), as `keystead_xmr::check_own_node_url` keeps it. When set, the
    /// only node asked, believed alone. Shown only: kept sealed in the
    /// safety file (XMR review #3), never read from this file (an old
    /// file's value is ignored, so the public nodes are used).
    #[serde(default, skip_deserializing)]
    pub own_node: Option<String>,
    /// An own node chosen and waiting out its 24 hours, and when it takes
    /// effect (Unix seconds). Shown only, like `own_node`.
    #[serde(default, skip_deserializing)]
    pub own_node_waiting: Option<String>,
    #[serde(default, skip_deserializing)]
    pub own_node_from: Option<u64>,
}

impl XmrSettings {
    pub(crate) fn load(wallet_dir: &Path) -> Self {
        std::fs::read(wallet_dir.join(XMR_SETTINGS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, wallet_dir: &Path) -> Result<(), UserError> {
        // The own node lives in the sealed safety file, never here.
        let kept = XmrSettings {
            own_node: None,
            own_node_waiting: None,
            own_node_from: None,
            ..self.clone()
        };
        let bytes = serde_json::to_vec_pretty(&kept).map_err(say)?;
        write_replacing(&wallet_dir.join(XMR_SETTINGS_FILE), &bytes)
            .map_err(|_| "Could not save the XMR setting.".to_string())
    }

    /// The start for the wallet at `address`, if one was kept for it.
    fn start_for(&self, address: &str) -> Option<u64> {
        self.start
            .as_ref()
            .filter(|s| s.address == address)
            .map(|s| s.height)
    }
}

/// Writes a new file, flushes it to disk, then renames it over the old one,
/// so a crash mid-write leaves the last good copy.
fn write_replacing(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

/// Whether XMR may run: never on mainnet; on a test network when the
/// setting or `KEYSTEAD_XMR=1` turns it on.
pub fn xmr_allowed(
    network: Network,
    settings: &XmrSettings,
    env_on: bool,
) -> Result<(), UserError> {
    network_for(network).map_err(|_| {
        "XMR isn't available on the main network yet: it waits for a separate review and a \
         test-network run."
            .to_string()
    })?;
    if !(settings.enabled || env_on) {
        return Err("XMR is off. You can turn it on in Settings, under Advanced.".into());
    }
    Ok(())
}

/// A refused own-node change in plain words: a node not in use needs the
/// right password (XMR review #3).
fn own_node_error(e: WalletError, password_given: bool) -> UserError {
    use keystead_wallet_core::keystore::KeystoreError;
    match e {
        WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) if !password_given => {
            "Using your own Monero node needs your password.".to_string()
        }
        WalletError::Keystore(KeystoreError::WrongPasswordOrCorrupt) => {
            "Using your own Monero node needs your password, and that password is not right."
                .to_string()
        }
        other => say(other),
    }
}

fn env_on() -> bool {
    std::env::var("KEYSTEAD_XMR").is_ok_and(|v| v == "1")
}

/// Piconero as XMR text, exact ("1.5", "0.000000000001").
pub fn xmr_text(piconero: u64) -> String {
    decimal_text(u128::from(piconero), 12)
}

/// XMR text as piconero (12 decimal places), above zero.
pub fn parse_xmr(text: &str) -> Result<u64, UserError> {
    const REFUSED: &str =
        "Enter the amount in XMR as a number with at most 12 decimal places, for example 0.5";
    let units = parse_decimal(text, 12, REFUSED)?;
    u64::try_from(units).map_err(|_| REFUSED.to_string())
}

/// A payment handed out and not yet 10 blocks deep: its bytes, handed out
/// again while it isn't in a block (the same bytes, never a new signing).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Outgoing {
    #[serde(with = "hex_32")]
    hash: [u8; 32],
    #[serde(with = "hex_bytes")]
    bytes: Vec<u8>,
    signed_at: u64,
    /// The wallet's verified Monero tip when it was signed: on mainnet it
    /// is given up only 3,600 blocks past it too (XMR review #8). Records
    /// from before it take the tip when first seen without it.
    #[serde(default)]
    signed_tip: Option<u64>,
}

/// When a payment with no record here (a step back brought it back) was
/// first seen, by the wallet's verified tip: its give-up counts blocks
/// from there (XMR review #8).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct OrphanSeen {
    #[serde(with = "hex_32")]
    hash: [u8; 32],
    tip: u64,
}

/// A ring kept across a new scan ("search earlier"): put back on the
/// output with that key once it is found again, so it is never chosen
/// anew (review of stage 3, H2).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Carried {
    #[serde(with = "hex_32")]
    key: [u8; 32],
    #[serde(with = "hex_bytes")]
    ring: Vec<u8>,
    ring_tip: u64,
    ring_tries: u8,
    /// Given-up payments that spent it (XMR review #1): kept across a new
    /// scan, so the next payment still conflicts with them. An output
    /// carried for these alone has an empty `ring`.
    #[serde(default)]
    given_up: Vec<[u8; 32]>,
}

/// What this wallet sent in one of its own payments, kept for its history:
/// the chain shows only what left the wallet (fee included), never how
/// much of it was the fee. No address is kept. Plain beside the scan state,
/// which holds the amounts already (ADR 0122).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct SentRecord {
    #[serde(with = "hex_32")]
    hash: [u8; 32],
    /// Piconero paid to the recipient.
    amount: u64,
    /// Piconero paid as the network fee.
    fee: u64,
}

/// The most payment records kept: as many as the scan keeps outputs; past
/// it the oldest go, and their rows show the fee included instead.
const MAX_SENT_RECORDS: usize = 20_000;

/// The scan state and the payments on their way, saved together.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct XmrStore {
    /// The primary address it was made for: another wallet in this folder
    /// starts afresh.
    address: String,
    /// `None` until scanning's start is known.
    scan: Option<ScanState>,
    #[serde(default)]
    sent: Vec<Outgoing>,
    #[serde(default)]
    carried: Vec<Carried>,
    /// This wallet's own payments' amounts and fees, for the history.
    #[serde(default)]
    sends: Vec<SentRecord>,
    /// The user's own node the scan state was last built from (`None`: the
    /// public nodes). When it differs from the one in use, the recent
    /// blocks are scanned again (XMR review #3).
    #[serde(default)]
    source: Option<String>,
    /// Payments with no record here, by the tip they were first seen at.
    #[serde(default)]
    orphans: Vec<OrphanSeen>,
    /// Where it is kept, sealed at rest (ADR 0122); not part of what
    /// is saved. `None` only for a store made in a test.
    #[serde(skip)]
    file: Option<crate::history_file::HistoryFile>,
}

impl XmrStore {
    fn fresh(address: &str) -> XmrStore {
        XmrStore {
            address: address.to_string(),
            scan: None,
            sent: Vec::new(),
            carried: Vec::new(),
            sends: Vec::new(),
            source: None,
            orphans: Vec::new(),
            file: None,
        }
    }

    /// Keeps a payment's amount and fee, the oldest going past the bound.
    fn record_send(&mut self, record: SentRecord) {
        self.sends.retain(|r| r.hash != record.hash);
        self.sends.push(record);
        let over = self.sends.len().saturating_sub(MAX_SENT_RECORDS);
        self.sends.drain(..over);
    }

    /// The saved store for `address`; a fresh one when there is none, or
    /// it is another wallet's. A file that can't be read is moved aside
    /// (never overwritten) and said: `true` with the fresh store. Sealed at
    /// rest (ADR 0122).
    fn load(file: &crate::history_file::HistoryFile, address: &str) -> (XmrStore, bool) {
        use crate::history_file::Read;
        let fresh = || XmrStore {
            file: Some(file.clone()),
            ..XmrStore::fresh(address)
        };
        match file.read(
            XMR_SCAN_FILE,
            keystead_wallet_core::at_rest::MAX_HISTORY_LEN,
        ) {
            Read::Nothing => (fresh(), false),
            Read::SetAside => (fresh(), true),
            // Still there and unread: said, and nowhere to save, so the
            // file's payments and records are never written over.
            Read::Unavailable => (XmrStore::fresh(address), true),
            Read::Contents(bytes) => match serde_json::from_slice::<XmrStore>(&bytes) {
                Ok(store) if store.address == address => (
                    XmrStore {
                        file: Some(file.clone()),
                        ..store
                    },
                    false,
                ),
                Ok(_) => (fresh(), false),
                Err(_) => (fresh(), true),
            },
        }
    }

    fn save(&self) -> Result<(), UserError> {
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(self).map_err(say)?);
        self.file
            .as_ref()
            .ok_or_else(|| "Could not save what the XMR scan found.".to_string())?
            .write(XMR_SCAN_FILE, &bytes)
            .map_err(|_| "Could not save what the XMR scan found.".to_string())
    }

    /// Puts kept rings back on outputs found again.
    fn restore_carried(&mut self) {
        let Some(scan) = self.scan.as_mut() else {
            return;
        };
        self.carried
            .retain(|c| match scan.outputs.iter_mut().find(|o| o.key == c.key) {
                Some(o) => {
                    if o.ring.is_none() && !c.ring.is_empty() {
                        o.ring = Some(c.ring.clone());
                        o.ring_tip = c.ring_tip;
                        o.ring_tries = c.ring_tries;
                    }
                    for h in &c.given_up {
                        if !o.given_up.contains(h) {
                            o.given_up.push(*h);
                        }
                    }
                    false
                }
                None => true,
            });
    }
}

const DAMAGED: &str = "The XMR scan's saved records couldn't be read, so they were set aside \
                       and your XMR is being looked for again. Until that is done, a payment on \
                       its way may show as spendable.";

mod hex_32 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(d)?;
        let bytes = hex::decode(text).map_err(serde::de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("not 32 bytes"))
    }
}

mod hex_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hex::encode(v))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        hex::decode(text).map_err(serde::de::Error::custom)
    }
}

/// The open XMR side: what the screens show, and the payment shown.
pub(crate) struct XmrSide {
    address: String,
    /// Where the scan state is kept, sealed at rest (ADR 0122).
    history: crate::history_file::HistoryFile,
    network: MoneroNetwork,
    session: Arc<XmrSession>,
    sources: Vec<XmrSource>,
    restored: bool,
    /// A copy of the scan state after the last step: what a payment is
    /// checked against, without waiting for a scan in progress.
    snapshot: Option<ScanState>,
    /// A copy of the store's payment records, for the history without
    /// waiting for a scan in progress.
    sends: Vec<SentRecord>,
    /// The newest block two operators have, as last seen.
    tip: Option<u64>,
    problem: Option<String>,
    /// A block too heavy to scan stopped the scan here.
    heavy: Option<u64>,
    /// Payments on their way, not yet 10 blocks deep.
    on_its_way: usize,
    resent_at: u64,
    pending: Option<PreparedXmrSend>,
    /// The fee priority `pending` was shown with: asked of the nodes when
    /// it is confirmed. Normal unless Advanced mode chose another.
    priority: Priority,
    /// The user's own node `sources` were made for (`None`: the public
    /// nodes), and when a change to another one waiting is due.
    own_node: Option<String>,
    own_node_due: Option<u64>,
    /// Faster's rate was capped when `pending` was shown, and said.
    fee_capped: bool,
}

/// XMR for the Home and XMR screens. Amounts are XMR text.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct XmrStatus {
    /// XMR can be turned on here (a test network).
    pub available: bool,
    pub enabled: bool,
    /// The XMR side is open (enabled, and this wallet unlocked).
    pub running: bool,
    /// What can be sent now (less the network fee).
    pub spendable: String,
    /// Received, still locked: "Not spendable yet" (10 blocks, about 20
    /// minutes; 60 for mining rewards).
    pub locked: String,
    /// This wallet's payments on their way, not yet 10 blocks deep.
    pub waiting: usize,
    /// "off", "needs_start", "starting", "scanning", "ok", "heavy" or
    /// "problem".
    pub sync: &'static str,
    pub sync_words: String,
    /// The block scanned up to, the newest the nodes have, and where
    /// scanning started.
    pub scanned_to: Option<u64>,
    pub tip: Option<u64>,
    pub scan_from: Option<u64>,
    /// A block too heavy to scan stopped the scan: the user may let it
    /// through ([`AppCore::xmr_allow_heavy_block`]).
    pub heavy_block: Option<u64>,
    /// A payment's decoy choice failed before: trying again needs the
    /// user's go-ahead ([`AppCore::xmr_allow_ring_retry`]).
    pub ring_retry: bool,
    pub price_usd: Option<String>,
    pub price_fresh: bool,
    /// "stagenet".
    pub network: String,
}

/// An XMR payment shown for confirming.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct XmrSendPreview {
    pub address: String,
    pub amount: String,
    /// The most the network fee can be (usually far less is paid).
    pub max_fee: String,
    /// Amount and the most the fee can be.
    pub total: String,
    pub new_recipient: bool,
    /// Large and to a new address: nothing was signed; it can only be
    /// scheduled.
    pub needs_wait: bool,
    pub price_note: Option<String>,
    /// What to check about the address before approving.
    pub warning: Option<String>,
    /// The network's rate at the priority chosen (Faster) is above the
    /// most this wallet pays per unit of weight, so the payment pays that
    /// most and may be slower than chosen: said before approving, never
    /// silently (XMR review #7).
    pub fee_capped: bool,
}

/// One XMR payment in the history, derived from the scan state each time
/// (so it follows a reorganisation as the balance does). Amounts are XMR
/// text. Kept on this device only; never logged.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct XmrHistoryItem {
    /// The transaction's hash, hex.
    pub txid: String,
    /// A payment of this wallet's (it spent this wallet's money). One that
    /// also paid this wallet (change) is one outgoing row, net.
    pub outgoing: bool,
    /// Incoming: what this wallet received. Outgoing: what was paid to
    /// the recipient when `fee` is known; otherwise what left the wallet,
    /// the fee included.
    pub amount: String,
    /// The network fee, known only for payments made by this wallet here.
    pub fee: Option<String>,
    /// Outgoing, not in a block, with no record of its amount: `amount`
    /// is everything it spends, some of which comes back as change.
    pub at_most: bool,
    /// The block it is in; `None` while not in a block.
    pub height: Option<u64>,
    /// Blocks deep by the last block scanned; 0 while not in a block.
    pub confirmations: u64,
    /// Blocks needed: 10, or 60 for a mining reward.
    pub needed: u64,
    /// "pending" (not in a block), "confirming" (fewer than `needed`
    /// blocks), "locked" (deep enough, but its sender locked it longer) or
    /// "done".
    pub state: &'static str,
    /// A mining reward.
    pub miner: bool,
    /// "locked": spendable from this block, or this time (the chain's,
    /// as its sender set it).
    pub unlock_block: Option<u64>,
    pub unlock_time: Option<u64>,
    /// About when its block was made, Unix seconds: the last scanned
    /// block's time by the chain less two minutes a block before it, so
    /// Activity can place it among other coins' payments. `None` while not
    /// in a block or before any block's time is known. An estimate, and
    /// said as one.
    pub about_time: Option<u64>,
}

/// What the XMR export screen shows (ADR 0059, "Export and restore"). The
/// keys cross to the page only here, the same approved exception as the
/// recovery phrase's, and only after the password.
#[derive(Serialize, Debug)]
pub struct XmrExportView {
    /// "stagenet" on the test networks.
    pub network: String,
    /// The main (primary) address.
    pub address: String,
    /// The Monero block to restore from; `None` when the wallet doesn't
    /// know where it started (restore from the beginning).
    pub restore_height: Option<u64>,
    pub view_key: SecretText,
    /// The full export only.
    pub words: Option<SecretText>,
    pub spend_key: Option<SecretText>,
}

/// A saved export file: where, and whether the place looked synced to the
/// cloud (the user chose it anyway).
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct SavedXmrExport {
    pub path: String,
    pub full: bool,
}

/// Whether `path` looks like it is inside a folder synced to the cloud
/// (ADR 0059: "warns about cloud-synced folders"). By name only: a sync
/// app's folder can be anywhere, so this can miss one, never mistake a
/// plain folder for one that matters.
pub fn looks_cloud_synced(path: &Path) -> bool {
    path.components().any(|c| {
        let name = c.as_os_str().to_string_lossy().to_lowercase();
        name.starts_with("onedrive")
            || name.starts_with("dropbox")
            || name.starts_with("icloud")
            || name == "mobile documents"
            || name.starts_with("google drive")
            || name == "googledrive"
            || name.starts_with("my drive")
            || name == "box"
            || name.starts_with("box sync")
            || name.starts_with("pcloud")
            || name == "mega"
            || name.starts_with("megasync")
            || name.starts_with("nextcloud")
            || name.starts_with("owncloud")
            || name == "sync"
            || name.starts_with("sync.com")
    })
}

/// Said when the chosen folder looks synced to the cloud.
pub const CLOUD_FOLDER: &str =
    "That folder looks like it is synced to the cloud (such as OneDrive, \
                                Dropbox or iCloud). Your file would be copied to someone else's \
                                computers. Choose a folder that stays on this computer, or a USB \
                                drive, or save there anyway.";

const XMR_NOT_OPEN: &str = "XMR opens when this wallet is unlocked.";
const NO_XMR_PAYMENT: &str = "There is no XMR payment waiting to be confirmed.";
const XMR_NOT_APPROVED: &str =
    "You didn't approve it, so nothing was sent. You can confirm it again or cancel it.";
const NOT_FOUND_YET: &str =
    "Your XMR hasn't been found yet, so nothing can be sent. Try again once the scan has run.";

/// Plain words for a scan that stopped. A node's own text is never shown:
/// it is hostile input (engineering-rules.md, Security), and means nothing to most people.
fn sync_words(e: &SyncError) -> String {
    match e {
        SyncError::TooFewNodes { .. } | SyncError::Node(_) | SyncError::Inconsistent(_) => {
            "Your XMR couldn't be checked: not enough Monero nodes answered properly. It will be \
             tried again; nothing was changed."
                .into()
        }
        SyncError::Disagree => {
            "Monero nodes disagree about the chain, so nothing new is shown. It will be tried \
             again."
                .into()
        }
        other => format!("{other}."),
    }
}

/// Plain words for a payment that couldn't be made; nothing was sent.
fn send_words(e: &SendError) -> String {
    match e {
        SendError::RingRetry => format!(
            "{e}. Nothing was sent. Choose \"Try again\" to go ahead; using other Monero nodes \
             first is better."
        ),
        SendError::Nodes(_) => "Not enough Monero nodes answered to make the payment. Nothing \
                                was sent: try again in a moment."
            .into(),
        SendError::Build(_) => "The payment couldn't be put together. Nothing was sent.".into(),
        SendError::FeeShort => "There isn't enough XMR for this amount and the network fee. \
                                Nothing was sent: try a little less."
            .into(),
        other => format!("{other}."),
    }
}

/// What the review says about the address, if anything.
fn xmr_warning(to: &keystead_xmr::XmrAddress) -> Option<String> {
    to.payment_id().map(|_| {
        "This address includes a payment ID, as exchanges use to tell their customers apart. \
         Check it is the one they gave you."
            .to_string()
    })
}

fn preview(prepared: &PreparedXmrSend, warning: Option<String>) -> XmrSendPreview {
    XmrSendPreview {
        address: prepared.to().to_string(),
        amount: xmr_text(prepared.amount()),
        max_fee: xmr_text(prepared.max_fee()),
        total: xmr_text(prepared.amount().saturating_add(prepared.max_fee())),
        new_recipient: prepared.new_recipient(),
        needs_wait: false,
        price_note: prepared
            .counted_at()
            .and_then(price_note)
            .map(|n| n.replace("Bitcoin", XMR)),
        warning,
        fee_capped: false,
    }
}

/// What the approval says about a fee rate capped at the wallet's most.
const FEE_CAPPED: &str = "Monero's network fee for Faster is above the most this wallet pays \
                          per unit of size right now, so this payment pays that most and may \
                          take longer than Faster usually does.";

/// What was approved: a payment replaced while the window was open is
/// never signed.
type Shown = (String, u64, Option<u64>);

fn shown(p: &PreparedXmrSend) -> Shown {
    (p.to().to_string(), p.amount(), p.scheduled_id())
}

fn approval(
    p: &PreparedXmrSend,
    warning: Option<&str>,
    priority: Priority,
    capped: bool,
) -> Approval {
    let amount = xmr_text(p.amount());
    let mut lines = vec![
        format!("Send {amount} XMR to\n{}", p.to()),
        format!(
            "Network fee: at most {} XMR, usually far less. In all, at most {} XMR leaves this \
             wallet.",
            xmr_text(p.max_fee()),
            xmr_text(p.amount().saturating_add(p.max_fee()))
        ),
    ];
    // Only Advanced mode chooses another speed (XMR review #7).
    match priority {
        Priority::Normal => {}
        Priority::Low => lines.push("Fee speed: Slower (a lower fee; it may take longer).".into()),
        Priority::Elevated => lines.push("Fee speed: Faster (a higher fee).".into()),
    }
    if capped {
        lines.push(FEE_CAPPED.into());
    }
    if p.new_recipient() {
        lines.push("This wallet has never paid this address before. Check it.".into());
    }
    if let Some(w) = warning {
        lines.push(w.to_string());
    }
    if let Some(note) = p.counted_at().and_then(price_note) {
        lines.push(note.replace("Bitcoin", XMR));
    }
    lines.push("Payments can't be undone.".into());
    Approval {
        title: "Approve this XMR payment".into(),
        message: lines.join("\n\n"),
        accept: "Send".into(),
    }
}

fn refs(sources: &[XmrSource]) -> Vec<&dyn ChainSource> {
    sources
        .iter()
        .map(|s| s.as_ref() as &dyn ChainSource)
        .collect()
}

/// The newest block two operators have reached (or the user's own node,
/// alone).
fn agreed_tip(sources: &[&dyn ChainSource]) -> Option<u64> {
    let agreeing = trust_of(sources).ok()?.agreeing();
    let mut seen: Vec<&str> = Vec::new();
    let mut tips = Vec::new();
    for s in sources {
        if seen.contains(&s.operator()) {
            continue;
        }
        if let Ok(tip) = s.tip() {
            seen.push(s.operator());
            tips.push(tip);
        }
    }
    tips.sort_unstable_by(|a, b| b.cmp(a));
    tips.get(agreeing.checked_sub(1)?).copied()
}

/// Where a payment of this wallet's stands in the scan.
enum Standing {
    /// Its outputs are pending: not in a block.
    Out,
    /// In a block, fewer than 10 deep: kept, in case a reorganisation
    /// takes it out again (review of stage 4, M5).
    Shallow,
    /// Deep enough, or given back: done with.
    Done,
}

fn standing(scan: &ScanState, hash: &[u8; 32]) -> Standing {
    let mut shallow = false;
    for o in &scan.outputs {
        match (o.spent, o.pending) {
            (None, Some((h, _))) if &h == hash => return Standing::Out,
            (Some((h, at)), _) if &h == hash => {
                let deep = scan
                    .verified_tip()
                    .is_some_and(|tip| tip.saturating_add(1) >= at.saturating_add(CONFIRMATIONS));
                shallow |= !deep;
            }
            _ => {}
        }
    }
    if shallow {
        Standing::Shallow
    } else {
        Standing::Done
    }
}

/// The history, newest first (payments not in a block first), at most
/// `limit` rows, from the scan state alone: no network, no clock.
///
/// - **Incoming:** outputs grouped by the transaction that paid them.
/// - **Outgoing:** outputs grouped by the transaction that spent them (or,
///   not yet in a block, the one signed to spend them). What left the
///   wallet is what they spent less the change the same transaction paid
///   back; with this wallet's own record, the amount paid and the fee.
/// - Confirmations count from the last verified block, as the balance does.
fn history(scan: &ScanState, sends: &[SentRecord], limit: usize) -> Vec<XmrHistoryItem> {
    use std::collections::BTreeMap;

    let tip = scan.verified_tip();
    // Blocks deep, as `Balance` counts them: `tip + 1 - height`.
    // Monero's target block time: what `about_time` counts back by.
    const BLOCK_SECS: u64 = 120;
    let about = |height: u64| match tip {
        Some(t) if scan.tip_time > 0 => Some(
            scan.tip_time
                .saturating_sub(t.saturating_sub(height).saturating_mul(BLOCK_SECS)),
        ),
        _ => None,
    };
    let deep = |height: u64| match tip {
        Some(t) if t >= height => t.saturating_sub(height).saturating_add(1),
        _ => 0,
    };

    struct Spend {
        spent: u64,
        height: Option<u64>,
        signed_at: u64,
    }
    let mut spends: BTreeMap<[u8; 32], Spend> = BTreeMap::new();
    for o in &scan.outputs {
        let (hash, height, signed_at) = match (o.spent, o.pending) {
            (Some((h, at)), _) => (h, Some(at), 0),
            (None, Some((h, signed))) => (h, None, signed),
            (None, None) => continue,
        };
        let s = spends.entry(hash).or_insert(Spend {
            spent: 0,
            height: None,
            signed_at: 0,
        });
        s.spent = s.spent.saturating_add(o.amount);
        if let Some(h) = height {
            s.height = Some(s.height.map_or(h, |x| x.max(h)));
        }
        s.signed_at = s.signed_at.max(signed_at);
    }

    struct Received {
        amount: u64,
        height: u64,
        miner: bool,
        unlock_block: Option<u64>,
        unlock_time: Option<u64>,
    }
    let mut received: BTreeMap<[u8; 32], Received> = BTreeMap::new();
    for o in &scan.outputs {
        let r = received.entry(o.tx).or_insert(Received {
            amount: 0,
            height: o.height,
            miner: false,
            unlock_block: None,
            unlock_time: None,
        });
        r.amount = r.amount.saturating_add(o.amount);
        r.height = r.height.max(o.height);
        r.miner |= o.miner;
        // Only a lock not yet over is kept, judged as the balance judges it.
        match o.lock {
            Lock::None => {}
            Lock::Block(n) => {
                if tip.is_none_or(|t| t.saturating_add(1) < n) {
                    r.unlock_block = Some(r.unlock_block.map_or(n, |x| x.max(n)));
                }
            }
            Lock::Time(t) => {
                if scan.tip_time.saturating_add(TIME_LOCK_LEEWAY) < t {
                    r.unlock_time = Some(r.unlock_time.map_or(t, |x| x.max(t)));
                }
            }
        }
    }

    /// (pending, height, signed_at): what the rows are ordered by.
    type Newness = (bool, u64, u64);
    let mut rows: Vec<(Newness, [u8; 32], XmrHistoryItem)> = Vec::new();
    for (hash, s) in &spends {
        let change = received.get(hash).map_or(0, |r| r.amount);
        let record = sends.iter().find(|r| &r.hash == hash);
        let (amount, fee, at_most) = match record {
            Some(r) => (r.amount, Some(r.fee), false),
            // Not in a block: its change isn't found yet.
            None if s.height.is_none() => (s.spent, None, true),
            None => (s.spent.saturating_sub(change), None, false),
        };
        let confirmations = s.height.map_or(0, deep);
        let state = match s.height {
            None => "pending",
            Some(_) if confirmations < CONFIRMATIONS => "confirming",
            Some(_) => "done",
        };
        rows.push((
            (s.height.is_none(), s.height.unwrap_or(0), s.signed_at),
            *hash,
            XmrHistoryItem {
                txid: hex::encode(hash),
                outgoing: true,
                amount: xmr_text(amount),
                fee: fee.map(xmr_text),
                at_most,
                height: s.height,
                confirmations,
                needed: CONFIRMATIONS,
                state,
                miner: false,
                unlock_block: None,
                unlock_time: None,
                about_time: s.height.and_then(about),
            },
        ));
    }
    for (hash, r) in &received {
        // Change of a payment of this wallet's: part of that payment's row.
        if spends.contains_key(hash) {
            continue;
        }
        let needed = if r.miner {
            MINER_CONFIRMATIONS
        } else {
            CONFIRMATIONS
        };
        let confirmations = deep(r.height);
        let locked = r.unlock_block.is_some() || r.unlock_time.is_some();
        let state = if confirmations < needed {
            "confirming"
        } else if locked {
            "locked"
        } else {
            "done"
        };
        rows.push((
            (false, r.height, 0),
            *hash,
            XmrHistoryItem {
                txid: hex::encode(hash),
                outgoing: false,
                amount: xmr_text(r.amount),
                fee: None,
                at_most: false,
                height: Some(r.height),
                confirmations,
                needed,
                state,
                miner: r.miner,
                unlock_block: r.unlock_block,
                unlock_time: r.unlock_time,
                about_time: about(r.height),
            },
        ));
    }
    // Newest first; the hash only breaks ties, so the order is the same
    // every time.
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rows.into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect()
}

impl AppCore {
    pub fn xmr_settings(&self) -> XmrSettings {
        XmrSettings::load(&self.wallet_dir)
    }

    /// Takes the store for `address` out of `slot` (another wallet's is
    /// dropped), or loads it; a damaged file is said in `damaged`.
    fn take_xmr_store(
        &self,
        slot: &mut Option<XmrStore>,
        address: &str,
        history: &crate::history_file::HistoryFile,
        damaged: &mut bool,
    ) -> XmrStore {
        match slot.take().filter(|s| s.address == address) {
            Some(store) => store,
            None => {
                let (store, bad) = XmrStore::load(history, address);
                *damaged |= bad;
                store
            }
        }
    }

    /// Puts a store back, unless XMR closed since `epoch` (a lock, or
    /// another wallet): then it is dropped, as it was saved.
    fn put_xmr_store(&self, slot: &mut Option<XmrStore>, store: XmrStore, epoch: u64) {
        if self.xmr_epoch.load(Ordering::SeqCst) == epoch {
            *slot = Some(store);
        }
    }

    /// The open side's address, the epoch, and where its store is kept.
    fn xmr_address_and_epoch(
        &self,
    ) -> Result<(String, u64, crate::history_file::HistoryFile), UserError> {
        let epoch = self.xmr_epoch.load(Ordering::SeqCst);
        let (address, history) = lock(&self.xmr)
            .as_ref()
            .map(|s| (s.address.clone(), s.history.clone()))
            .ok_or(XMR_NOT_OPEN)?;
        Ok((address, epoch, history))
    }

    /// Turns XMR on or off, opening or closing it at once if this wallet is
    /// unlocked. Turning it on is refused on mainnet. Where scanning starts
    /// is kept.
    pub fn set_xmr_enabled(&self, enabled: bool) -> Result<XmrSettings, UserError> {
        let mut settings = self.xmr_settings();
        settings.enabled = enabled;
        if enabled {
            xmr_allowed(self.network, &settings, false)?;
        }
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        settings.save(&self.wallet_dir)?;
        if self.xmr_gate().is_ok() {
            self.open_xmr();
        } else {
            self.close_xmr();
        }
        Ok(self.shown_xmr_settings(settings))
    }

    /// The XMR settings for the screens: with the own node in use and any
    /// change waiting, from the sealed safety file (none while locked).
    pub fn xmr_settings_shown(&self) -> XmrSettings {
        self.shown_xmr_settings(self.xmr_settings())
    }

    fn shown_xmr_settings(&self, mut settings: XmrSettings) -> XmrSettings {
        let (now, waiting) = self.xmr_own_node_now();
        settings.own_node = now;
        settings.own_node_waiting = waiting.as_ref().map(|w| w.url.clone());
        settings.own_node_from = waiting.map(|w| w.effective_at);
        settings
    }

    /// The own node in use and a change waiting, from the sealed safety
    /// file; none while the wallet is locked. Takes the session's lock:
    /// never called holding `xmr_store` or `xmr`.
    fn xmr_own_node_now(
        &self,
    ) -> (
        Option<String>,
        Option<keystead_wallet_core::safety::PendingXmrNode>,
    ) {
        self.with_wallet(|active| active.wallet.xmr_own_node().map_err(say))
            .unwrap_or((None, None))
    }

    /// Sets or clears (`None` or blank) the user's own Monero node (Advanced
    /// mode, open decision #87 option (c)). The address is checked
    /// (`keystead_xmr::check_own_node_url`: https, or plain http to this
    /// computer only; no user name or password, at most 200 characters).
    /// By the spending-safety rule (XMR review #3): back to the public
    /// nodes is stricter and applies at once; a node not in use is believed
    /// alone, so it needs the password and takes effect 24 hours later
    /// (`own_node_from`). It is kept sealed in the safety file. When the
    /// node in use changes, an open XMR side is closed and opened again, so
    /// the next question goes to the new source (a payment shown and not
    /// yet approved is cancelled by that), and the recent blocks are
    /// scanned again from it.
    pub fn set_xmr_own_node(
        &self,
        url: Option<String>,
        password: Option<&str>,
    ) -> Result<XmrSettings, UserError> {
        let own_node = match url.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(url) => Some(check_own_node_url(url).map_err(|e| {
                let text = e.to_string();
                let mut chars = text.chars();
                match chars.next() {
                    Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
                    None => text,
                }
            })?),
        };
        if !keystead_wallet_core::Wallet::exists(&self.wallet_dir) {
            return Err("Create or restore a wallet first.".into());
        }
        let (before, _) = self.xmr_own_node_now();
        self.with_wallet(|active| {
            active
                .wallet
                .set_xmr_own_node(own_node.as_deref(), password)
                .map_err(|e| own_node_error(e, password.is_some()))
        })?;
        let settings = self.xmr_settings_shown();
        let in_use = lock(&self.xmr).as_ref().map(|s| s.own_node.clone());
        if settings.own_node != before || in_use.is_some_and(|n| n != settings.own_node) {
            self.close_xmr();
            self.open_xmr();
        } else if let Some(side) = lock(&self.xmr).as_mut() {
            side.own_node_due = settings.own_node_from;
        }
        Ok(settings)
    }

    /// Sets the Monero block scanning starts at (a restored wallet, or
    /// "search earlier"), and scans again from there. Refused while a
    /// payment is on its way; decoys already chosen are kept for the
    /// outputs found again.
    pub fn set_xmr_scan_from(&self, height: u64) -> Result<XmrSettings, UserError> {
        self.xmr_gate()?;
        let network = network_for(self.network).map_err(say)?;
        // Never past where the chain can be by the clock, with a week's
        // margin: that would skip money still to come.
        let latest = start::estimate(network, unix_now()).saturating_add(2 * start::MARGIN);
        if height > latest {
            return Err(format!(
                "Monero hasn't reached block {height} yet. Choose an earlier date."
            ));
        }
        let (address, epoch, history) = self.xmr_address_and_epoch()?;
        // Lock order: the store first.
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        let on_its_way = !store.sent.is_empty()
            || store.scan.as_ref().is_some_and(|scan| {
                scan.outputs
                    .iter()
                    .any(|o| o.spent.is_none() && o.pending.is_some())
            });
        if on_its_way {
            self.put_xmr_store(&mut slot, store, epoch);
            return Err(
                "A payment of this wallet's is still on its way. Change where scanning starts \
                 once it has gone through."
                    .into(),
            );
        }
        let mut next = store.clone();
        if let Some(scan) = &next.scan {
            for o in scan.outputs.iter().filter(|o| o.spent.is_none()) {
                // A given-up payment's marks too (XMR review #1): a new scan
                // must not let the next payment skip its outputs.
                if o.ring.is_some() || !o.given_up.is_empty() {
                    next.carried.push(Carried {
                        key: o.key,
                        ring: o.ring.clone().unwrap_or_default(),
                        ring_tip: o.ring_tip,
                        ring_tries: o.ring_tries,
                        given_up: o.given_up.clone(),
                    });
                }
            }
            for (key, marks) in &scan.kept_marks {
                next.carried.push(Carried {
                    key: *key,
                    ring: Vec::new(),
                    ring_tip: 0,
                    ring_tries: 0,
                    given_up: marks.clone(),
                });
            }
        }
        // Subaddresses handed out stay handed out, and watched.
        let mut fresh = ScanState::new(height);
        fresh.issued = store
            .scan
            .as_ref()
            .map(|scan| scan.issued.clone())
            .unwrap_or_default();
        next.scan = Some(fresh);
        // The store first: if it can't be saved, nothing changes.
        if let Err(e) = next.save() {
            self.put_xmr_store(&mut slot, store, epoch);
            return Err(e);
        }
        let snapshot = next.scan.clone();
        self.put_xmr_store(&mut slot, next, epoch);
        drop(slot);
        let mut settings = self.xmr_settings();
        settings.start = Some(XmrStart {
            address,
            height,
            chosen: true,
            reset: false,
        });
        settings.save(&self.wallet_dir)?;
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.snapshot = snapshot;
            side.problem = None;
            side.heavy = None;
        }
        self.activity
            .push(format!("XMR scanning starts again from block {height}"));
        Ok(self.shown_xmr_settings(settings))
    }

    /// "About when did you make this wallet?": scans from a week before
    /// the Monero block of that time (Unix seconds; ADR 0059 #5). Zero
    /// scans everything ("I've used these words elsewhere").
    pub fn set_xmr_scan_from_date(&self, time: u64) -> Result<XmrSettings, UserError> {
        let network = network_for(self.network).map_err(say)?;
        let height = if time == 0 {
            0
        } else {
            start::height_at(network, time)
        };
        self.set_xmr_scan_from(height)
    }

    pub(crate) fn xmr_gate(&self) -> Result<(), UserError> {
        xmr_allowed(self.network, &self.xmr_settings(), env_on())
    }

    /// Opens XMR for the unlocked wallet, if it is on. Logged, never fatal.
    pub(crate) fn open_xmr(&self) {
        if self.xmr_gate().is_err() || lock(&self.xmr).is_some() {
            return;
        }
        let Ok(network) = network_for(self.network) else {
            return;
        };
        // Whatever an earlier wallet left is not this one's. Lock order:
        // the store first, and nothing else is held here.
        *lock(&self.xmr_store) = None;
        // From the sealed safety file (XMR review #3).
        let (own_node, waiting) = self.xmr_own_node_now();
        let own_node_due = waiting.map(|w| w.effective_at);
        let sources = xmr_sources_for(network, own_node.as_deref(), &lock(&self.xmr_sources));
        // Stored while the session is held, so a lock can't leave this
        // behind. Lock order: session, then `xmr`.
        let opened = self.with_wallet(|active| {
            let address = active.wallet.xmr_address().map_err(say)?;
            let session = Arc::new(active.wallet.xmr_session().map_err(say)?);
            let restored = active.wallet.is_restored().map_err(say)?;
            let history = crate::history_file::HistoryFile::new(
                &self.wallet_dir,
                active.wallet.at_rest(),
                active.wallet.history_sealed(),
            );
            let mut xmr = lock(&self.xmr);
            if xmr.is_none() {
                *xmr = Some(XmrSide {
                    address,
                    history,
                    network,
                    session,
                    sources,
                    restored,
                    snapshot: None,
                    sends: Vec::new(),
                    tip: None,
                    problem: None,
                    heavy: None,
                    on_its_way: 0,
                    resent_at: 0,
                    pending: None,
                    priority: Priority::Normal,
                    own_node,
                    own_node_due,
                    fee_capped: false,
                });
            }
            Ok(())
        });
        if opened.is_ok() {
            self.activity.push("XMR opened");
        }
    }

    /// Closes XMR: the keys are wiped once a scan in progress lets go of
    /// them. When XMR is turned off, a payment shown and not signed gives
    /// its count back; when the wallet locks the session is gone already,
    /// so it stays counted until it ages out, as a Bitcoin one does.
    pub(crate) fn close_xmr(&self) {
        self.cancel_xmr_send();
        self.xmr_epoch.fetch_add(1, Ordering::SeqCst);
        *lock(&self.xmr) = None;
        // A scan or a payment in progress holds the store, and drops it
        // itself on seeing the epoch changed.
        if let Ok(mut store) = self.xmr_store.try_lock() {
            *store = None;
        }
    }

    /// Follows the Monero chain for up to 20 seconds, then hands waiting
    /// payments out again and gives up those no node has. Blocking (it
    /// asks nodes over the internet): called from a thread of its own. No
    /// lock but the scan state's is held while nodes are asked.
    pub fn xmr_tick(&self) {
        if self.xmr_gate().is_err() {
            return;
        }
        // A change of own node whose 24 hours are over: XMR is opened
        // again on the new source (XMR review #3). Nothing is held here.
        let due = lock(&self.xmr)
            .as_ref()
            .and_then(|s| s.own_node_due.map(|at| (at, s.own_node.clone())));
        if let Some((at, in_use)) = due {
            if unix_now() >= at {
                let (now_used, waiting) = self.xmr_own_node_now();
                if now_used != in_use {
                    self.activity
                        .push("The Monero node change chosen a day ago is now in effect");
                    self.close_xmr();
                    self.open_xmr();
                    return;
                }
                if let Some(side) = lock(&self.xmr).as_mut() {
                    side.own_node_due = waiting.map(|w| w.effective_at);
                }
            }
        }
        let epoch = self.xmr_epoch.load(Ordering::SeqCst);
        let (session, sources, address, network, restored, resend, history, own_node) = {
            let mut xmr = lock(&self.xmr);
            let Some(side) = xmr.as_mut() else {
                return;
            };
            let now = unix_now();
            let resend = now.saturating_sub(side.resent_at) >= RESEND_SECS;
            if resend {
                side.resent_at = now;
            }
            (
                Arc::clone(&side.session),
                side.sources.clone(),
                side.address.clone(),
                side.network,
                side.restored,
                resend,
                side.history.clone(),
                side.own_node.clone(),
            )
        };
        let nodes = refs(&sources);
        let mut settings = self.xmr_settings();
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let mut store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        let mut problem = damaged.then(|| DAMAGED.to_string());
        if damaged {
            // Its records of subaddresses handed out are gone: none is
            // handed out until the scan has caught up again.
            if let Some(start) = settings.start.as_mut().filter(|s| s.address == address) {
                start.reset = true;
                let _ = settings.save(&self.wallet_dir);
            }
        }
        let mut heavy = None;
        let mut tip = None;
        if store.scan.is_none() {
            store.scan = match (settings.start_for(&address), restored) {
                (Some(from), _) => Some(ScanState::new(from)),
                // A restored wallet waits for the user (ADR 0059 #5).
                (None, true) => None,
                (None, false) => match agreed_tip(&nodes) {
                    Some(t) => {
                        let height = start::clamp(start::estimate(network, unix_now()), t);
                        // Kept outside the scan's file too, so a damaged
                        // file never moves it (review of stage 4, M3).
                        settings.start = Some(XmrStart {
                            address: address.clone(),
                            height,
                            chosen: false,
                            reset: false,
                        });
                        if settings.save(&self.wallet_dir).is_ok() {
                            Some(ScanState::new(height))
                        } else {
                            None
                        }
                    }
                    None => {
                        problem.get_or_insert_with(|| {
                            "Your XMR couldn't be checked: not enough Monero nodes answered. It \
                             will be tried again."
                                .to_string()
                        });
                        None
                    }
                },
            };
            if store.scan.is_some() {
                let _ = store.save();
            }
        }
        // Built from another source (an own node set, changed or dropped):
        // the recent blocks are fetched again from this one, so what the
        // old source alone said is checked again (XMR review #3). Not while
        // a payment is on its way (re-review R1), as "search earlier" waits
        // too: stepping back would drop its outputs' pending marks and
        // rings, so it could be paid twice or its real input shown by a
        // second ring. The check waits; the scan goes on from the new
        // source meanwhile.
        let on_its_way = !store.sent.is_empty()
            || store.scan.as_ref().is_some_and(|scan| {
                scan.outputs
                    .iter()
                    .any(|o| o.spent.is_none() && o.pending.is_some())
            });
        if store.source != own_node && !on_its_way {
            if let Some(scan) = store.scan.as_mut() {
                if let Some(from) = scan.recheck_recent() {
                    self.activity.push(format!(
                        "The Monero node changed: XMR is checked again from block {from}"
                    ));
                }
            }
            store.source = own_node.clone();
            let _ = store.save();
        }
        if let Some(mut scan) = store.scan.take() {
            let began = Instant::now();
            let mut since_save = 0;
            // The newest block two operators have, known before the scan
            // gets there, so the screens can say how far it has to go.
            if tip.is_none() {
                tip = agreed_tip(&nodes);
            }
            loop {
                if self.xmr_epoch.load(Ordering::SeqCst) != epoch {
                    break;
                }
                match session.scan_step(&mut scan, &nodes) {
                    Ok(Step::UpToDate { tip: t }) => {
                        tip = Some(t);
                        break;
                    }
                    Ok(Step::Scanned { .. } | Step::SteppedBack { .. }) => {
                        // Shown as it goes, not only at the end of the tick.
                        self.xmr_progress(epoch, &address, &scan, tip);
                    }
                    Err(e) => {
                        if let SyncError::TooHeavy(h) = e {
                            heavy = Some(h);
                        }
                        problem.get_or_insert_with(|| sync_words(&e));
                        break;
                    }
                }
                since_save += 1;
                if since_save >= SAVE_EVERY {
                    since_save = 0;
                    store.scan = Some(scan.clone());
                    store.restore_carried();
                    let _ = store.save();
                    if let Some(s) = store.scan.take() {
                        scan = s;
                    }
                }
                if began.elapsed() >= TICK_BUDGET {
                    break;
                }
            }
            store.scan = Some(scan);
            store.restore_carried();
        }
        if resend {
            self.xmr_resend(&mut store, &nodes);
        }
        let _ = store.save();
        let snapshot = store.scan.clone();
        let sends = store.sends.clone();
        let on_its_way = store.sent.len();
        self.put_xmr_store(&mut slot, store, epoch);
        drop(slot);
        drop(session);
        if let Some(side) = lock(&self.xmr).as_mut() {
            if self.xmr_epoch.load(Ordering::SeqCst) != epoch || side.address != address {
                return;
            }
            side.snapshot = snapshot;
            side.sends = sends;
            side.on_its_way = on_its_way;
            side.problem = problem;
            side.heavy = heavy;
            if tip.is_some() {
                side.tip = tip;
            }
        }
    }

    /// What the scan has reached, for the screens, while it goes on. Lock
    /// order: the store is held, then `xmr`, briefly.
    fn xmr_progress(&self, epoch: u64, address: &str, scan: &ScanState, tip: Option<u64>) {
        if let Some(side) = lock(&self.xmr).as_mut() {
            if self.xmr_epoch.load(Ordering::SeqCst) != epoch || side.address != address {
                return;
            }
            side.snapshot = Some(scan.clone());
            if tip.is_some() {
                side.tip = tip;
            }
        }
    }

    /// Hands each payment not in a block out again; keeps those in a block
    /// until 10 deep; gives up those two operators don't have, long after
    /// signing, and any pending output whose payment has no record here (a
    /// reorganisation brought it back, review of stage 4, M5).
    fn xmr_resend(&self, store: &mut XmrStore, nodes: &[&dyn ChainSource]) {
        let Some(scan) = store.scan.as_mut() else {
            return;
        };
        let now = unix_now();
        let mainnet = self.network == Network::Mainnet;
        // The wallet's own verified tip: the give-up counts blocks by it,
        // and a node behind it isn't believed about "missing" (XMR review #6, #8).
        let tip = scan.verified_tip();
        let mut kept = Vec::new();
        for mut out in std::mem::take(&mut store.sent) {
            if out.signed_tip.is_none() {
                out.signed_tip = tip;
            }
            match standing(scan, &out.hash) {
                Standing::Done => continue,
                Standing::Shallow => {
                    kept.push(out);
                    continue;
                }
                Standing::Out => {}
            }
            // A refusal is usually "already known": nothing to do.
            if xmr_resend_due(out.signed_at, now, mainnet) {
                let _ = publish(nodes, &out.bytes);
            }
            // Not yet known when signed: never given up on mainnet.
            let signed_tip = out.signed_tip.unwrap_or(u64::MAX);
            if xmr_give_up_due(out.signed_at, now, signed_tip, tip, mainnet)
                && gone(nodes, &out.hash, tip)
            {
                // Its outputs stay marked: the next payment spends one, so
                // the two can never both be mined (XMR review #1).
                give_up(scan, &out.hash);
                self.activity.push(
                    "An XMR payment no Monero node had was given up; its money counts again, and \
                     your next XMR payment cancels it",
                );
                continue;
            }
            kept.push(out);
        }
        store.sent = kept;
        let mut orphans: Vec<([u8; 32], u64)> = scan
            .outputs
            .iter()
            .filter(|o| o.spent.is_none())
            .filter_map(|o| o.pending)
            .filter(|(h, _)| !store.sent.iter().any(|s| &s.hash == h))
            .collect();
        orphans.sort_unstable();
        orphans.dedup_by_key(|(h, _)| *h);
        // Each one's tip when first seen, kept for the block count.
        store
            .orphans
            .retain(|o| orphans.iter().any(|(h, _)| *h == o.hash));
        if let Some(t) = tip {
            for (hash, _) in &orphans {
                if !store.orphans.iter().any(|o| &o.hash == hash) {
                    store.orphans.push(OrphanSeen {
                        hash: *hash,
                        tip: t,
                    });
                }
            }
        }
        for (hash, since) in orphans {
            let seen = store
                .orphans
                .iter()
                .find(|o| o.hash == hash)
                .map_or(u64::MAX, |o| o.tip);
            if xmr_give_up_due(since, now, seen, tip, mainnet) && gone(nodes, &hash, tip) {
                give_up(scan, &hash);
                self.activity.push(
                    "An XMR payment taken out of the chain never came back; its money counts \
                     again",
                );
            }
        }
    }

    pub fn xmr_status(&self) -> XmrStatus {
        let network = match network_for(self.network) {
            Ok(MoneroNetwork::Stagenet) => "stagenet",
            Ok(MoneroNetwork::Testnet) => "testnet",
            Ok(MoneroNetwork::Mainnet) | Err(_) => "mainnet",
        }
        .to_string();
        let (price_usd, price_fresh) =
            crate::price::shown_price(self.network, *lock(&self.xmr_price), unix_now());
        let settings = self.xmr_settings();
        let mut status = XmrStatus {
            // DECISION #87: false on mainnet while the gate is off.
            available: network_for(self.network).is_ok(),
            enabled: self.xmr_gate().is_ok(),
            running: false,
            spendable: "0".into(),
            locked: "0".into(),
            waiting: 0,
            sync: "off",
            sync_words: "XMR is off.".into(),
            scanned_to: None,
            tip: None,
            scan_from: None,
            heavy_block: None,
            ring_retry: false,
            price_usd,
            price_fresh,
            network,
        };
        if !status.enabled {
            return status;
        }
        let xmr = lock(&self.xmr);
        let Some(side) = xmr.as_ref() else {
            status.sync_words = XMR_NOT_OPEN.into();
            return status;
        };
        status.running = true;
        status.tip = side.tip;
        status.heavy_block = side.heavy;
        status.waiting = side.on_its_way;
        status.scan_from = settings.start_for(&side.address);
        if let Some(scan) = &side.snapshot {
            let Balance { spendable, locked } = scan.balance();
            status.spendable = xmr_text(spendable);
            status.locked = xmr_text(locked);
            status.scanned_to = scan.verified_tip();
            status.scan_from = Some(scan.start);
            status.ring_retry = scan
                .outputs
                .iter()
                .any(|o| o.ring.is_none() && o.ring_tries > 0);
        }
        let needs_start = side.restored && settings.start_for(&side.address).is_none();
        (status.sync, status.sync_words) = match (&side.snapshot, &side.problem, side.heavy) {
            (_, _, Some(h)) => (
                "heavy",
                format!(
                    "Monero block {h} is too heavy to scan quickly; scanning stopped there. You \
                     can let it through: it may keep this computer busy for a while."
                ),
            ),
            (_, Some(p), None) => ("problem", p.clone()),
            (None, None, None) if needs_start => (
                "needs_start",
                "Tell the wallet about when you made it, so it can find your XMR.".into(),
            ),
            (None, None, None) => ("starting", "Asking Monero nodes for your XMR…".into()),
            (Some(scan), None, None) => match (scan.verified_tip(), side.tip) {
                (Some(at), Some(tip)) if at >= tip => (
                    "ok",
                    "Up to date, checked by Monero nodes of two different operators.".into(),
                ),
                (Some(at), Some(tip)) => ("scanning", scanning_words(at, tip)),
                _ => (
                    "scanning",
                    "Looking for your XMR… Amounts may be missing until it's done.".into(),
                ),
            },
        };
        status
    }

    /// XMR payments in and out, newest first, at most `limit`: from what
    /// the scan has found, on this device only (nothing is asked of a
    /// node). Empty until the scan has begun.
    pub fn xmr_history(&self, limit: u32) -> Result<Vec<XmrHistoryItem>, UserError> {
        self.xmr_gate()?;
        let xmr = lock(&self.xmr);
        let side = xmr.as_ref().ok_or(XMR_NOT_OPEN)?;
        let limit = usize::try_from(limit).unwrap_or(usize::MAX);
        Ok(side
            .snapshot
            .as_ref()
            .map(|scan| history(scan, &side.sends, limit))
            .unwrap_or_default())
    }

    /// The primary address to receive XMR at, with its QR code.
    /// A fresh subaddress to receive XMR at, with its QR code (ADR 0059 #4:
    /// a new one each time, never more than 150 past the highest paid). It
    /// is saved as handed out before it is shown.
    pub fn xmr_receive(&self) -> Result<ReceiveInfo, UserError> {
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        self.xmr_gate()?;
        let (address, epoch, history) = self.xmr_address_and_epoch()?;
        let (restored, tip) = lock(&self.xmr)
            .as_ref()
            .map(|s| (s.restored, s.tip))
            .ok_or(XMR_NOT_OPEN)?;
        // A wallet made here, scanning from its own start, has handed out
        // nothing it doesn't know of. A restored one, a new start or rebuilt
        // records may not know which subaddresses were already handed out
        // and paid until the scan has caught up (review of subaddresses, M3).
        let fresh = !restored
            && self
                .xmr_settings()
                .start
                .is_some_and(|s| s.address == address && !s.chosen && !s.reset);
        // Lock order: the store, then the session.
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let mut store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        let result = match store.scan.as_mut() {
            None => Err(
                "XMR is still starting. Try again in a moment, once it says where it is looking \
                 from."
                    .to_string(),
            ),
            Some(scan) if !(fresh || scan.caught_up) => Err(match (scan.verified_tip(), tip) {
                (Some(at), Some(tip)) => format!(
                    "The wallet is still looking through the Monero chain (block {at} of {tip}). \
                     A new address is given once it's done, so it never repeats one already used."
                ),
                _ => "The wallet is still looking through the Monero chain. A new address is \
                      given once it's done, so it never repeats one already used."
                    .to_string(),
            }),
            Some(scan) => {
                let before = scan.clone();
                match self
                    .with_wallet(|active| active.wallet.xmr_receive_address(scan).map_err(say))
                {
                    Err(e) => Err(e),
                    Ok(sub) => match store.save() {
                        Ok(()) => Ok(sub),
                        // Not saved, so never shown: not handed out either.
                        Err(e) => {
                            store.scan = Some(before);
                            Err(e)
                        }
                    },
                }
            }
        };
        let snapshot = store.scan.clone();
        self.put_xmr_store(&mut slot, store, epoch);
        drop(slot);
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.snapshot = snapshot;
        }
        let sub = result?;
        let qr = qr_modules(&sub)?;
        Ok(ReceiveInfo { address: sub, qr })
    }

    /// The primary address `(0, 0)`: shown in Advanced mode and the export,
    /// never offered for receiving in Simple mode (ADR 0059 #4).
    pub fn xmr_primary_address(&self) -> Result<String, UserError> {
        // An address that can be paid: only once the phrase is backed up
        // (review of subaddresses, M4).
        if !self.with_wallet(|active| active.wallet.backup_confirmed().map_err(say))? {
            return Err("Confirm your recovery phrase before receiving money.".into());
        }
        self.xmr_gate()?;
        lock(&self.xmr)
            .as_ref()
            .map(|side| side.address.clone())
            .ok_or_else(|| XMR_NOT_OPEN.to_string())
    }

    /// The password, checked as for the recovery phrase (stretched before the
    /// wallet is taken, so the rest of the app isn't held up).
    fn check_password(&self, password: &str) -> Result<(), UserError> {
        keystead_wallet_core::Wallet::recovery_phrase(&self.wallet_dir, self.network, password)
            .map(drop)
            .map_err(|e| match e {
                WalletError::Keystore(
                    keystead_wallet_core::keystore::KeystoreError::WrongPasswordOrCorrupt,
                ) => "That password is not right.".to_string(),
                other => say(other),
            })
    }

    /// The export's contents, after the password (each time). The restore
    /// height is where this wallet's scanning starts.
    fn xmr_export_contents(
        &self,
        password: &str,
        full: bool,
    ) -> Result<(keystead_xmr::ExportContents, bool), UserError> {
        self.xmr_gate()?;
        self.check_password(password)?;
        let address = self.xmr_primary_address_unchecked()?;
        let known = self.xmr_settings().start_for(&address);
        let contents = self.with_wallet(|active| {
            active
                .wallet
                .xmr_export(full, known.unwrap_or(0))
                .map_err(say)
        })?;
        Ok((contents, known.is_some()))
    }

    /// Advanced mode's "Export Monero keys" (ADR 0059): view-only by
    /// default; `full` adds the 25 words and the spend key. Needs the
    /// password every time.
    pub fn xmr_export(&self, password: &str, full: bool) -> Result<XmrExportView, UserError> {
        let (c, known) = self.xmr_export_contents(password, full)?;
        self.activity.push(if full {
            "The full Monero export was shown"
        } else {
            "The view-only Monero export was shown"
        });
        Ok(XmrExportView {
            network: c.network.clone(),
            address: c.address.clone(),
            restore_height: known.then_some(c.restore_height),
            view_key: SecretText::new(&c.view_key),
            words: c.words.as_deref().map(SecretText::new),
            spend_key: c.spend_key.as_deref().map(SecretText::new),
        })
    }

    /// "Save encrypted": the export sealed under `file_password`, written
    /// to a new file at `path` (chosen in a dialog Rust opened), readable
    /// only by this user. Refused in a folder that looks synced to the
    /// cloud unless `allow_cloud`. A plaintext file is never written.
    pub fn save_xmr_export(
        &self,
        password: &str,
        full: bool,
        file_password: &str,
        path: &Path,
        allow_cloud: bool,
    ) -> Result<SavedXmrExport, UserError> {
        if !allow_cloud && looks_cloud_synced(path) {
            return Err(CLOUD_FOLDER.into());
        }
        let (contents, _) = self.xmr_export_contents(password, full)?;
        let sealed = keystead_xmr::export::seal(&contents, file_password).map_err(say)?;
        drop(contents);
        let mut file =
            keystead_wallet_core::private_file::create_new_private(path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    "A file with that name is already there. Choose a new name.".to_string()
                } else {
                    "Could not save the file there.".to_string()
                }
            })?;
        file.write_all(&sealed)
            .and_then(|()| file.sync_all())
            .map_err(|_| "Could not save the file there.".to_string())?;
        self.activity.push("An encrypted Monero export was saved");
        Ok(SavedXmrExport {
            path: path.display().to_string(),
            full,
        })
    }

    fn xmr_primary_address_unchecked(&self) -> Result<String, UserError> {
        lock(&self.xmr)
            .as_ref()
            .map(|side| side.address.clone())
            .ok_or_else(|| XMR_NOT_OPEN.to_string())
    }

    /// Lets the block that stopped the scan through, however heavy.
    pub fn xmr_allow_heavy_block(&self) -> Result<(), UserError> {
        let height = lock(&self.xmr)
            .as_ref()
            .and_then(|s| s.heavy)
            .ok_or("No Monero block is waiting to be let through.")?;
        let (address, epoch, history) = self.xmr_address_and_epoch()?;
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let mut store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        let saved = match store.scan.as_mut() {
            Some(scan) => {
                scan.allow_heavy_block(height);
                store.save()
            }
            None => Err(XMR_NOT_OPEN.to_string()),
        };
        self.put_xmr_store(&mut slot, store, epoch);
        drop(slot);
        saved?;
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.heavy = None;
            side.problem = None;
        }
        Ok(())
    }

    /// The user's go-ahead to choose decoys again after a failed try
    /// (review of XMR stage 3, H-A), through `wallet-core`.
    pub fn xmr_allow_ring_retry(&self) -> Result<usize, UserError> {
        self.xmr_gate()?;
        let (address, epoch, history) = self.xmr_address_and_epoch()?;
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let mut store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        // Lock order: the store, then the session.
        let result = match store.scan.as_mut() {
            Some(scan) => self
                .with_wallet(|active| Ok(active.wallet.xmr_allow_ring_retry(scan)))
                .and_then(|n| store.save().map(|()| n)),
            None => Err(XMR_NOT_OPEN.to_string()),
        };
        let snapshot = store.scan.clone();
        self.put_xmr_store(&mut slot, store, epoch);
        drop(slot);
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.snapshot = snapshot;
        }
        result
    }

    /// Takes an agreed XMR price (micro-dollars per coin) seen at `now`.
    pub(crate) fn observe_xmr_price(&self, price: crate::price::MicroUsd, now: u64) {
        *lock(&self.xmr_price) = Some((price, now));
        if let Ok(per_coin) = u64::try_from(price) {
            let _ = self
                .with_wallet(|active| active.wallet.observe_usd_price(XMR, per_coin).map_err(say));
        }
    }

    pub(crate) fn observe_xmr_disagreement(&self) {
        let _ = self.with_wallet(|active| active.wallet.observe_usd_disagreement(XMR).map_err(say));
    }

    /// Runs `f` with the open Bitcoin and Litecoin wallets (for the dollar
    /// limit's history floor), then holding `xmr`. Called with the session
    /// held: the lock order is session, `btc`, `ltc`, `xmr`.
    fn with_xmr_and_others<T>(
        &self,
        f: impl FnOnce(&mut XmrSide, &[&BtcWallet]) -> Result<T, UserError>,
    ) -> Result<T, UserError> {
        let btc = lock(&self.btc);
        let ltc = lock(&self.ltc);
        let others: Vec<&BtcWallet> = btc
            .iter()
            .chain(ltc.iter())
            .map(|side| &side.wallet)
            .collect();
        let mut xmr = lock(&self.xmr);
        let side = xmr.as_mut().ok_or_else(|| XMR_NOT_OPEN.to_string())?;
        f(side, &others)
    }

    fn xmr_price_note(wallet: &keystead_wallet_core::Wallet) -> Option<String> {
        price_note(wallet.safety_state().ok()?.usd_price(XMR, unix_now())?)
            .map(|n| n.replace("Bitcoin", XMR))
    }

    /// The address checked for this network, before anything is counted.
    fn xmr_to(&self, to: &str) -> Result<keystead_xmr::XmrAddress, UserError> {
        let network = network_for(self.network).map_err(say)?;
        parse_address(to, network).map_err(say)
    }

    /// Builds an XMR payment under the spending-safety rules and shows what
    /// it costs. Nothing is signed until [`AppCore::confirm_xmr_send`],
    /// which asks the nodes for the fee at `priority` (Advanced mode's
    /// choice; Simple mode sends [`Priority::Normal`]). The priority
    /// changes only the fee rate asked: every fee check, and the dollar
    /// limit's count of [`MAX_FEE`], is the same at each.
    pub fn prepare_xmr_send(
        &self,
        to: &str,
        amount_text: &str,
        priority: Priority,
    ) -> Result<XmrSendPreview, UserError> {
        self.xmr_gate()?;
        let amount = parse_xmr(amount_text)?;
        let to = to.trim().to_string();
        let parsed = self.xmr_to(&to)?;
        let warning = xmr_warning(&parsed);
        // Faster's rate asked now, with no lock held, so a cap is said in
        // the approval (XMR review #7). No answer: nothing said here; the
        // payment then can't be planned without it either.
        let capped = if priority == Priority::Elevated {
            let sources = lock(&self.xmr)
                .as_ref()
                .map(|s| s.sources.clone())
                .unwrap_or_default();
            fee_rate_capped(&refs(&sources), priority).is_ok_and(|(_, capped)| capped)
        } else {
            false
        };
        self.with_wallet(|active| {
            let note = Self::xmr_price_note(&active.wallet);
            self.with_xmr_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.xmr_not_sent(old);
                }
                let scan = side.snapshot.as_ref().ok_or(NOT_FOUND_YET)?;
                match active.wallet.prepare_xmr_send(&to, amount, scan, others) {
                    Ok(prepared) => {
                        let p = XmrSendPreview {
                            fee_capped: capped,
                            ..preview(&prepared, warning.clone())
                        };
                        side.pending = Some(prepared);
                        side.priority = priority;
                        side.fee_capped = capped;
                        Ok(p)
                    }
                    Err(WalletError::Safety(SafetyError::NeedsWait)) => Ok(XmrSendPreview {
                        address: parsed.to_string(),
                        amount: xmr_text(amount),
                        max_fee: xmr_text(MAX_FEE),
                        total: xmr_text(amount.saturating_add(MAX_FEE)),
                        new_recipient: true,
                        needs_wait: true,
                        price_note: note,
                        warning: warning.clone(),
                        fee_capped: false,
                    }),
                    Err(e) => Err(say_priced(e, note)),
                }
            })
        })
    }

    /// Sends the payment last shown, once the user approves it through
    /// `approver`: the fee rate and decoys from two operators (no wallet
    /// lock held), then signed in `wallet-core`, its outputs marked pending
    /// and saved, then handed to the nodes.
    pub fn confirm_xmr_send(&self, approver: &dyn Approver) -> Result<String, UserError> {
        let (approval, terms, sources, priority, capped) = {
            let xmr = lock(&self.xmr);
            let side = xmr.as_ref().ok_or(XMR_NOT_OPEN)?;
            let prepared = side.pending.as_ref().ok_or(NO_XMR_PAYMENT)?;
            let warning = xmr_warning(prepared.to());
            (
                approval(prepared, warning.as_deref(), side.priority, side.fee_capped),
                shown(prepared),
                side.sources.clone(),
                side.priority,
                side.fee_capped,
            )
        };
        if !self.ask(approver, &approval)? {
            return Err(XMR_NOT_APPROVED.into());
        }
        let nodes = refs(&sources);
        let (address, epoch, history) = self.xmr_address_and_epoch()?;
        // Lock order: the store first; held until the payment is saved.
        let mut slot = lock(&self.xmr_store);
        let mut damaged = false;
        let mut store = self.take_xmr_store(&mut slot, &address, &history, &mut damaged);
        let result = if damaged {
            // Records lost: a payment now could spend what is on its way.
            self.give_back_xmr();
            Err(DAMAGED.to_string())
        } else {
            self.sign_and_keep(&mut store, &nodes, &terms, priority, capped)
        };
        let snapshot = store.scan.clone();
        let sends = store.sends.clone();
        self.put_xmr_store(&mut slot, store, epoch);
        drop(slot);
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.snapshot = snapshot;
            side.sends = sends;
        }
        let (prepared, out) = result?;
        let id = hex::encode(out.hash);
        let took = publish(&nodes, &out.bytes).unwrap_or_default();
        if let Some(side) = lock(&self.xmr).as_mut() {
            side.on_its_way = side.on_its_way.saturating_add(1);
        }
        // What happened is said whether or not the wallet locked meanwhile
        // (review of stage 4, M4); the dollar bucket is told if it can be.
        let _ = self.with_wallet(|active| {
            if took.is_empty() {
                active.wallet.xmr_maybe_sent(prepared);
                Ok(())
            } else {
                active.wallet.xmr_sent(prepared).map_err(say)
            }
        });
        if took.is_empty() {
            self.activity
                .push("An XMR payment's sending couldn't be confirmed");
            Err(format!(
                "No Monero node confirmed taking the payment. It may still go through, so don't \
                 send it again: the wallet hands it to them again, and if none has it after {} \
                 its money counts as yours again. It counts against today's limit either way. \
                 Its id: {id}",
                if self.network == Network::Mainnet {
                    format!("{} days", XMR_MAINNET_GIVE_UP_SECS / (24 * 3600))
                } else {
                    format!("{} minutes", XMR_GIVE_UP_SECS / 60)
                }
            ))
        } else {
            self.activity
                .push("An XMR payment was handed to Monero nodes");
            Ok(id)
        }
    }

    /// Gives the payment shown back to the dollar bucket, unsigned.
    fn give_back_xmr(&self) {
        let _ = self.with_wallet(|active| {
            if let Some(p) = lock(&self.xmr).as_mut().and_then(|s| s.pending.take()) {
                let _ = active.wallet.xmr_not_sent(p);
            }
            Ok(())
        });
    }

    /// Plans (network work, no wallet lock), signs and saves the payment
    /// shown, under the store's lock. Never hands anything out.
    fn sign_and_keep(
        &self,
        store: &mut XmrStore,
        nodes: &[&dyn ChainSource],
        terms: &Shown,
        priority: Priority,
        capped_shown: bool,
    ) -> Result<(PreparedXmrSend, Outgoing), UserError> {
        let Some(scan) = store.scan.as_mut() else {
            self.give_back_xmr();
            return Err(NOT_FOUND_YET.into());
        };
        let planned = plan_payment(scan, nodes, terms.1, priority);
        // Rings chosen are kept whatever happens next.
        let _ = store.save();
        let plan = match planned {
            Ok(plan) => plan,
            Err(e) => {
                self.give_back_xmr();
                return Err(send_words(&e));
            }
        };
        // Capped, and not said when it was approved: never paid silently
        // at a lower rate than chosen (XMR review #7).
        if plan.capped() && !capped_shown {
            self.give_back_xmr();
            return Err(
                "Monero's network fee rose above the most this wallet pays per unit of \
                        size since you reviewed the payment, so nothing was sent. Review it again."
                    .into(),
            );
        }
        let Some(scan) = store.scan.as_mut() else {
            self.give_back_xmr();
            return Err(NO_XMR_PAYMENT.into());
        };
        let signed_tip = scan.verified_tip();
        let (prepared, signed) = self.with_wallet(|active| {
            let mut xmr = lock(&self.xmr);
            let side = xmr.as_mut().ok_or(XMR_NOT_OPEN)?;
            let mut prepared = side.pending.take().ok_or(NO_XMR_PAYMENT)?;
            // Another payment took its place while the window was open:
            // given back, never signed.
            if &shown(&prepared) != terms {
                let _ = active.wallet.xmr_not_sent(prepared);
                return Err(crate::NOT_SHOWN.into());
            }
            match active.wallet.sign_xmr_send(&mut prepared, scan, plan) {
                Ok(signed) => Ok((prepared, signed)),
                Err(e) => {
                    let _ = active.wallet.xmr_not_sent(prepared);
                    Err(say(e))
                }
            }
        })?;
        let out = Outgoing {
            hash: signed.hash,
            bytes: signed.bytes(),
            signed_at: unix_now(),
            signed_tip,
        };
        store.sent.push(out.clone());
        store.record_send(SentRecord {
            hash: signed.hash,
            amount: prepared.amount(),
            fee: signed.fee,
        });
        if let Err(e) = store.save() {
            // Not kept, so never handed out: its outputs count again. Its
            // dollar count stays, as for any signed payment.
            store.sent.retain(|o| o.hash != out.hash);
            store.sends.retain(|r| r.hash != out.hash);
            if let Some(scan) = store.scan.as_mut() {
                release_pending(scan, &out.hash);
            }
            let _ = self.with_wallet(|active| {
                active.wallet.xmr_maybe_sent(prepared);
                Ok(())
            });
            return Err(format!("{e} Nothing was sent."));
        }
        Ok((prepared, out))
    }

    /// Drops the payment shown, giving its count back.
    pub fn cancel_xmr_send(&self) {
        self.give_back_xmr();
    }

    /// Schedules a large payment to a new address to wait 24 hours.
    pub fn schedule_xmr_send(
        &self,
        to: &str,
        amount_text: &str,
    ) -> Result<BtcScheduledItem, UserError> {
        self.xmr_gate()?;
        let amount = parse_xmr(amount_text)?;
        let to = to.trim().to_string();
        self.xmr_to(&to)?;
        self.with_wallet(|active| {
            let note = Self::xmr_price_note(&active.wallet);
            self.with_xmr_and_others(|side, others| {
                let scan = side.snapshot.as_ref().ok_or(NOT_FOUND_YET)?;
                let s = active
                    .wallet
                    .schedule_xmr_send(&to, amount, scan, others)
                    .map_err(|e| say_priced(e, note.clone()))?;
                Ok(scheduled_item(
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

    /// XMR payments waiting out their 24 hours.
    pub fn xmr_scheduled(&self) -> Result<Vec<BtcScheduledItem>, UserError> {
        self.with_wallet(|active| {
            let state = active.wallet.safety_state().map_err(say)?;
            let now = unix_now();
            let chain = state.chain_time();
            Ok(state
                .usd
                .scheduled
                .iter()
                .filter(|s| s.asset == XMR)
                .map(|s| {
                    scheduled_item(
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

    /// Builds a scheduled payment whose wait is over, to confirm with
    /// [`AppCore::confirm_xmr_send`].
    pub fn prepare_scheduled_xmr_send(&self, id: u64) -> Result<XmrSendPreview, UserError> {
        self.xmr_gate()?;
        self.with_wallet(|active| {
            self.with_xmr_and_others(|side, others| {
                if let Some(old) = side.pending.take() {
                    let _ = active.wallet.xmr_not_sent(old);
                }
                let scan = side.snapshot.as_ref().ok_or(NOT_FOUND_YET)?;
                let prepared = active
                    .wallet
                    .prepare_scheduled_xmr_send(id, scan, others)
                    .map_err(|e| say_priced(e, Self::xmr_price_note(&active.wallet)))?;
                let p = preview(&prepared, xmr_warning(prepared.to()));
                side.pending = Some(prepared);
                // Scheduled without a choice: sent at the usual priority.
                side.priority = Priority::Normal;
                side.fee_capped = false;
                Ok(p)
            })
        })
    }

    /// Tests: the Monero nodes faked.
    #[cfg(test)]
    pub(crate) fn use_xmr_sources(&self, factory: XmrSourcesFactory) {
        *lock(&self.xmr_sources) = factory;
    }
}

/// "Looking for your XMR: block 2,236,400 of 2,240,312 (3,912 to go)".
fn scanning_words(at: u64, tip: u64) -> String {
    format!(
        "Looking for your XMR: block {} of {} ({} to go). Amounts may be missing until it's done.",
        grouped(at),
        grouped(tip),
        grouped(tip.saturating_sub(at))
    )
}

/// A number with thousands separators.
fn grouped(n: u64) -> String {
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

fn scheduled_item(
    id: u64,
    address: String,
    units: u64,
    ready_at: u64,
    ready: bool,
    price_note: Option<String>,
) -> BtcScheduledItem {
    BtcScheduledItem {
        id,
        address,
        amount: format!("{} XMR", xmr_text(units)),
        ready_at,
        ready,
        price_note,
    }
}

#[cfg(test)]
mod tests {
    use keystead_xmr::{Lock, Owned};

    use super::*;
    use crate::history_file::HistoryFile;

    /// Piconero per XMR.
    const PICONERO: u64 = 1_000_000_000_000;

    #[test]
    fn amounts_read_and_show_exactly() {
        assert_eq!(parse_xmr("1.5").unwrap(), 1_500_000_000_000);
        assert_eq!(parse_xmr("0.000000000001").unwrap(), 1);
        assert!(parse_xmr("0.0000000000001").is_err());
        assert!(parse_xmr("0").is_err());
        assert!(parse_xmr("-1").is_err());
        // More than a u64 of piconero.
        assert!(parse_xmr("18446745").is_err());
        assert_eq!(xmr_text(1_500_000_000_000), "1.5");
        assert_eq!(xmr_text(PICONERO), "1");
        assert_eq!(xmr_text(MAX_FEE), "0.01");
    }

    /// Open decision #87 (c): the user's own node, when set, is the only source
    /// and believed alone; an address that no longer checks out gives no
    /// source at all, never the public nodes in its place.
    #[test]
    fn the_own_node_replaces_the_public_nodes() {
        let public: XmrSourcesFactory = Box::new(|_| {
            vec![
                Arc::new(Node::own("http://127.0.0.1:1").unwrap()) as XmrSource,
                Arc::new(Node::own("http://127.0.0.1:2").unwrap()),
            ]
        });
        let got = xmr_sources_for(MoneroNetwork::Stagenet, None, &public);
        assert_eq!(got.len(), 2);
        let got = xmr_sources_for(
            MoneroNetwork::Stagenet,
            Some("http://127.0.0.1:18081"),
            &public,
        );
        assert_eq!(got.len(), 1);
        assert_eq!(trust_of(&refs(&got)), Ok(keystead_xmr::Trust::Own));
        let got = xmr_sources_for(
            MoneroNetwork::Stagenet,
            Some("http://u:p@127.0.0.1:18081"),
            &public,
        );
        assert!(got.is_empty());
        // Saved with the other XMR settings; an old file without it reads
        // as none.
        let old: XmrSettings = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(old.own_node, None);
        // An own node written into the plain file is ignored (XMR review
        // #3: it is kept sealed), and never written there.
        let planted: XmrSettings =
            serde_json::from_str(r#"{"enabled":true,"own_node":"http://127.0.0.1:1"}"#).unwrap();
        assert_eq!(planted.own_node, None);
        let dir = tempfile::tempdir().unwrap();
        let shown = XmrSettings {
            own_node: Some("https://node.example".into()),
            ..planted
        };
        shown.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(XMR_SETTINGS_FILE)).unwrap();
        assert!(!text.contains("node.example"), "{text}");
        // Mainnet's public list is pinned HTTPS (none dropped out).
        assert_eq!(
            public_nodes()(MoneroNetwork::Mainnet).len(),
            default_nodes(MoneroNetwork::Mainnet).len()
        );
    }

    #[test]
    fn xmr_is_off_unless_chosen_and_never_on_mainnet() {
        let on = XmrSettings {
            enabled: true,
            ..XmrSettings::default()
        };
        // DECISION #87: mainnet only once its gate is on.
        assert_eq!(
            xmr_allowed(Network::Mainnet, &on, true).is_err(),
            !keystead_xmr::XMR_MAINNET_ENABLED
        );
        assert!(xmr_allowed(Network::Testnet, &XmrSettings::default(), false).is_err());
        assert!(xmr_allowed(Network::Testnet, &on, false).is_ok());
        assert!(xmr_allowed(Network::Regtest, &XmrSettings::default(), true).is_ok());
    }

    #[test]
    fn the_store_is_kept_for_its_own_wallet_only_and_a_damaged_one_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = XmrStore::load(&HistoryFile::for_tests(dir.path()), "5mine").0;
        assert!(store.scan.is_none());
        store.scan = Some(ScanState::new(42));
        store.sent.push(Outgoing {
            hash: [7; 32],
            bytes: vec![1, 2, 3],
            signed_at: 9,
            signed_tip: Some(4),
        });
        store.save().unwrap();
        let again = XmrStore::load(&HistoryFile::for_tests(dir.path()), "5mine").0;
        assert_eq!(again.scan.unwrap().start, 42);
        assert_eq!(again.sent, store.sent);
        assert!(
            XmrStore::load(&HistoryFile::for_tests(dir.path()), "5another")
                .0
                .scan
                .is_none()
        );
        // Damaged (it doesn't open under the key): set aside, never
        // overwritten, and said.
        std::fs::write(dir.path().join(XMR_SCAN_FILE), b"not what was sealed").unwrap();
        assert!(XmrStore::load(&HistoryFile::for_tests(dir.path()), "5mine").1);
        assert!(!dir.path().join(XMR_SCAN_FILE).exists());
        let aside = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".damaged-"))
            .count();
        assert_eq!(aside, 1);
    }

    #[test]
    fn a_scan_state_that_cant_be_read_is_said_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        // Something in its place that can't be read (a folder, here).
        std::fs::create_dir(dir.path().join(XMR_SCAN_FILE)).unwrap();
        let (store, damaged) = XmrStore::load(&HistoryFile::for_tests(dir.path()), "5mine");
        assert!(damaged, "said");
        assert!(store.save().is_err(), "nowhere to save");
        assert!(dir.path().join(XMR_SCAN_FILE).is_dir());
    }

    #[test]
    fn a_start_is_kept_for_its_own_wallet_only() {
        let settings = XmrSettings {
            enabled: true,
            start: Some(XmrStart {
                address: "5mine".into(),
                height: 7,
                chosen: false,
                reset: false,
            }),
            ..XmrSettings::default()
        };
        assert_eq!(settings.start_for("5mine"), Some(7));
        assert_eq!(settings.start_for("5another"), None);
    }

    fn owned(key: u8, ring: Option<Vec<u8>>) -> Owned {
        Owned {
            tx: [key; 32],
            index: 0,
            global_index: u64::from(key),
            amount: 5,
            major: 0,
            minor: 0,
            height: 10,
            miner: false,
            lock: Lock::None,
            key: [key; 32],
            key_image: [key; 32],
            spent: None,
            wallet_output: Vec::new(),
            ring,
            pending: None,
            ring_tip: 0,
            ring_tries: 0,
            given_up: Vec::new(),
        }
    }

    /// "Search earlier" keeps decoys already chosen: put back on the output
    /// found again, never chosen anew.
    #[test]
    fn kept_rings_go_back_on_outputs_found_again() {
        let mut store = XmrStore::fresh("5mine");
        store.carried.push(Carried {
            key: [1; 32],
            ring: vec![9, 9],
            ring_tip: 77,
            ring_tries: 0,
            given_up: Vec::new(),
        });
        let mut scan = ScanState::new(5);
        scan.outputs = vec![owned(2, None)];
        store.scan = Some(scan);
        store.restore_carried();
        assert_eq!(store.carried.len(), 1);
        store.scan.as_mut().unwrap().outputs.push(owned(1, None));
        store.restore_carried();
        assert!(store.carried.is_empty());
        let o = &store.scan.as_ref().unwrap().outputs[1];
        assert_eq!((o.ring.clone(), o.ring_tip), (Some(vec![9, 9]), 77));
        // A given-up mark alone (no ring) goes back too (XMR review #1).
        store.carried.push(Carried {
            key: [2; 32],
            ring: Vec::new(),
            ring_tip: 0,
            ring_tries: 0,
            given_up: vec![[6; 32]],
        });
        store.restore_carried();
        let o = &store.scan.as_ref().unwrap().outputs[0];
        assert_eq!((o.ring.clone(), o.given_up.clone()), (None, vec![[6; 32]]));
    }

    /// A payment in a block stays recorded until 10 deep; pending is "out".
    #[test]
    fn a_payment_is_kept_until_ten_blocks_deep() {
        let mut scan = ScanState::new(100);
        scan.next = 200;
        let mut o = owned(1, None);
        o.pending = Some(([4; 32], 1));
        scan.outputs = vec![o];
        assert!(matches!(standing(&scan, &[4; 32]), Standing::Out));
        scan.outputs[0].pending = None;
        scan.outputs[0].spent = Some(([4; 32], 195));
        assert!(matches!(standing(&scan, &[4; 32]), Standing::Shallow));
        scan.outputs[0].spent = Some(([4; 32], 190));
        assert!(matches!(standing(&scan, &[4; 32]), Standing::Done));
        assert!(matches!(standing(&scan, &[5; 32]), Standing::Done));
    }

    /// An output of `amount` XMR paid by transaction `tx` at `height`.
    fn paid(tx: u8, index: u64, amount: u64, height: u64) -> Owned {
        let mut o = owned(tx.wrapping_mul(16).wrapping_add(index as u8), None);
        o.tx = [tx; 32];
        o.index = index;
        o.amount = amount;
        o.height = height;
        o
    }

    /// A scan verified up to block `tip`.
    fn scanned_to(tip: u64, outputs: Vec<Owned>) -> ScanState {
        let mut scan = ScanState::new(1);
        scan.next = tip + 1;
        scan.outputs = outputs;
        scan
    }

    #[test]
    fn incoming_outputs_are_one_row_per_transaction() {
        let scan = scanned_to(
            200,
            vec![
                paid(1, 0, 2 * PICONERO, 100),
                paid(1, 1, PICONERO, 100),
                paid(2, 0, PICONERO / 2, 195),
            ],
        );
        let rows = history(&scan, &[], 50);
        assert_eq!(rows.len(), 2);
        // Newest first.
        assert_eq!(rows[0].txid, hex::encode([2u8; 32]));
        assert_eq!(rows[0].amount, "0.5");
        assert!(!rows[0].outgoing);
        assert_eq!((rows[0].state, rows[0].confirmations), ("confirming", 6));
        assert_eq!(rows[0].needed, CONFIRMATIONS);
        assert_eq!(rows[1].amount, "3");
        assert_eq!((rows[1].state, rows[1].confirmations), ("done", 101));
        assert_eq!(rows[1].height, Some(100));
    }

    /// A payment with change: one row, what was spent less the change.
    #[test]
    fn a_payment_with_change_is_one_row_net() {
        let mut a = paid(1, 0, 3 * PICONERO, 100);
        a.spent = Some(([9; 32], 150));
        let mut b = paid(2, 0, PICONERO, 110);
        b.spent = Some(([9; 32], 150));
        // The change, paid back by the spending transaction itself.
        let change = paid(9, 1, PICONERO / 4, 150);
        let scan = scanned_to(155, vec![a, b, change]);
        let rows = history(&scan, &[], 50);
        assert_eq!(rows.len(), 3);
        let out = &rows[0];
        assert!(out.outgoing);
        assert_eq!(out.txid, hex::encode([9u8; 32]));
        // 4 spent, 0.25 back: 3.75 left, the fee included (no record).
        assert_eq!(out.amount, "3.75");
        assert_eq!(out.fee, None);
        assert!(!out.at_most);
        assert_eq!((out.state, out.confirmations), ("confirming", 6));
        // The change is no incoming row of its own.
        assert!(rows[1..].iter().all(|r| !r.outgoing && r.txid != out.txid));

        // With this wallet's record, the amount paid and the fee.
        let record = SentRecord {
            hash: [9; 32],
            amount: 3_700_000_000_000,
            fee: 50_000_000_000,
        };
        let rows = history(&scan, &[record], 50);
        assert_eq!(rows[0].amount, "3.7");
        assert_eq!(rows[0].fee.as_deref(), Some("0.05"));
    }

    /// Signed and handed out, not yet in a block.
    #[test]
    fn a_pending_payment_shows_as_not_in_a_block() {
        let mut a = paid(1, 0, 2 * PICONERO, 100);
        a.pending = Some(([9; 32], 1_000));
        let scan = scanned_to(300, vec![a.clone()]);
        let record = SentRecord {
            hash: [9; 32],
            amount: PICONERO,
            fee: 30_000_000,
        };
        let rows = history(&scan, std::slice::from_ref(&record), 50);
        assert_eq!(rows.len(), 2);
        let out = &rows[0];
        assert!(out.outgoing);
        assert_eq!(
            (out.state, out.height, out.confirmations),
            ("pending", None, 0)
        );
        assert_eq!(out.amount, "1");
        assert_eq!(out.fee.as_deref(), Some("0.00003"));
        // The money it spends was still received.
        assert_eq!((rows[1].state, rows[1].outgoing), ("done", false));
        // With no record, everything it spends, as "at most".
        let rows = history(&scan, &[], 50);
        assert_eq!(rows[0].amount, "2");
        assert!(rows[0].at_most);
        // A spend seen in a block wins over the mark of pending.
        let mut mined = a;
        mined.spent = Some(([9; 32], 299));
        let rows = history(&scanned_to(300, vec![mined]), &[record], 50);
        assert_eq!((rows[0].state, rows[0].confirmations), ("confirming", 2));
    }

    #[test]
    fn a_mining_reward_needs_sixty_blocks() {
        let mut o = paid(1, 0, PICONERO, 100);
        o.miner = true;
        let rows = history(&scanned_to(150, vec![o.clone()]), &[], 50);
        assert_eq!(
            (rows[0].state, rows[0].needed),
            ("confirming", MINER_CONFIRMATIONS)
        );
        assert!(rows[0].miner);
        assert_eq!(rows[0].confirmations, 51);
        let rows = history(&scanned_to(159, vec![o]), &[], 50);
        assert_eq!(rows[0].state, "done");
    }

    #[test]
    fn a_sender_lock_keeps_it_not_spendable() {
        let mut o = paid(1, 0, PICONERO, 100);
        o.lock = Lock::Block(500);
        let rows = history(&scanned_to(200, vec![o.clone()]), &[], 50);
        assert_eq!((rows[0].state, rows[0].unlock_block), ("locked", Some(500)));
        let rows = history(&scanned_to(499, vec![o.clone()]), &[], 50);
        assert_eq!((rows[0].state, rows[0].unlock_block), ("done", None));
        o.lock = Lock::Time(10_000);
        let mut scan = scanned_to(200, vec![o]);
        scan.tip_time = 5_000;
        let rows = history(&scan, &[], 50);
        assert_eq!(
            (rows[0].state, rows[0].unlock_time),
            ("locked", Some(10_000))
        );
        scan.tip_time = 10_000;
        assert_eq!(history(&scan, &[], 50)[0].state, "done");
    }

    /// Each row's estimated time counts back two minutes a block from the
    /// last scanned block's own time; with no block time known, none.
    #[test]
    fn rows_get_an_estimated_time_from_the_chain_not_the_clock() {
        let a = paid(1, 0, PICONERO, 100);
        let b = paid(2, 0, PICONERO, 150);
        let mut scan = scanned_to(200, vec![a, b]);
        let rows = history(&scan, &[], 50);
        assert!(rows.iter().all(|r| r.about_time.is_none()));
        scan.tip_time = 1_000_000;
        let rows = history(&scan, &[], 50);
        let at = |txid: [u8; 32]| {
            rows.iter()
                .find(|r| r.txid == hex::encode(txid))
                .and_then(|r| r.about_time)
                .unwrap()
        };
        assert_eq!(at([2; 32]) - at([1; 32]), 50 * 120);
        assert!(at([2; 32]) <= 1_000_000);
    }

    /// A transaction that spends this wallet's money and pays it only
    /// change is a payment out, never money in.
    #[test]
    fn a_payment_paying_back_only_change_is_outgoing() {
        let mut a = paid(1, 0, 2 * PICONERO, 100);
        a.spent = Some(([9; 32], 120));
        let change = paid(9, 0, PICONERO + PICONERO / 2, 120);
        let rows = history(&scanned_to(200, vec![a, change]), &[], 50);
        let nine: Vec<_> = rows
            .iter()
            .filter(|r| r.txid == hex::encode([9u8; 32]))
            .collect();
        assert_eq!(nine.len(), 1);
        assert!(nine[0].outgoing);
        assert_eq!(nine[0].amount, "0.5");
        assert_eq!(nine[0].state, "done");
    }

    #[test]
    fn the_history_is_newest_first_and_bounded() {
        let mut outputs: Vec<Owned> = (1..=20u8)
            .map(|i| paid(i, 0, PICONERO, 100 + u64::from(i)))
            .collect();
        outputs[0].pending = Some(([99; 32], 5));
        let scan = scanned_to(500, outputs);
        let all = history(&scan, &[], 1_000);
        assert_eq!(all.len(), 21);
        // The payment not in a block first, then by block, newest first.
        assert_eq!(all[0].state, "pending");
        let heights: Vec<u64> = all[1..].iter().filter_map(|r| r.height).collect();
        assert!(heights.windows(2).all(|w| w[0] > w[1]));
        let five = history(&scan, &[], 5);
        assert_eq!(five, all[..5].to_vec());
        assert!(history(&scan, &[], 0).is_empty());
        // No block verified yet: nothing counted as confirmed.
        let mut unverified = ScanState::new(1);
        unverified.outputs = vec![paid(1, 0, PICONERO, 1)];
        let rows = history(&unverified, &[], 5);
        assert_eq!((rows[0].state, rows[0].confirmations), ("confirming", 0));
    }

    #[test]
    fn payment_records_are_bounded_and_kept_once() {
        let mut store = XmrStore::fresh("5mine");
        for i in 0..3u8 {
            store.record_send(SentRecord {
                hash: [i; 32],
                amount: 1,
                fee: 1,
            });
        }
        store.record_send(SentRecord {
            hash: [0; 32],
            amount: 2,
            fee: 2,
        });
        assert_eq!(store.sends.len(), 3);
        assert_eq!(store.sends.last().map(|r| r.amount), Some(2));
        // Saved and read back.
        let dir = tempfile::tempdir().unwrap();
        store.file = Some(HistoryFile::for_tests(dir.path()));
        store.save().unwrap();
        assert_eq!(
            XmrStore::load(&HistoryFile::for_tests(dir.path()), "5mine")
                .0
                .sends,
            store.sends
        );
    }

    #[test]
    fn cloud_folders_are_told_apart_by_name() {
        for synced in [
            r"C:\Users\me\OneDrive\Documents\keys.json",
            r"C:\Users\me\OneDrive - Work\keys.json",
            "/Users/me/Library/Mobile Documents/com~apple~CloudDocs/keys.json",
            "/home/me/Dropbox/keys.json",
            r"G:\My Drive\keys.json",
        ] {
            assert!(looks_cloud_synced(Path::new(synced)), "{synced}");
        }
        for local in [
            r"C:\Users\me\Desktop\keys.json",
            r"C:\Users\Megan\Documents\keys.json",
            r"C:\Users\me\Synced notes\keys.json",
            "/media/usb/keys.json",
            r"E:\keys.json",
        ] {
            assert!(!looks_cloud_synced(Path::new(local)), "{local}");
        }
    }

    #[test]
    fn scanning_progress_reads_plainly() {
        assert_eq!(
            scanning_words(2_236_400, 2_240_312),
            "Looking for your XMR: block 2,236,400 of 2,240,312 (3,912 to go). Amounts may be \
             missing until it's done."
        );
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_345_678), "12,345,678");
    }
}
