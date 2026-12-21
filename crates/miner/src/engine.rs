//! The mining loop: worker threads that hash, and a coordinator that keeps
//! their work fresh and pauses them when the machine needs a rest.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use keystead_common::{Encode, Hash256};
use keystead_consensus::block::HEADER_SIZE;
use keystead_consensus::multi::{kawpow_header_hash, KAWPOW, RANDOMX, SHA256D};
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{Block, LockHash, Network};
use keystead_pow_algos::{RandomXCache, RandomXDataset, RandomXVm, RANDOMX_FAST_MODE_BYTES};
use primitive_types::U256;

use crate::environment::Environment;
use crate::gpu::{check_kawpow_epoch, GpuBackend};
use crate::hasher::HeaderHasher;
use crate::kawpow_cl::PERIOD_LENGTH;
use crate::work::{WorkError, WorkSource};
use keystead_pow_algos::kawpow_epoch;

/// Tries per worker between checks for new work or a stop request.
const BATCH: u64 = 20_000;
/// The same for RandomX, about a thousand times slower per try.
const RANDOMX_BATCH: u64 = 32;
/// Where the nonce sits in a header (spec §4: only `extra` follows it).
const NONCE_AT: usize = HEADER_SIZE - 32 - 8;
/// Free memory fast mode wants beyond its own 2.3 GB, so the computer
/// stays usable.
const FAST_MODE_HEADROOM: u64 = 512 * 1024 * 1024;
/// What RandomX's fast mode needs free: the dataset and cache, plus the
/// headroom above.
pub const FAST_MODE_NEEDS_BYTES: u64 = RANDOMX_FAST_MODE_BYTES + FAST_MODE_HEADROOM;
/// Work older than this is rebuilt, to pick up new transactions and time.
const JOB_MAX_AGE: Duration = Duration::from_secs(20);
const COORDINATOR_TICK: Duration = Duration::from_millis(200);
const TIP_POLL: Duration = Duration::from_secs(1);
const ENVIRONMENT_POLL: Duration = Duration::from_secs(2);
/// Speed is averaged over this long.
const RATE_WINDOW: Duration = Duration::from_secs(10);
/// Once paused for heat, wait until this far below the limit to resume, so
/// the miner does not flap on and off at the threshold.
const COOL_DOWN_MARGIN: f32 = 10.0;
/// Shortest time between two RandomX seeds the node may make this miner
/// build (pentest F-33): each is a 256 MB cache and a 2.3 GB dataset. A
/// real seed lasts 2,048 blocks.
const SEED_CHANGE_MIN_INTERVAL: Duration = Duration::from_secs(60);
/// The same for KawPow epochs (a new cache and dataset each; a real epoch
/// lasts 7,500 blocks).
const EPOCH_CHANGE_MIN_INTERVAL: Duration = Duration::from_secs(60);
/// The same for ProgPoW periods (a kernel compile each on the GPU; a real
/// period lasts 3 blocks, about 3 minutes).
const PERIOD_CHANGE_MIN_INTERVAL: Duration = Duration::from_secs(10);
/// Retry delays after failures in a row (pentest F-32: a failing GPU, or a
/// node whose work is refused, was retried every second or 200 ms
/// forever): doubling from the first to the cap.
const RETRY_FIRST: Duration = Duration::from_millis(200);
const TEMPLATE_RETRY_MAX: Duration = Duration::from_secs(10);
const GPU_RETRY_FIRST: Duration = Duration::from_secs(1);
const GPU_RETRY_MAX: Duration = Duration::from_secs(60);
/// GPU failures kept for the log between reads ([`Miner::take_failures`]).
const FAILURES_KEPT: usize = 32;
/// Characters of one GPU failure's text kept for the log.
const FAILURE_TEXT_CHARS: usize = 400;
/// How often a waiting thread checks for a stop request.
const STOP_CHECK: Duration = Duration::from_millis(100);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking worker must not take the whole miner down with it.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sleeps `duration`, waking early when the miner is stopped, so a long
/// back-off never holds up shutdown.
fn nap(shared: &Shared, duration: Duration) {
    let until = Instant::now() + duration;
    while !shared.stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        thread::sleep(left.min(STOP_CHECK));
    }
}

/// A delay that doubles with each failure in a row, up to a cap, and
/// starts again after a success.
#[derive(Debug)]
struct Backoff {
    first: Duration,
    max: Duration,
    next: Duration,
    /// When the next try is due, after a failure.
    until: Option<Instant>,
}

impl Backoff {
    fn new(first: Duration, max: Duration) -> Self {
        Backoff {
            first,
            max,
            next: first,
            until: None,
        }
    }

    /// Records a failure at `now`; returns how long to wait.
    fn failed(&mut self, now: Instant) -> Duration {
        let wait = self.next;
        self.next = (self.next * 2).min(self.max);
        self.until = Some(now + wait);
        wait
    }

    fn succeeded(&mut self) {
        self.next = self.first;
        self.until = None;
    }

    fn due(&self, now: Instant) -> bool {
        self.until.is_none_or(|t| now >= t)
    }
}

/// Lets a costly resource (a RandomX seed, a KawPow epoch or period) change
/// at most once per `min_interval` (pentest F-33: a node rotating them on
/// every tip change kept the miner rebuilding at 100% CPU). Staying on the
/// current one is always allowed.
#[derive(Debug)]
struct ChangeLimiter<K> {
    current: Option<K>,
    changed: Option<Instant>,
    min_interval: Duration,
}

impl<K: PartialEq + Copy> ChangeLimiter<K> {
    fn new(min_interval: Duration) -> Self {
        ChangeLimiter {
            current: None,
            changed: None,
            min_interval,
        }
    }

    fn allows(&self, key: K, now: Instant) -> bool {
        self.current == Some(key)
            || self
                .changed
                .is_none_or(|t| now.saturating_duration_since(t) >= self.min_interval)
    }

    fn record(&mut self, key: K, now: Instant) {
        if self.current != Some(key) {
            self.current = Some(key);
            self.changed = Some(now);
        }
    }
}

/// The checks on a job before anything costly is built for it.
struct JobGuards {
    seed: ChangeLimiter<Hash256>,
    epoch: ChangeLimiter<u64>,
    period: ChangeLimiter<u64>,
}

impl JobGuards {
    fn new() -> Self {
        JobGuards {
            seed: ChangeLimiter::new(SEED_CHANGE_MIN_INTERVAL),
            epoch: ChangeLimiter::new(EPOCH_CHANGE_MIN_INTERVAL),
            period: ChangeLimiter::new(PERIOD_CHANGE_MIN_INTERVAL),
        }
    }

    /// Whether `kind` may be mined now. A KawPow job's epoch must be within
    /// one of the node's own tip (`tip_height`, asked only for KawPow) and
    /// fit the device's `memory` (pentest F-32); a new seed, epoch or period
    /// must not come too soon after the last (F-33).
    fn admit(
        &mut self,
        kind: &JobKind,
        tip_height: impl FnOnce() -> Result<Option<u64>, crate::work::WorkError>,
        memory: Option<u64>,
        now: Instant,
    ) -> Result<(), String> {
        match kind {
            JobKind::Sha256d(_) => Ok(()),
            JobKind::RandomX { seed, .. } => {
                if !self.seed.allows(*seed, now) {
                    return Err(format!(
                        "the node changed the RandomX seed again within {} s; \
                         waiting before building another",
                        SEED_CHANGE_MIN_INTERVAL.as_secs()
                    ));
                }
                self.seed.record(*seed, now);
                Ok(())
            }
            JobKind::KawPow { height, .. } => {
                let epoch = kawpow_epoch(*height);
                if let Some(tip) = tip_height().map_err(|e| e.to_string())? {
                    let highest = kawpow_epoch(tip.saturating_add(1)).saturating_add(1);
                    if epoch > highest {
                        return Err(format!(
                            "the node's KawPow work is for block {height}, epoch {epoch}, \
                             far past its own tip at block {tip}; refused"
                        ));
                    }
                }
                check_kawpow_epoch(epoch, memory).map_err(|e| e.0)?;
                let period = height / PERIOD_LENGTH;
                if !self.epoch.allows(epoch, now) {
                    return Err(format!(
                        "the node changed the KawPow epoch again within {} s; waiting",
                        EPOCH_CHANGE_MIN_INTERVAL.as_secs()
                    ));
                }
                if !self.period.allows(period, now) {
                    return Err(format!(
                        "the node changed the KawPow period again within {} s; waiting",
                        PERIOD_CHANGE_MIN_INTERVAL.as_secs()
                    ));
                }
                self.epoch.record(epoch, now);
                self.period.record(period, now);
                Ok(())
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct MinerConfig {
    /// The algorithm this lane mines (multi-algo §1): RandomX on the CPU
    /// (SHA-256d is kept for tests; nobody mines it on a CPU for real).
    pub algo: u8,
    /// Use RandomX's fast mode (the 2.3 GB dataset) when there's room;
    /// light mode otherwise, and always when false.
    pub randomx_fast: bool,
    /// Try the dataset in large pages (ADR 0073: about a fifth faster);
    /// normal pages if the machine doesn't allow them.
    pub randomx_large_pages: bool,
    pub threads: usize,
    /// Who gets paid for blocks found.
    pub finder: LockHash,
    /// Shortest time between blocks this miner submits. Zero normally; on
    /// regtest, where every try wins, it stops the chain growing thousands
    /// of blocks per second.
    pub min_block_interval: Duration,
    pub pause_on_battery: bool,
    /// Pause above this processor temperature, in degrees Celsius.
    pub max_temperature: f32,
}

impl MinerConfig {
    /// Sensible defaults for a home computer.
    pub fn new(finder: LockHash, network: Network) -> Self {
        MinerConfig {
            algo: RANDOMX,
            // Regtest's blocks are trivial: no 2.3 GB dataset for them.
            randomx_fast: !network.params().no_retarget,
            randomx_large_pages: true,
            threads: default_threads(),
            finder,
            min_block_interval: if network.params().no_retarget {
                Duration::from_secs(5)
            } else {
                Duration::ZERO
            },
            pause_on_battery: true,
            max_temperature: 85.0,
        }
    }
}

/// Half the processor's threads, so the computer stays pleasant to use.
pub fn default_threads() -> usize {
    (available_threads() / 2).max(1)
}

pub fn available_threads() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

/// The processor's physical cores (hyper-threads not counted): RandomX's
/// best thread count on a machine given over to mining (ADR 0073), since
/// two threads on one core share its cache. All threads if unknown.
pub fn physical_cores() -> usize {
    sysinfo::System::new()
        .physical_core_count()
        .filter(|&n| n > 0)
        .unwrap_or_else(available_threads)
}

/// How many mining threads: a number, or one per physical core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Threads {
    Count(usize),
    PhysicalCores,
}

impl Threads {
    /// The thread count on this machine.
    pub fn count(self) -> usize {
        match self {
            Threads::Count(n) => n,
            Threads::PhysicalCores => physical_cores(),
        }
    }
}

impl std::str::FromStr for Threads {
    type Err = String;

    /// A number, or `cores` for one per physical core.
    fn from_str(text: &str) -> Result<Self, String> {
        if text.trim().eq_ignore_ascii_case("cores") {
            return Ok(Threads::PhysicalCores);
        }
        text.trim()
            .parse()
            .map(Threads::Count)
            .map_err(|_| format!("{text:?} isn't a number of threads or \"cores\""))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    OnBattery,
    TooHot,
    /// Paused on request (`kstd-miner`'s control API).
    ByUser,
}

/// How RandomX runs (ADR 0067).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RandomXMode {
    /// The 2.3 GB dataset: full speed; `large_pages` when it's in large
    /// pages (faster still).
    Fast { large_pages: bool },
    /// The 256 MB cache only: slower. `low_memory` when fast mode was
    /// wanted but the computer hadn't the room, which the user is told.
    Light { low_memory: bool },
}

/// Why RandomX's fast mode was wanted but not used: what it needs free and
/// what was free when the mode was chosen, so the user can be told how much
/// to free rather than only that it didn't fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryShortfall {
    /// Bytes fast mode needs free: the dataset and cache plus headroom.
    pub needed: u64,
    /// Bytes free when it was decided; `None` if the system didn't say.
    pub available: Option<u64>,
}

impl MemoryShortfall {
    /// Bytes to free for fast mode. `None` when unknown, or when enough
    /// looked free and the allocation failed anyway: then no number is
    /// honest.
    pub fn to_free(&self) -> Option<u64> {
        self.available
            .map(|free| self.needed.saturating_sub(free))
            .filter(|&short| short > 0)
    }
}

/// `bytes` in tenths of a gigabyte (2^30 bytes), rounded up so a figure
/// to free is never too small: 1.01 GB is "1.1".
pub fn tenths_of_gb(bytes: u64) -> u64 {
    let tenths = (u128::from(bytes) * 10).div_ceil(1 << 30);
    u64::try_from(tenths).unwrap_or(u64::MAX)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MinerStatus {
    pub algo: u8,
    /// The GPU this lane mines on, by name; `None` for the CPU lane.
    pub device: Option<String>,
    /// RandomX's mode, once it's ready.
    pub randomx_mode: Option<RandomXMode>,
    /// Building what the lane hashes with: RandomX's cache or dataset on
    /// the CPU lane (seconds; a new seed every 2,048 blocks), KawPow's
    /// dataset (DAG) on the GPU lane (on start and each new epoch).
    pub preparing: bool,
    /// Fast mode was wanted but didn't fit: how short memory was.
    pub low_memory: Option<MemoryShortfall>,
    pub threads: usize,
    /// Average tries per second over the last few seconds.
    pub hashes_per_second: u64,
    pub total_hashes: u64,
    pub blocks_found: u64,
    /// Shares a pool was handed (pool mining only; 0 for solo).
    pub shares_sent: u64,
    /// Set while the miner is holding back on purpose.
    pub paused: Option<PauseReason>,
    pub temperature: Option<f32>,
    /// The most recent problem getting or submitting work, if unresolved.
    pub last_error: Option<String>,
    /// The node refused work for this lane's algorithm: it has 40 of the
    /// last 100 blocks while the cap is in force. Nothing is hashed
    /// meanwhile; the lane retries and resumes by itself.
    pub capped: bool,
}

/// What a job's workers hash.
enum JobKind {
    Sha256d(HeaderHasher),
    /// The header (its nonce rewritten per try), keyed by its seed; a win is
    /// a little-endian result at most `target` (multi-algo §3).
    RandomX {
        header: [u8; HEADER_SIZE],
        target: U256,
        seed: Hash256,
    },
    /// KawPow on the GPU: the header's KawPow hash, the height (the
    /// coinbase's lock time, a consensus rule), and the target the final
    /// hash, read big-endian, must meet.
    KawPow {
        header_hash: [u8; 32],
        height: u64,
        target: U256,
    },
}

struct Job {
    block: Block,
    kind: JobKind,
    generation: u64,
    created: Instant,
    /// A pool's job: each win is a share, and the job carries on.
    shares: bool,
    /// The source's nonce range when the job was built: a pool gives a new
    /// one on each connection, and the workers must move to it.
    nonce_base: u64,
}

/// What a RandomX VM is built on, shared by every worker.
#[derive(Clone)]
enum RandomXBacking {
    Light(Arc<RandomXCache>),
    Fast(Arc<RandomXDataset>),
}

impl RandomXBacking {
    fn vm(&self) -> Result<RandomXVm, keystead_pow_algos::PowError> {
        match self {
            RandomXBacking::Light(cache) => RandomXVm::light(Arc::clone(cache)),
            RandomXBacking::Fast(dataset) => RandomXVm::fast(Arc::clone(dataset)),
        }
    }
}

struct Shared {
    stop: AtomicBool,
    hashes: AtomicU64,
    blocks: AtomicU64,
    shares: AtomicU64,
    /// Set when the current job is used up and a new one is wanted at once.
    refresh: AtomicBool,
    job: Mutex<Option<Arc<Job>>>,
    paused: Mutex<Option<PauseReason>>,
    /// Held back on request, whatever the machine reports.
    user_paused: AtomicBool,
    temperature: Mutex<Option<f32>>,
    last_error: Mutex<Option<String>>,
    /// Every GPU failure since the last [`Miner::take_failures`], with how
    /// long the lane waits before trying again: for the wallet's log, so
    /// each one is kept, not just the latest. The oldest go past
    /// [`FAILURES_KEPT`].
    failures: Mutex<VecDeque<String>>,
    last_found: Mutex<Option<Instant>>,
    samples: Mutex<VecDeque<(Instant, u64)>>,
    /// RandomX's cache or dataset, for the seed named.
    randomx: Mutex<Option<(Hash256, RandomXBacking)>>,
    randomx_mode: Mutex<Option<RandomXMode>>,
    low_memory: Mutex<Option<MemoryShortfall>>,
    preparing: AtomicBool,
    /// The last template was refused for the cap ([`WorkError::Capped`]).
    capped: AtomicBool,
    /// The GPU lane's device; `None` on the CPU lane.
    gpu: Option<Arc<dyn GpuBackend>>,
}

/// A running miner. Dropping it stops it.
pub struct Miner {
    shared: Arc<Shared>,
    threads: usize,
    algo: u8,
    handles: Vec<JoinHandle<()>>,
}

impl Miner {
    /// Starts a CPU lane.
    pub fn start(
        source: Arc<dyn WorkSource>,
        environment: Arc<dyn Environment>,
        config: MinerConfig,
    ) -> Miner {
        Miner::start_lane(source, environment, config, None)
    }

    /// Starts a GPU lane mining KawPow on `device` (ADR 0067): one thread
    /// drives the device; `config.threads` isn't used.
    pub fn start_gpu(
        source: Arc<dyn WorkSource>,
        environment: Arc<dyn Environment>,
        config: MinerConfig,
        device: Arc<dyn GpuBackend>,
    ) -> Miner {
        let config = MinerConfig {
            algo: KAWPOW,
            threads: 1,
            ..config
        };
        Miner::start_lane(source, environment, config, Some(device))
    }

    fn start_lane(
        source: Arc<dyn WorkSource>,
        environment: Arc<dyn Environment>,
        config: MinerConfig,
        gpu: Option<Arc<dyn GpuBackend>>,
    ) -> Miner {
        let threads = config.threads.clamp(1, available_threads().max(1) * 2);
        let algo = config.algo;
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            hashes: AtomicU64::new(0),
            blocks: AtomicU64::new(0),
            shares: AtomicU64::new(0),
            refresh: AtomicBool::new(false),
            job: Mutex::new(None),
            paused: Mutex::new(None),
            user_paused: AtomicBool::new(false),
            temperature: Mutex::new(None),
            last_error: Mutex::new(None),
            failures: Mutex::new(VecDeque::new()),
            last_found: Mutex::new(None),
            samples: Mutex::new(VecDeque::new()),
            randomx: Mutex::new(None),
            randomx_mode: Mutex::new(None),
            low_memory: Mutex::new(None),
            preparing: AtomicBool::new(false),
            capped: AtomicBool::new(false),
            gpu,
        });

        let mut handles = Vec::with_capacity(threads + 1);
        for index in 0..threads {
            let (shared, source) = (Arc::clone(&shared), Arc::clone(&source));
            handles.push(thread::spawn(move || {
                worker(&shared, source.as_ref(), index as u64, threads as u64);
            }));
        }
        {
            let shared = Arc::clone(&shared);
            handles.push(thread::spawn(move || {
                coordinator(
                    &shared,
                    source.as_ref(),
                    environment.as_ref(),
                    &config,
                    threads,
                );
            }));
        }
        Miner {
            shared,
            threads,
            algo,
            handles,
        }
    }

    pub fn status(&self) -> MinerStatus {
        let samples = lock(&self.shared.samples);
        let hashes_per_second = match (samples.front(), samples.back()) {
            (Some((t0, h0)), Some((t1, h1))) if t1 > t0 => {
                let millis = t1.duration_since(*t0).as_millis().max(1);
                u64::try_from(u128::from(h1 - h0) * 1000 / millis).unwrap_or(u64::MAX)
            }
            _ => 0,
        };
        drop(samples);
        MinerStatus {
            algo: self.algo,
            device: self.shared.gpu.as_ref().map(|g| g.name()),
            randomx_mode: *lock(&self.shared.randomx_mode),
            preparing: self.shared.preparing.load(Ordering::Relaxed),
            threads: self.threads,
            hashes_per_second,
            total_hashes: self.shared.hashes.load(Ordering::Relaxed),
            blocks_found: self.shared.blocks.load(Ordering::Relaxed),
            shares_sent: self.shared.shares.load(Ordering::Relaxed),
            paused: if self.shared.user_paused.load(Ordering::SeqCst) {
                Some(PauseReason::ByUser)
            } else {
                *lock(&self.shared.paused)
            },
            temperature: *lock(&self.shared.temperature),
            last_error: lock(&self.shared.last_error).clone(),
            low_memory: *lock(&self.shared.low_memory),
            capped: self.shared.capped.load(Ordering::Relaxed),
        }
    }

    /// The GPU failures since the last call, oldest first, each with the
    /// wait before the lane tries again (for the wallet's log).
    pub fn take_failures(&self) -> Vec<String> {
        lock(&self.shared.failures).drain(..).collect()
    }

    /// Pauses or resumes mining on request. Battery and heat pauses still
    /// apply on their own; resuming never overrides them.
    pub fn set_paused(&self, paused: bool) {
        self.shared.user_paused.store(paused, Ordering::SeqCst);
    }

    /// Stops every thread and waits for them to finish.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for handle in self.handles.drain(..) {
            // A worker that panicked has already stopped.
            let _ = handle.join();
        }
    }
}

impl Drop for Miner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// One worker thread's state for its job.
enum ThreadHasher {
    Sha256d(HeaderHasher),
    RandomX {
        header: [u8; HEADER_SIZE],
        target: U256,
    },
    KawPow {
        header_hash: [u8; 32],
        height: u64,
        target: U256,
    },
}

fn worker(shared: &Shared, source: &dyn WorkSource, index: u64, stride: u64) {
    // (job, this thread's hasher for it, next nonce to try)
    let mut current: Option<(Arc<Job>, ThreadHasher, u64)> = None;
    // This thread's RandomX VM and the seed it's for: kept across jobs.
    let mut vm: Option<(Hash256, RandomXVm)> = None;
    let mut gpu_backoff = Backoff::new(GPU_RETRY_FIRST, GPU_RETRY_MAX);
    // The KawPow epoch the device last searched: a search in another one
    // builds that epoch's dataset (DAG) first, which takes a while and is
    // shown as getting ready rather than as no speed.
    let mut gpu_epoch: Option<u64> = None;
    // GPU failures in a row, for the log; 0 once a search works again.
    let mut gpu_failures: u64 = 0;
    while !shared.stop.load(Ordering::Relaxed) {
        let Some(job) = lock(&shared.job).clone() else {
            current = None;
            thread::sleep(Duration::from_millis(20));
            continue;
        };
        if current.as_ref().map(|c| c.0.generation) != Some(job.generation) {
            // Each thread walks its own residue class of nonces, so no two
            // threads ever try the same one.
            let hasher = match &job.kind {
                JobKind::Sha256d(h) => ThreadHasher::Sha256d(h.clone()),
                JobKind::RandomX {
                    header,
                    target,
                    seed,
                } => {
                    if vm.as_ref().map(|(s, _)| s) != Some(seed) {
                        vm = None;
                        let backing = lock(&shared.randomx)
                            .as_ref()
                            .filter(|(s, _)| s == seed)
                            .map(|(_, b)| b.clone());
                        match backing.map(|b| b.vm()) {
                            Some(Ok(new)) => vm = Some((*seed, new)),
                            Some(Err(e)) => {
                                *lock(&shared.last_error) = Some(e.to_string());
                                thread::sleep(Duration::from_millis(200));
                                continue;
                            }
                            // Not ready yet.
                            None => {
                                thread::sleep(Duration::from_millis(20));
                                continue;
                            }
                        }
                    }
                    ThreadHasher::RandomX {
                        header: *header,
                        target: *target,
                    }
                }
                JobKind::KawPow {
                    header_hash,
                    height,
                    target,
                } => ThreadHasher::KawPow {
                    header_hash: *header_hash,
                    height: *height,
                    target: *target,
                },
            };
            current = Some((
                Arc::clone(&job),
                hasher,
                source.nonce_base().wrapping_add(index),
            ));
        }
        let Some((job, hasher, nonce)) = current.as_mut() else {
            continue;
        };

        let mut tried = 0;
        let mut winner = None;
        // KawPow's winning mix, which goes in the header's `extra`.
        let mut mix = None;
        match hasher {
            ThreadHasher::Sha256d(hasher) => {
                while tried < BATCH {
                    tried += 1;
                    if hasher.wins(*nonce) {
                        winner = Some(*nonce);
                        break;
                    }
                    *nonce = nonce.wrapping_add(stride);
                }
            }
            ThreadHasher::RandomX { header, target } => {
                let Some((_, machine)) = vm.as_mut() else {
                    current = None;
                    continue;
                };
                while tried < RANDOMX_BATCH {
                    tried += 1;
                    header[NONCE_AT..NONCE_AT + 8].copy_from_slice(&nonce.to_le_bytes());
                    let result = machine.hash(&header[..]);
                    if U256::from_little_endian(&result) <= *target {
                        winner = Some(*nonce);
                        break;
                    }
                    *nonce = nonce.wrapping_add(stride);
                }
            }
            ThreadHasher::KawPow {
                header_hash,
                height,
                target,
            } => {
                let Some(device) = shared.gpu.as_ref() else {
                    current = None;
                    continue;
                };
                let count = device.batch();
                let epoch = kawpow_epoch(*height);
                let building = gpu_epoch != Some(epoch);
                if building {
                    shared.preparing.store(true, Ordering::Relaxed);
                }
                let searched = device.search(header_hash, *height, *target, *nonce, count);
                if building {
                    shared.preparing.store(false, Ordering::Relaxed);
                }
                match searched {
                    Ok(found) => {
                        gpu_epoch = Some(epoch);
                        if gpu_failures > 0 {
                            // Working again: the problem shown is over.
                            gpu_failures = 0;
                            *lock(&shared.last_error) = None;
                        }
                        gpu_backoff.succeeded();
                        tried = count;
                        if let Some((n, m)) = found {
                            winner = Some(n);
                            mix = Some(m);
                        }
                        *nonce = nonce.wrapping_add(count);
                    }
                    // The device failed (lost, out of memory): this lane
                    // says so and tries again later, waiting longer after
                    // each failure in a row (never giving up); the CPU
                    // lane, a separate miner, carries on (ADR 0067). The
                    // backend has torn its device down by then, so the next
                    // try sets the card up afresh, dataset included.
                    Err(e) => {
                        let text = format!("{}: {e}", device.name());
                        *lock(&shared.last_error) = Some(text.clone());
                        let wait = gpu_backoff.failed(Instant::now());
                        gpu_failures += 1;
                        gpu_epoch = None;
                        let mut failures = lock(&shared.failures);
                        if failures.len() >= FAILURES_KEPT {
                            failures.pop_front();
                        }
                        // A driver's words (a kernel's build log, many
                        // lines of it): printable text only, cut short
                        // (pentest F-36), before the wallet or a terminal
                        // shows it.
                        failures.push_back(format!(
                            "{} (failure {gpu_failures} in a row; trying again in {} s)",
                            crate::rpc::plain_text(&text, FAILURE_TEXT_CHARS),
                            wait.as_secs()
                        ));
                        drop(failures);
                        nap(shared, wait);
                        continue;
                    }
                }
            }
        }
        shared.hashes.fetch_add(tried, Ordering::Relaxed);

        if let (Some(found), true) = (winner, job.shares) {
            // A pool's share: handed over, and this thread carries on with
            // the next nonce of the same job (the pool says when it ends).
            let mut block = job.block.clone();
            block.header.nonce = found;
            if let Some(mix) = mix {
                block.header.extra = Hash256(mix);
            }
            match source.submit(&block) {
                Ok(()) => {
                    shared.shares.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => *lock(&shared.last_error) = Some(e.to_string()),
            }
            if !matches!(hasher, ThreadHasher::KawPow { .. }) {
                *nonce = found.wrapping_add(stride);
            }
            continue;
        }
        if let Some(nonce) = winner {
            // Retire the job first, so only one thread submits for it and
            // the others stop working on a block that is already found.
            let ours = {
                let mut slot = lock(&shared.job);
                let same = slot.as_ref().map(|j| j.generation) == Some(job.generation);
                if same {
                    *slot = None;
                }
                same
            };
            if ours {
                let mut block = job.block.clone();
                block.header.nonce = nonce;
                if let Some(mix) = mix {
                    block.header.extra = Hash256(mix);
                }
                match source.submit(&block) {
                    Ok(()) => {
                        shared.blocks.fetch_add(1, Ordering::Relaxed);
                        *lock(&shared.last_found) = Some(Instant::now());
                    }
                    Err(e) => *lock(&shared.last_error) = Some(e.to_string()),
                }
                shared.refresh.store(true, Ordering::SeqCst);
            }
            current = None;
        }
    }
}

/// Makes RandomX ready for `seed`: the cache, then the 2.3 GB dataset when
/// fast mode is wanted and fits, else light mode (ADR 0067). Takes seconds;
/// workers wait meanwhile.
fn prepare_randomx(
    shared: &Shared,
    environment: &dyn Environment,
    config: &MinerConfig,
    threads: usize,
    seed: &Hash256,
) -> Result<(), String> {
    if lock(&shared.randomx)
        .as_ref()
        .is_some_and(|(s, _)| s == seed)
    {
        return Ok(());
    }
    shared.preparing.store(true, Ordering::Relaxed);
    // The old one goes first, so the two are never in memory together.
    *lock(&shared.randomx) = None;
    let result = (|| {
        let cache = RandomXCache::new(&seed.0).map_err(|e| e.to_string())?;
        let shortfall = MemoryShortfall {
            needed: FAST_MODE_NEEDS_BYTES,
            available: environment.available_memory(),
        };
        let fits = shortfall
            .available
            .is_none_or(|free| free >= shortfall.needed);
        let (backing, mode) = if config.randomx_fast && fits {
            match RandomXDataset::new(&cache, threads, config.randomx_large_pages) {
                Ok(dataset) => {
                    let large_pages = dataset.large_pages();
                    (
                        RandomXBacking::Fast(Arc::new(dataset)),
                        RandomXMode::Fast { large_pages },
                    )
                }
                // The allocation failed after all: light mode, said plainly.
                Err(_) => (
                    RandomXBacking::Light(Arc::new(cache)),
                    RandomXMode::Light { low_memory: true },
                ),
            }
        } else {
            (
                RandomXBacking::Light(Arc::new(cache)),
                RandomXMode::Light {
                    low_memory: config.randomx_fast,
                },
            )
        };
        *lock(&shared.randomx) = Some((*seed, backing));
        *lock(&shared.randomx_mode) = Some(mode);
        *lock(&shared.low_memory) = match mode {
            RandomXMode::Light { low_memory: true } => Some(shortfall),
            _ => None,
        };
        Ok(())
    })();
    shared.preparing.store(false, Ordering::Relaxed);
    result
}

/// The job for a template: what its workers hash. `share`: a pool's share
/// target, used only where it is easier than the block's.
fn job_kind(
    block: &Block,
    gpu: bool,
    share: Option<U256>,
) -> Result<JobKind, crate::work::WorkError> {
    let malformed = || crate::work::WorkError::Other("work has malformed difficulty".into());
    let target = |bits: u32| {
        compact_to_target(bits)
            .map(|own| share.map_or(own, |s| s.max(own)))
            .ok_or_else(malformed)
    };
    match block.header.algo {
        SHA256D => {
            let hasher = HeaderHasher::new(&block.header).ok_or_else(malformed)?;
            Ok(JobKind::Sha256d(match share {
                Some(s) => hasher.with_target(s),
                None => hasher,
            }))
        }
        RANDOMX => {
            let mut header = [0u8; HEADER_SIZE];
            header.copy_from_slice(&block.header.to_bytes());
            Ok(JobKind::RandomX {
                header,
                target: target(block.header.bits)?,
                seed: block.header.extra,
            })
        }
        KAWPOW if gpu => Ok(JobKind::KawPow {
            header_hash: kawpow_header_hash(&block.header),
            height: block
                .txs
                .first()
                .map(|tx| u64::from(tx.lock_time))
                .ok_or_else(|| crate::work::WorkError::Other("work has no coinbase".into()))?,
            target: target(block.header.bits)?,
        }),
        other => Err(crate::work::WorkError::Other(format!(
            "this lane can't mine algorithm {other}"
        ))),
    }
}

/// Decides whether to hold back, given what the machine reports.
fn pause_reason(
    environment: &dyn Environment,
    config: &MinerConfig,
    currently: Option<PauseReason>,
    temperature: Option<f32>,
) -> Option<PauseReason> {
    if config.pause_on_battery && environment.on_battery() == Some(true) {
        return Some(PauseReason::OnBattery);
    }
    let limit = if currently == Some(PauseReason::TooHot) {
        config.max_temperature - COOL_DOWN_MARGIN
    } else {
        config.max_temperature
    };
    match temperature {
        Some(t) if t >= limit => Some(PauseReason::TooHot),
        _ => None,
    }
}

fn coordinator(
    shared: &Shared,
    source: &dyn WorkSource,
    environment: &dyn Environment,
    config: &MinerConfig,
    threads: usize,
) {
    let mut generation = 0u64;
    let mut environment_checked: Option<Instant> = None;
    let mut tip_checked = Instant::now();
    let mut sampled: Option<Instant> = None;
    let mut guards = JobGuards::new();
    // After a failed template, prepare or refused job, the next try waits.
    let mut retry = Backoff::new(RETRY_FIRST, TEMPLATE_RETRY_MAX);

    while !shared.stop.load(Ordering::Relaxed) {
        if environment_checked.is_none_or(|t| t.elapsed() >= ENVIRONMENT_POLL) {
            environment_checked = Some(Instant::now());
            // Each lane pauses on its own device's heat (ADR 0067).
            let temperature = match &shared.gpu {
                Some(device) => device.temperature(),
                None => environment.cpu_temperature(),
            };
            *lock(&shared.temperature) = temperature;
            let mut paused = lock(&shared.paused);
            *paused = pause_reason(environment, config, *paused, temperature);
        }

        if shared.user_paused.load(Ordering::SeqCst) || lock(&shared.paused).is_some() {
            // Workers idle while there is no job.
            *lock(&shared.job) = None;
            // No template is asked for while paused, so the cap isn't
            // known: the pause is what the lane reports, never the cap.
            shared.capped.store(false, Ordering::Relaxed);
        } else {
            let current = lock(&shared.job).clone();
            let throttled = lock(&shared.last_found)
                .is_some_and(|found| found.elapsed() < config.min_block_interval);
            let stale = match &current {
                None => true,
                Some(job) => {
                    let tip_moved = tip_checked.elapsed() >= TIP_POLL && {
                        tip_checked = Instant::now();
                        // If the node cannot be reached, keep the work we have.
                        source
                            .tip()
                            .is_ok_and(|tip| tip != job.block.header.prev_hash)
                    };
                    tip_moved
                        || shared.refresh.load(Ordering::SeqCst)
                        || job.created.elapsed() >= JOB_MAX_AGE
                }
            };
            if stale && !throttled && retry.due(Instant::now()) {
                let template = source.template(config.finder, config.algo);
                let capped = matches!(template, Err(WorkError::Capped(_)));
                shared.capped.store(capped, Ordering::Relaxed);
                let built = template
                    .and_then(|block| {
                        job_kind(&block, shared.gpu.is_some(), source.share_target(&block))
                            .map(|kind| (block, kind))
                    })
                    .map_err(|e| e.to_string())
                    .and_then(|(block, kind)| {
                        // Before anything is built for it (pentest F-32,
                        // F-33).
                        let memory = shared.gpu.as_ref().and_then(|g| g.memory());
                        guards
                            .admit(&kind, || source.tip_height(), memory, Instant::now())
                            .map(|()| (block, kind))
                    });
                match built {
                    // The same block again (a template held at the tip's
                    // time plus `cap_escape_secs - 1`, ADR 0070, and nothing
                    // new in the mempool): the job keeps its generation, so
                    // the workers carry on from the nonces they reached.
                    // Restarting them would try the same nonces every
                    // `JOB_MAX_AGE` and, below a block's expected work in
                    // that time, never find one until the stall rule moved
                    // the time again (testnet, 2026-10-29).
                    // A pool that reconnected gave a new nonce range: shares
                    // in the old one are refused, so that is a new job
                    // (review of the pool wiring, M1).
                    Ok((block, kind))
                        if current.as_ref().is_some_and(|job| {
                            job.block == block && job.nonce_base == source.nonce_base()
                        }) =>
                    {
                        let mut slot = lock(&shared.job);
                        // Unless a worker retired it meanwhile (a win): then
                        // the next pass builds afresh.
                        let generation = current.as_ref().map(|c| c.generation);
                        if slot.as_ref().map(|j| j.generation) == generation {
                            shared.refresh.store(false, Ordering::SeqCst);
                            let shares = source.share_target(&block).is_some();
                            *slot = Some(Arc::new(Job {
                                block,
                                kind,
                                generation: generation.unwrap_or_default(),
                                created: Instant::now(),
                                shares,
                                nonce_base: source.nonce_base(),
                            }));
                            retry.succeeded();
                        }
                    }
                    Ok((block, kind)) => {
                        // RandomX: its cache or dataset first (workers wait).
                        let ready = match &kind {
                            JobKind::RandomX { seed, .. } => {
                                *lock(&shared.job) = None;
                                prepare_randomx(shared, environment, config, threads, seed)
                            }
                            JobKind::Sha256d(_) | JobKind::KawPow { .. } => Ok(()),
                        };
                        match ready {
                            Ok(()) => {
                                generation += 1;
                                shared.refresh.store(false, Ordering::SeqCst);
                                let shares = source.share_target(&block).is_some();
                                *lock(&shared.job) = Some(Arc::new(Job {
                                    block,
                                    kind,
                                    generation,
                                    created: Instant::now(),
                                    shares,
                                    nonce_base: source.nonce_base(),
                                }));
                                *lock(&shared.last_error) = None;
                                retry.succeeded();
                            }
                            Err(e) => {
                                *lock(&shared.last_error) = Some(e);
                                retry.failed(Instant::now());
                            }
                        }
                    }
                    // The cap: nothing valid to mine on this lane until the
                    // share drops (or the escape time passes, when the node
                    // builds again). The old job is on a tip that has moved
                    // (the same tip would still be refused), so it goes:
                    // the lane shows no speed rather than hashing a dead
                    // block, and the status says why in its own field.
                    Err(_) if capped => {
                        *lock(&shared.job) = None;
                        *lock(&shared.last_error) = None;
                        retry.failed(Instant::now());
                    }
                    Err(e) => {
                        *lock(&shared.last_error) = Some(e);
                        retry.failed(Instant::now());
                    }
                }
            }
        }

        if sampled.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            let now = Instant::now();
            sampled = Some(now);
            let mut samples = lock(&shared.samples);
            samples.push_back((now, shared.hashes.load(Ordering::Relaxed)));
            while samples
                .front()
                .is_some_and(|(t, _)| now.duration_since(*t) > RATE_WINDOW)
            {
                samples.pop_front();
            }
        }
        thread::sleep(COORDINATOR_TICK);
    }
}

/// Measures raw hashing speed without connecting to anything. Returns
/// tries per second across all threads.
pub fn benchmark(threads: usize, duration: Duration) -> u64 {
    let threads = threads.max(1);
    let header = Network::Mainnet.params().genesis_block().header;
    let Some(hasher) = HeaderHasher::new(&header) else {
        return 0;
    };
    let stop = AtomicBool::new(false);
    let total = AtomicU64::new(0);
    let started = Instant::now();
    thread::scope(|scope| {
        for index in 0..threads {
            let (stop, total) = (&stop, &total);
            let mut hasher = hasher.clone();
            scope.spawn(move || {
                let mut nonce = index as u64;
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..BATCH {
                        // The result is irrelevant; only the work is timed.
                        std::hint::black_box(hasher.hash(nonce));
                        nonce = nonce.wrapping_add(threads as u64);
                    }
                    total.fetch_add(BATCH, Ordering::Relaxed);
                }
            });
        }
        thread::sleep(duration);
        stop.store(true, Ordering::Relaxed);
    });
    let millis = started.elapsed().as_millis().max(1);
    u64::try_from(u128::from(total.load(Ordering::Relaxed)) * 1000 / millis).unwrap_or(u64::MAX)
}

/// Both lanes of one machine (ADR 0067): RandomX on the CPU and KawPow on
/// a GPU, each its own miner, so one failing or pausing never stops the
/// other.
pub struct Rig {
    pub cpu: Option<Miner>,
    pub gpu: Option<Miner>,
}

impl Rig {
    /// Starts the lanes asked for. With a GPU lane on, the CPU lane leaves
    /// one core free to feed the GPU.
    pub fn start(
        source: Arc<dyn WorkSource>,
        environment: Arc<dyn Environment>,
        cpu: Option<MinerConfig>,
        gpu: Option<(MinerConfig, Arc<dyn GpuBackend>)>,
    ) -> Rig {
        let gpu_on = gpu.is_some();
        let cpu = cpu.map(|mut config| {
            if gpu_on {
                config.threads = config
                    .threads
                    .min(available_threads().saturating_sub(1))
                    .max(1);
            }
            Miner::start(Arc::clone(&source), Arc::clone(&environment), config)
        });
        let gpu = gpu.map(|(config, device)| {
            Miner::start_gpu(
                Arc::clone(&source),
                Arc::clone(&environment),
                config,
                device,
            )
        });
        Rig { cpu, gpu }
    }

    /// Each lane's status.
    pub fn status(&self) -> (Option<MinerStatus>, Option<MinerStatus>) {
        (
            self.cpu.as_ref().map(Miner::status),
            self.gpu.as_ref().map(Miner::status),
        )
    }

    /// Stops both lanes.
    pub fn stop(self) {
        if let Some(cpu) = self.cpu {
            cpu.stop();
        }
        if let Some(gpu) = self.gpu {
            gpu.stop();
        }
    }
}

/// Measures RandomX speed without connecting to anything, in fast mode
/// when `fast` and the dataset fits (else light mode, as the miner would).
/// Building the cache and dataset isn't timed. Returns tries per second
/// across all threads and the mode used.
pub fn benchmark_randomx(
    threads: usize,
    duration: Duration,
    fast: bool,
    large_pages: bool,
    environment: &dyn Environment,
) -> Result<(u64, RandomXMode), String> {
    let threads = threads.max(1);
    let seed = Hash256::sha256(b"KSTD RandomX benchmark");
    let config = MinerConfig {
        algo: RANDOMX,
        randomx_fast: fast,
        randomx_large_pages: large_pages,
        threads,
        finder: LockHash([0; 32]),
        min_block_interval: Duration::ZERO,
        pause_on_battery: false,
        max_temperature: f32::MAX,
    };
    let shared = Shared {
        stop: AtomicBool::new(false),
        hashes: AtomicU64::new(0),
        blocks: AtomicU64::new(0),
        shares: AtomicU64::new(0),
        refresh: AtomicBool::new(false),
        job: Mutex::new(None),
        paused: Mutex::new(None),
        user_paused: AtomicBool::new(false),
        temperature: Mutex::new(None),
        last_error: Mutex::new(None),
        failures: Mutex::new(VecDeque::new()),
        last_found: Mutex::new(None),
        samples: Mutex::new(VecDeque::new()),
        randomx: Mutex::new(None),
        randomx_mode: Mutex::new(None),
        low_memory: Mutex::new(None),
        preparing: AtomicBool::new(false),
        capped: AtomicBool::new(false),
        gpu: None,
    };
    prepare_randomx(&shared, environment, &config, threads, &seed)?;
    let backing = lock(&shared.randomx)
        .as_ref()
        .map(|(_, b)| b.clone())
        .ok_or("RandomX wasn't prepared")?;
    let mode = lock(&shared.randomx_mode).ok_or("RandomX wasn't prepared")?;
    let header = Network::Mainnet.params().genesis_block().header.to_bytes();
    let stop = AtomicBool::new(false);
    let total = AtomicU64::new(0);
    let started = Instant::now();
    thread::scope(|scope| {
        for index in 0..threads {
            let (stop, total, backing, mut header) =
                (&stop, &total, backing.clone(), header.clone());
            scope.spawn(move || {
                let Ok(mut vm) = backing.vm() else {
                    return;
                };
                let mut nonce = index as u64;
                while !stop.load(Ordering::Relaxed) {
                    for _ in 0..RANDOMX_BATCH {
                        header[NONCE_AT..NONCE_AT + 8].copy_from_slice(&nonce.to_le_bytes());
                        std::hint::black_box(vm.hash(&header));
                        nonce = nonce.wrapping_add(threads as u64);
                    }
                    total.fetch_add(RANDOMX_BATCH, Ordering::Relaxed);
                }
            });
        }
        thread::sleep(duration);
        stop.store(true, Ordering::Relaxed);
    });
    let millis = started.elapsed().as_millis().max(1);
    let rate = u64::try_from(u128::from(total.load(Ordering::Relaxed)) * 1000 / millis)
        .unwrap_or(u64::MAX);
    Ok((rate, mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::FixedEnvironment;
    use crate::work::WorkError;
    use keystead_common::Hash256;
    use keystead_consensus::Params;

    fn params() -> &'static Params {
        Network::Regtest.params()
    }

    /// A stand-in node: hands out easy work and checks what comes back.
    #[derive(Default)]
    struct FakeNode {
        accepted: Mutex<Vec<Block>>,
        templates: AtomicU64,
        unreachable: AtomicBool,
        /// Refuses work as the node does when the algorithm is at its cap.
        capped: AtomicBool,
        /// A target to hand out instead of the easiest.
        bits: Option<u32>,
    }

    impl FakeNode {
        fn height(&self) -> usize {
            lock(&self.accepted).len()
        }
    }

    impl WorkSource for FakeNode {
        fn tip(&self) -> Result<Hash256, WorkError> {
            Ok(lock(&self.accepted)
                .last()
                .map_or(Hash256::ZERO, |b| b.id()))
        }

        fn template(&self, _finder: LockHash, algo: u8) -> Result<Block, WorkError> {
            if self.unreachable.load(Ordering::SeqCst) {
                return Err(WorkError::Other("node is not answering".into()));
            }
            if self.capped.load(Ordering::SeqCst) {
                return Err(WorkError::Capped(algo));
            }
            self.templates.fetch_add(1, Ordering::SeqCst);
            let mut block = params().genesis_block();
            block.header.prev_hash = self.tip()?;
            block.header.nonce = 0;
            block.header.algo = algo;
            if algo == RANDOMX {
                block.header.extra = Hash256([0x5e; 32]);
                block.header.bits = params().pow_limits[usize::from(RANDOMX)];
            }
            if let Some(bits) = self.bits {
                block.header.bits = bits;
            }
            Ok(block)
        }

        fn submit(&self, block: &Block) -> Result<(), WorkError> {
            // Each algorithm's real check (a RandomX block's seed is its own
            // here: the fake chain has no native schedule).
            let mut engines = keystead_consensus::multi::PowCache::with_capacity(1, 1);
            let height = u64::from(block.txs[0].lock_time);
            keystead_consensus::multi::check_pow(
                &block.header,
                height,
                &block.header.extra,
                &mut engines,
                params(),
            )
            .map_err(|e| WorkError::Other(e.to_string()))?;
            let mut accepted = lock(&self.accepted);
            let tip = accepted.last().map_or(Hash256::ZERO, |b| b.id());
            if block.header.prev_hash != tip {
                return Err(WorkError::Other("stale block".into()));
            }
            accepted.push(block.clone());
            Ok(())
        }
    }

    fn config(interval_ms: u64) -> MinerConfig {
        MinerConfig {
            algo: SHA256D,
            randomx_fast: false,
            randomx_large_pages: false,
            threads: 2,
            finder: LockHash([7; 32]),
            min_block_interval: Duration::from_millis(interval_ms),
            pause_on_battery: true,
            max_temperature: 85.0,
        }
    }

    /// The RandomX lane (P5-4f): real RandomX hashes in light mode, blocks
    /// the consensus check accepts, and the status says which mode.
    #[test]
    fn the_randomx_lane_mines_blocks_consensus_accepts() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            MinerConfig {
                algo: RANDOMX,
                ..config(0)
            },
        );
        wait_until("two RandomX blocks", || node.height() >= 2);
        let status = miner.status();
        assert_eq!(status.algo, RANDOMX);
        assert_eq!(
            status.randomx_mode,
            Some(RandomXMode::Light { low_memory: false })
        );
        assert!(!status.preparing);
        miner.stop();
        for block in lock(&node.accepted).iter() {
            assert_eq!(block.header.algo, RANDOMX);
        }
    }

    /// Fast mode wanted, but the computer reports too little free memory:
    /// light mode, and the status says why (ADR 0067).
    #[test]
    fn short_of_memory_the_randomx_lane_says_it_uses_light_mode() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment {
                available_memory: Some(1 << 30),
                ..FixedEnvironment::default()
            }),
            MinerConfig {
                algo: RANDOMX,
                randomx_fast: true,
                randomx_large_pages: false,
                ..config(0)
            },
        );
        wait_until("a RandomX block", || node.height() >= 1);
        let status = miner.status();
        assert_eq!(
            status.randomx_mode,
            Some(RandomXMode::Light { low_memory: true })
        );
        // How short it was, so the user can be told what to free.
        let short = status.low_memory.unwrap();
        assert_eq!(
            short,
            MemoryShortfall {
                needed: RANDOMX_FAST_MODE_BYTES + FAST_MODE_HEADROOM,
                available: Some(1 << 30),
            }
        );
        assert_eq!(
            short.to_free(),
            Some(RANDOMX_FAST_MODE_BYTES + FAST_MODE_HEADROOM - (1 << 30))
        );
        miner.stop();
    }

    /// Light mode chosen, not forced by memory: nothing to free.
    #[test]
    fn light_mode_by_choice_reports_no_shortfall() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            MinerConfig {
                algo: RANDOMX,
                ..config(0)
            },
        );
        wait_until("a RandomX block", || node.height() >= 1);
        assert_eq!(miner.status().low_memory, None);
        miner.stop();
    }

    #[test]
    fn what_to_free_is_in_tenths_of_a_gigabyte_rounded_up() {
        let gb = 1u64 << 30;
        assert_eq!(tenths_of_gb(0), 0);
        assert_eq!(tenths_of_gb(gb), 10);
        assert_eq!(tenths_of_gb(gb + 1), 11);
        assert_eq!(tenths_of_gb(gb / 10), 1);
        assert_eq!(tenths_of_gb(1), 1);
        // Fast mode's own need: 2,336 MiB plus 512 MiB of headroom, 2.8 GB.
        assert_eq!(
            tenths_of_gb(RANDOMX_FAST_MODE_BYTES + FAST_MODE_HEADROOM),
            28
        );
        assert_eq!(tenths_of_gb(u64::MAX), 171_798_691_840);
        // Enough looked free (the allocation failed anyway), or unknown: no
        // figure to free.
        let short = |available| MemoryShortfall {
            needed: 3 * gb,
            available,
        };
        assert_eq!(short(Some(2 * gb)).to_free(), Some(gb));
        assert_eq!(short(Some(4 * gb)).to_free(), None);
        assert_eq!(short(Some(3 * gb)).to_free(), None);
        assert_eq!(short(None).to_free(), None);
    }

    /// The node refusing work for the cap (multi-algo §7) reaches the
    /// status typed, not as error text; nothing is hashed meanwhile, and
    /// mining resumes by itself when the node builds again.
    #[test]
    fn a_capped_lane_says_so_hashes_nothing_and_resumes() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("a block", || node.height() >= 1);
        node.capped.store(true, Ordering::SeqCst);
        // The next template, after the next block (or the job's age), is
        // refused.
        wait_until("the cap to show", || miner.status().capped);
        let status = miner.status();
        assert_eq!(status.last_error, None, "the cap isn't shown as an error");
        let blocks = node.height();
        let hashed = miner.status().total_hashes;
        thread::sleep(Duration::from_millis(600));
        assert_eq!(miner.status().total_hashes, hashed, "nothing hashed");
        assert_eq!(node.height(), blocks);

        node.capped.store(false, Ordering::SeqCst);
        wait_until("mining to resume", || node.height() > blocks);
        assert!(!miner.status().capped);
        miner.stop();
    }

    /// A GPU that has gone (unplugged, driver reset): every search fails.
    struct LostGpu;

    impl crate::gpu::GpuBackend for LostGpu {
        fn name(&self) -> String {
            "a lost GPU".into()
        }
        fn temperature(&self) -> Option<f32> {
            Some(50.0)
        }
        fn batch(&self) -> u64 {
            16
        }
        fn search(
            &self,
            _: &[u8; 32],
            _: u64,
            _: U256,
            _: u64,
            _: u64,
        ) -> Result<Option<(u64, [u8; 32])>, crate::gpu::GpuError> {
            Err(crate::gpu::GpuError("the device was lost".into()))
        }
    }

    /// The reference KawPow device, reporting a fixed temperature.
    struct HotGpu(crate::gpu::CpuKawPow, f32);

    impl crate::gpu::GpuBackend for HotGpu {
        fn name(&self) -> String {
            "a hot GPU".into()
        }
        fn temperature(&self) -> Option<f32> {
            Some(self.1)
        }
        fn batch(&self) -> u64 {
            self.0.batch()
        }
        fn search(
            &self,
            h: &[u8; 32],
            height: u64,
            t: U256,
            s: u64,
            c: u64,
        ) -> Result<Option<(u64, [u8; 32])>, crate::gpu::GpuError> {
            self.0.search(h, height, t, s, c)
        }
    }

    /// A pause (here on request; battery and heat take the same branch)
    /// clears the cap: a paused lane reports the pause, never the cap.
    #[test]
    fn a_paused_lane_never_reports_the_cap() {
        let node = Arc::new(FakeNode::default());
        node.capped.store(true, Ordering::SeqCst);
        let miner = Miner::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("the cap to show", || miner.status().capped);
        miner.set_paused(true);
        wait_until("the cap to clear", || !miner.status().capped);
        assert_eq!(miner.status().paused, Some(PauseReason::ByUser));
        thread::sleep(Duration::from_millis(600));
        assert!(!miner.status().capped, "stays clear while paused");
        // Resumed, still capped: it says so again.
        miner.set_paused(false);
        wait_until("the cap to show again", || miner.status().capped);
        miner.stop();
    }

    /// The reference device, whose first search (building the epoch's
    /// dataset on a real card) waits until released.
    struct GatedGpu(crate::gpu::CpuKawPow, AtomicBool);

    impl crate::gpu::GpuBackend for GatedGpu {
        fn name(&self) -> String {
            "a gated GPU".into()
        }
        fn temperature(&self) -> Option<f32> {
            Some(50.0)
        }
        fn batch(&self) -> u64 {
            self.0.batch()
        }
        fn search(
            &self,
            h: &[u8; 32],
            height: u64,
            t: U256,
            s: u64,
            c: u64,
        ) -> Result<Option<(u64, [u8; 32])>, crate::gpu::GpuError> {
            while !self.1.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
            self.0.search(h, height, t, s, c)
        }
    }

    /// The GPU lane says it is building its dataset (DAG) while the first
    /// search of an epoch runs, rather than showing no speed and no reason.
    #[test]
    fn the_gpu_lane_says_when_it_builds_its_dataset() {
        let node = Arc::new(FakeNode::default());
        let gpu = Arc::new(GatedGpu(
            crate::gpu::CpuKawPow::new(4),
            AtomicBool::new(false),
        ));
        let miner = Miner::start_gpu(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            config(0),
            Arc::clone(&gpu) as Arc<dyn crate::gpu::GpuBackend>,
        );
        wait_until("the dataset to be building", || miner.status().preparing);
        assert_eq!(miner.status().total_hashes, 0);
        gpu.1.store(true, Ordering::SeqCst);
        wait_until("the first search", || miner.status().total_hashes > 0);
        assert!(!miner.status().preparing);
        miner.stop();
    }

    fn rig(node: &Arc<FakeNode>, gpu: Arc<dyn crate::gpu::GpuBackend>) -> Rig {
        Rig::start(
            Arc::clone(node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            Some(MinerConfig {
                algo: RANDOMX,
                ..config(0)
            }),
            // The reference device finds a block a second on this trivial
            // target; spaced out, as regtest mining is, so the tip doesn't
            // replace the CPU lane's (slow, light-mode) job before it can
            // finish a hash.
            Some((config(3_000), gpu)),
        )
    }

    fn mined(node: &FakeNode, algo: u8) -> usize {
        lock(&node.accepted)
            .iter()
            .filter(|b| b.header.algo == algo)
            .count()
    }

    /// ADR 0067: both lanes at once on one machine, each finding blocks
    /// consensus accepts (KawPow's on the reference device here).
    #[test]
    fn both_lanes_mine_at_once() {
        let node = Arc::new(FakeNode::default());
        let rig = rig(&node, Arc::new(crate::gpu::CpuKawPow::new(4)));
        wait_until("blocks from both lanes", || {
            mined(&node, RANDOMX) >= 1 && mined(&node, KAWPOW) >= 1
        });
        let (cpu, gpu) = rig.status();
        assert_eq!(cpu.as_ref().map(|s| s.algo), Some(RANDOMX));
        assert_eq!(gpu.as_ref().map(|s| s.algo), Some(KAWPOW));
        assert!(gpu.unwrap().device.unwrap().contains("reference"));
        rig.stop();
    }

    /// One lane failing never stops the other (ADR 0067).
    #[test]
    fn a_lost_gpu_leaves_the_cpu_lane_mining() {
        let node = Arc::new(FakeNode::default());
        let rig = rig(&node, Arc::new(LostGpu));
        wait_until("CPU blocks", || mined(&node, RANDOMX) >= 2);
        // The lanes run apart: under load the GPU lane may record its error
        // after the CPU's blocks, so wait for it rather than race it.
        wait_until("the GPU lane's error", || {
            rig.status().1.is_some_and(|s| s.last_error.is_some())
        });
        let (_, gpu) = rig.status();
        assert!(gpu
            .unwrap()
            .last_error
            .unwrap()
            .contains("the device was lost"));
        assert_eq!(mined(&node, KAWPOW), 0);
        rig.stop();
    }

    /// A hot GPU pauses only the GPU lane (ADR 0067).
    #[test]
    fn a_hot_gpu_pauses_only_the_gpu_lane() {
        let node = Arc::new(FakeNode::default());
        let rig = rig(&node, Arc::new(HotGpu(crate::gpu::CpuKawPow::new(4), 99.0)));
        wait_until("CPU blocks", || mined(&node, RANDOMX) >= 2);
        wait_until("the GPU lane to pause", || {
            rig.status().1.unwrap().paused == Some(PauseReason::TooHot)
        });
        let (cpu, _) = rig.status();
        assert_eq!(cpu.unwrap().paused, None);
        assert_eq!(mined(&node, KAWPOW), 0);
        rig.stop();
    }

    /// With the GPU lane on, the CPU lane leaves a core free for it.
    #[test]
    fn the_cpu_lane_leaves_a_core_for_the_gpu() {
        let node = Arc::new(FakeNode::default());
        let all = available_threads();
        let rig = Rig::start(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            Some(MinerConfig {
                algo: SHA256D,
                threads: all,
                ..config(0)
            }),
            Some((
                config(0),
                Arc::new(LostGpu) as Arc<dyn crate::gpu::GpuBackend>,
            )),
        );
        assert_eq!(
            rig.status().0.unwrap().threads,
            all.saturating_sub(1).max(1)
        );
        rig.stop();
    }

    /// Waits for `condition`, which takes a second or so here. The limit
    /// only stops a hung test: under a full workspace run, with every core
    /// hashing, `the_same_template_again_keeps_the_nonces_going` once
    /// waited more than 20 s for a coordinator tick (2026-12-03).
    fn wait_until(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn finds_valid_blocks_and_builds_a_chain() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("three blocks", || node.height() >= 3);
        let status = miner.status();
        assert!(status.blocks_found >= 3);
        assert!(status.total_hashes > 0);
        assert_eq!(status.threads, 2);
        assert_eq!(status.paused, None);
        miner.stop();

        // Every block was accepted in order, so each extends the last.
        let accepted = lock(&node.accepted);
        for pair in accepted.windows(2) {
            assert_eq!(pair[1].header.prev_hash, pair[0].id());
        }
        // Stopped means stopped.
        let height = accepted.len();
        drop(accepted);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(node.height(), height);
    }

    /// Testnet, 2026-10-29: a template held at the tip's time plus 599 s is
    /// the same block every time it is fetched. Refetching it must not
    /// restart the nonces, or a miner slower than the block's work per
    /// refresh tries the same ones forever.
    #[test]
    fn the_same_template_again_keeps_the_nonces_going() {
        let node = Arc::new(FakeNode {
            // Bitcoin's difficulty 1: never found within the test.
            bits: Some(0x1d00ffff),
            ..FakeNode::default()
        });
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("a job", || lock(&miner.shared.job).is_some());
        let first = lock(&miner.shared.job).as_ref().map(|j| j.generation);
        for _ in 0..5 {
            let asked = node.templates.load(Ordering::SeqCst);
            miner.shared.refresh.store(true, Ordering::SeqCst);
            wait_until("a refetch", || {
                node.templates.load(Ordering::SeqCst) > asked
            });
        }
        wait_until("the refetch taken", || {
            !miner.shared.refresh.load(Ordering::SeqCst)
        });
        assert_eq!(
            lock(&miner.shared.job).as_ref().map(|j| j.generation),
            first
        );
        miner.stop();
    }

    #[test]
    fn pauses_and_resumes_on_request() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("a block", || node.height() >= 1);
        miner.set_paused(true);
        assert_eq!(miner.status().paused, Some(PauseReason::ByUser));
        // Let any block already in flight land, then nothing more comes.
        thread::sleep(Duration::from_millis(300));
        let height = node.height();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(node.height(), height, "mined while paused");
        miner.set_paused(false);
        assert_eq!(miner.status().paused, None);
        wait_until("mining again", || node.height() > height);
        miner.stop();
    }

    #[test]
    fn resuming_never_overrides_a_heat_pause() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment {
                cpu_temperature: Some(99.0),
                ..FixedEnvironment::default()
            }),
            config(0),
        );
        wait_until("the heat pause", || {
            miner.status().paused == Some(PauseReason::TooHot)
        });
        miner.set_paused(true);
        assert_eq!(miner.status().paused, Some(PauseReason::ByUser));
        miner.set_paused(false);
        assert_eq!(miner.status().paused, Some(PauseReason::TooHot));
        thread::sleep(Duration::from_millis(300));
        assert_eq!(node.height(), 0, "mined while too hot");
        miner.stop();
    }

    #[test]
    fn respects_the_minimum_block_interval() {
        let node = Arc::new(FakeNode::default());
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment::default()),
            config(60_000),
        );
        wait_until("the first block", || node.height() >= 1);
        thread::sleep(Duration::from_millis(1_000));
        assert_eq!(
            node.height(),
            1,
            "a second block arrived inside the interval"
        );
        miner.stop();
    }

    #[test]
    fn does_not_mine_on_battery_or_when_hot() {
        for environment in [
            FixedEnvironment {
                on_battery: Some(true),
                cpu_temperature: None,

                available_memory: None,
            },
            FixedEnvironment {
                on_battery: Some(false),
                cpu_temperature: Some(96.0),

                available_memory: None,
            },
        ] {
            let node = Arc::new(FakeNode::default());
            let miner = Miner::start(node.clone(), Arc::new(environment), config(0));
            wait_until("the pause to register", || miner.status().paused.is_some());
            thread::sleep(Duration::from_millis(500));
            let status = miner.status();
            assert_eq!(node.height(), 0);
            assert_eq!(node.templates.load(Ordering::SeqCst), 0);
            assert_eq!(status.total_hashes, 0);
            let expected = if environment.on_battery == Some(true) {
                PauseReason::OnBattery
            } else {
                PauseReason::TooHot
            };
            assert_eq!(status.paused, Some(expected));
            miner.stop();
        }
    }

    #[test]
    fn pause_rules() {
        let cfg = config(0);
        let env = |on_battery, _t: Option<f32>| FixedEnvironment {
            on_battery,
            cpu_temperature: None,
            available_memory: None,
        };
        let reason = |battery, now, temp| pause_reason(&env(battery, temp), &cfg, now, temp);

        assert_eq!(reason(None, None, None), None);
        assert_eq!(reason(Some(false), None, Some(60.0)), None);
        assert_eq!(
            reason(Some(true), None, Some(60.0)),
            Some(PauseReason::OnBattery)
        );
        assert_eq!(
            reason(Some(false), None, Some(85.0)),
            Some(PauseReason::TooHot)
        );
        // Once hot, stay paused until 10 degrees below the limit.
        let hot = Some(PauseReason::TooHot);
        assert_eq!(reason(Some(false), hot, Some(80.0)), hot);
        assert_eq!(reason(Some(false), hot, Some(74.9)), None);
        // The battery check can be switched off; an unknown state never pauses.
        let mut plugged_only = config(0);
        plugged_only.pause_on_battery = false;
        assert_eq!(
            pause_reason(&env(Some(true), None), &plugged_only, None, None),
            None
        );
    }

    #[test]
    fn reports_when_the_node_cannot_be_reached_and_recovers() {
        let node = Arc::new(FakeNode::default());
        node.unreachable.store(true, Ordering::SeqCst);
        let miner = Miner::start(
            node.clone(),
            Arc::new(FixedEnvironment::default()),
            config(0),
        );
        wait_until("the error to surface", || {
            miner.status().last_error.is_some()
        });
        assert!(miner
            .status()
            .last_error
            .is_some_and(|e| e.contains("not answering")));
        assert_eq!(node.height(), 0);

        node.unreachable.store(false, Ordering::SeqCst);
        wait_until("mining to resume", || node.height() >= 1);
        wait_until("the error to clear", || miner.status().last_error.is_none());
        miner.stop();
    }

    fn kawpow(height: u64) -> JobKind {
        JobKind::KawPow {
            header_hash: [0; 32],
            height,
            target: U256::MAX,
        }
    }

    fn randomx(seed: u8) -> JobKind {
        JobKind::RandomX {
            header: [0; HEADER_SIZE],
            target: U256::MAX,
            seed: Hash256([seed; 32]),
        }
    }

    /// Pentest F-32: a KawPow template's height can't pick an epoch past
    /// the node's own tip, nor one whose dataset can't fit the device; both
    /// are refused before any context is built.
    #[test]
    fn a_kawpow_epoch_far_past_the_tip_or_the_device_is_refused() {
        let now = Instant::now();
        let tip = |h: u64| move || Ok(Some(h));
        let eight_gb = Some(8u64 << 30);
        // The next block, and the next epoch at most.
        assert!(JobGuards::new()
            .admit(&kawpow(101), tip(100), eight_gb, now)
            .is_ok());
        assert!(JobGuards::new()
            .admit(&kawpow(7_500), tip(100), eight_gb, now)
            .is_ok());
        let far = JobGuards::new()
            .admit(&kawpow(15_000), tip(100), eight_gb, now)
            .unwrap_err();
        assert!(far.contains("far past its own tip"), "{far}");
        // The pentest's case: the top epoch from a node that also lies
        // about its tip is still refused, by the device's memory.
        let top = keystead_pow_algos::KAWPOW_MAX_EPOCH * 7_500;
        let big = JobGuards::new()
            .admit(&kawpow(top), tip(top), eight_gb, now)
            .unwrap_err();
        assert!(big.contains("GPU memory"), "{big}");
        // A source with no tip to check against still has the memory cap.
        assert!(JobGuards::new()
            .admit(&kawpow(top), || Ok(None), None, now)
            .is_err());
        // A node that can't say its height: refused, not guessed.
        assert!(JobGuards::new()
            .admit(
                &kawpow(101),
                || Err(WorkError::Other("no answer".into())),
                eight_gb,
                now
            )
            .is_err());
        // The tip is only asked for KawPow.
        let asked = AtomicBool::new(false);
        let ask = || {
            asked.store(true, Ordering::SeqCst);
            Ok(None)
        };
        assert!(JobGuards::new().admit(&randomx(1), ask, None, now).is_ok());
        assert!(!asked.load(Ordering::SeqCst));
    }

    /// Pentest F-33: a node rotating seeds, epochs or periods can't make
    /// the miner rebuild more than once per interval; staying put is free.
    #[test]
    fn seeds_epochs_and_periods_change_at_most_once_per_interval() {
        let t0 = Instant::now();
        let none = || Ok(None);
        let mut guards = JobGuards::new();
        assert!(guards.admit(&randomx(1), none, None, t0).is_ok());
        assert!(guards.admit(&randomx(1), none, None, t0).is_ok());
        let soon = t0 + Duration::from_secs(1);
        let error = guards.admit(&randomx(2), none, None, soon).unwrap_err();
        assert!(error.contains("RandomX seed"), "{error}");
        // The old seed is still fine meanwhile; the new one after the wait.
        assert!(guards.admit(&randomx(1), none, None, soon).is_ok());
        let later = t0 + SEED_CHANGE_MIN_INTERVAL;
        assert!(guards.admit(&randomx(2), none, None, later).is_ok());
        assert!(guards
            .admit(&randomx(1), none, None, later + Duration::from_secs(1))
            .is_err());

        // KawPow: a new period waits its interval, a new epoch its own.
        let mut guards = JobGuards::new();
        assert!(guards.admit(&kawpow(3), none, None, t0).is_ok());
        assert!(guards.admit(&kawpow(5), none, None, t0).is_ok());
        assert!(guards.admit(&kawpow(6), none, None, soon).is_err());
        let period_later = t0 + PERIOD_CHANGE_MIN_INTERVAL;
        assert!(guards.admit(&kawpow(6), none, None, period_later).is_ok());
        let error = guards
            .admit(
                &kawpow(7_500),
                none,
                None,
                period_later + PERIOD_CHANGE_MIN_INTERVAL,
            )
            .unwrap_err();
        assert!(error.contains("epoch"), "{error}");
        let epoch_later = t0 + EPOCH_CHANGE_MIN_INTERVAL;
        assert!(guards
            .admit(&kawpow(7_500), none, None, epoch_later)
            .is_ok());
        // A refused change records nothing: the period limit still counts
        // from the last admitted change.
        let mut guards = JobGuards::new();
        assert!(guards.admit(&kawpow(0), none, None, t0).is_ok());
        assert!(guards.admit(&kawpow(7_500), none, None, soon).is_err());
        assert!(guards.admit(&kawpow(0), none, None, soon).is_ok());
    }

    #[test]
    fn retries_back_off_and_reset() {
        let t0 = Instant::now();
        let mut backoff = Backoff::new(Duration::from_secs(1), Duration::from_secs(5));
        assert!(backoff.due(t0));
        assert_eq!(backoff.failed(t0), Duration::from_secs(1));
        assert!(!backoff.due(t0));
        assert!(backoff.due(t0 + Duration::from_secs(1)));
        assert_eq!(backoff.failed(t0), Duration::from_secs(2));
        assert_eq!(backoff.failed(t0), Duration::from_secs(4));
        assert_eq!(backoff.failed(t0), Duration::from_secs(5));
        assert_eq!(backoff.failed(t0), Duration::from_secs(5));
        backoff.succeeded();
        assert!(backoff.due(t0));
        assert_eq!(backoff.failed(t0), Duration::from_secs(1));
    }

    /// A GPU that keeps failing is retried less and less often (it was
    /// every second, forever), and stopping never waits out the back-off.
    #[test]
    fn a_failing_gpu_is_retried_less_often_and_stops_at_once() {
        struct Counting(AtomicU64);
        impl crate::gpu::GpuBackend for Counting {
            fn name(&self) -> String {
                "a failing GPU".into()
            }
            fn temperature(&self) -> Option<f32> {
                None
            }
            fn batch(&self) -> u64 {
                16
            }
            fn search(
                &self,
                _: &[u8; 32],
                _: u64,
                _: U256,
                _: u64,
                _: u64,
            ) -> Result<Option<(u64, [u8; 32])>, crate::gpu::GpuError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(crate::gpu::GpuError("out of memory".into()))
            }
        }
        let node = Arc::new(FakeNode::default());
        let gpu = Arc::new(Counting(AtomicU64::new(0)));
        let miner = Miner::start_gpu(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            config(0),
            Arc::clone(&gpu) as Arc<dyn crate::gpu::GpuBackend>,
        );
        // 1 + 2 + 4 s of back-off: at most 4 tries in 6 s (was 6 or 7).
        thread::sleep(Duration::from_secs(6));
        let tries = gpu.0.load(Ordering::SeqCst);
        assert!((1..=4).contains(&tries), "{tries} tries");
        let stopping = Instant::now();
        miner.stop();
        assert!(stopping.elapsed() < Duration::from_secs(2));
    }

    /// A GPU that fails and then works again (the backend set it up
    /// afresh) is mined on again with no restart: the lane never stays
    /// dead, its shown problem clears, and every failure is logged with
    /// the error and the wait before the next try (RTX 4060 report,
    /// 2026-12-19).
    #[test]
    fn a_gpu_that_recovers_mines_again_and_each_failure_is_logged() {
        struct Flaky(AtomicU64);
        impl crate::gpu::GpuBackend for Flaky {
            fn name(&self) -> String {
                "a flaky GPU".into()
            }
            fn temperature(&self) -> Option<f32> {
                None
            }
            fn batch(&self) -> u64 {
                16
            }
            fn search(
                &self,
                _: &[u8; 32],
                _: u64,
                _: U256,
                _: u64,
                _: u64,
            ) -> Result<Option<(u64, [u8; 32])>, crate::gpu::GpuError> {
                if self.0.fetch_add(1, Ordering::SeqCst) < 2 {
                    return Err(crate::gpu::GpuError(
                        "OpenCL, starting a search: CL_OUT_OF_RESOURCES".into(),
                    ));
                }
                Ok(None)
            }
        }
        let node = Arc::new(FakeNode::default());
        let gpu = Arc::new(Flaky(AtomicU64::new(0)));
        let miner = Miner::start_gpu(
            Arc::clone(&node) as Arc<dyn WorkSource>,
            Arc::new(FixedEnvironment::default()),
            config(0),
            Arc::clone(&gpu) as Arc<dyn crate::gpu::GpuBackend>,
        );
        // Failures after 0 s and 1 s, then working from 3 s (1 + 2 s waits).
        wait_until("the GPU lane mining again", || {
            miner.status().total_hashes > 0
        });
        assert_eq!(miner.status().last_error, None, "the problem clears");
        let failures = miner.take_failures();
        assert_eq!(failures.len(), 2, "{failures:?}");
        assert!(failures[0].contains("a flaky GPU: OpenCL, starting a search: CL_OUT_OF_RESOURCES"));
        assert!(
            failures[0].ends_with("(failure 1 in a row; trying again in 1 s)"),
            "{}",
            failures[0]
        );
        assert!(
            failures[1].ends_with("(failure 2 in a row; trying again in 2 s)"),
            "{}",
            failures[1]
        );
        assert!(miner.take_failures().is_empty(), "each is logged once");
        miner.stop();
    }

    #[test]
    fn benchmark_measures_something() {
        assert!(benchmark(1, Duration::from_millis(200)) > 1_000);
        assert!(default_threads() >= 1);
    }
}
