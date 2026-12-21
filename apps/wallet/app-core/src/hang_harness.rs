//! Long-running reproduction of the "every screen loading forever" hang
//! (owner report on 0.2.0, 2026-12-04). Not part of any release: run with
//! `cargo test -p keystead-wallet-app-core --lib hang_harness -- --ignored --nocapture`.
//!
//! It builds the backend as the app does on testnet (Bitcoin on signet,
//! the real light client), runs the app's background threads, and has a
//! 16-worker tokio runtime send the top bar's poll every 2 s, modelling the
//! fixed app: each call runs through [`crate::diag::off_workers`] as the
//! shell's commands now do, and a poll's next round starts only once its
//! last round has been answered (the interface's in-flight rule). It
//! prints, every 30 s, how many calls are waiting and the oldest one, and
//! fails if a call has waited 2 minutes.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use keystead_miner::FixedEnvironment;
use keystead_node::chain::Chain;
use keystead_node::store::MemoryStore;
use keystead_wallet_core::keystore::KdfParams;

use super::*;

const PASSWORD: &str = "correct horse battery";
const FAST: KdfParams = KdfParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

type Calls = Arc<Mutex<BTreeMap<u64, (Instant, &'static str)>>>;
/// The longest time each background stage or command took since the last
/// report, in milliseconds, by name.
type Longest = Arc<Mutex<BTreeMap<&'static str, u64>>>;

fn timed<T>(longest: &Longest, name: &'static str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let out = f();
    let ms = t.elapsed().as_millis() as u64;
    let mut map = lock(longest);
    let slot = map.entry(name).or_insert(0);
    *slot = (*slot).max(ms);
    out
}

#[test]
#[ignore = "long-running, real network: the hang reproduction"]
fn hang_harness() {
    let minutes: u64 = std::env::var("HARNESS_MINUTES")
        .ok()
        .and_then(|m| m.parse().ok())
        .unwrap_or(30);
    let chain = Chain::open(Box::new(MemoryStore::default()), Network::Testnet.params()).unwrap();
    let node = Node::new(chain).unwrap();
    // A real testnet node, as the app runs in full mode: it finds peers
    // from the seeds and syncs the chain.
    if std::env::var("HARNESS_NODE").is_ok() {
        node.start_discovery(None, true);
        eprintln!("harness: testnet node discovering peers");
    }
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(AppCore::with_environment(
        node,
        dir.path().to_path_buf(),
        FAST,
        Arc::new(FixedEnvironment::default()),
    ));
    let words = core.create_wallet(PASSWORD).unwrap();
    let positions = core.backup_quiz().unwrap();
    let answers: Vec<String> = positions.iter().map(|p| words[p - 1].clone()).collect();
    assert!(core.confirm_backup(answers).unwrap());
    core.set_btc_settings(
        BtcSettings {
            enabled: true,
            keep_in_tray: false,
        },
        None,
    )
    .unwrap();
    if std::env::var("HARNESS_ALL_COINS").is_ok() {
        eprintln!(
            "ltc {:?}",
            core.set_ltc_settings(ltc::LtcSettings { enabled: true }, None)
                .map(|_| ())
        );
        eprintln!(
            "eth {:?}",
            core.set_eth_settings(eth::EthSettings { enabled: true })
                .map(|_| ())
        );
        eprintln!(
            "sol {:?}",
            core.set_sol_settings(sol::SolSettings { enabled: true })
                .map(|_| ())
        );
    }
    eprintln!("harness: wallet ready, Bitcoin on ({minutes} min)");

    let stop = Arc::new(AtomicBool::new(false));
    let steps = Arc::new(AtomicU64::new(0));
    let longest_step_ms = Arc::new(AtomicU64::new(0));
    let stages: Longest = Arc::new(Mutex::new(BTreeMap::new()));

    // The app's sync loop (src-tauri `start`), timing the Bitcoin step.
    {
        let (core, stop, steps, longest, st) = (
            Arc::clone(&core),
            Arc::clone(&stop),
            Arc::clone(&steps),
            Arc::clone(&longest_step_ms),
            Arc::clone(&stages),
        );
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = timed(&st, "stage:sync", || core.sync_step());
                let t = Instant::now();
                timed(&st, "stage:btc_sync", || core.btc_sync());
                let ms = t.elapsed().as_millis() as u64;
                longest.fetch_max(ms, Ordering::Relaxed);
                steps.fetch_add(1, Ordering::Relaxed);
                timed(&st, "stage:ltc_sync", || core.ltc_sync());
                let _ = timed(&st, "stage:swap_tick", || core.swap_tick());
                timed(&st, "stage:offer_tick", || core.offer_tick());
                let _ = timed(&st, "stage:delegation_tick", || core.delegation_tick());
                let _ = timed(&st, "stage:check_events", || core.check_events());
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }
    {
        let (core, stop) = (Arc::clone(&core), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                core.xmr_tick();
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    }
    // The price thread and the chat thread.
    {
        let (core, stop, st) = (Arc::clone(&core), Arc::clone(&stop), Arc::clone(&stages));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                timed(&st, "stage:price_tick", || core.price_tick());
                timed(&st, "stage:sol_tick", || core.sol_tick());
                timed(&st, "stage:eth_tick", || core.eth_tick());
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    }
    {
        let (core, stop) = (Arc::clone(&core), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if core.swaps_checked() {
                    let _ = core.chat_tick(false);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(16)
        .thread_name("harness-worker")
        .enable_time()
        .build()
        .unwrap();
    let calls: Calls = Arc::new(Mutex::new(BTreeMap::new()));
    let next_id = Arc::new(AtomicU64::new(0));
    let done = Arc::new(AtomicU64::new(0));
    let longest_call_ms = Arc::new(AtomicU64::new(0));

    // Calls of each poll's current round still unanswered.
    let main_round = Arc::new(AtomicU64::new(0));
    let mine_round = Arc::new(AtomicU64::new(0));
    // The Settings screen, open the whole time (owner report on 0.2.2:
    // its panels stayed empty for 30-45 s).
    let settings_round = Arc::new(AtomicU64::new(0));
    let skipped = Arc::new(AtomicU64::new(0));

    let send = |name: &'static str, call: fn(&AppCore), round: &Arc<AtomicU64>| {
        let id = next_id.fetch_add(1, Ordering::Relaxed);
        lock(&calls).insert(id, (Instant::now(), name));
        round.fetch_add(1, Ordering::SeqCst);
        let (core, calls, done, longest, round, st) = (
            Arc::clone(&core),
            Arc::clone(&calls),
            Arc::clone(&done),
            Arc::clone(&longest_call_ms),
            Arc::clone(round),
            Arc::clone(&stages),
        );
        // On a worker, as Tauri runs a sync `(async)` command, and off it
        // through the same helper as the shell's commands.
        rt.spawn(async move {
            let t = Instant::now();
            timed(&st, name, || crate::diag::off_workers(name, || call(&core)));
            longest.fetch_max(t.elapsed().as_millis() as u64, Ordering::Relaxed);
            lock(&calls).remove(&id);
            done.fetch_add(1, Ordering::Relaxed);
            round.fetch_sub(1, Ordering::SeqCst);
        });
    };
    // The interface's in-flight rule: a round starts only once the last
    // one was answered.
    let idle = |round: &Arc<AtomicU64>| {
        let idle = round.load(Ordering::SeqCst) == 0;
        if !idle {
            skipped.fetch_add(1, Ordering::Relaxed);
        }
        idle
    };

    let start = Instant::now();
    let mut last_report = Instant::now();
    let mut hung = false;
    while start.elapsed() < Duration::from_secs(minutes * 60) {
        // Main.tsx's 2-second refresh, with its in-flight guard.
        if idle(&main_round) {
            let r = &main_round;
            send("overview", |c| drop(c.overview()), r);
            send("history", |c| drop(c.history(100)), r);
            send("scheduled", |c| drop(c.scheduled()), r);
            for _ in 0..2 {
                send("btc_status", |c| drop(c.btc_status()), r);
                send("ltc_status", |c| drop(c.ltc_status()), r);
                send("sol_status", |c| drop(c.sol_status()), r);
                send("eth_status", |c| drop(c.eth_status()), r);
                send("xmr_status", |c| drop(c.xmr_status()), r);
            }
            send("btc_history", |c| drop(c.btc_history(100)), r);
            send("ltc_history", |c| drop(c.ltc_history(100)), r);
            send("sol_history", |c| drop(c.sol_history(100)), r);
            send("eth_history", |c| drop(c.eth_history(100)), r);
        }
        if idle(&settings_round) {
            let r = &settings_round;
            send("safety_info", |c| drop(c.safety_info()), r);
            send(
                "btc_settings",
                |c| {
                    let _ = c.btc_settings();
                },
                r,
            );
            send(
                "ltc_settings",
                |c| {
                    let _ = c.ltc_settings();
                },
                r,
            );
            send("xmr_settings", |c| drop(c.xmr_settings()), r);
            send("chat_status", |c| drop(c.chat_status()), r);
            send("family_info", |c| drop(c.family_info()), r);
            send("inheritance_info", |c| drop(c.inheritance_info()), r);
        }
        // The Mine screen's 1-second refresh, guarded the same way.
        for _ in 0..2 {
            if idle(&mine_round) {
                send("miner_status", |c| drop(c.miner_status()), &mine_round);
            }
            std::thread::sleep(Duration::from_secs(1));
        }

        if last_report.elapsed() >= Duration::from_secs(30) {
            last_report = Instant::now();
            let waiting = lock(&calls);
            let oldest_age = waiting.values().map(|(t, _)| t.elapsed()).max();
            let oldest = waiting
                .values()
                .min_by_key(|(t, _)| *t)
                .map(|(t, n)| format!("{n} waiting {}s", t.elapsed().as_secs()))
                .unwrap_or_else(|| "none".into());
            let n = waiting.len();
            drop(waiting);
            eprintln!(
                "harness t={}s waiting={n} oldest={oldest} done={} rounds_skipped={} longest_call={}ms btc_steps={} longest_btc_step={}ms",
                start.elapsed().as_secs(),
                done.load(Ordering::Relaxed),
                skipped.load(Ordering::Relaxed),
                longest_call_ms.swap(0, Ordering::Relaxed),
                steps.load(Ordering::Relaxed),
                longest_step_ms.swap(0, Ordering::Relaxed),
            );
            let slow: Vec<String> = std::mem::take(&mut *lock(&stages))
                .into_iter()
                .filter(|(_, ms)| *ms >= 500)
                .map(|(n, ms)| format!("{n}={ms}ms"))
                .collect();
            eprintln!("harness slow: {}", slow.join(" "));
            // With the in-flight rule the backlog can't grow, so a hang
            // shows as a call that is never answered.
            if oldest_age.is_some_and(|age| age > Duration::from_secs(120)) {
                eprintln!("harness: HUNG (a call unanswered for 2 minutes)");
                hung = true;
                break;
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    eprintln!(
        "harness: done after {}s, hung={hung}",
        start.elapsed().as_secs()
    );
    // Workers may be stuck for good: don't wait for them.
    rt.shutdown_background();
    assert!(!hung, "a call was never answered");
}
