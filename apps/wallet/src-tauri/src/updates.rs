//! The Tauri side of in-app updates and announcements (updates-and-vaults.md
//! Part 1). The policy and its tests are in app-core's `updates.rs`; this
//! drives Tauri's updater plugin by it.
//!
//! The plugin is registered only when this build has a release key and a
//! manifest address. Without them there is no updater in the app at all:
//! nothing is checked, downloaded or installed. The page can't call the
//! plugin itself (the window's capability allows only the app's own
//! commands); it can only ask for an install of the package Rust already
//! downloaded and checked.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use keystead_wallet_app_core::updates::{
    build_setup, is_strictly_newer, AppVersion, Held, UpdaterSetup, FETCH_TIMEOUT_SECS,
};
use keystead_wallet_app_core::{AppCore, ShownAnnouncement, UpdateStatus, UserError};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

/// The longest a package download may take.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The largest package downloaded (today's installers are well under a
/// tenth of this).
const MAX_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;

/// The downloaded package, its signature checked, waiting for the user.
pub type Downloaded = Held<(Update, Vec<u8>)>;

/// What the screen is told when the package is gone: it shows Check now
/// again, and that check downloads it.
const DOWNLOAD_AGAIN: &str =
    "The update has to be downloaded again. Press Check now, then Update now.";
const NOT_INSTALLED: &str = "The update couldn't be installed. Your wallet is untouched.";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Adds the updater plugin, and its configuration, when this build may
/// update; otherwise leaves both out.
pub fn register(
    builder: tauri::Builder<tauri::Wry>,
    context: &mut tauri::Context<tauri::Wry>,
) -> tauri::Builder<tauri::Wry> {
    match build_setup(crate::chosen_network()) {
        UpdaterSetup::On {
            pubkey,
            manifest_url,
        } => {
            // `requireSignedVersion`: the version must be inside the signed
            // part of the package's signature, so a hostile manifest can't
            // pair a high version number with an older signed package
            // (a downgrade the plugin's own comparison wouldn't see).
            context.config_mut().plugins.0.insert(
                "updater".into(),
                serde_json::json!({
                    "pubkey": pubkey,
                    "endpoints": [manifest_url],
                    "requireSignedVersion": true,
                }),
            );
            // Always `.pubkey(pubkey)`, the network's own key: tauri.conf.json
            // still carries testnet's as a static default, which must never
            // be what a mainnet build checks against (ADR 0100).
            builder.plugin(tauri_plugin_updater::Builder::new().pubkey(pubkey).build())
        }
        UpdaterSetup::Off(reason) => {
            eprintln!("{reason}");
            builder
        }
    }
}

/// Asks the update host whether there's a strictly newer version.
async fn find(app: &AppHandle) -> Result<Option<Update>, String> {
    let updater = app
        .updater_builder()
        .version_comparator(|current, remote| {
            is_strictly_newer(&current.to_string(), &remote.version.to_string())
        })
        .timeout(Duration::from_secs(FETCH_TIMEOUT_SECS))
        .build()
        .map_err(|e| {
            eprintln!("updater: {e}");
            "Updates can't be checked in this build.".to_string()
        })?;
    updater.check().await.map_err(|e| {
        eprintln!("update check failed: {e}");
        "Couldn't check for updates. Keystead will try again later.".to_string()
    })
}

/// One round: announcements, then (when the updater can run) a check and,
/// if a newer version is found, its download. Nothing is installed.
pub async fn check_round(app: AppHandle) -> UpdateStatus {
    let core = Arc::clone(app.state::<Arc<AppCore>>().inner());
    core.begin_check_round(now());
    let announce = Arc::clone(&core);
    let _ = crate::spawn_counted("refresh_announcements", move || {
        if let Err(e) = announce.refresh_announcements() {
            eprintln!("announcements: {e}");
        }
    })
    .await;
    if core.begin_update_check().is_err() {
        return core.update_status();
    }
    let (status, update) = match find(&app).await {
        Ok(Some(update)) => {
            let found = Some((update.version.clone(), update.body.clone()));
            (core.finish_update_check(Ok(found), now()), Some(update))
        }
        Ok(None) => (core.finish_update_check(Ok(None), now()), None),
        Err(problem) => (core.finish_update_check(Err(problem), now()), None),
    };
    // Only the version app-core took (strictly newer, plain text), and
    // only when it isn't downloaded yet.
    let (Some(mut update), Some(wanted)) = (update, core.update_to_download()) else {
        return status;
    };
    if wanted != update.version {
        return status;
    }
    if update.download_url.scheme() != "https" {
        eprintln!("update refused: its download address isn't HTTPS");
        core.note_update_problem(
            "The update's download address isn't secure (HTTPS), so it wasn't downloaded.",
        );
        return core.update_status();
    }
    update.timeout = Some(DOWNLOAD_TIMEOUT);
    match download_capped(update).await {
        Ok((update, bytes)) => {
            let version = update.version.clone();
            app.state::<Downloaded>().put((update, bytes));
            for notice in core.note_update_downloaded(&version) {
                crate::notify(&app, &notice);
            }
        }
        Err(problem) => {
            eprintln!("update download failed: {problem}");
            core.note_update_problem(
                "The update couldn't be downloaded, or its signature didn't check out. Keystead will try again later.",
            );
        }
    }
    core.update_status()
}

/// Downloads `update` in a task of its own, cancelled as soon as more than
/// [`MAX_DOWNLOAD_BYTES`] arrive, so a hostile host can't fill memory.
/// `download` checks the package's signature against the release key
/// before returning it; a bad one is an error, never bytes.
async fn download_capped(update: Update) -> Result<(Update, Vec<u8>), String> {
    let received = Arc::new(AtomicU64::new(0));
    let too_big = Arc::new(AtomicBool::new(false));
    let cancel: Arc<OnceLock<Box<dyn Fn() + Send + Sync>>> = Arc::new(OnceLock::new());
    let (count, flag, stop) = (
        Arc::clone(&received),
        Arc::clone(&too_big),
        Arc::clone(&cancel),
    );
    let task = tauri::async_runtime::spawn(async move {
        let result = update
            .download(
                move |chunk, _| {
                    let total = count.fetch_add(chunk as u64, Ordering::Relaxed) + chunk as u64;
                    if total > MAX_DOWNLOAD_BYTES {
                        flag.store(true, Ordering::Relaxed);
                        // Takes effect at the download's next wait.
                        if let Some(stop) = stop.get() {
                            stop();
                        }
                    }
                },
                || {},
            )
            .await;
        (update, result)
    });
    let abort = task.inner().abort_handle();
    let _ = cancel.set(Box::new(move || abort.abort()));
    match task.await {
        _ if too_big.load(Ordering::Relaxed) => Err(format!(
            "over {} MiB; stopped",
            MAX_DOWNLOAD_BYTES / (1024 * 1024)
        )),
        Ok((update, Ok(bytes))) => Ok((update, bytes)),
        Ok((_, Err(e))) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Checks on start and every 12 hours while automatic checks are on.
pub fn start_schedule(app: AppHandle) {
    std::thread::spawn(move || loop {
        let due = app
            .try_state::<Arc<AppCore>>()
            .is_some_and(|core| core.update_check_due(now()));
        if due {
            tauri::async_runtime::block_on(check_round(app.clone()));
        }
        std::thread::sleep(Duration::from_secs(60));
    });
}

type Core<'a> = State<'a, Arc<AppCore>>;

/// Settings' version line: this build's version and network.
#[tauri::command]
pub fn app_version() -> AppVersion {
    keystead_wallet_app_core::updates::app_version(crate::chosen_network())
}

#[tauri::command(async)]
pub fn update_status(core: Core<'_>) -> UpdateStatus {
    core.update_status()
}

/// Checks now (and downloads a newer version); never installs.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<UpdateStatus, UserError> {
    Ok(check_round(app).await)
}

#[tauri::command(async)]
pub fn set_update_auto_check(core: Core<'_>, on: bool) -> Result<UpdateStatus, UserError> {
    core.set_update_auto_check(on)
}

/// Installs the downloaded, checked update, after the user confirmed in
/// the interface (which shows `install_note` first). Stops mining and
/// closes the wallet, then installs and restarts.
#[tauri::command]
pub async fn update_install(
    app: AppHandle,
    core: Core<'_>,
    downloaded: State<'_, Downloaded>,
) -> Result<(), UserError> {
    // Checked and taken under one lock, so a download finishing meanwhile
    // can't swap in another package between the two.
    let (update, bytes) = downloaded.with(|slot| {
        let Some(version) = slot.as_ref().map(|(u, _)| u.version.clone()) else {
            // Nothing held while the screen offered it: say so, and offer
            // the download again rather than this error on every try.
            core.forget_update_download(DOWNLOAD_AGAIN);
            return Err(UserError::from(DOWNLOAD_AGAIN));
        };
        core.prepare_update_install(&version)?;
        slot.take().ok_or_else(|| UserError::from(DOWNLOAD_AGAIN))
    })?;
    // Closed as on quitting, so chat and the wallet file are shut cleanly
    // (on Windows the installer ends this process itself). Off the async
    // worker, like the install: closing waits on files and light-client
    // threads, and a panic there kept 0.1.1 from installing at all. The
    // package comes back out with the result, so a failed install can
    // keep it for another try (0.1.2 lost it).
    let closing = Arc::clone(core.inner());
    let joined = crate::spawn_counted("install_update", move || {
        closing.lock_wallet();
        let installed = update.install(&bytes);
        (update, bytes, installed)
    })
    .await;
    match joined {
        Ok((_, _, Ok(()))) => app.restart(),
        Ok((update, bytes, Err(e))) => {
            eprintln!("update install failed: {e}");
            downloaded.give_back((update, bytes));
            core.note_install_failed(NOT_INSTALLED);
            Err(NOT_INSTALLED.into())
        }
        // A panic while closing or installing: the package went with it.
        Err(e) => {
            eprintln!("update install stopped: {e}");
            core.forget_update_download(DOWNLOAD_AGAIN);
            Err(DOWNLOAD_AGAIN.into())
        }
    }
}

/// Verified announcements to show (not dismissed, not expired).
#[tauri::command(async)]
pub fn announcements(core: Core<'_>) -> Vec<ShownAnnouncement> {
    core.announcements()
}

/// Info announcements only; the others stay until the app is updated.
#[tauri::command(async)]
pub fn dismiss_announcement(core: Core<'_>, id: u64) -> Result<(), UserError> {
    core.dismiss_announcement(id)
}

/// The important banner's words when most of the network signals rules
/// this version doesn't know; null otherwise.
#[tauri::command(async)]
pub fn network_version_warning(core: Core<'_>) -> Option<String> {
    core.network_version_warning()
}
