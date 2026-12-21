//! `diag.log`: what a hang report needs, kept across runs (the 0.2.0
//! "every screen loading forever" report, 2026-12-04).
//!
//! Beside `crash.log` in the network's data folder. **Fixed text only,
//! never wallet data:** every name that reaches a line is a `&'static str`
//! (a command, a loop, a stage of a loop), so no address, amount, txid,
//! label, message or error text can get in by accident. Numbers are
//! durations and counts. Capped at [`DIAG_CAP`] with one older file kept
//! (`diag.log.1`), so it can't fill the disk.
//!
//! Four kinds of line:
//! - a command that took [`SLOW_COMMAND`] or more ([`off_workers`],
//!   [`counted`]);
//! - a command still unanswered after [`STUCK_AFTER`], by name, once, and
//!   how long it took if it ever returns;
//! - a background loop stuck in one stage for [`STUCK_AFTER`] or more,
//!   once per time it happens, and how long that stage took in the end;
//! - [`BUSY_COMMANDS`] or more commands waiting for [`STUCK_AFTER`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use keystead_node::node::lock;

/// The file's size limit before it is moved to `diag.log.1`.
pub const DIAG_CAP: u64 = 1024 * 1024;
/// A command this slow gets a line.
pub const SLOW_COMMAND: Duration = Duration::from_secs(5);
/// A loop stage this long, or this many commands waiting this long, gets a
/// line. Every stage of the background loops normally takes seconds.
pub const STUCK_AFTER: Duration = Duration::from_secs(30);
/// Commands in flight at once that count as backed up. The interface's
/// polls send about 15 at a time, one round at a time, each answered in
/// milliseconds.
pub const BUSY_COMMANDS: usize = 25;
/// How often the watchdog looks.
const WATCH_EVERY: Duration = Duration::from_secs(5);

/// A size-capped log file with one rotated predecessor.
pub struct DiagLog {
    path: PathBuf,
    cap: u64,
    /// One writer at a time, so a rotation can't interleave with a line.
    writing: Mutex<()>,
}

impl DiagLog {
    pub fn new(path: PathBuf, cap: u64) -> Self {
        DiagLog {
            path,
            cap,
            writing: Mutex::new(()),
        }
    }

    /// The rotated file: `diag.log.1` beside `diag.log`.
    pub fn rotated_path(&self) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".1");
        PathBuf::from(name)
    }

    /// Appends `line`, stamped with the time and version, moving the file
    /// to `.1` first if the line would take it past the cap. Best effort:
    /// a log that can't be written is no reason to disturb the app.
    fn write(&self, line: &str) {
        let _one = lock(&self.writing);
        let secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let text = format!("{secs} {} {line}\n", env!("CARGO_PKG_VERSION"));
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        let mut options = std::fs::OpenOptions::new();
        options.create(true);
        if size > 0 && size + text.len() as u64 > self.cap {
            // Replaces any older `.1`: only the latest two files are kept.
            // If it can't be moved (held open elsewhere, say), it starts
            // again empty: the cap holds either way.
            if std::fs::rename(&self.path, self.rotated_path()).is_err() {
                options.write(true).truncate(true);
            } else {
                options.append(true);
            }
        } else {
            options.append(true);
        }
        if let Ok(mut file) = options.open(&self.path) {
            let _ = file.write_all(text.as_bytes());
        }
    }
}

/// The app's `diag.log`, once the shell knows the data folder.
static DIAG: OnceLock<DiagLog> = OnceLock::new();

/// Starts writing to `diag.log` in `dir`, with the watchdog. Once a run;
/// later calls do nothing.
pub fn start(dir: &Path) {
    if DIAG
        .set(DiagLog::new(dir.join("diag.log"), DIAG_CAP))
        .is_ok()
    {
        note("started");
        // Best effort: without its thread the log still gets slow commands.
        let _ = std::thread::Builder::new()
            .name("keystead-watchdog".into())
            .spawn(watch);
    }
}

/// Writes a fixed line. Nothing happens until [`start`].
pub fn note(line: &'static str) {
    write(line);
}

fn write(line: &str) {
    if let Some(log) = DIAG.get() {
        log.write(line);
    }
}

/// A command running now.
struct Call {
    name: &'static str,
    began: Instant,
    /// Whether it was already called stuck.
    told: bool,
}

/// Every command running now, by a number of its own.
#[derive(Default)]
struct Calls {
    next: u64,
    running: BTreeMap<u64, Call>,
}

impl Calls {
    fn enter(&mut self, name: &'static str, now: Instant) -> u64 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        self.running.insert(
            id,
            Call {
                name,
                began: now,
                told: false,
            },
        );
        id
    }

    /// Takes the call off the list: the line to write if it had been
    /// called stuck.
    fn leave(&mut self, id: u64, now: Instant) -> Option<String> {
        let call = self.running.remove(&id)?;
        call.told.then(|| {
            format!(
                "command {} answered after {}s",
                call.name,
                now.saturating_duration_since(call.began).as_secs()
            )
        })
    }

    /// A line for each call past [`STUCK_AFTER`] not yet called stuck.
    fn check(&mut self, now: Instant) -> Vec<String> {
        self.running
            .values_mut()
            .filter_map(|call| {
                let ran = now.saturating_duration_since(call.began);
                if call.told || ran < STUCK_AFTER {
                    return None;
                }
                call.told = true;
                Some(format!("command {} waiting {}s", call.name, ran.as_secs()))
            })
            .collect()
    }
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    next: 0,
    running: BTreeMap::new(),
});

/// Keeps a command on the list for as long as it runs, panic or not.
struct InFlight(u64);

impl InFlight {
    fn enter(name: &'static str) -> Self {
        InFlight(lock(&CALLS).enter(name, Instant::now()))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let line = lock(&CALLS).leave(self.0, Instant::now());
        if let Some(line) = line {
            write(&line);
        }
    }
}

/// Runs a command's body where it already is (a blocking-pool thread),
/// listed and timed as [`off_workers`] does, so a stuck one is named in
/// `diag.log` too.
pub fn counted<T>(command: &'static str, body: impl FnOnce() -> T) -> T {
    let _listed = InFlight::enter(command);
    let began = Instant::now();
    let out = body();
    note_if_slow(command, began.elapsed());
    out
}

fn note_if_slow(command: &'static str, took: Duration) {
    if took >= SLOW_COMMAND {
        write(&slow_command_line(command, took));
    }
}

/// Runs a command's body off the async runtime's workers, timing it.
///
/// Tauri runs a `#[tauri::command(async)] fn` that isn't itself `async`
/// inline on a shared tokio worker. A body that waits on a lock or on the
/// network holds that worker the whole time, and once every worker waits,
/// no call from the interface is answered at all: the 0.2.0 hang. Inside a
/// multi-thread runtime, `block_in_place` hands this worker's other tasks
/// to a new thread first, so the runtime keeps answering. Elsewhere (a
/// plain thread, a current-thread runtime, where `block_in_place` would
/// panic) the body just runs.
pub fn off_workers<T>(command: &'static str, body: impl FnOnce() -> T) -> T {
    let _listed = InFlight::enter(command);
    let began = Instant::now();
    let multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    let out = if multi_thread {
        tokio::task::block_in_place(body)
    } else {
        body()
    };
    note_if_slow(command, began.elapsed());
    out
}

fn slow_command_line(command: &'static str, took: Duration) -> String {
    format!("command {command} took {}s", took.as_secs())
}

/// Where one background loop is: which stage, since when.
pub struct LoopWatch {
    name: &'static str,
    now: Mutex<Option<Stage>>,
}

struct Stage {
    name: &'static str,
    began: Instant,
    /// Whether this stage, this time, was already called stuck.
    told: bool,
}

/// Every loop being watched.
static LOOPS: Mutex<Vec<Arc<LoopWatch>>> = Mutex::new(Vec::new());

/// Watches the loop called `name` (e.g. "sync loop").
pub fn watch_loop(name: &'static str) -> Arc<LoopWatch> {
    let watch = Arc::new(LoopWatch::new(name));
    lock(&LOOPS).push(Arc::clone(&watch));
    watch
}

impl LoopWatch {
    fn new(name: &'static str) -> Self {
        LoopWatch {
            name,
            now: Mutex::new(None),
        }
    }

    /// The loop starts `stage` now (the last one, if any, is over).
    pub fn stage(&self, stage: &'static str) {
        self.set(Some(stage), Instant::now());
    }

    /// The loop is between stages (sleeping until its next pass).
    pub fn idle(&self) {
        self.set(None, Instant::now());
    }

    fn set(&self, stage: Option<&'static str>, now: Instant) {
        let ended = std::mem::replace(
            &mut *lock(&self.now),
            stage.map(|name| Stage {
                name,
                began: now,
                told: false,
            }),
        );
        // A stage called stuck says how it ended, so a report shows
        // whether it was a long wait or the end of the run.
        if let Some(line) = ended.and_then(|e| self.ended_line(&e, now)) {
            write(&line);
        }
    }

    fn ended_line(&self, ended: &Stage, now: Instant) -> Option<String> {
        ended.told.then(|| {
            format!(
                "{} {} ended after {}s",
                self.name,
                ended.name,
                now.saturating_duration_since(ended.began).as_secs()
            )
        })
    }

    /// The line to write if the current stage has run [`STUCK_AFTER`] and
    /// wasn't called stuck yet.
    fn check(&self, now: Instant) -> Option<String> {
        let mut current = lock(&self.now);
        let stage = current.as_mut()?;
        let ran = now.saturating_duration_since(stage.began);
        if stage.told || ran < STUCK_AFTER {
            return None;
        }
        stage.told = true;
        Some(format!(
            "{} stuck {}s in {}",
            self.name,
            ran.as_secs(),
            stage.name
        ))
    }
}

/// The watchdog's memory of the command count.
#[derive(Default)]
struct Busy {
    /// Since when the count has been at [`BUSY_COMMANDS`] or more.
    since: Option<Instant>,
    told: bool,
}

impl Busy {
    fn check(&mut self, in_flight: usize, now: Instant) -> Option<String> {
        if in_flight < BUSY_COMMANDS {
            *self = Busy::default();
            return None;
        }
        let since = *self.since.get_or_insert(now);
        let ran = now.saturating_duration_since(since);
        if self.told || ran < STUCK_AFTER {
            return None;
        }
        self.told = true;
        Some(format!(
            "{in_flight} commands in flight for {}s",
            ran.as_secs()
        ))
    }
}

/// One look at every loop and every command: the lines to write.
fn watch_pass(
    loops: &[Arc<LoopWatch>],
    calls: &Mutex<Calls>,
    busy: &mut Busy,
    now: Instant,
) -> Vec<String> {
    let mut lines: Vec<String> = loops.iter().filter_map(|l| l.check(now)).collect();
    let mut calls = lock(calls);
    lines.extend(calls.check(now));
    lines.extend(busy.check(calls.running.len(), now));
    lines
}

fn watch() {
    let mut busy = Busy::default();
    loop {
        std::thread::sleep(WATCH_EVERY);
        let loops: Vec<Arc<LoopWatch>> = lock(&LOOPS).clone();
        for line in watch_pass(&loops, &CALLS, &mut busy, Instant::now()) {
            write(&line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn the_log_moves_to_dot_one_at_the_cap_and_keeps_two_files() {
        let dir = tempfile::tempdir().unwrap();
        let log = DiagLog::new(dir.path().join("diag.log"), 200);
        assert_eq!(log.rotated_path(), dir.path().join("diag.log.1"));
        for _ in 0..4 {
            log.write("sync loop stuck 31s in btc_sync");
        }
        let first = std::fs::read_to_string(&log.path).unwrap();
        assert_eq!(first.lines().count(), 4);
        assert!(!log.rotated_path().exists());
        // The line that would pass the cap starts a new file.
        log.write("command overview took 6s");
        assert_eq!(std::fs::read_to_string(log.rotated_path()).unwrap(), first);
        let now = std::fs::read_to_string(&log.path).unwrap();
        assert_eq!(now.lines().count(), 1);
        assert!(now.ends_with(" command overview took 6s\n"));
        // Again: the older `.1` is replaced, never a third file.
        for _ in 0..8 {
            log.write("command overview took 6s");
        }
        let files = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(files, 2);
        for path in [log.path.clone(), log.rotated_path()] {
            assert!(std::fs::metadata(path).unwrap().len() <= 200);
        }
    }

    /// The watchdog's lines are built from fixed names and numbers only.
    #[test]
    fn the_watchdog_writes_fixed_text_once_per_stuck_stage() {
        let sync = Arc::new(LoopWatch::new("sync loop"));
        let price = Arc::new(LoopWatch::new("price thread"));
        let loops = vec![Arc::clone(&sync), Arc::clone(&price)];
        let mut busy = Busy::default();
        let no_calls = Mutex::new(Calls::default());
        let t0 = Instant::now();
        sync.set(Some("btc_sync"), t0);
        price.set(Some("price_tick"), t0);
        assert!(watch_pass(&loops, &no_calls, &mut busy, t0 + Duration::from_secs(29)).is_empty());
        price.set(None, t0 + Duration::from_secs(29));
        let lines = watch_pass(&loops, &no_calls, &mut busy, t0 + Duration::from_secs(45));
        assert_eq!(lines, vec!["sync loop stuck 45s in btc_sync".to_string()]);
        // Once per occurrence of a stuck stage.
        assert!(watch_pass(&loops, &no_calls, &mut busy, t0 + Duration::from_secs(90)).is_empty());
        let ended = lock(&sync.now).take().unwrap();
        assert_eq!(
            sync.ended_line(&ended, t0 + Duration::from_secs(95)),
            Some("sync loop btc_sync ended after 95s".to_string())
        );
        // The same stage again, stuck again: a new line.
        sync.set(Some("btc_sync"), t0 + Duration::from_secs(100));
        assert_eq!(
            watch_pass(&loops, &no_calls, &mut busy, t0 + Duration::from_secs(131)),
            vec!["sync loop stuck 31s in btc_sync".to_string()]
        );
        assert_eq!(
            slow_command_line("overview", Duration::from_millis(7_900)),
            "command overview took 7s"
        );
        let mut busy = Busy::default();
        assert_eq!(busy.check(BUSY_COMMANDS - 1, t0), None);
        assert_eq!(busy.check(80, t0), None);
        assert_eq!(
            busy.check(80, t0 + Duration::from_secs(30)),
            Some("80 commands in flight for 30s".to_string())
        );
        assert_eq!(busy.check(90, t0 + Duration::from_secs(60)), None);
    }

    /// A command that never returns is named once, and again with its
    /// time if it ever does.
    #[test]
    fn a_stuck_command_is_named_once_and_when_it_answers() {
        let calls = Mutex::new(Calls::default());
        let mut busy = Busy::default();
        let t0 = Instant::now();
        let stuck = lock(&calls).enter("btc_status", t0);
        let quick = lock(&calls).enter("overview", t0 + Duration::from_secs(20));
        assert_eq!(
            lock(&calls).leave(quick, t0 + Duration::from_secs(21)),
            None
        );
        assert!(watch_pass(&[], &calls, &mut busy, t0 + Duration::from_secs(29)).is_empty());
        assert_eq!(
            watch_pass(&[], &calls, &mut busy, t0 + Duration::from_secs(41)),
            vec!["command btc_status waiting 41s".to_string()]
        );
        assert!(watch_pass(&[], &calls, &mut busy, t0 + Duration::from_secs(300)).is_empty());
        assert_eq!(
            lock(&calls).leave(stuck, t0 + Duration::from_secs(302)),
            Some("command btc_status answered after 302s".to_string())
        );
        // Many at once, for long: the count too.
        for _ in 0..BUSY_COMMANDS {
            lock(&calls).enter("history", t0);
        }
        let lines = watch_pass(&[], &calls, &mut busy, t0 + Duration::from_secs(400));
        assert_eq!(lines.len(), BUSY_COMMANDS);
        let lines = watch_pass(&[], &calls, &mut busy, t0 + Duration::from_secs(430));
        assert_eq!(
            lines,
            vec![format!("{BUSY_COMMANDS} commands in flight for 30s")]
        );
    }

    /// A log that can't be moved aside starts again empty rather than
    /// growing past the cap.
    #[test]
    fn a_log_that_cant_rotate_still_keeps_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let log = DiagLog::new(dir.path().join("diag.log"), 200);
        // A folder where `.1` would go: the move fails on every system.
        std::fs::create_dir(log.rotated_path()).unwrap();
        for _ in 0..20 {
            log.write("sync loop stuck 31s in btc_sync");
            assert!(std::fs::metadata(&log.path).unwrap().len() <= 200);
        }
        assert!(log.rotated_path().is_dir());
    }

    #[test]
    fn counted_runs_the_body_and_lists_it_meanwhile() {
        let seen = counted("test_counted", || {
            lock(&CALLS)
                .running
                .values()
                .any(|c| c.name == "test_counted")
        });
        assert!(seen);
        assert!(!lock(&CALLS)
            .running
            .values()
            .any(|c| c.name == "test_counted"));
    }

    /// The 0.2.0 hang in small: two workers, four commands waiting on a
    /// lock. Through [`off_workers`] a fifth, trivial task still runs; run
    /// inline (as Tauri runs a sync `(async)` command) it can't.
    #[test]
    fn blocked_commands_off_the_workers_leave_the_runtime_answering() {
        fn fifth_runs(through_helper: bool) -> bool {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_time()
                .build()
                .unwrap();
            let held = Arc::new(Mutex::new(()));
            let guard = lock(&held);
            let started = Arc::new(AtomicU64::new(0));
            for _ in 0..4 {
                let (held, started) = (Arc::clone(&held), Arc::clone(&started));
                rt.spawn(async move {
                    let wait = || {
                        started.fetch_add(1, Ordering::SeqCst);
                        drop(lock(&held));
                    };
                    if through_helper {
                        off_workers("test_blocked", wait);
                    } else {
                        wait();
                    }
                });
            }
            // Both workers are taken (inline, only two can start at all),
            // and the rest have had their chance to.
            let began = Instant::now();
            while started.load(Ordering::SeqCst) < 2 && began.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(100));
            let (tx, rx) = std::sync::mpsc::channel();
            rt.spawn(async move {
                let _ = tx.send(());
            });
            let answered = rx.recv_timeout(Duration::from_secs(1)).is_ok();
            // Lets every waiting command finish, so no thread is left.
            drop(guard);
            rt.shutdown_timeout(Duration::from_secs(5));
            answered
        }
        assert!(fifth_runs(true), "the runtime stopped answering");
        assert!(!fifth_runs(false), "inline, the workers should be stuck");
    }

    #[test]
    fn off_workers_runs_the_body_anywhere() {
        // A plain thread.
        assert_eq!(off_workers("test_plain", || 7), 7);
        // A current-thread runtime, where `block_in_place` would panic.
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert_eq!(rt.block_on(async { off_workers("test_current", || 8) }), 8);
    }
}
