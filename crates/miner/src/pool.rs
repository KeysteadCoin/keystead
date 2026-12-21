//! Pool mining: a [`WorkSource`] that gets jobs from a Keystead pool over
//! its stratum protocol (`keystead_pool::protocol`; kstd-miner.md: stratum
//! v1, with failover later) and hands back shares. The pool pays the
//! address given at connection: the miner holds no key and sends none.
//!
//! The pool is another party: every job it sends is hostile input. A line
//! is bounded before it is read, a header must decode at the right size and
//! be of this lane's algorithm, and the engine's own guards (seed, epoch and
//! period changes; pentest F-32, F-33) apply to pool jobs as to a node's.
//! Lost connections are made again, with backoff.
//!
//! To the official pool the connection is TLS, pinned to the key the
//! release names ([`PoolWork::connect_tls`], ADR 0118): someone on the
//! network path can't send the miner elsewhere or rewrite its payout
//! address on the way.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::block::{PowProof, HEADER_SIZE};
use keystead_consensus::multi::{self, RANDOMX};
use keystead_consensus::{Block, BlockHeader, LockHash, Tx};
use primitive_types::U256;
use serde_json::{json, Value};

use crate::work::{WorkError, WorkSource};

/// Where the pool's nonce prefix goes (`keystead_pool::share::PREFIX_SHIFT`).
const NONCE_PREFIX_SHIFT: u32 = 48;
/// The longest line read from a pool.
const MAX_LINE: usize = 16 * 1024;
/// Jobs remembered, to match a share back to its job.
const JOBS_KEPT: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(300);
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct PoolJob {
    id: String,
    header: BlockHeader,
    height: u64,
    target: U256,
}

/// What a pool connection has seen, for the status line.
#[derive(Debug, Default)]
pub struct PoolStats {
    pub accepted: AtomicU64,
    pub rejected: AtomicU64,
}

struct Inner {
    addr: String,
    payout: String,
    worker: String,
    algo: u8,
    /// TLS, trusting only this certificate; plain TCP without.
    pin: Option<crate::tls::Fingerprint>,
    writer: Mutex<Option<TcpStream>>,
    jobs: Mutex<VecDeque<PoolJob>>,
    connected: AtomicBool,
    stop: AtomicBool,
    last_error: Mutex<Option<String>>,
    next_id: AtomicU64,
    /// This connection's nonce range, as the pool's subscribe reply gives
    /// it, already shifted into place.
    nonce_base: AtomicU64,
    stats: PoolStats,
}

/// A connection to a pool for one algorithm's lane, kept up in the
/// background.
pub struct PoolWork {
    inner: Arc<Inner>,
}

impl Drop for PoolWork {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        if let Some(s) = lock(&self.inner.writer).take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// The key a job is found by: its header with the parts a miner changes
/// zeroed (the nonce, and for KawPow the mix in `extra`).
fn job_key(header: &BlockHeader) -> Vec<u8> {
    let mut h = *header;
    h.nonce = 0;
    if h.algo != RANDOMX {
        h.extra = Hash256::default();
    }
    h.to_bytes()
}

impl PoolWork {
    /// Connects to the pool at `addr` (`host:port`) for `algo`, paying
    /// `payout` (a KSTD address; the pool checks it), as `worker`.
    pub fn connect(addr: &str, payout: &str, worker: &str, algo: u8) -> PoolWork {
        Self::start(addr, None, payout, worker, algo)
    }

    /// As [`Self::connect`], over TLS to a pool whose certificate has the
    /// SHA-256 `pin` (ADR 0118); any other key ends the connection.
    pub fn connect_tls(
        addr: &str,
        pin: crate::tls::Fingerprint,
        payout: &str,
        worker: &str,
        algo: u8,
    ) -> PoolWork {
        Self::start(addr, Some(pin), payout, worker, algo)
    }

    fn start(
        addr: &str,
        pin: Option<crate::tls::Fingerprint>,
        payout: &str,
        worker: &str,
        algo: u8,
    ) -> PoolWork {
        let inner = Arc::new(Inner {
            addr: addr.to_string(),
            payout: payout.to_string(),
            worker: worker.to_string(),
            algo,
            pin,
            writer: Mutex::new(None),
            jobs: Mutex::new(VecDeque::new()),
            connected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            last_error: Mutex::new(None),
            next_id: AtomicU64::new(1),
            nonce_base: AtomicU64::new(0),
            stats: PoolStats::default(),
        });
        let run = Arc::clone(&inner);
        std::thread::spawn(move || run.keep_connected());
        PoolWork { inner }
    }

    pub fn stats(&self) -> &PoolStats {
        &self.inner.stats
    }

    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::SeqCst)
    }

    pub fn last_error(&self) -> Option<String> {
        lock(&self.inner.last_error).clone()
    }

    fn latest(&self) -> Result<PoolJob, WorkError> {
        lock(&self.inner.jobs).back().cloned().ok_or_else(|| {
            WorkError::Other(
                self.last_error()
                    .unwrap_or_else(|| "waiting for work from the pool".into()),
            )
        })
    }

    fn find(&self, header: &BlockHeader) -> Option<PoolJob> {
        let key = job_key(header);
        lock(&self.inner.jobs)
            .iter()
            .find(|j| job_key(&j.header) == key)
            .cloned()
    }
}

impl Inner {
    fn keep_connected(&self) {
        let mut wait = RETRY_FIRST;
        while !self.stop.load(Ordering::SeqCst) {
            let ended = self.session();
            // The old connection goes now, not after the wait: over TLS it
            // holds a relay thread, and the pool counts it per address
            // (review L).
            if let Some(s) = lock(&self.writer).take() {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            match ended {
                Ok(()) => wait = RETRY_FIRST,
                Err(e) => {
                    *lock(&self.last_error) = Some(format!("the pool: {e}"));
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(RETRY_MAX);
                }
            }
            self.connected.store(false, Ordering::SeqCst);
            lock(&self.jobs).clear();
        }
    }

    fn send(&self, v: Value) -> Result<(), String> {
        let mut w = lock(&self.writer);
        let s = w.as_mut().ok_or("not connected")?;
        s.write_all(format!("{v}\n").as_bytes())
            .map_err(|e| format!("couldn't write to it: {e}"))
    }

    /// One connection, to its end.
    fn session(&self) -> Result<(), String> {
        let target = self
            .addr
            .to_socket_addrs()
            .map_err(|_| "its address doesn't resolve")?
            .next()
            .ok_or("its address doesn't resolve")?;
        let stream = match self.pin {
            Some(pin) => {
                let host = self
                    .addr
                    .rsplit_once(':')
                    .map_or(self.addr.as_str(), |(host, _)| host);
                crate::tls::connect_pinned(target, host, pin, CONNECT_TIMEOUT)
                    .map_err(|e| format!("couldn't connect securely: {e}"))?
            }
            None => TcpStream::connect_timeout(&target, CONNECT_TIMEOUT)
                .map_err(|e| format!("couldn't connect: {e}"))?,
        };
        stream.set_read_timeout(Some(READ_TIMEOUT)).ok();
        stream.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
        *lock(&self.writer) = Some(stream.try_clone().map_err(|e| e.to_string())?);
        let algo_name = multi::algo_name(self.algo).ok_or("unknown algorithm")?;
        self.send(json!({"id": 1, "method": "mining.subscribe",
            "params": [concat!("keystead-miner/", env!("CARGO_PKG_VERSION")), algo_name]}))?;
        self.send(json!({"id": 2, "method": "mining.authorize",
            "params": [self.payout, self.worker]}))?;
        let mut reader = BufReader::new(stream);
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            let mut line = Vec::new();
            let n = (&mut reader)
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)
                .map_err(|e| format!("the connection broke: {e}"))?;
            if n == 0 {
                return Err("it closed the connection".into());
            }
            if line.last() != Some(&b'\n') {
                return Err("it sent a line too long".into());
            }
            let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                return Err("it sent something that isn't JSON".into());
            };
            if v["method"] == "mining.notify" {
                match self.read_job(&v["params"]) {
                    Ok(job) => {
                        let mut jobs = lock(&self.jobs);
                        if v["params"]["clean"] == true {
                            jobs.clear();
                        }
                        jobs.push_back(job);
                        while jobs.len() > JOBS_KEPT {
                            jobs.pop_front();
                        }
                        self.connected.store(true, Ordering::SeqCst);
                        *lock(&self.last_error) = None;
                    }
                    Err(e) => return Err(format!("it sent a bad job: {e}")),
                }
                continue;
            }
            // Replies: the subscribe (id 1), the authorize (id 2) and
            // shares (id 3 and up).
            let id = v["id"].as_u64().unwrap_or(0);
            if id == 1 {
                let prefix = v["result"]["nonce_prefix"]
                    .as_str()
                    .filter(|p| p.len() == 4)
                    .and_then(|p| u64::from_str_radix(p, 16).ok())
                    .ok_or("it gave no nonce range")?;
                self.nonce_base
                    .store(prefix << NONCE_PREFIX_SHIFT, Ordering::SeqCst);
                continue;
            }
            let ok = v["result"] == true || v["result"].is_object();
            if id == 2 && !ok {
                return Err("it refused the payout address".into());
            }
            if id >= 3 {
                if ok {
                    self.stats.accepted.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stats.rejected.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn read_job(&self, p: &Value) -> Result<PoolJob, &'static str> {
        let id = p["job"].as_str().filter(|s| s.len() == 8).ok_or("its id")?;
        let header = p["header"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .filter(|b| b.len() == HEADER_SIZE)
            .ok_or("its header")?;
        let header = BlockHeader::from_bytes(&header).map_err(|_| "its header")?;
        if header.algo != self.algo {
            return Err("another algorithm");
        }
        let target = p["target"]
            .as_str()
            .and_then(|t| hex::decode(t).ok())
            .filter(|b| b.len() == 32)
            .ok_or("its target")?;
        let height = p["height"].as_u64().ok_or("its height")?;
        if height > u64::from(u32::MAX) {
            return Err("its height");
        }
        Ok(PoolJob {
            id: id.to_string(),
            header,
            height,
            target: U256::from_big_endian(&target),
        })
    }
}

impl WorkSource for PoolWork {
    fn tip(&self) -> Result<Hash256, WorkError> {
        Ok(self.latest()?.header.prev_hash)
    }

    fn tip_height(&self) -> Result<Option<u64>, WorkError> {
        Ok(Some(self.latest()?.height.saturating_sub(1)))
    }

    /// The pool's latest job, as a block the engine can hash: the header,
    /// and a stand-in coinbase carrying only the height (what KawPow reads).
    /// The pool pays the address given at connection, whatever `finder`.
    fn template(&self, _finder: LockHash, algo: u8) -> Result<Block, WorkError> {
        let job = self.latest()?;
        if job.header.algo != algo {
            return Err(WorkError::Other(
                "the pool sent work of another algorithm".into(),
            ));
        }
        Ok(Block {
            header: job.header,
            pow_proof: PowProof::Native,
            txs: vec![Tx {
                version: 1,
                inputs: Vec::new(),
                outputs: Vec::new(),
                lock_time: u32::try_from(job.height).unwrap_or(u32::MAX),
                extensions: Vec::new(),
            }],
            votes: Vec::new(),
            extensions: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        })
    }

    fn nonce_base(&self) -> u64 {
        self.inner.nonce_base.load(Ordering::SeqCst)
    }

    fn share_target(&self, block: &Block) -> Option<U256> {
        self.find(&block.header).map(|j| j.target)
    }

    fn submit(&self, block: &Block) -> Result<(), WorkError> {
        let job = self
            .find(&block.header)
            .ok_or_else(|| WorkError::Other("the pool's job is gone".into()))?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 2;
        let mix = (block.header.algo == multi::KAWPOW).then(|| hex::encode(block.header.extra.0));
        self.inner
            .send(json!({"id": id, "method": "mining.submit",
                "params": [job.id, format!("{:016x}", block.header.nonce), mix]}))
            .map_err(WorkError::Other)
    }
}
