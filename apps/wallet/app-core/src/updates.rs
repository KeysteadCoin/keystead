//! In-app updates, signed announcements and the network-version warning
//! (updates-and-vaults.md Part 1).
//!
//! - **Updates** come through Tauri's updater plugin (in `src-tauri`),
//!   which installs only packages signed with the network's release key
//!   ([`updater_pubkey`]). This module holds the policy the plugin is
//!   driven by: off unless the key and the manifest address are set, never
//!   a version that isn't strictly newer, download on its own but install
//!   only when the user asks, and mining stopped first.
//! - **Announcements** are short texts signed with the team's ed25519 key
//!   ([`keystead_wallet_core::announcement`]), checked here against
//!   [`announcement_key`]. Anything that fails a check is dropped and
//!   logged without its content.
//! - **The network-version warning** comes from the chain itself (ADR
//!   0053): most of the last signalling window set a bit this version
//!   knows nothing about.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ed25519_dalek::VerifyingKey;
use keystead_common::Hash256;
use keystead_consensus::activation::{self, DeploymentState, SIGNAL_BITS};
use keystead_consensus::{Network, Params};
use keystead_node::node::{lock, unix_now};
use keystead_wallet_core::announcement::{self, Announcement, Level};
use keystead_wallet_core::link::display_safe;
use serde::{Deserialize, Serialize};

use crate::{say, AppCore, Backend, Notice, NoticeKind, UserError};

/// Testnet's release key, its public part exactly as `pnpm tauri signer
/// generate` prints it (base64 minisign).
// DECISION #60 (decided, ADR 0100): made offline by the owner, who pasted
// its public part here (2026-11-06; minisign key ID 3ED8A57AC8501762). Its
// private part is never in the repo or CI.
pub const TESTNET_UPDATER_PUBKEY: Option<&str> = Some(
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDNFRDhBNTdBQzg1MDE3NjIKUldSaUYxREllcVhZUHFQWkhPY0htTGhmODVPbmJzK2NRRDlEN040d3JlRnJhSXE1enJ4RlJIZGsK",
);

/// Mainnet's release key: its own key, never testnet's, so a package
/// signed for testers can never install on a mainnet wallet.
// DECISION #60 (ADR 0100): made offline at the launch key ceremony
// (2026-12-20; minisign key ID AEA909A1850AA785, public key
// RWSFpwqFoQmprsMnjnWuArFl0471RkMX2lA/PPoiIIMqYIAZFgMO3rI8), checked by
// verify-ceremony and the owner (OUT fingerprint 011076789ccc1265). Its
// private part is on the ceremony's storage sticks only, never in the
// repo or CI.
pub const MAINNET_UPDATER_PUBKEY: Option<&str> = Some(
    "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEFFQTkwOUExODUwQUE3ODUKUldTRnB3cUZvUW1wcnNNbmpuV3VBckZsMDQ3MVJrTVgybEEvUFBvaUlJTXFZSUFaRmdNTzNySTgK",
);

/// The release key packages for `network` must be signed with. Regtest
/// has none: it never updates.
pub fn updater_pubkey(network: Network) -> Option<&'static str> {
    match network {
        Network::Testnet => TESTNET_UPDATER_PUBKEY,
        Network::Mainnet => MAINNET_UPDATER_PUBKEY,
        Network::Regtest => None,
    }
}

/// Where testnet's update manifest (Tauri's `latest.json`) and signed
/// announcements are published, under the project domain (ADR 0083, second
/// addendum), hosted on Cloudflare (ADR 0100; `tools/updates-site/`).
const TESTNET_MANIFEST_URL: &str = "https://updates.keysteadcoin.com/testnet/latest.json";
const TESTNET_ANNOUNCEMENTS_URL: &str =
    "https://updates.keysteadcoin.com/testnet/announcements.json";
/// Mainnet's, beside testnet's on the same site (owner, 2026-12-19). They
/// are used only once mainnet's keys are set: without
/// [`MAINNET_UPDATER_PUBKEY`] the updater stays off, and without
/// [`MAINNET_ANNOUNCEMENT_KEY`] nothing is fetched.
const MAINNET_MANIFEST_URL: &str = "https://updates.keysteadcoin.com/mainnet/latest.json";
const MAINNET_ANNOUNCEMENTS_URL: &str =
    "https://updates.keysteadcoin.com/mainnet/announcements.json";

/// Where `network`'s update manifest is published, HTTPS. Regtest has no
/// updates.
pub fn update_manifest_url(network: Network) -> Option<&'static str> {
    match network {
        Network::Testnet => Some(TESTNET_MANIFEST_URL),
        Network::Mainnet => Some(MAINNET_MANIFEST_URL),
        Network::Regtest => None,
    }
}

/// The announcement file's address for each network, next to the
/// manifest. On regtest only, `KEYSTEAD_ANNOUNCEMENTS_URL` sets one, for
/// trying announcements out locally (regtest's key is public anyway).
pub fn announcements_url(network: Network) -> Option<String> {
    match network {
        Network::Testnet => Some(TESTNET_ANNOUNCEMENTS_URL.to_string()),
        Network::Mainnet => Some(MAINNET_ANNOUNCEMENTS_URL.to_string()),
        Network::Regtest => std::env::var("KEYSTEAD_ANNOUNCEMENTS_URL")
            .ok()
            .filter(|u| !u.is_empty()),
    }
}

/// Regtest's announcement key: a public test key, labelled as one. Its
/// private part is `SHA-256("keystead regtest announcement key")`, written
/// out in the tests below and nowhere else; anyone may sign regtest
/// announcements with it, which is the point of regtest.
pub const REGTEST_ANNOUNCEMENT_KEY: &str =
    "d5fe85e7fe22ccfebf63085d5a86ea549b52a229b006914e1eef7aba09a6f318";

/// Testnet's announcement key (DECISION #62): the public half of the key
/// the owner holds offline.
pub const TESTNET_ANNOUNCEMENT_KEY: &str =
    "c2ef14d2cec80fdca1d0ac1d2e0b141e3b28bf972ad9510ced159732841a7a90";

/// Mainnet's announcement key, hex: its own key, never testnet's or
/// regtest's.
// DECISION #62 (ADR 0100): made offline with `kstd-keytool announce-key
// new` at the launch key ceremony (2026-12-20), checked by
// verify-ceremony and the owner (OUT fingerprint 011076789ccc1265).
pub const MAINNET_ANNOUNCEMENT_KEY: Option<&str> =
    Some("2edae519655049a7fca5b5eda37755c0553c34f6dc43beb31a1e98ce853bf66e");

/// The public key announcements on `network` must be signed with.
pub fn announcement_key(network: Network) -> Option<VerifyingKey> {
    let hex_key = match network {
        Network::Regtest => REGTEST_ANNOUNCEMENT_KEY,
        // DECISION #62 (decided, ADR 0100): made offline by the owner with
        // `kstd-keytool announce-key new` (2026-11-06); its public key.
        Network::Testnet => TESTNET_ANNOUNCEMENT_KEY,
        // Made with the launch keys (ceremony of 2026-12-20).
        Network::Mainnet => MAINNET_ANNOUNCEMENT_KEY?,
    };
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(hex_key, &mut bytes).ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// How often the app checks, while "Check for updates automatically" is on.
pub const CHECK_EVERY_SECS: u64 = 12 * 3_600;
/// The longest a check or announcement fetch may take.
pub const FETCH_TIMEOUT_SECS: u64 = 30;
/// Release notes come from the manifest, which nothing signs: they are
/// shown only as plain text, cut to this length, and only when they pass
/// the announcement text rule.
pub const MAX_NOTES_CHARS: usize = 1_000;
/// Dismissed info announcements remembered.
const MAX_DISMISSED: usize = 64;
/// Not secret; next to the wallet files.
const UPDATES_FILE: &str = "updates.json";
/// The app has no Tor setting yet. When it gains one, checks must go
/// through it or stay off: the updater plugin's HTTP client is built
/// without SOCKS support, so for now [`updater_setup`] turns checks off
/// whenever Tor is on rather than leak the user's address.
const TOR_ON: bool = false;

/// The important banner's words for the network-version warning.
pub const NETWORK_VERSION_WARNING: &str =
    "Most of the network runs a newer version: update to stay on the same chain.";
/// Before an update restarts the app.
pub const INSTALL_PAUSES: &str =
    "Mining and staking votes pause for about a minute while Keystead restarts. Your wallet is untouched.";

/// This build's version.
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// What Settings' version line shows: this build's version and the network
/// it runs on.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AppVersion {
    pub version: &'static str,
    pub network: &'static str,
}

pub fn app_version(network: Network) -> AppVersion {
    AppVersion {
        version: current_version(),
        network: network.name(),
    }
}

/// Whether `offered` is a strictly newer version than `current`. Anything
/// that doesn't parse as a version is never newer: a downgrade, a repeat,
/// or junk all refuse.
///
/// Build metadata (`0.4.2+x`) on either side is refused: semver ignores it
/// for precedence, but the crate orders it, so `0.4.2+x` would sort above
/// `0.4.2` and a rebuilt old release could pass as newer.
pub fn is_strictly_newer(current: &str, offered: &str) -> bool {
    match (
        semver::Version::parse(current),
        semver::Version::parse(offered),
    ) {
        (Ok(current), Ok(offered)) if current.build.is_empty() && offered.build.is_empty() => {
            offered > current
        }
        _ => false,
    }
}

/// The longest version string the app takes from the manifest.
const MAX_VERSION_CHARS: usize = 32;

/// Whether a version from the (unsigned) manifest may be offered: strictly
/// newer, short, and passing the text rule (a pre-release tag such as
/// `1.0.0-get.evil.com` could otherwise carry a link into Settings).
fn offerable(version: &str) -> bool {
    version.len() <= MAX_VERSION_CHARS
        && announcement::check_no_links(version).is_ok()
        && is_strictly_newer(current_version(), version)
}

/// Whether the updater may run in this build, and with what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdaterSetup {
    On {
        pubkey: &'static str,
        manifest_url: &'static str,
    },
    /// Off, with the reason in plain words.
    Off(&'static str),
}

/// The updater's setup from the build's key and manifest address. With
/// either unset it is off: nothing is checked, downloaded or installed,
/// and there is no fallback.
pub fn updater_setup(
    pubkey: Option<&'static str>,
    manifest_url: Option<&'static str>,
    tor_on: bool,
) -> UpdaterSetup {
    match (pubkey, manifest_url) {
        (None, _) | (Some(""), _) => {
            UpdaterSetup::Off("Updates are off in this build: its release key isn't set yet.")
        }
        (_, None) | (_, Some("")) => {
            UpdaterSetup::Off("Updates are off in this build: where to find them isn't set yet.")
        }
        (Some(_), Some(url)) if !url.starts_with("https://") => {
            UpdaterSetup::Off("Updates are off in this build: their address isn't HTTPS.")
        }
        _ if tor_on => UpdaterSetup::Off(
            "Update checks are off while Tor is on: they can't go through Tor yet.",
        ),
        (Some(pubkey), Some(manifest_url)) => UpdaterSetup::On {
            pubkey,
            manifest_url,
        },
    }
}

/// This build's updater setup on `network`, from its constants.
pub fn build_setup(network: Network) -> UpdaterSetup {
    updater_setup(
        updater_pubkey(network),
        update_manifest_url(network),
        TOR_ON,
    )
}

/// The downloaded, checked package (the app holds its updater's package
/// here): at most one, taken out to install and given back if the
/// install didn't happen.
pub struct Held<T>(Mutex<Option<T>>);

impl<T> Default for Held<T> {
    fn default() -> Self {
        Held(Mutex::new(None))
    }
}

impl<T> Held<T> {
    /// A new download replaces whatever was held.
    pub fn put(&self, item: T) {
        *lock(&self.0) = Some(item);
    }

    /// Looks and takes under one lock, so a download finishing meanwhile
    /// can't swap in another package between the two.
    pub fn with<R>(&self, f: impl FnOnce(&mut Option<T>) -> R) -> R {
        f(&mut lock(&self.0))
    }

    /// Puts a package back after a failed install, unless a download
    /// finished meanwhile: the newer one stays.
    pub fn give_back(&self, item: T) {
        let mut slot = lock(&self.0);
        if slot.is_none() {
            *slot = Some(item);
        }
    }
}

/// An update found by a check.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    /// Plain-text release notes, or `None` when there were none or they
    /// didn't pass the text rule.
    pub notes: Option<String>,
}

/// Settings → Updates.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct UpdateStatus {
    pub current_version: String,
    /// The updater can run in this build.
    pub configured: bool,
    /// Why not, when it can't.
    pub off_reason: Option<String>,
    pub auto_check: bool,
    pub checking: bool,
    /// Unix seconds.
    pub last_checked: Option<u64>,
    /// A newer version, only once its package was downloaded and its
    /// signature checked (the manifest itself is unsigned).
    pub available: Option<AvailableUpdate>,
    /// Downloaded and its signature checked: ready to install.
    pub downloaded: bool,
    /// The last check's problem, in plain words.
    pub problem: Option<String>,
    /// What happens on Update now, to say before the user confirms.
    pub install_note: String,
}

/// An announcement fit to show: signature checked, for this network, not
/// expired, not dismissed, and for an older version than this one.
#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct ShownAnnouncement {
    pub id: u64,
    /// "info", "important" or "critical".
    pub level: &'static str,
    /// Plain text; never a link or address ([`announcement::check_text`]).
    pub text: String,
    pub issued: u64,
    pub expires: u64,
    /// Info only; the others go away when the app is updated.
    pub dismissable: bool,
    /// The only action an announcement offers: Update now (when the
    /// updater can run in this build).
    pub can_update_now: bool,
}

/// What is kept between runs (not secret).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
struct Saved {
    auto_check: bool,
    /// The newest accepted announcement, as signed: checked again every
    /// time it is shown, so editing this file can't add one.
    announcement: Option<String>,
    /// The highest announcement id accepted on this network, and its
    /// issue time: nothing older (or a different text under the same id)
    /// is taken again.
    highest_id: u64,
    highest_issued: u64,
    dismissed: BTreeSet<u64>,
    /// The version the "Update ready" notice was raised for.
    notified_version: Option<String>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved {
            auto_check: true,
            announcement: None,
            highest_id: 0,
            highest_issued: 0,
            dismissed: BTreeSet::new(),
            notified_version: None,
        }
    }
}

#[derive(Default)]
struct Runtime {
    /// When the last round (announcements, then the updater) began.
    last_attempt: Option<u64>,
    checking: bool,
    last_checked: Option<u64>,
    available: Option<AvailableUpdate>,
    downloaded: bool,
    problem: Option<String>,
}

/// The update state AppCore holds.
pub(crate) struct Updates {
    path: PathBuf,
    setup: Mutex<UpdaterSetup>,
    saved: Mutex<Saved>,
    runtime: Mutex<Runtime>,
    /// The network-version warning's bits, for the tip they were worked
    /// out at (light mode reads a whole window of headers).
    signals: Mutex<Option<(Hash256, Vec<u8>)>>,
}

/// Reads the saved state. A missing file is a first run: defaults. A file
/// that is there but can't be read or parsed has lost the replay floor (the
/// highest announcement seen), so it is logged (without its content) and
/// the floor becomes `now`: from then on only announcements issued at or
/// after this start are taken. An older one, still unexpired, can't come
/// back that way; a new one the team issues afterwards is taken as usual.
/// (The rest resets to defaults: automatic checks on, nothing dismissed.)
fn load_saved(path: &Path, now: u64) -> Saved {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Saved::default(),
        Err(e) => {
            eprintln!(
                "{UPDATES_FILE} couldn't be read ({}); announcements issued before now are refused",
                e.kind()
            );
            return Saved {
                highest_issued: now,
                ..Saved::default()
            };
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(saved) => saved,
        Err(_) => {
            eprintln!("{UPDATES_FILE} is damaged; announcements issued before now are refused");
            Saved {
                highest_issued: now,
                ..Saved::default()
            }
        }
    }
}

impl Updates {
    pub(crate) fn new(wallet_dir: &Path, network: Network) -> Self {
        let path = wallet_dir.join(UPDATES_FILE);
        let saved = load_saved(&path, unix_now());
        Updates {
            path,
            setup: Mutex::new(build_setup(network)),
            saved: Mutex::new(saved),
            runtime: Mutex::new(Runtime::default()),
            signals: Mutex::new(None),
        }
    }

    fn save(&self, saved: &Saved) -> Result<(), UserError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(say)?;
        }
        let bytes = serde_json::to_vec_pretty(saved).map_err(say)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes).map_err(say)?;
        std::fs::rename(&tmp, &self.path).map_err(say)
    }
}

/// Plain-text release notes from the (unsigned) manifest: hidden
/// characters removed line by line, cut to [`MAX_NOTES_CHARS`], and
/// dropped altogether when they hold a link or address, as announcements
/// would be. `None` when nothing is left.
pub fn clean_notes(notes: Option<&str>) -> Option<String> {
    let notes = notes?;
    let lines: Vec<String> = notes
        .lines()
        .map(display_safe)
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let mut text = String::new();
    for line in lines {
        match line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            Some(item) => {
                text.push_str("• ");
                text.push_str(item.trim());
            }
            None => text.push_str(&line),
        }
        text.push(' ');
    }
    // Checked whole, before cutting, so a cut can't hide half a link.
    let clean = announcement::check_no_links(&text).is_ok();
    let text: String = text.trim().chars().take(MAX_NOTES_CHARS).collect();
    (clean && !text.is_empty()).then_some(text)
}

/// Signal bits most of the last complete window set that no deployment
/// this build implements was using then (spec §4.9), from headers read by
/// `version_at` (missing ones count as not signalling). The same rule as
/// the node's `Chain::unknown_signals`, for light mode's headers.
pub fn unknown_signals_from(
    params: &Params,
    tip_height: u64,
    version_at: impl Fn(u64) -> Option<u32>,
) -> Vec<u8> {
    let window = params.activation_window;
    let complete = (tip_height + 1).checked_div(window).unwrap_or(0);
    if complete == 0 {
        return Vec::new();
    }
    let first = (complete - 1) * window;
    let mut counts = [0u64; SIGNAL_BITS as usize];
    for height in first..first + window {
        let Some(version) = version_at(height) else {
            continue;
        };
        for (bit, count) in (0..SIGNAL_BITS).zip(counts.iter_mut()) {
            if activation::signals(version, bit) {
                *count += 1;
            }
        }
    }
    (0..SIGNAL_BITS)
        .zip(counts)
        .filter(|(_, count)| *count >= params.activation_threshold)
        .map(|(bit, _)| bit)
        .filter(|bit| {
            !params.deployments.iter().any(|d| {
                d.bit == *bit
                    && matches!(
                        activation::state_at(d, first, params, &version_at),
                        DeploymentState::Started | DeploymentState::LockedIn
                    )
            })
        })
        .collect()
}

/// Reads at most `limit` bytes of `url` (one more is refused as too big).
fn fetch_bounded(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(FETCH_TIMEOUT_SECS))
        .redirects(0)
        .build();
    let response = agent.get(url).call().map_err(|e| match e {
        ureq::Error::Status(code, _) => format!("the server answered {code}"),
        ureq::Error::Transport(_) => "the server couldn't be reached".to_string(),
    })?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "the download was cut off".to_string())?;
    if bytes.len() > limit {
        return Err("the file is too big".into());
    }
    Ok(bytes)
}

impl AppCore {
    /// Whether the updater may run in this build, and with what.
    pub fn updater_setup(&self) -> UpdaterSetup {
        lock(&self.updates.setup).clone()
    }

    /// Tests: the updater as a build with a key and manifest would have it.
    #[cfg(test)]
    pub(crate) fn set_updater_setup(&self, setup: UpdaterSetup) {
        *lock(&self.updates.setup) = setup;
    }

    pub fn update_status(&self) -> UpdateStatus {
        let setup = self.updater_setup();
        let auto_check = lock(&self.updates.saved).auto_check;
        let rt = lock(&self.updates.runtime);
        UpdateStatus {
            current_version: current_version().to_string(),
            configured: matches!(setup, UpdaterSetup::On { .. }),
            off_reason: match setup {
                UpdaterSetup::Off(reason) => Some(reason.to_string()),
                UpdaterSetup::On { .. } => None,
            },
            auto_check,
            checking: rt.checking,
            last_checked: rt.last_checked,
            // Nothing from the manifest is shown until the package it
            // names has been downloaded and its signature checked.
            available: if rt.downloaded {
                rt.available.clone()
            } else {
                None
            },
            downloaded: rt.downloaded,
            problem: rt.problem.clone(),
            install_note: INSTALL_PAUSES.to_string(),
        }
    }

    /// "Check for updates automatically" (on by default).
    pub fn set_update_auto_check(&self, on: bool) -> Result<UpdateStatus, UserError> {
        {
            let mut saved = lock(&self.updates.saved);
            saved.auto_check = on;
            self.updates.save(&saved)?;
        }
        Ok(self.update_status())
    }

    /// Whether an automatic check is due: on start, then every 12 hours,
    /// while the switch is on.
    pub fn update_check_due(&self, now: u64) -> bool {
        if !lock(&self.updates.saved).auto_check {
            return false;
        }
        let rt = lock(&self.updates.runtime);
        !rt.checking
            && rt
                .last_attempt
                .is_none_or(|t| now.saturating_sub(t) >= CHECK_EVERY_SECS)
    }

    /// A round of checks (announcements, then the updater if it can run)
    /// begins now: the next automatic one is 12 hours on.
    pub fn begin_check_round(&self, now: u64) {
        lock(&self.updates.runtime).last_attempt = Some(now);
    }

    /// Starts a check: refused while the updater is off or a check runs.
    pub fn begin_update_check(&self) -> Result<UpdaterSetup, UserError> {
        let setup = self.updater_setup();
        if let UpdaterSetup::Off(reason) = setup {
            return Err(reason.into());
        }
        let mut rt = lock(&self.updates.runtime);
        if rt.checking {
            return Err("Already checking for updates.".into());
        }
        rt.checking = true;
        Ok(setup)
    }

    /// Ends a check with what the updater found: `Ok(Some((version,
    /// notes)))`, `Ok(None)` for up to date, or the problem. A version
    /// that isn't strictly newer than this build is treated as none (a
    /// downgrade is never offered).
    pub fn finish_update_check(
        &self,
        found: Result<Option<(String, Option<String>)>, String>,
        now: u64,
    ) -> UpdateStatus {
        {
            let mut rt = lock(&self.updates.runtime);
            rt.checking = false;
            rt.last_checked = Some(now);
            match found {
                Ok(Some((version, notes))) if offerable(&version) => {
                    if rt.available.as_ref().map(|a| &a.version) != Some(&version) {
                        rt.downloaded = false;
                    }
                    rt.available = Some(AvailableUpdate {
                        version,
                        notes: clean_notes(notes.as_deref()),
                    });
                    rt.problem = None;
                }
                Ok(Some((version, _))) => {
                    let shown = display_safe(&version).chars().take(32).collect::<String>();
                    eprintln!("update check: offered version {shown:?} is not newer, or not a plain version; ignored");
                    rt.available = None;
                    rt.downloaded = false;
                    rt.problem = None;
                }
                Ok(None) => {
                    rt.available = None;
                    rt.downloaded = false;
                    rt.problem = None;
                }
                Err(problem) => rt.problem = Some(problem),
            }
        }
        self.update_status()
    }

    /// The updater downloaded `version` and checked its signature. Raises
    /// the "Update ready" notice once per version.
    pub fn note_update_downloaded(&self, version: &str) -> Vec<Notice> {
        {
            let mut rt = lock(&self.updates.runtime);
            if rt.available.as_ref().map(|a| a.version.as_str()) != Some(version) {
                return Vec::new();
            }
            rt.downloaded = true;
        }
        let mut saved = lock(&self.updates.saved);
        if saved.notified_version.as_deref() == Some(version) {
            return Vec::new();
        }
        saved.notified_version = Some(version.to_string());
        let _ = self.updates.save(&saved);
        drop(saved);
        self.add_notices(vec![(
            NoticeKind::Update,
            format!("Update ready: Keystead {version}"),
            "Signed by the Keystead team. Signature checked ✓".to_string(),
        )])
    }

    /// The version a check found and that still needs downloading (and
    /// its signature checking) before anything about it is shown.
    pub fn update_to_download(&self) -> Option<String> {
        let rt = lock(&self.updates.runtime);
        if rt.downloaded {
            return None;
        }
        rt.available.as_ref().map(|a| a.version.clone())
    }

    /// The download failed or its signature didn't check out: nothing the
    /// manifest said is kept.
    pub fn note_update_problem(&self, problem: &str) {
        let mut rt = lock(&self.updates.runtime);
        rt.downloaded = false;
        rt.available = None;
        rt.problem = Some(problem.to_string());
    }

    /// The install didn't happen and the checked package is still held:
    /// it stays ready for another try, with the problem shown.
    pub fn note_install_failed(&self, problem: &str) {
        lock(&self.updates.runtime).problem = Some(problem.to_string());
    }

    /// The checked package was lost (an install that failed partway, or
    /// nothing held at all): it's no longer offered as ready, so the screen
    /// goes back to Check now, and the next check downloads it again.
    /// Unlike [`Self::note_update_problem`], the version found is kept.
    pub fn forget_update_download(&self, problem: &str) {
        let mut rt = lock(&self.updates.runtime);
        rt.downloaded = false;
        rt.problem = Some(problem.to_string());
    }

    /// Before installing `version`: it must be the downloaded, checked,
    /// strictly newer update, and no swap may be open (it needs this app
    /// running to finish). Stops mining cleanly and returns what to tell
    /// the user. Staking votes pause by themselves while the app is shut.
    pub fn prepare_update_install(&self, version: &str) -> Result<String, UserError> {
        if let UpdaterSetup::Off(reason) = self.updater_setup() {
            return Err(reason.into());
        }
        if !is_strictly_newer(current_version(), version) {
            return Err("That version isn't newer than this one.".into());
        }
        {
            let rt = lock(&self.updates.runtime);
            let ready =
                rt.downloaded && rt.available.as_ref().map(|a| a.version.as_str()) == Some(version);
            if !ready {
                return Err("The update hasn't finished downloading and checking yet.".into());
            }
        }
        if self.swap_hold().is_some() {
            return Err(
                "A swap is in progress: Keystead must keep running until it is done. Update after it finishes."
                    .into(),
            );
        }
        self.miner_stop();
        Ok(INSTALL_PAUSES.to_string())
    }

    /// Takes a fetched announcement file if it checks out (signature,
    /// network, dates, text, size) and is newer than every one taken
    /// before. Returns whether it was taken. Failures are logged without
    /// the content.
    pub fn accept_announcement(&self, json: &[u8], now: u64) -> bool {
        let Some(key) = announcement_key(self.network) else {
            return false;
        };
        let a = match announcement::verify(json, &key, self.network, now) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("announcement dropped: {e}");
                return false;
            }
        };
        let mut saved = lock(&self.updates.saved);
        let same = saved.announcement.as_deref().map(str::as_bytes) == Some(json);
        if same {
            return true;
        }
        if a.id <= saved.highest_id || a.issued < saved.highest_issued {
            eprintln!(
                "announcement dropped: id {} is not newer than the one already seen (id {})",
                a.id, saved.highest_id
            );
            return false;
        }
        let Ok(text) = std::str::from_utf8(json) else {
            return false;
        };
        saved.announcement = Some(text.to_string());
        saved.highest_id = a.id;
        saved.highest_issued = a.issued;
        if let Err(e) = self.updates.save(&saved) {
            eprintln!("could not save the announcement state: {e}");
        }
        true
    }

    /// Fetches this network's announcement file, if it has an address and
    /// a key, and takes it if it checks out.
    pub fn refresh_announcements(&self) -> Result<bool, UserError> {
        if TOR_ON {
            return Ok(false);
        }
        let (Some(url), Some(_)) = (
            announcements_url(self.network),
            announcement_key(self.network),
        ) else {
            return Ok(false);
        };
        // HTTPS only, except a local test address on regtest.
        let local = self.network == Network::Regtest && url.starts_with("http://127.0.0.1");
        if !url.starts_with("https://") && !local {
            return Err("The announcement address must be HTTPS.".into());
        }
        let bytes = fetch_bounded(&url, announcement::MAX_JSON_BYTES)?;
        Ok(self.accept_announcement(&bytes, unix_now()))
    }

    /// The announcement to show, if any, as of `now`.
    pub fn announcements_at(&self, now: u64) -> Vec<ShownAnnouncement> {
        let Some(key) = announcement_key(self.network) else {
            return Vec::new();
        };
        let saved = lock(&self.updates.saved).clone();
        let Some(json) = saved.announcement else {
            return Vec::new();
        };
        let Ok(a) = announcement::verify(json.as_bytes(), &key, self.network, now) else {
            return Vec::new();
        };
        if !shows_for(&a, current_version()) || saved.dismissed.contains(&a.id) {
            return Vec::new();
        }
        vec![ShownAnnouncement {
            id: a.id,
            level: a.level.name(),
            text: a.text,
            issued: a.issued,
            expires: a.expires,
            dismissable: a.level == Level::Info,
            can_update_now: matches!(self.updater_setup(), UpdaterSetup::On { .. }),
        }]
    }

    pub fn announcements(&self) -> Vec<ShownAnnouncement> {
        self.announcements_at(unix_now())
    }

    /// Hides an info announcement. Important and critical ones stay until
    /// the app is updated past them (or they expire).
    pub fn dismiss_announcement(&self, id: u64) -> Result<(), UserError> {
        self.dismiss_announcement_at(id, unix_now())
    }

    fn dismiss_announcement_at(&self, id: u64, now: u64) -> Result<(), UserError> {
        let shown = self.announcements_at(now);
        let Some(a) = shown.iter().find(|a| a.id == id) else {
            return Ok(());
        };
        if !a.dismissable {
            return Err("This notice goes away when you update Keystead.".into());
        }
        let mut saved = lock(&self.updates.saved);
        saved.dismissed.insert(id);
        while saved.dismissed.len() > MAX_DISMISSED {
            saved.dismissed.pop_first();
        }
        self.updates.save(&saved)
    }

    /// The important banner's words when most of the last signalling
    /// window signals a rule this version doesn't know (ADR 0053); `None`
    /// otherwise. From the chain alone: no server, nothing to fake.
    pub fn network_version_warning(&self) -> Option<String> {
        let bits = match &self.backend {
            Backend::Full(node) => lock(&node.chain).unknown_signals(),
            Backend::Light(light) => {
                let (height, tip) = light.known_tip().ok()?;
                if let Some((at, bits)) = lock(&self.updates.signals).as_ref() {
                    if *at == tip {
                        return (!bits.is_empty()).then(|| NETWORK_VERSION_WARNING.to_string());
                    }
                }
                let bits = unknown_signals_from(self.params, height, |h| {
                    let hash = light.hash_at(h).ok()??;
                    Some(light.stored_header(&hash).ok()??.version)
                });
                *lock(&self.updates.signals) = Some((tip, bits.clone()));
                bits
            }
        };
        (!bits.is_empty()).then(|| NETWORK_VERSION_WARNING.to_string())
    }
}

/// Whether `a` applies to a build at `version`: always without a
/// `min_version`, else only below it.
fn shows_for(a: &Announcement, version: &str) -> bool {
    a.min_version
        .as_deref()
        .is_none_or(|min| is_strictly_newer(version, min))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use keystead_miner::FixedEnvironment;
    use keystead_node::chain::Chain;
    use keystead_node::node::Node;
    use keystead_node::store::MemoryStore;
    use keystead_wallet_core::announcement::sign;
    use keystead_wallet_core::keystore::KdfParams;
    use std::sync::Arc;

    const NOW: u64 = 1_800_000_000;

    fn core_in(dir: &Path) -> AppCore {
        let chain =
            Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
        AppCore::with_environment(
            Node::new(chain).unwrap(),
            dir.to_path_buf(),
            KdfParams {
                memory_kib: 64,
                iterations: 1,
                parallelism: 1,
            },
            Arc::new(FixedEnvironment::default()),
        )
    }

    fn announcement(id: u64, level: Level, issued: u64) -> Announcement {
        Announcement {
            network: "regtest".into(),
            id,
            level,
            text: format!("Notice number {id}. Update now."),
            issued,
            expires: issued + 7 * 86_400,
            min_version: (level != Level::Info).then(|| "99.0.0".to_string()),
        }
    }

    fn signed(a: &Announcement) -> Vec<u8> {
        sign(a, &regtest_key()).unwrap().into_bytes()
    }

    #[test]
    fn a_good_announcement_is_shown_and_bad_ones_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert!(core.announcements_at(NOW).is_empty());
        let good = announcement(5, Level::Important, NOW - 10);
        // Forged: another key; wrong network; expired; oversized; a link.
        let throwaway = SigningKey::from_bytes(&[9u8; 32]);
        let forged = sign(&announcement(6, Level::Critical, NOW), &throwaway).unwrap();
        assert!(!core.accept_announcement(forged.as_bytes(), NOW));
        let mut testnet = announcement(6, Level::Critical, NOW);
        testnet.network = "testnet".into();
        assert!(!core.accept_announcement(&signed(&testnet), NOW));
        let old = announcement(6, Level::Critical, NOW - 8 * 86_400);
        assert!(!core.accept_announcement(&signed(&old), NOW));
        assert!(!core.accept_announcement(&[b' '; 5_000], NOW));
        // The signing side refuses link-bearing text; one signed anyway
        // (by hand, as an attacker with the key would) is still dropped.
        let mut link = announcement(6, Level::Critical, NOW);
        link.text = "Get the fix at keystead-update.com".into();
        assert!(sign(&link, &regtest_key()).is_err());
        let sig = ed25519_dalek::Signer::sign(
            &regtest_key(),
            &announcement::signing_bytes(&link).unwrap(),
        );
        let by_hand = serde_json::json!({
            "network": "regtest", "id": 6, "level": "critical",
            "text": link.text, "issued": link.issued, "expires": link.expires,
            "min_version": "99.0.0",
            "signature": hex::encode(sig.to_bytes()),
        })
        .to_string();
        assert!(!core.accept_announcement(by_hand.as_bytes(), NOW));
        assert!(core.announcements_at(NOW).is_empty());

        assert!(core.accept_announcement(&signed(&good), NOW));
        let shown = core.announcements_at(NOW);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, 5);
        assert_eq!(shown[0].level, "important");
        assert!(!shown[0].dismissable);
        // Updates are off in this build, so Update now isn't offered.
        assert!(!shown[0].can_update_now);
        assert!(core.dismiss_announcement_at(5, NOW).is_err());
        // Gone once expired.
        assert!(core.announcements_at(good.expires).is_empty());
    }

    #[test]
    fn older_or_replayed_announcements_are_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let five = announcement(5, Level::Info, NOW - 100);
        assert!(core.accept_announcement(&signed(&five), NOW));
        // The same file again: kept, still shown.
        assert!(core.accept_announcement(&signed(&five), NOW));
        assert_eq!(core.announcements_at(NOW)[0].id, 5);
        // An older id, or the same id with other words: dropped.
        let four = announcement(4, Level::Critical, NOW);
        assert!(!core.accept_announcement(&signed(&four), NOW));
        let mut changed = five.clone();
        changed.text = "Other words. Update now.".into();
        assert!(!core.accept_announcement(&signed(&changed), NOW));
        // A higher id issued before the one held: dropped.
        let six = announcement(6, Level::Info, NOW - 200);
        assert!(!core.accept_announcement(&signed(&six), NOW));
        assert_eq!(core.announcements_at(NOW)[0].id, 5);
        // A newer one replaces it, and survives a restart.
        let seven = announcement(7, Level::Info, NOW - 50);
        assert!(core.accept_announcement(&signed(&seven), NOW));
        drop(core);
        let core = core_in(dir.path());
        assert_eq!(core.announcements_at(NOW)[0].id, 7);
        assert!(!core.accept_announcement(&signed(&five), NOW));
        // Info dismisses, and stays dismissed.
        assert!(core.announcements_at(NOW)[0].dismissable);
        core.dismiss_announcement_at(7, NOW).unwrap();
        assert!(core.announcements_at(NOW).is_empty());
        drop(core);
        assert!(core_in(dir.path()).announcements_at(NOW).is_empty());
    }

    #[test]
    fn an_edited_state_file_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        assert!(core.accept_announcement(&signed(&announcement(5, Level::Info, NOW)), NOW));
        drop(core);
        let path = dir.path().join(UPDATES_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("Notice number 5", "Notice number 9")).unwrap();
        assert!(core_in(dir.path()).announcements_at(NOW).is_empty());
    }

    #[test]
    fn a_damaged_state_file_keeps_a_replay_floor() {
        // Real time here: the floor is the moment the app loads the file.
        let start = unix_now();
        let dir = tempfile::tempdir().unwrap();
        let old = announcement(5, Level::Info, start - 1_000);
        // A first run (no file) takes a current announcement.
        assert!(core_in(dir.path()).accept_announcement(&signed(&old), start));
        // The file is damaged: the floor is lost, so it becomes the start.
        std::fs::write(dir.path().join(UPDATES_FILE), b"{not json").unwrap();
        let core = core_in(dir.path());
        assert!(core.announcements_at(start).is_empty());
        assert!(!core.accept_announcement(&signed(&old), start));
        // One issued after the reset is taken.
        let newer = announcement(6, Level::Info, start + 10);
        assert!(core.accept_announcement(&signed(&newer), start + 20));
        assert_eq!(core.announcements_at(start + 20)[0].id, 6);
        // A missing file is a first run, not a reset.
        assert_eq!(
            load_saved(&dir.path().join("none.json"), start),
            Saved::default()
        );
    }

    #[test]
    fn min_version_hides_it_once_updated() {
        let mut a = announcement(1, Level::Critical, NOW);
        a.min_version = Some("99.0.0".into());
        assert!(shows_for(&a, current_version()));
        a.min_version = Some(current_version().into());
        assert!(!shows_for(&a, current_version()));
        a.min_version = None;
        assert!(shows_for(&a, current_version()));
    }

    #[test]
    fn the_updater_refuses_everything_while_off() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        let status = core.update_status();
        assert!(!status.configured);
        assert!(status.off_reason.is_some());
        assert!(status.auto_check);
        assert!(core.begin_update_check().is_err());
        assert!(core.prepare_update_install("99.0.0").is_err());
    }

    #[test]
    fn a_downgrade_is_never_offered_or_installed() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        core.set_updater_setup(UpdaterSetup::On {
            pubkey: "test",
            manifest_url: "https://updates.test/latest.json",
        });
        assert!(core.update_check_due(NOW));
        core.begin_check_round(NOW);
        core.begin_update_check().unwrap();
        assert!(core.begin_update_check().is_err(), "one check at a time");
        let status = core.finish_update_check(Ok(Some(("0.0.1".into(), None))), NOW);
        assert_eq!(status.available, None);
        assert!(core.note_update_downloaded("0.0.1").is_empty());
        assert!(core.prepare_update_install("0.0.1").is_err());
        assert!(core.prepare_update_install(current_version()).is_err());
        // Not due again for 12 hours.
        assert!(!core.update_check_due(NOW + 60));
        assert!(core.update_check_due(NOW + CHECK_EVERY_SECS));
    }

    #[test]
    fn a_newer_update_downloads_then_installs_on_request() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        core.set_updater_setup(UpdaterSetup::On {
            pubkey: "test",
            manifest_url: "https://updates.test/latest.json",
        });
        core.begin_update_check().unwrap();
        let status = core.finish_update_check(
            Ok(Some(("99.0.0".into(), Some("- Faster sync".into())))),
            NOW,
        );
        // Nothing from the unsigned manifest shows before the download.
        assert_eq!(status.available, None);
        assert!(!status.downloaded);
        assert_eq!(core.update_to_download().as_deref(), Some("99.0.0"));
        // Not installable before its download is checked.
        assert!(core.prepare_update_install("99.0.0").is_err());
        let notices = core.note_update_downloaded("99.0.0");
        let available = core.update_status().available.unwrap();
        assert_eq!(available.version, "99.0.0");
        assert_eq!(available.notes.as_deref(), Some("• Faster sync"));
        assert_eq!(core.update_to_download(), None);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, NoticeKind::Update);
        assert_eq!(notices[0].title, "Update ready: Keystead 99.0.0");
        assert_eq!(
            notices[0].body,
            "Signed by the Keystead team. Signature checked ✓"
        );
        // Once per version.
        assert!(core.note_update_downloaded("99.0.0").is_empty());
        assert!(core.update_status().downloaded);
        assert_eq!(
            core.prepare_update_install("99.0.0").unwrap(),
            INSTALL_PAUSES
        );
        // Another version than the one downloaded isn't installed.
        assert!(core.prepare_update_install("98.0.0").is_err());
        // The switch turns automatic checks off and is remembered.
        core.set_update_auto_check(false).unwrap();
        assert!(!core.update_check_due(NOW + 2 * CHECK_EVERY_SECS));
        drop(core);
        assert!(!core_in(dir.path()).update_status().auto_check);
    }

    #[test]
    fn a_failed_download_keeps_nothing_from_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        core.set_updater_setup(UpdaterSetup::On {
            pubkey: "test",
            manifest_url: "https://updates.test/latest.json",
        });
        core.begin_update_check().unwrap();
        core.finish_update_check(Ok(Some(("99.0.0".into(), Some("Notes".into())))), NOW);
        core.note_update_problem("bad signature");
        let status = core.update_status();
        assert_eq!(status.available, None);
        assert!(!status.downloaded);
        assert_eq!(status.problem.as_deref(), Some("bad signature"));
        assert_eq!(core.update_to_download(), None);
        // And a late "downloaded" for it is ignored.
        assert!(core.note_update_downloaded("99.0.0").is_empty());
        assert!(core.prepare_update_install("99.0.0").is_err());
    }

    /// 0.1.2: an install that failed after taking the package left the
    /// screen offering it, and every try then said "No update is ready to
    /// install yet." until the next check, up to 12 hours later.
    #[test]
    fn a_lost_package_is_offered_for_download_again() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        core.set_updater_setup(UpdaterSetup::On {
            pubkey: "test",
            manifest_url: "https://updates.test/latest.json",
        });
        core.begin_update_check().unwrap();
        core.finish_update_check(Ok(Some(("99.0.0".into(), None))), NOW);
        let _ = core.note_update_downloaded("99.0.0");
        assert!(core.update_status().downloaded);

        core.forget_update_download("Download it again.");
        let status = core.update_status();
        assert!(!status.downloaded);
        assert_eq!(status.available, None);
        assert_eq!(status.problem.as_deref(), Some("Download it again."));
        assert!(core.prepare_update_install("99.0.0").is_err());
        // The next check downloads it again.
        assert_eq!(core.update_to_download().as_deref(), Some("99.0.0"));
        core.begin_update_check().unwrap();
        core.finish_update_check(Ok(Some(("99.0.0".into(), None))), NOW + 60);
        assert_eq!(core.update_to_download().as_deref(), Some("99.0.0"));
        let _ = core.note_update_downloaded("99.0.0");
        let status = core.update_status();
        assert!(status.downloaded);
        assert_eq!(status.problem, None);
        assert!(core.prepare_update_install("99.0.0").is_ok());
    }

    #[test]
    fn a_package_given_back_is_held_again() {
        let held = Held::default();
        let taken = held.with(|slot| slot.take());
        assert_eq!(taken, None);
        held.put("0.1.4");
        let taken = held.with(|slot| slot.take()).unwrap();
        assert!(held.with(|slot| slot.is_none()));
        held.give_back(taken);
        assert_eq!(held.with(|slot| *slot), Some("0.1.4"));
    }

    #[test]
    fn a_newer_download_wins_over_one_given_back() {
        let held = Held::default();
        held.put("0.1.5");
        held.give_back("0.1.4");
        assert_eq!(held.with(|slot| *slot), Some("0.1.5"));
    }

    /// An install that failed with the package still held keeps it ready.
    #[test]
    fn a_failed_install_keeps_the_package_ready() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_in(dir.path());
        core.set_updater_setup(UpdaterSetup::On {
            pubkey: "test",
            manifest_url: "https://updates.test/latest.json",
        });
        core.begin_update_check().unwrap();
        core.finish_update_check(Ok(Some(("99.0.0".into(), None))), NOW);
        let _ = core.note_update_downloaded("99.0.0");
        core.note_install_failed("The update couldn't be installed.");
        let status = core.update_status();
        assert!(status.downloaded);
        assert_eq!(
            status.available.map(|a| a.version).as_deref(),
            Some("99.0.0")
        );
        assert_eq!(
            status.problem.as_deref(),
            Some("The update couldn't be installed.")
        );
        assert!(core.prepare_update_install("99.0.0").is_ok());
    }

    #[test]
    fn the_network_version_warning_is_off_on_a_quiet_chain() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(core_in(dir.path()).network_version_warning(), None);
    }

    /// Regtest's labelled public test key (see [`REGTEST_ANNOUNCEMENT_KEY`]).
    fn regtest_key() -> SigningKey {
        let seed = Hash256::sha256(b"keystead regtest announcement key");
        SigningKey::from_bytes(&seed.0)
    }

    #[test]
    fn regtest_key_is_the_labelled_test_key() {
        assert_eq!(
            hex::encode(regtest_key().verifying_key().to_bytes()),
            REGTEST_ANNOUNCEMENT_KEY
        );
        assert!(announcement_key(Network::Regtest).is_some());
        // Testnet's is the owner's key, a valid Ed25519 point; mainnet's
        // comes with the launch keys.
        assert_eq!(
            announcement_key(Network::Testnet).map(|k| hex::encode(k.to_bytes())),
            Some(TESTNET_ANNOUNCEMENT_KEY.to_string())
        );
        assert_ne!(TESTNET_ANNOUNCEMENT_KEY, REGTEST_ANNOUNCEMENT_KEY);
        assert_eq!(
            announcement_key(Network::Mainnet).is_some(),
            MAINNET_ANNOUNCEMENT_KEY.is_some()
        );
    }

    #[test]
    fn versions_must_be_strictly_newer() {
        assert!(is_strictly_newer("0.4.1", "0.4.2"));
        assert!(is_strictly_newer("0.4.1", "1.0.0"));
        assert!(is_strictly_newer("0.4.2-rc.1", "0.4.2"));
        assert!(!is_strictly_newer("0.4.2", "0.4.2"));
        assert!(!is_strictly_newer("0.4.2", "0.4.1"));
        assert!(!is_strictly_newer("0.4.2", "0.4.2-rc.1"));
        assert!(!is_strictly_newer("0.4.2", "junk"));
        assert!(!is_strictly_newer("0.4.2", ""));
        // Build metadata on either side never counts as newer.
        assert!(!is_strictly_newer("0.4.2", "0.4.2+x"));
        assert!(!is_strictly_newer("0.4.2", "0.4.3+x"));
        assert!(!is_strictly_newer("0.4.2+x", "0.4.3"));
    }

    #[test]
    fn manifest_versions_pass_the_text_rule() {
        assert!(offerable("99.0.0"));
        assert!(offerable("99.0.0-rc.1"));
        assert!(!offerable("99.0.0-get.evil.com"));
        assert!(!offerable("99.0.0-a.b.c.d.e.f.g.h.i.j.k.l.m.n"));
        assert!(!offerable("0.0.1"));
    }

    #[test]
    fn the_updater_is_off_until_configured() {
        assert!(matches!(
            updater_setup(None, Some("https://x.test/latest.json"), false),
            UpdaterSetup::Off(_)
        ));
        assert!(matches!(
            updater_setup(Some("key"), None, false),
            UpdaterSetup::Off(_)
        ));
        assert!(matches!(
            updater_setup(Some(""), Some("https://x.test/l.json"), false),
            UpdaterSetup::Off(_)
        ));
        assert!(matches!(
            updater_setup(Some("key"), Some("http://x.test/l.json"), false),
            UpdaterSetup::Off(_)
        ));
        assert!(matches!(
            updater_setup(Some("key"), Some("https://x.test/l.json"), true),
            UpdaterSetup::Off(_)
        ));
        assert_eq!(
            updater_setup(Some("key"), Some("https://x.test/l.json"), false),
            UpdaterSetup::On {
                pubkey: "key",
                manifest_url: "https://x.test/l.json"
            }
        );
        // On only where the network has both its own release key
        // (DECISION #60) and an update address: testnet alone for now.
        for network in Network::ALL {
            assert_eq!(
                matches!(build_setup(network), UpdaterSetup::On { .. }),
                updater_pubkey(network).is_some() && update_manifest_url(network).is_some(),
                "{network:?}"
            );
        }
        assert!(matches!(
            build_setup(Network::Testnet),
            UpdaterSetup::On { .. }
        ));
    }

    /// DECISION #60: testnet's release key in this build, and the same key
    /// in tauri.conf.json's updater block (the app writes the network's own
    /// key over it at start). It is a minisign public key, and only
    /// testnet's updater is on until mainnet has its key and address.
    #[test]
    fn the_testnet_release_key_matches_the_bundled_config() {
        let pubkey = TESTNET_UPDATER_PUBKEY.expect("the release key is set");
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src-tauri/tauri.conf.json");
        let conf: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(conf["plugins"]["updater"]["pubkey"], pubkey);
        // Base64 of "untrusted comment: minisign public key:" (39 bytes, so
        // a whole prefix of the key's base64), as `tauri signer generate`
        // writes every public key.
        assert!(pubkey.starts_with("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6"));
        assert!(matches!(
            build_setup(Network::Testnet),
            UpdaterSetup::On { .. }
        ));
        // Mainnet follows its own key and address (checked network by
        // network above), so it isn't pinned to Off here.
        assert!(matches!(
            build_setup(Network::Regtest),
            UpdaterSetup::Off(_)
        ));
    }

    /// ADR 0100: each network has its own release and
    /// announcement keys. A mainnet key that repeats a test network's would
    /// let something signed for testers reach mainnet wallets, so this
    /// fails the build the moment one is pasted in.
    #[test]
    fn mainnet_never_reuses_a_test_network_key() {
        assert_eq!(updater_pubkey(Network::Regtest), None);
        assert_eq!(updater_pubkey(Network::Testnet), TESTNET_UPDATER_PUBKEY);
        assert_eq!(updater_pubkey(Network::Mainnet), MAINNET_UPDATER_PUBKEY);
        if let Some(main) = MAINNET_UPDATER_PUBKEY {
            assert_ne!(Some(main), TESTNET_UPDATER_PUBKEY);
            assert!(main.starts_with("dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6"));
        } else {
            assert!(matches!(
                build_setup(Network::Mainnet),
                UpdaterSetup::Off(_)
            ));
        }
        match MAINNET_ANNOUNCEMENT_KEY {
            Some(main) => {
                assert_ne!(main, TESTNET_ANNOUNCEMENT_KEY);
                assert_ne!(main, REGTEST_ANNOUNCEMENT_KEY);
                assert!(
                    announcement_key(Network::Mainnet).is_some(),
                    "mainnet's announcement key must be a valid ed25519 public key"
                );
            }
            None => assert!(announcement_key(Network::Mainnet).is_none()),
        }
    }

    /// The launch key ceremony's keys (2026-12-20, OUT fingerprint
    /// 011076789ccc1265): the updater key decodes to minisign's public key
    /// with ID AEA909A1850AA785, and the announcement key is the ceremony's.
    #[test]
    fn mainnet_has_the_ceremony_keys() {
        use base64::Engine as _;
        let encoded = MAINNET_UPDATER_PUBKEY.expect("mainnet's release key is set");
        let text = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            text,
            "untrusted comment: minisign public key: AEA909A1850AA785\n\
             RWSFpwqFoQmprsMnjnWuArFl0471RkMX2lA/PPoiIIMqYIAZFgMO3rI8\n"
        );
        assert!(matches!(
            build_setup(Network::Mainnet),
            UpdaterSetup::On { .. }
        ));
        assert_eq!(
            MAINNET_ANNOUNCEMENT_KEY,
            Some("2edae519655049a7fca5b5eda37755c0553c34f6dc43beb31a1e98ce853bf66e")
        );
        assert!(announcement_key(Network::Mainnet).is_some());
    }

    /// One version everywhere: Tauri's updater compares against
    /// tauri.conf.json's, this module against the crate's, and the version
    /// line shows the crate's. A bump to only one would offer the same
    /// release again, or never offer it.
    #[test]
    fn the_version_shown_is_the_one_every_part_of_the_build_uses() {
        let read = |path: &str| -> String {
            let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            json["version"].as_str().unwrap().to_string()
        };
        assert_eq!(read("../src-tauri/tauri.conf.json"), current_version());
        assert_eq!(read("../package.json"), current_version());
        assert_eq!(
            app_version(Network::Testnet),
            AppVersion {
                version: current_version(),
                network: "testnet"
            }
        );
    }

    #[test]
    fn updates_and_announcements_come_from_the_project_domain() {
        for (network, folder) in [(Network::Testnet, "testnet"), (Network::Mainnet, "mainnet")] {
            let manifest = update_manifest_url(network).unwrap();
            let announcements = announcements_url(network).unwrap();
            for url in [manifest, announcements.as_str()] {
                assert!(
                    url.starts_with(&format!("https://updates.keysteadcoin.com/{folder}/")),
                    "{url}"
                );
            }
            assert!(manifest.ends_with("/latest.json"));
            assert!(announcements.ends_with("/announcements.json"));
        }
        // Regtest never checks for updates.
        assert_eq!(update_manifest_url(Network::Regtest), None);
        // Mainnet's addresses are set, but without its keys nothing is
        // checked, installed or shown there.
        if MAINNET_UPDATER_PUBKEY.is_none() {
            assert!(matches!(
                build_setup(Network::Mainnet),
                UpdaterSetup::Off(_)
            ));
        }
        if MAINNET_ANNOUNCEMENT_KEY.is_none() {
            assert!(announcement_key(Network::Mainnet).is_none());
        }
        let manifest = update_manifest_url(Network::Testnet).unwrap();
        // With a key set, testnet's setup would be on, at that address.
        assert_eq!(
            updater_setup(Some("key"), update_manifest_url(Network::Testnet), false),
            UpdaterSetup::On {
                pubkey: "key",
                manifest_url: manifest
            }
        );
    }

    #[test]
    fn notes_are_plain_text_without_links() {
        assert_eq!(
            clean_notes(Some("Fixes:\n- a sync problem\n- faster start\u{202E}")),
            Some("Fixes: • a sync problem • faster start".to_string())
        );
        assert_eq!(clean_notes(Some("See https://evil.example")), None);
        assert_eq!(clean_notes(Some("Get it at evil-site.com")), None);
        assert_eq!(clean_notes(Some("   ")), None);
        assert_eq!(clean_notes(None), None);
        let long = "word ".repeat(400);
        assert!(clean_notes(Some(&long)).unwrap().chars().count() <= MAX_NOTES_CHARS);
    }

    #[test]
    fn unknown_signals_follow_the_threshold() {
        let params = Network::Regtest.params();
        let window = params.activation_window;
        let threshold = params.activation_threshold;
        let bit5 = activation::with_signal(keystead_consensus::block::BLOCK_VERSION, 5);
        let plain = keystead_consensus::block::BLOCK_VERSION;
        // The last complete window is 0..window when the tip is window - 1.
        let at = |signalling: u64| move |h: u64| Some(if h < signalling { bit5 } else { plain });
        assert_eq!(
            unknown_signals_from(params, window - 1, at(threshold)),
            vec![5]
        );
        assert!(unknown_signals_from(params, window - 1, at(threshold - 1)).is_empty());
        // No complete window yet: nothing to say.
        assert!(unknown_signals_from(params, window - 2, at(window)).is_empty());
        // Missing headers (light mode from a checkpoint) count as silent.
        assert!(unknown_signals_from(params, window - 1, |_| None).is_empty());
    }
}
