//! Settings after an upgrade, and while the wallet is busy (owner report on
//! 0.2.2: after upgrading from 0.2.0, Spending safety and other Settings
//! panels stayed empty for 30-45 s).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use keystead_miner::FixedEnvironment;
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;

use super::*;

const PASSWORD: &str = "correct horse battery";
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

fn core_in(dir: &std::path::Path) -> AppCore {
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Regtest.params()).unwrap();
    AppCore::with_environment(
        Node::new(chain).unwrap(),
        dir.to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    )
}

fn ready(core: &AppCore) {
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers: Vec<String> = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());
}

/// Every call a Settings panel makes when it opens (src/screens/Settings.tsx,
/// Family.tsx, Inheritance.tsx), as JSON for comparing.
fn every_panel(core: &AppCore) -> Vec<(&'static str, serde_json::Value)> {
    let json = |v: &dyn erased::Json| v.json();
    vec![
        ("safety_info", json(&core.safety_info().unwrap())),
        ("preferences", json(&core.preferences())),
        ("chat_status", json(&core.chat_status())),
        ("family_info", json(&core.family_info().unwrap())),
        ("inheritance_info", json(&core.inheritance_info().unwrap())),
        ("connection_settings", json(&core.connection_settings())),
        ("btc_settings", json(&core.btc_settings())),
        ("btc_status", json(&core.btc_status())),
        ("ltc_settings", json(&core.ltc_settings())),
        ("ltc_status", json(&core.ltc_status())),
        ("sol_settings", json(&core.sol_settings())),
        ("eth_settings", json(&core.eth_settings())),
        ("xmr_settings", json(&core.xmr_settings_shown())),
    ]
}

mod erased {
    pub trait Json {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap()
        }
    }
}

/// A wallet whose safety file is as 0.2.0 wrote it opens every Settings
/// panel, with the limits, the waiting loosening and everything else as
/// they were: nothing reset, nothing paused.
#[test]
fn a_wallet_left_by_0_2_0_opens_every_settings_panel_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let core = core_in(dir.path());
    ready(&core);
    // Settings a 0.2.0 user may have: tighter limits in force, a looser
    // one waiting out its 24 hours, in KSTD and in dollars.
    assert_eq!(
        core.change_safety(Some("50"), Some("10"), None).unwrap(),
        None
    );
    assert!(core
        .change_safety(Some("500"), Some("10"), Some(PASSWORD))
        .unwrap()
        .is_some());
    assert_eq!(
        core.change_usd_safety(Some("300"), Some("40"), None)
            .unwrap(),
        None
    );
    assert!(core
        .change_usd_safety(Some("900"), Some("40"), Some(PASSWORD))
        .unwrap()
        .is_some());
    let before = every_panel(&core);

    // The folder as 0.2.0 left it, opened by this build.
    core.with_wallet(|active| {
        active.wallet.rewrite_safety_as_0_2_0();
        Ok(())
    })
    .unwrap();
    core.lock_wallet();
    core.unlock(PASSWORD).unwrap();

    let after = every_panel(&core);
    for ((name, was), (_, now)) in before.iter().zip(&after) {
        assert_eq!(was, now, "{name} changed across the upgrade");
    }
    let safety = core.safety_info().unwrap();
    assert!(!safety.paused, "the upgrade reset the safety record");
    assert!(safety.pending.is_some() && safety.usd.pending.is_some());
}

/// Spending safety answers at once while a coin's light client holds its
/// lock (its sync step), leaving out only "left today", instead of
/// waiting with the wallet held and stalling every other screen too.
#[test]
fn spending_safety_answers_while_a_coin_is_busy_syncing() {
    let dir = tempfile::tempdir().unwrap();
    let core = core_in(dir.path());
    ready(&core);
    assert_eq!(
        core.change_usd_safety(Some("300"), Some("40"), None)
            .unwrap(),
        None
    );
    assert!(core.safety_info().unwrap().usd.left_today.is_some());

    for coin in [&core.btc, &core.ltc] {
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let _busy = lock(coin);
                held_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            });
            held_rx.recv().unwrap();
            let started = Instant::now();
            let info = core.safety_info().unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "waited {:?} for a busy coin",
                started.elapsed()
            );
            assert_eq!(info.usd.left_today, None);
            assert!(
                info.usd.left_today_busy,
                "busy said as busy, not as no limit"
            );
            assert_eq!(info.usd.daily_limit.as_deref(), Some("300"));
            release_tx.send(()).unwrap();
        });
        let info = core.safety_info().unwrap();
        assert!(info.usd.left_today.is_some() && !info.usd.left_today_busy);
    }
}
