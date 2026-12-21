//! The stratum server: miners connect, subscribe to one algorithm's lane,
//! authorize with their KSTD payout address, and submit shares; the pool
//! follows the chain's tip, hands out jobs, hands found blocks to the node,
//! and keeps the ledger.
//!
//! Every connection is hostile (engineering-rules.md; review of the pool, H3, H4): a
//! cap on connections, and per address; lines bounded before they are read;
//! idle and write timeouts; a cap on lines and on submits per second; each
//! session its own nonce range and its own duplicate record; a connection
//! dropped after too many bad shares in a row, and its address turned away
//! for a while after repeated abuse. Nothing a miner sends is echoed back
//! but its request id. No lock is held while writing to a miner or asking
//! the node, but the job and settle threads' own.
//!
//! [`Pool::serve_stats`] answers three requests:
//! - `GET /stats`: what the wallet's pool list shows (power per lane,
//!   miners, share of recent blocks, fee, minimum payout);
//! - `GET /miner/<KSTD address>`: what the pool holds for that miner in
//!   KSTD (maturing, owed, in a payout), and in the parent coins only for a
//!   request carrying the miner's read token (`X-Keystead-Token`), so
//!   nobody else can match their exact parent amounts to the pool's payout
//!   transactions and so tie their KSTD address to a BTC or LTC one;
//! - `POST /miner/<KSTD address>/addresses`: the miner's BTC and LTC payout
//!   addresses, in a message signed with that KSTD address's key
//!   ([`keystead_wallet_core::message::pool_payout_addresses`]); the answer
//!   is a new read token. This is the only way addresses are set: a mining
//!   login proves nothing about who holds a KSTD address.
//!
//! It takes nothing else.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use keystead_common::{address, Hash256};
use keystead_consensus::multi::PowCache;
use keystead_consensus::pow::compact_to_target;
use keystead_consensus::{LockHash, Network};
use primitive_types::U256;
use serde_json::json;

use crate::chain::{PoolChain, View};
use crate::fee::{self, FeePolicy, PoolMode};
use crate::ledger::{self, Funds, Ledger, PayoutPlan};
use crate::pplns::{Window, MAX_SHARES};
use crate::protocol::{self, Id, JobNotice, Request, MAX_LINE};
use crate::share::{self, Job, Jobs, Seen, ShareError, PREFIX_SHIFT};

mod asic;
pub use asic::{AsicLane, ParentSource, MAX_ASIC_PER_ADDRESS};

/// How the pool runs.
#[derive(Clone, Debug)]
pub struct Config {
    pub network: Network,
    /// The KSTD address templates pay (the operator holds its key elsewhere).
    pub pool_address: String,
    /// The algorithms offered, each with its share difficulty (the share
    /// target is the algorithm's easiest target divided by it).
    pub lanes: BTreeMap<u8, u64>,
    /// The ASIC lanes (SHA-256d and Scrypt through merged mining, each on
    /// a port of its own; docs/plans/asic-lanes.md). An algorithm is a
    /// KSTD lane or an ASIC lane, not both.
    pub asic_lanes: BTreeMap<u8, AsicLane>,
    /// How far back a block's PPLNS window reaches, in multiples of the
    /// block's own difficulty (ADR 0099 #1).
    pub window_factor: u64,
    pub max_connections: usize,
    /// Where the ledger is saved; `None` keeps it in memory (tests).
    pub ledger_path: Option<PathBuf>,
    /// The pool's name, for its stats.
    pub name: Option<String>,
    /// `None` for the official pool; an independent pool's fee and fee
    /// address otherwise (payout plan §4).
    pub independent: Option<Independent>,
}

/// An independent pool's terms (payout plan §4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Independent {
    /// The operator's fee, in basis points (at most
    /// [`fee::MAX_INDEPENDENT_FEE_BP`]).
    pub fee_bp: u64,
    /// The KSTD address the fee and the rounding dust are paid to: never
    /// the pool's own address.
    pub fee_address: String,
}

impl Config {
    /// How a block's reward is shared out.
    pub fn fee_policy(&self) -> FeePolicy {
        match &self.independent {
            None => FeePolicy::Official,
            Some(i) => FeePolicy::Independent { bp: i.fee_bp },
        }
    }

    pub fn mode(&self) -> PoolMode {
        self.fee_policy().mode()
    }
}

/// The longest pool name taken.
pub const MAX_NAME_LEN: usize = 64;

/// Checks a pool's `--name`: short, plain text, and in independent mode
/// never claiming to be Keystead's official pool (payout plan §4.1).
pub fn check_name(name: &str, mode: PoolMode) -> Result<(), String> {
    if name.trim().is_empty() || name.chars().count() > MAX_NAME_LEN {
        return Err(format!(
            "the pool's name must be 1 to {MAX_NAME_LEN} characters"
        ));
    }
    if name
        .chars()
        .any(|c| c.is_control() || is_bidi_control(c) || is_format_or_separator(c))
    {
        return Err("the pool's name must be plain text".into());
    }
    // Compared without case, spaces or punctuation, so "Keystead-Official"
    // and "KeysteadOfficial" are caught too (review of 445b87e, L2).
    let plain: String = name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if mode == PoolMode::Independent && plain.contains("keysteadofficial") {
        return Err("an independent pool's name can't claim to be Keystead's official pool".into());
    }
    Ok(())
}

/// Bidirectional-override and isolate characters: never in a name a wallet
/// shows (CLAUDE.md security rules).
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

/// Unicode's format characters (general category Cf: zero-width spaces and
/// joiners, the byte-order mark, invisible operators, tags and the like)
/// and the line and paragraph separators: invisible in a name, so they
/// could hide a word from the check above or from a reader (review of
/// 445b87e, L2). The Cf ranges as of Unicode 15.1.
fn is_format_or_separator(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Checks an independent pool's fee address: a KSTD address of `network`,
/// in lowercase, and not the pool's own `pool_address` (when known): the
/// fee must leave the address that holds miners' balances, or
/// reconciliation can't tell them apart (payout plan §4.1). Its lock.
pub fn fee_lock(
    network: Network,
    fee_address: &str,
    pool_address: Option<&str>,
) -> Result<LockHash, String> {
    let hrp = network.params().hrp;
    let lock = address::decode(hrp, fee_address)
        .map(LockHash)
        .map_err(|e| format!("the fee address isn't a {} address: {e}", network.name()))?;
    if fee_address != fee_address.to_ascii_lowercase() {
        return Err("the fee address must be in lowercase".into());
    }
    if let Some(pool) = pool_address {
        let pool = address::decode(hrp, pool).map(LockHash).ok();
        if pool == Some(lock) {
            return Err(
                "the fee address must not be the pool's own --address: the fee has to leave the \
                 address that holds miners' balances"
                    .into(),
            );
        }
    }
    Ok(lock)
}

/// An independent pool's notice (payout plan §4.3), printed at every start
/// and served in its stats.
pub fn independent_notice(fee_bp: u64, fee_address: &str) -> String {
    format!(
        "This is an independent Keystead pool. Keystead does not run, check or back it. The \
         pool's operator holds miners' coins until they are paid, and is responsible for paying \
         them. Pool fee: {}.{:02}% to {fee_address}. Every block still pays the protocol's 0.5% \
         dev fund and 0.5% liquidity-pool outputs, as all Keystead blocks do.",
        fee_bp / 100,
        fee_bp % 100
    )
}

/// The PPLNS reach: twice the block's difficulty (ADR 0099 #1, owner,
/// 2026-10-31).
pub const DEFAULT_WINDOW_FACTOR: u64 = 2;
/// Connections at once, and from one address.
pub const DEFAULT_MAX_CONNECTIONS: usize = 256;
pub const MAX_PER_ADDRESS: usize = 8;
/// A connection idle this long is closed.
const IDLE: Duration = Duration::from_secs(300);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a TLS miner has to finish its handshake (ADR 0118).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Lines and submits a connection may send per second.
const MAX_LINES_PER_SECOND: u32 = 100;
const MAX_SUBMITS_PER_SECOND: u32 = 50;
/// Bad shares in a row before a connection is dropped (stale ones, which a
/// new tip makes of honest work, don't count).
const MAX_BAD_IN_A_ROW: u32 = 64;
/// Connections an address may have dropped for abuse before it is turned
/// away, and for how long.
const STRIKES_BEFORE_BAN: u32 = 3;
const BAN: Duration = Duration::from_secs(600);
/// How often the tip is asked for, and a template remade on the same tip.
const TIP_POLL: Duration = Duration::from_secs(1);
const REFRESH: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(60);
/// How often the PPLNS windows are saved, when they changed: a stop (every
/// payout round stops the pool) or a crash shifts at most this much of the
/// shares' credit (review of the mainnet ASIC lanes, M4).
const WINDOW_SAVE: Duration = Duration::from_secs(10);
/// A saved windows file larger than this isn't read (four lanes at
/// [`MAX_SHARES`] each fit many times over).
const MAX_WINDOWS_FILE: u64 = 64 << 20;

/// The address a connection counts under for limits and bans. The pool
/// listens on IPv6 too (owner, 2026-12-20), where an IPv4 client arrives as
/// `::ffff:a.b.c.d`: it counts as itself. An IPv6 client counts by its
/// /64, which one user (a home, a server) holds whole: one address each
/// would let a single user step around every limit.
pub(crate) fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

/// Where the PPLNS windows are kept, beside the ledger at `ledger`.
pub fn windows_path(ledger: &std::path::Path) -> PathBuf {
    let mut name = ledger.file_stem().unwrap_or_default().to_os_string();
    name.push(".windows.json");
    ledger.with_file_name(name)
}

/// One lane's window as saved: its kept weight and its shares, oldest first.
type WindowCopy = (u8, u128, Vec<(LockHash, u64)>);

/// A plain copy of the windows, taken under their lock: the JSON is built
/// after the lock is released (re-review of M4: building it under the lock
/// stalled every share for as long, every 10 s).
fn copy_windows(windows: &BTreeMap<u8, Window<LockHash>>) -> Vec<WindowCopy> {
    windows
        .iter()
        .map(|(algo, w)| {
            let (keep, shares) = w.parts();
            (*algo, keep, shares.cloned().collect())
        })
        .collect()
}

/// The windows as JSON: per lane its kept weight (decimal text: a u128),
/// its miners once each, and its shares oldest first as [miner, weight].
fn windows_to_json(windows: &[WindowCopy]) -> String {
    let lanes: Vec<serde_json::Value> = windows
        .iter()
        .map(|(algo, keep, shares)| {
            let shares = shares.iter();
            let mut index: BTreeMap<LockHash, usize> = BTreeMap::new();
            let mut miners: Vec<String> = Vec::new();
            let shares: Vec<serde_json::Value> = shares
                .map(|(miner, weight)| {
                    let i = *index.entry(*miner).or_insert_with(|| {
                        miners.push(hex::encode(miner.0));
                        miners.len() - 1
                    });
                    json!([i, weight])
                })
                .collect();
            json!({"algo": algo, "keep": keep.to_string(), "miners": miners, "shares": shares})
        })
        .collect();
    json!({"version": 1, "lanes": lanes}).to_string()
}

/// [`windows_to_json`]'s text back. Our own file, still checked: bounded,
/// typed, every index and weight in range.
fn windows_from_json(text: &str) -> Result<BTreeMap<u8, Window<LockHash>>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if v["version"] != 1 {
        return Err("unknown version".into());
    }
    let mut out = BTreeMap::new();
    for lane in v["lanes"].as_array().ok_or("no lanes")? {
        let algo = lane["algo"]
            .as_u64()
            .and_then(|a| u8::try_from(a).ok())
            .ok_or("bad algo")?;
        let keep: u128 = lane["keep"]
            .as_str()
            .and_then(|k| k.parse().ok())
            .ok_or("bad keep")?;
        let miners: Vec<LockHash> = lane["miners"]
            .as_array()
            .ok_or("no miners")?
            .iter()
            .map(|m| {
                let bytes = hex::decode(m.as_str().ok_or("bad miner")?).map_err(|_| "bad miner")?;
                <[u8; 32]>::try_from(bytes.as_slice())
                    .map(LockHash)
                    .map_err(|_| "bad miner")
            })
            .collect::<Result<_, _>>()?;
        let shares = lane["shares"].as_array().ok_or("no shares")?;
        if shares.len() > MAX_SHARES {
            return Err("too many shares".into());
        }
        let shares = shares
            .iter()
            .map(|s| {
                let miner = s[0]
                    .as_u64()
                    .and_then(|i| miners.get(usize::try_from(i).ok()?))
                    .ok_or("bad share")?;
                let weight = s[1].as_u64().filter(|w| *w > 0).ok_or("bad share")?;
                Ok((*miner, weight))
            })
            .collect::<Result<Vec<_>, &str>>()?;
        if out.insert(algo, Window::restore(keep, shares)).is_some() {
            return Err("a lane twice".into());
        }
    }
    Ok(out)
}
/// How long a lane may go without a template before it is said. The node
/// waits a few seconds for stake votes after nearly every block; only a
/// longer wait is worth a line.
const WAIT_NOTE: Duration = Duration::from_secs(30);
/// Accepted shares the stats count, by age and number per lane.
const RECENT: Duration = Duration::from_secs(600);
const MAX_RECENT_PER_LANE: usize = 200_000;
/// The chain blocks a pool's share of blocks is taken over.
const RECENT_BLOCKS: u64 = 100;
/// About a day of chain blocks (1,440 at the 60-second target; real block
/// times vary, so it is "about a day", not 24 hours).
const DAY_BLOCKS: u64 = 1_440;
/// A stats request: its longest head, and how long a client may take.
const MAX_STATS_REQUEST: usize = 4096;
/// The largest body a registration may carry.
const MAX_REGISTER_BODY: usize = 2048;
/// How far ahead of the pool's clock a signed message's time may be.
const MAX_REGISTER_AHEAD_SECS: u64 = 600;
/// The header a wallet sends its read token in.
const TOKEN_HEADER: &str = "x-keystead-token";
/// One miner registers at most this often.
const REGISTER_EVERY: Duration = Duration::from_secs(60);
/// Registrations taken per minute, at most, from each kind of miner
/// together: each one rewrites the parent ledger file (re-review of part
/// B, M2). The kinds are counted apart so one can't crowd out another: a
/// few addresses re-registering every minute stop neither new miners nor
/// miners the pool owes from linking (second re-review, finding 2).
const MAX_REGISTERS_PER_MINUTE: usize = 30;

/// Who is registering, for the limit above.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum RegisterKind {
    /// Recent shares and no registration yet.
    First,
    /// Registered before, and owed nothing.
    Again,
    /// Owed something, or in a found block, in either ledger.
    Owed,
}

/// When registrations were taken: per miner, and per kind.
#[derive(Default)]
struct RegisterLimits {
    per_miner: HashMap<LockHash, Instant>,
    recent: HashMap<RegisterKind, VecDeque<Instant>>,
}

impl RegisterLimits {
    /// Takes a registration slot for `miner`, of `kind`, at `now`, or says
    /// why not. At most `REGISTER_EVERY` per miner and
    /// `MAX_REGISTERS_PER_MINUTE` per kind, so it holds at most about
    /// three times that many miners at once.
    fn take(&mut self, miner: LockHash, kind: RegisterKind, now: Instant) -> Result<(), String> {
        for times in self.recent.values_mut() {
            while times
                .front()
                .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60))
            {
                times.pop_front();
            }
        }
        self.per_miner
            .retain(|_, t| now.duration_since(*t) < REGISTER_EVERY);
        if self.per_miner.contains_key(&miner) {
            return Err("this address registered less than a minute ago: wait a minute".into());
        }
        let times = self.recent.entry(kind).or_default();
        if times.len() >= MAX_REGISTERS_PER_MINUTE {
            return Err("the pool is taking too many registrations: try again in a minute".into());
        }
        times.push_back(now);
        self.per_miner.insert(miner, now);
        Ok(())
    }
}
const STATS_TIMEOUT: Duration = Duration::from_secs(2);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One miner's connection, for sending it jobs.
struct Session {
    writer: Mutex<TcpStream>,
    algo: Mutex<Option<u8>>,
    /// This session's nonce range: the nonce's top 16 bits.
    prefix: u64,
    seen: Seen,
}

impl Session {
    fn send(&self, line: &str) -> bool {
        let mut w = lock(&self.writer);
        w.write_all(line.as_bytes()).is_ok() && w.write_all(b"\n").is_ok()
    }
}

/// Counters for the operator.
#[derive(Debug, Default)]
pub struct Stats {
    pub shares: AtomicU64,
    pub rejected: AtomicU64,
    pub blocks: AtomicU64,
    /// Real parent blocks (BTC, LTC) the parents' nodes took.
    pub parent_blocks: AtomicU64,
}

/// The pool's published terms, for its stats.
#[derive(Clone, Copy, Debug)]
pub struct Terms {
    /// The smallest payout, in base units (ADR 0099 #2).
    pub threshold: u64,
    /// The port miners connect to (every lane on one port).
    pub stratum_port: u16,
    /// The ASIC lanes' ports, if they are served.
    pub sha256d_port: Option<u16>,
    pub scrypt_port: Option<u16>,
}

/// An accepted share, for the stats: when, its weight, whose, and from
/// which of that address's workers ([`worker_tag`]).
type Recent = VecDeque<(Instant, u64, LockHash, u64)>;

/// A worker name as a number, for counting distinct `address.worker`
/// logins (FNV-1a; any stable hash does, it never leaves the pool).
pub(crate) fn worker_tag(worker: &str) -> u64 {
    worker.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Distinct workers among a lane's recent shares.
fn workers_in(lane: &Recent) -> usize {
    lane.iter()
        .map(|(_, _, m, w)| (*m, *w))
        .collect::<BTreeSet<_>>()
        .len()
}

/// Now, in Unix seconds (0 if the clock is before 1970).
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// An address's record of abuse.
#[derive(Default)]
struct Strikes {
    count: u32,
    banned_until: Option<Instant>,
}

/// A CPU or GPU lane the node gives no template for.
struct LaneWait {
    since: Instant,
    said: bool,
}

/// The pool's state, shared by the job thread and every connection.
pub struct Pool {
    cfg: Config,
    pool_lock: LockHash,
    /// Where a payout plan's fee outputs go.
    funds: Funds,
    chain: Arc<dyn PoolChain>,
    jobs: Mutex<Jobs>,
    windows: Mutex<BTreeMap<u8, Window<LockHash>>>,
    ledger: Mutex<Ledger>,
    engines: Mutex<PowCache>,
    sessions: Mutex<Vec<Arc<Session>>>,
    connections: AtomicUsize,
    per_address: Mutex<HashMap<IpAddr, usize>>,
    strikes: Mutex<HashMap<IpAddr, Strikes>>,
    next_prefix: AtomicU64,
    pub stats: Stats,
    recent: Mutex<BTreeMap<u8, Recent>>,
    started: Instant,
    asic: asic::AsicState,
    parent_ledger: Mutex<crate::parent_ledger::ParentLedger>,
    register_limits: Mutex<RegisterLimits>,
    /// The CPU and GPU lanes the node gives no template for now: since
    /// when, and whether that has been said.
    lane_waits: Mutex<BTreeMap<u8, LaneWait>>,
    /// Held while the pool runs, so `kstd-pool plan` and `paid` can't
    /// change the ledger file under it (its own copy would be saved over
    /// theirs).
    _ledger_lock: Option<std::fs::File>,
}

impl Pool {
    /// A pool for `cfg`, its ledger read back if one was saved. Refused
    /// with a pool address not of this network, a lane the network doesn't
    /// have, an independent pool's terms that don't check out ([`fee_lock`],
    /// [`check_name`], a fee over [`fee::MAX_INDEPENDENT_FEE_BP`]), or a
    /// ledger of the other mode. Mainnet is allowed in either mode (payout
    /// plan §4.1, Q10); the binary requires the mode to be given there.
    pub fn new(cfg: Config, chain: Arc<dyn PoolChain>) -> Result<Arc<Pool>, String> {
        let params = cfg.network.params();
        let mode = cfg.mode();
        if let Some(name) = &cfg.name {
            check_name(name, mode)?;
        }
        let funds = match &cfg.independent {
            None => Funds::official(params),
            Some(i) => {
                FeePolicy::independent(i.fee_bp)?;
                Funds::Independent {
                    operator: fee_lock(cfg.network, &i.fee_address, Some(&cfg.pool_address))?,
                }
            }
        };
        let pool_lock = address::decode(params.hrp, &cfg.pool_address)
            .map(LockHash)
            .map_err(|e| format!("the pool address: {e}"))?;
        // Wallets name the pool by this address in the payout links they
        // sign and take it in lowercase only (second re-review, 7).
        if cfg.pool_address != cfg.pool_address.to_ascii_lowercase() {
            return Err("the pool address must be in lowercase".into());
        }
        if cfg.lanes.is_empty() && cfg.asic_lanes.is_empty() {
            return Err("no algorithm to mine".into());
        }
        for (algo, lane) in &cfg.asic_lanes {
            if *algo != keystead_consensus::multi::SHA256D
                && *algo != keystead_consensus::multi::SCRYPT
            {
                return Err("ASIC lanes are SHA-256d and Scrypt only".into());
            }
            if cfg.lanes.contains_key(algo) {
                return Err("an algorithm can be a KSTD lane or an ASIC lane, not both".into());
            }
            if lane.min.0 == 0 || lane.min > lane.start || lane.start > lane.max {
                return Err("an ASIC lane's difficulties must be min <= start <= max".into());
            }
            // Mainnet's ASIC lanes are standalone, KSTD only (owner,
            // 2026-12-20): a backstop behind kstd-pool's own refusal (review
            // of the mainnet ASIC lanes, L3).
            if cfg.network == Network::Mainnet && lane.parent.is_some() {
                return Err(
                    "on mainnet the ASIC lanes use a standalone parent: no BTC or LTC \
                     parent"
                        .into(),
                );
            }
            // Shares are never easier than the lane's limit: a vardiff floor
            // below it would tell a machine a difficulty its honest shares
            // then fail (review of the mainnet ASIC lanes, L1).
            let limit = params
                .pow_limits
                .get(usize::from(*algo))
                .and_then(|b| compact_to_target(*b))
                .ok_or("an ASIC lane's algorithm has no limit")?;
            if lane.min.target() > limit {
                let scrypt = *algo == keystead_consensus::multi::SCRYPT;
                return Err(format!(
                    "the {} ASIC lane's lowest difficulty ({}, a 1,024th of its start) is below \
                     what the network takes as a share: start it higher",
                    keystead_consensus::multi::algo_name(*algo).unwrap_or("?"),
                    lane.min.to_json(scrypt)
                ));
            }
        }
        for (algo, diff) in &cfg.lanes {
            if usize::from(*algo) >= params.pow_limits.len() || *diff == 0 {
                return Err("a lane is unknown or has no share difficulty".into());
            }
        }
        let ledger_lock = match &cfg.ledger_path {
            Some(path) => Some(ledger::lock_file(path)?),
            None => None,
        };
        let ledger = match &cfg.ledger_path {
            Some(path) if path.exists() => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| format!("couldn't read the ledger: {e}"))?;
                Ledger::from_json_as(&text, mode)?
            }
            _ => Ledger::new(mode),
        };
        let parent_ledger = match &cfg.ledger_path {
            Some(path) => {
                let p = crate::parent_ledger::path_beside(path);
                if p.exists() {
                    let text = std::fs::read_to_string(&p)
                        .map_err(|e| format!("couldn't read the parent ledger: {e}"))?;
                    crate::parent_ledger::ParentLedger::from_json_as(&text, mode)?
                } else {
                    crate::parent_ledger::ParentLedger::new(mode)
                }
            }
            None => crate::parent_ledger::ParentLedger::new(mode),
        };
        // Each ledger is the configured mode's (`from_json_as` refuses the
        // other's; a new one is made in it): checked once more here, since
        // every split recorded later assumes it (review of 445b87e, M3).
        if ledger.mode != mode || parent_ledger.mode != mode {
            return Err(format!(
                "the ledgers are {} and {}, but the pool is {}: a pool never switches mode \
                 mid-ledger",
                ledger.mode.name(),
                parent_ledger.mode.name(),
                mode.name()
            ));
        }
        let mut windows: BTreeMap<u8, Window<LockHash>> = cfg
            .lanes
            .keys()
            .chain(cfg.asic_lanes.keys())
            .map(|a| (*a, Window::new(1)))
            .collect();
        // The windows a stop left (M4): each configured lane takes its own
        // back. A file that can't be read is set aside and said, never
        // silently dropped, and the pool starts with empty windows.
        if let Some(path) = &cfg.ledger_path {
            let wpath = windows_path(path);
            if wpath.exists() {
                let read = std::fs::File::open(&wpath)
                    .and_then(|f| {
                        let mut text = String::new();
                        f.take(MAX_WINDOWS_FILE + 1).read_to_string(&mut text)?;
                        Ok(text)
                    })
                    .map_err(|e| e.to_string())
                    .and_then(|text| {
                        if text.len() as u64 > MAX_WINDOWS_FILE {
                            Err("too large".to_string())
                        } else {
                            windows_from_json(&text)
                        }
                    });
                match read {
                    Ok(saved) => {
                        let mut shares = 0;
                        for (algo, w) in saved {
                            if let Some(slot) = windows.get_mut(&algo) {
                                shares += w.len();
                                *slot = w;
                            }
                        }
                        eprintln!("kstd-pool: carried {shares} shares over from the last run");
                    }
                    Err(e) => {
                        let aside = wpath.with_extension("json.unreadable");
                        let _ = std::fs::rename(&wpath, &aside);
                        eprintln!(
                            "kstd-pool: couldn't read the saved PPLNS windows ({e}); set aside as \
                             {}, starting with empty windows",
                            aside.display()
                        );
                    }
                }
            }
        }
        Ok(Arc::new(Pool {
            pool_lock,
            funds,
            chain,
            jobs: Mutex::new(Jobs::default()),
            windows: Mutex::new(windows),
            ledger: Mutex::new(ledger),
            engines: Mutex::new(PowCache::with_capacity(2, 2)),
            sessions: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
            per_address: Mutex::new(HashMap::new()),
            strikes: Mutex::new(HashMap::new()),
            next_prefix: AtomicU64::new(1),
            stats: Stats::default(),
            recent: Mutex::new(BTreeMap::new()),
            started: Instant::now(),
            asic: asic::AsicState::default(),
            parent_ledger: Mutex::new(parent_ledger),
            register_limits: Mutex::new(RegisterLimits::default()),
            lane_waits: Mutex::new(BTreeMap::new()),
            _ledger_lock: ledger_lock,
            cfg,
        }))
    }

    fn limit(&self, algo: u8) -> U256 {
        compact_to_target(self.cfg.network.params().pow_limits[usize::from(algo)])
            .unwrap_or(U256::MAX)
    }

    /// New jobs for every lane on the current tip; returned to be sent.
    ///
    /// A lane the node gives no template for (waiting for stake votes on a
    /// new tip, say) has its jobs on older tips retired: a block found on
    /// one could only be refused, so its shares are stale rather than
    /// credited as found blocks that never land (2026-11-28: 28 such
    /// blocks in under an hour). A wait longer than [`WAIT_NOTE`] is said,
    /// and so is its end.
    pub fn refresh_jobs(&self) -> Vec<Arc<Job>> {
        let tip = self.chain.tip().ok().map(|(tip, _)| tip);
        let mut made = Vec::new();
        for (algo, diff) in &self.cfg.lanes {
            let (block, height) = match self.chain.template(&self.cfg.pool_address, *algo) {
                Ok(t) => t,
                Err(e) => {
                    if let Some(tip) = &tip {
                        lock(&self.jobs).retire(*algo, tip);
                    }
                    self.lane_waiting(*algo, &e);
                    continue;
                }
            };
            self.lane_back(*algo);
            let limit = self.limit(*algo);
            let share_target = limit / U256::from(*diff);
            let id = lock(&self.jobs).next_id();
            let Ok(job) = Job::new(id, block, height, self.pool_lock, share_target, limit) else {
                continue;
            };
            // Keep enough shares for the block's window, with room to spare.
            let reach = u128::from(job.block_weight) * u128::from(self.cfg.window_factor.max(1));
            if reach / u128::from(job.share_weight.max(1)) > MAX_SHARES as u128 {
                // The window would hold fewer shares than its reach needs:
                // a block would pay a shorter window (review M9). Said; the
                // share difficulty should be raised (vardiff is later).
                eprintln!(
                    "kstd-pool: the {} lane's share difficulty is too low for its window; raise it",
                    keystead_consensus::multi::algo_name(*algo).unwrap_or("?")
                );
            }
            if let Some(w) = lock(&self.windows).get_mut(algo) {
                w.keep_at_least(reach.saturating_mul(2));
            }
            made.push(lock(&self.jobs).add(job));
        }
        made
    }

    /// `algo`'s lane got no template: `why`, the node's answer. Said once,
    /// when the wait passes [`WAIT_NOTE`].
    fn lane_waiting(&self, algo: u8, why: &str) {
        let mut waits = lock(&self.lane_waits);
        let wait = waits.entry(algo).or_insert_with(|| LaneWait {
            since: Instant::now(),
            said: false,
        });
        if !wait.said && wait.since.elapsed() >= WAIT_NOTE {
            wait.said = true;
            eprintln!(
                "kstd-pool: {} lane: no KSTD job for {} s: the node said: {why}; \
                 its miners' shares on older jobs are stale until it gives one",
                lane_name(algo),
                wait.since.elapsed().as_secs()
            );
        }
    }

    /// `algo`'s lane has a template again; a wait that was said is ended.
    fn lane_back(&self, algo: u8) {
        if let Some(wait) = lock(&self.lane_waits).remove(&algo) {
            if wait.said {
                eprintln!(
                    "kstd-pool: {} lane: KSTD jobs back after {} s",
                    lane_name(algo),
                    wait.since.elapsed().as_secs()
                );
            }
        }
    }

    /// Takes a share from `miner` in the session with nonce `prefix` and
    /// duplicate record `seen`. `Ok(true)` when it was also a block.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_share(
        &self,
        miner: LockHash,
        worker: u64,
        algo: u8,
        job_id: &str,
        nonce: u64,
        mix: Option<[u8; 32]>,
        prefix: u64,
        seen: &Seen,
    ) -> Result<bool, ShareError> {
        let result = self.share(miner, worker, algo, job_id, nonce, mix, prefix, seen);
        match &result {
            Ok(_) => self.stats.shares.fetch_add(1, Ordering::Relaxed),
            Err(_) => self.stats.rejected.fetch_add(1, Ordering::Relaxed),
        };
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn share(
        &self,
        miner: LockHash,
        worker: u64,
        algo: u8,
        job_id: &str,
        nonce: u64,
        mix: Option<[u8; 32]>,
        prefix: u64,
        seen: &Seen,
    ) -> Result<bool, ShareError> {
        if nonce >> PREFIX_SHIFT != prefix {
            return Err(ShareError::OutOfRange);
        }
        let job = lock(&self.jobs)
            .get(algo, job_id)
            .ok_or(ShareError::Stale)?;
        // Before any hashing: a repeated share costs nothing.
        seen.insert(job_id, nonce, mix, |id| {
            lock(&self.jobs).get(algo, id).is_some()
        })?;
        let accepted = share::check(&job, nonce, mix, &self.engines)?;
        let credits = {
            let mut windows = lock(&self.windows);
            let w = windows.get_mut(&algo).ok_or(ShareError::Stale)?;
            w.push(miner, job.share_weight);
            let mut recent = lock(&self.recent);
            let lane = recent.entry(algo).or_default();
            lane.push_back((Instant::now(), job.share_weight, miner, worker));
            if lane.len() > MAX_RECENT_PER_LANE {
                lane.pop_front();
            }
            drop(recent);
            accepted.block.then(|| {
                w.credits(u128::from(job.block_weight) * u128::from(self.cfg.window_factor.max(1)))
            })
        };
        let Some(credits) = credits else {
            return Ok(false);
        };
        let mut block = job.block.clone();
        block.header = accepted.header;
        // Recorded whether or not the node answered: a call that timed out
        // may still have been taken (review M5); settling orphans it at
        // maturity if the chain doesn't have it.
        // Said either way: a refusal is otherwise invisible, the block only
        // orphaned at maturity (2026-11-28).
        let taken = match self.chain.submit(&block) {
            Ok(()) => {
                eprintln!(
                    "kstd-pool: {} lane: found a KSTD block at height {}",
                    lane_name(algo),
                    job.height
                );
                true
            }
            Err(e) => {
                eprintln!(
                    "kstd-pool: {} lane: the node didn't take a KSTD block at height {}: {e}",
                    lane_name(algo),
                    job.height
                );
                false
            }
        };
        let weights: Vec<(LockHash, u64)> = credits.into_iter().collect();
        let split = self.cfg.fee_policy().split(job.reward, &weights);
        {
            let mut ledger = lock(&self.ledger);
            record_found(&mut ledger, block.id(), job.height, algo, job.reward, split);
            ledger.stamp(&block.id(), unix_now());
            self.save(&ledger);
        }
        if taken {
            self.stats.blocks.fetch_add(1, Ordering::Relaxed);
        }
        Ok(taken)
    }

    /// Credits matured blocks and orphans lost ones. The chain is asked
    /// first, and the ledger locked only to apply the answers (review M8).
    pub fn settle(&self) -> Result<(), String> {
        let maturity = self.cfg.network.params().coinbase_maturity;
        let snapshot = lock(&self.ledger).clone();
        let answers = snapshot.ask(&View(&*self.chain), maturity)?;
        let mut ledger = lock(&self.ledger);
        ledger.apply(&answers);
        self.save(&ledger);
        Ok(())
    }

    /// What should be paid now (unsigned), to miners owed at least
    /// `threshold` and to the consensus fund addresses (the official pool)
    /// or the operator's fee address (an independent pool).
    pub fn payout_plan(&self, threshold: u64) -> PayoutPlan {
        lock(&self.ledger).payout_plan(threshold, self.funds)
    }

    /// An independent pool's notice (payout plan §4.3); `None` for the
    /// official pool.
    pub fn notice(&self) -> Option<String> {
        self.cfg
            .independent
            .as_ref()
            .map(|i| independent_notice(i.fee_bp, &i.fee_address))
    }

    pub fn ledger(&self) -> Ledger {
        lock(&self.ledger).clone()
    }

    /// The parent coins' ledger (BTC, LTC), as it stands.
    pub fn parent_ledger(&self) -> crate::parent_ledger::ParentLedger {
        lock(&self.parent_ledger).clone()
    }

    /// Settles the real parents' pending blocks now (also done every
    /// minute while the pool runs).
    pub fn settle_parent_blocks(&self) {
        self.settle_parents();
    }

    /// Saves the PPLNS windows beside the ledger (new file, flushed,
    /// renamed over the old), so a stop doesn't reset them (M4).
    pub fn save_windows(&self) -> std::io::Result<()> {
        let Some(path) = &self.cfg.ledger_path else {
            return Ok(());
        };
        let copy = copy_windows(&lock(&self.windows));
        let text = windows_to_json(&copy);
        let path = windows_path(path);
        let tmp = path.with_extension("tmp");
        // Never through a link: a stale temp file (or a planted link) is
        // removed, and the new one must not exist yet (re-review of the
        // mainnet pool script: a link could aim the write at the key).
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    }

    /// [`Pool::save_windows`] if any window changed since `last`.
    fn save_windows_if_changed(&self, last: &mut Vec<(u8, crate::pplns::Fingerprint)>) {
        let now: Vec<_> = lock(&self.windows)
            .iter()
            .map(|(a, w)| (*a, w.fingerprint()))
            .collect();
        if now == *last {
            return;
        }
        match self.save_windows() {
            Ok(()) => *last = now,
            Err(e) => eprintln!("kstd-pool: couldn't save the PPLNS windows: {e}"),
        }
    }

    fn save_parents(&self, ledger: &crate::parent_ledger::ParentLedger) {
        let Some(path) = &self.cfg.ledger_path else {
            return;
        };
        if let Err(e) = ledger.save(&crate::parent_ledger::path_beside(path)) {
            eprintln!("kstd-pool: couldn't save the parent ledger: {e}");
        }
    }

    /// Saved (a new file, flushed, renamed over the old); a failure is
    /// said, never silent.
    fn save(&self, ledger: &Ledger) {
        let Some(path) = &self.cfg.ledger_path else {
            return;
        };
        if let Err(e) = ledger.save(path) {
            eprintln!("kstd-pool: couldn't save the ledger: {e}");
        }
    }

    /// What the wallet's pool list shows, as JSON: each lane's power from
    /// the shares accepted in the last 10 minutes, the miners who sent
    /// them, the pool's share of the last 100 blocks (its found blocks not
    /// orphaned), and the terms. `null` where a figure can't be had.
    pub fn stats_json(&self, terms: Terms) -> serde_json::Value {
        let now = Instant::now();
        let seconds = now
            .duration_since(self.started)
            .min(RECENT)
            .as_secs()
            .max(1);
        let mut miners = BTreeSet::new();
        let mut lanes = Vec::new();
        {
            let mut recent = lock(&self.recent);
            for algo in self.cfg.lanes.keys() {
                let lane = recent.entry(*algo).or_default();
                while lane
                    .front()
                    .is_some_and(|(t, ..)| now.duration_since(*t) > RECENT)
                {
                    lane.pop_front();
                }
                let work: u128 = lane.iter().map(|(_, w, ..)| u128::from(*w)).sum();
                miners.extend(lane.iter().map(|(_, _, m, _)| *m));
                // A share of weight w took about w × 2^256 / limit tries.
                let per_unit = U256::MAX / self.limit(*algo).max(U256::one());
                let tries = U256::from(work)
                    .checked_mul(per_unit)
                    .map(|t| t / U256::from(seconds))
                    .unwrap_or(U256::MAX);
                lanes.push(json!({
                    "algo": keystead_consensus::multi::algo_name(*algo),
                    "hashes_per_second": u64::try_from(tries.min(U256::from(u64::MAX))).unwrap_or(u64::MAX),
                    "workers": workers_in(lane),
                }));
            }
        }
        lanes.extend(self.asic_stats(&terms, seconds, &mut miners));
        let tip = self.chain.tip().ok().map(|(_, tip)| tip);
        let (recent_blocks, blocks_last_day, last_block_secs) = {
            let ledger = lock(&self.ledger);
            (
                tip.map(|tip| found_among(&ledger, tip, RECENT_BLOCKS)),
                tip.map(|tip| found_among(&ledger, tip, DAY_BLOCKS)),
                ledger.last_found_at(),
            )
        };
        json!({
            "network": self.cfg.network.name(),
            // Which pool this is: a miner's signed payout addresses name it,
            // so they can't be taken to another pool (re-review, L3).
            "pool_address": self.cfg.pool_address,
            "name": self.cfg.name,
            "mode": self.cfg.mode().name(),
            "official": self.cfg.mode() == PoolMode::Official,
            "notice": self.notice(),
            "fee_bp": self.cfg.fee_policy().fee_bp(),
            "min_payout": terms.threshold,
            "payout_every_secs": ledger::payout_every_secs(self.cfg.network),
            "stratum_port": terms.stratum_port,
            "miners": miners.len(),
            "recent_blocks": recent_blocks,
            // The same count over about a day of blocks (the public API's
            // `blocks_24h`).
            "blocks_last_day": blocks_last_day,
            // When it last found a KSTD block (not orphaned), Unix seconds.
            "last_block_secs": last_block_secs,
            "lanes": lanes,
        })
    }

    /// What the pool holds for the miner paid at `miner`, as JSON, in base
    /// units of each coin: `maturing` (its part of found blocks not yet
    /// mature), `owed` (matured, unpaid) and `in_payout` (in a payout made
    /// and not yet recorded as paid). KSTD always; with `parents` (the
    /// caller showed the miner's read token), also each parent coin the
    /// pool mines or has a record in, with whether the miner gave an
    /// address on that chain. Never the address itself.
    pub fn miner_json(&self, miner: LockHash, parents: bool) -> serde_json::Value {
        use crate::parent_chain::ParentCoin;
        use crate::parent_ledger::{ParentState, Payee};
        let add = |a: u64, b: u64| a.saturating_add(b);
        let kstd = {
            let ledger = lock(&self.ledger);
            let maturing = ledger
                .blocks
                .iter()
                .filter(|b| b.state == ledger::BlockState::Pending)
                .filter_map(|b| b.miners.get(&miner).copied())
                .fold(0, add);
            let owed = ledger.balances.get(&miner).copied().unwrap_or(0);
            let in_payout = ledger
                .reserved
                .values()
                .flat_map(|p| p.miners.iter())
                .filter(|o| o.to == miner)
                .map(|o| o.amount)
                .fold(0, add);
            json!({"maturing": maturing, "owed": owed, "in_payout": in_payout})
        };
        if !parents {
            return json!({"network": self.cfg.network.name(), "kstd": kstd, "parents": null});
        }
        let key = hex::encode(miner.0);
        let book = lock(&self.parent_ledger);
        let mut coins: BTreeSet<ParentCoin> = self
            .cfg
            .asic_lanes
            .values()
            .filter_map(|lane| lane.parent.as_ref().map(|p| p.rpc.coin))
            .collect();
        coins.extend(book.blocks.iter().map(|b| b.coin));
        coins.extend(book.balances.keys().copied());
        let parents: Vec<serde_json::Value> = coins
            .into_iter()
            .map(|coin| {
                let maturing = book
                    .blocks
                    .iter()
                    .filter(|b| b.coin == coin && b.state == ParentState::Pending)
                    .filter_map(|b| b.miners.get(&key).copied())
                    .fold(0, add);
                let owed = book
                    .balances
                    .get(&coin)
                    .and_then(|b| b.get(&key))
                    .copied()
                    .unwrap_or(0);
                let in_payout = book
                    .plans
                    .values()
                    .filter(|p| p.coin == coin)
                    .flat_map(|p| p.outputs.iter())
                    .filter(|o| o.payee == Payee::Miner(key.clone()))
                    .map(|o| o.amount)
                    .fold(0, add);
                let address_set = book
                    .addresses
                    .get(&coin)
                    .is_some_and(|a| a.contains_key(&key));
                json!({
                    "coin": coin.ticker().to_ascii_lowercase(),
                    "maturing": maturing,
                    "owed": owed,
                    "in_payout": in_payout,
                    "address_set": address_set,
                })
            })
            .collect();
        json!({"network": self.cfg.network.name(), "kstd": kstd, "parents": parents})
    }

    /// Records the payout addresses in a miner's signed message (`POST
    /// /miner/<address>/addresses`, body `{"btc", "ltc", "time",
    /// "signature"}`), returning a new read token for their parent coins'
    /// figures. Refused, changing nothing, unless the signature is by
    /// `miner`'s key over exactly these addresses and time, each address is
    /// on its coin's chain for this network, and the time is later than the
    /// miner's last message and not far ahead of `now`.
    pub fn register_addresses(
        &self,
        miner_text: &str,
        body: &[u8],
        now: u64,
    ) -> Result<String, String> {
        use crate::parent_chain::ParentCoin;
        // Nothing is paid in BTC or LTC on mainnet: no address is taken
        // for it (review of the mainnet ASIC lanes, L2).
        if self.cfg.network == Network::Mainnet {
            return Err(
                "the pool pays KSTD only on mainnet: no BTC or LTC address is taken".into(),
            );
        }
        let hrp = self.cfg.network.params().hrp;
        let miner = LockHash(
            address::decode(hrp, miner_text).map_err(|_| "not a KSTD address of this network")?,
        );
        let v: serde_json::Value =
            serde_json::from_slice(body).map_err(|_| "the request isn't JSON")?;
        let text = |name: &str| -> Result<Option<String>, String> {
            match v.get(name) {
                None | Some(serde_json::Value::Null) => Ok(None),
                Some(serde_json::Value::String(s)) if !s.is_empty() && s.len() <= 100 => {
                    Ok(Some(s.clone()))
                }
                _ => Err(format!("{name} must be an address or null")),
            }
        };
        let btc = text("btc")?;
        let ltc = text("ltc")?;
        let time = v
            .get("time")
            .and_then(|t| t.as_u64())
            .ok_or("time must be a whole number of seconds")?;
        let signature = v
            .get("signature")
            .and_then(|s| s.as_str())
            .filter(|s| s.len() <= 1_000)
            .ok_or("signature is needed")?;
        if time > now.saturating_add(MAX_REGISTER_AHEAD_SECS) {
            return Err("the message's time is ahead of the pool's clock".into());
        }
        for (coin, address) in [(ParentCoin::Btc, &btc), (ParentCoin::Ltc, &ltc)] {
            if let Some(a) = address {
                coin.payout_script(self.cfg.network, a)
                    .map_err(|e| format!("{} address: {e}", coin.ticker()))?;
            }
        }
        let message = keystead_wallet_core::message::pool_payout_addresses(
            self.cfg.network.name(),
            &self.cfg.pool_address,
            miner_text,
            btc.as_deref(),
            ltc.as_deref(),
            time,
        );
        if !keystead_wallet_core::message::verify(
            self.cfg.network.params().magic,
            &miner,
            &message,
            signature,
        ) {
            return Err(
                "the signature isn't by this KSTD address's key over these addresses".into(),
            );
        }
        // Only miners the pool knows (shares in the last ten minutes, or
        // anything in either ledger), and not too often: a registration
        // rewrites the parent ledger, and throwaway keys must not fill its
        // record of registrations (re-review of part B, M2).
        let kind = self
            .register_kind(&miner)
            .ok_or("the pool has no shares or balance from this address yet: mine first")?;
        // An old message (a replay, say) is refused before it takes a slot,
        // so it can't use up the miner's minute (second re-review, 1).
        if lock(&self.parent_ledger)
            .registered
            .get(&hex::encode(miner.0))
            .is_some_and(|r| r.time >= time)
        {
            return Err(crate::parent_ledger::ParentLedgerError::StaleRegistration.to_string());
        }
        lock(&self.register_limits).take(miner, kind, Instant::now())?;
        let mut token = [0u8; 32];
        getrandom::getrandom(&mut token).map_err(|_| "no randomness for a token")?;
        let token = hex::encode(token);
        let mut book = lock(&self.parent_ledger);
        let before = book.clone();
        book.register(
            miner,
            time,
            &[(ParentCoin::Btc, btc), (ParentCoin::Ltc, ltc)],
            token_hash(&token),
        )
        .map_err(|e| e.to_string())?;
        // Not taken unless saved: a token the wallet keeps must still work
        // after a restart.
        if let Some(path) = &self.cfg.ledger_path {
            if let Err(e) = book.save(&crate::parent_ledger::path_beside(path)) {
                *book = before;
                eprintln!("kstd-pool: couldn't save the parent ledger: {e}");
                return Err("the pool couldn't save it: try again later".into());
            }
        }
        Ok(json!({ "token": token }).to_string())
    }

    /// What kind of miner `miner` is to the pool, for registering: `None`
    /// for one it doesn't know (no shares in the last ten minutes on any
    /// lane, nothing in the KSTD or parent ledger, never registered).
    fn register_kind(&self, miner: &LockHash) -> Option<RegisterKind> {
        {
            let ledger = lock(&self.ledger);
            if ledger.balances.contains_key(miner)
                || ledger.blocks.iter().any(|b| b.miners.contains_key(miner))
            {
                return Some(RegisterKind::Owed);
            }
        }
        let key = hex::encode(miner.0);
        {
            let book = lock(&self.parent_ledger);
            if book.balances.values().any(|b| b.contains_key(&key))
                || book.blocks.iter().any(|b| b.miners.contains_key(&key))
            {
                return Some(RegisterKind::Owed);
            }
            if book.registered.contains_key(&key) {
                return Some(RegisterKind::Again);
            }
        }
        let now = Instant::now();
        // ASIC lanes record their shares here too.
        let recent = lock(&self.recent).values().any(|lane| {
            lane.iter()
                .any(|(t, _, m, _)| m == miner && now.duration_since(*t) <= RECENT)
        });
        recent.then_some(RegisterKind::First)
    }

    /// The answer to one request (its head, and body for a POST): the
    /// status and body sent back.
    fn stats_answer(&self, head: &[u8], body: &[u8], terms: Terms) -> (&'static str, String) {
        let not_found = ("404 Not Found", String::from("{}"));
        let Ok(head) = std::str::from_utf8(head) else {
            return not_found;
        };
        let mut lines = head.split("\r\n");
        let first = lines.next().unwrap_or_default();
        let mut parts = first.split(' ');
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return not_found;
        };
        if method == "GET" && path == "/stats" {
            return ("200 OK", self.stats_json(terms).to_string());
        }
        let Some(rest) = path.strip_prefix("/miner/") else {
            return not_found;
        };
        let (text, registering) = match rest.strip_suffix("/addresses") {
            Some(text) => (text, true),
            None => (rest, false),
        };
        // A KSTD address is lowercase bech32m, far under 128 characters.
        if text.is_empty()
            || text.len() > 128
            || !text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return not_found;
        }
        let Ok(miner) = address::decode(self.cfg.network.params().hrp, text) else {
            return not_found;
        };
        let miner = LockHash(miner);
        match (method, registering) {
            ("GET", false) => {
                let shown = lines
                    .filter_map(|l| l.split_once(':'))
                    .find(|(name, _)| name.trim().eq_ignore_ascii_case(TOKEN_HEADER))
                    .map(|(_, value)| value.trim())
                    .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
                    .is_some_and(|t| {
                        lock(&self.parent_ledger).token_matches(&miner, &token_hash(t))
                    });
                ("200 OK", self.miner_json(miner, shown).to_string())
            }
            ("POST", true) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                match self.register_addresses(text, body, now) {
                    Ok(answer) => ("200 OK", answer),
                    Err(e) => ("400 Bad Request", json!({ "error": e }).to_string()),
                }
            }
            _ => not_found,
        }
    }

    /// Answers `GET /stats`, `GET /miner/<address>` and `POST
    /// /miner/<address>/addresses` on `listener` until the process ends, one
    /// request at a time: a request's head and body are bounded and timed,
    /// and anything else gets a 404. Only a registration changes anything
    /// (a miner's own signed payout addresses), and it is rate-limited.
    pub fn serve_stats(self: &Arc<Self>, listener: TcpListener, terms: Terms) {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            if stream.set_read_timeout(Some(STATS_TIMEOUT)).is_err()
                || stream.set_write_timeout(Some(STATS_TIMEOUT)).is_err()
            {
                continue;
            }
            // One deadline for the whole request, not per read: a client
            // trickling bytes can't hold the only handler (review M2).
            let deadline = Instant::now() + STATS_TIMEOUT;
            let mut head = Vec::new();
            let mut buf = [0u8; 512];
            while head.len() < MAX_STATS_REQUEST && !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
                    break;
                }
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }
            // A body (a registration's) follows the head: read exactly its
            // stated length, bounded, within the same deadline.
            let (head, mut body) = match head.windows(4).position(|w| w == b"\r\n\r\n") {
                Some(end) => (head[..end].to_vec(), head[end + 4..].to_vec()),
                None => (head, Vec::new()),
            };
            let length = std::str::from_utf8(&head)
                .ok()
                .and_then(|h| {
                    h.split("\r\n")
                        .filter_map(|l| l.split_once(':'))
                        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let (status, answer) = if length > MAX_REGISTER_BODY {
                ("413 Payload Too Large", String::from("{}"))
            } else {
                while body.len() < length {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
                        break;
                    }
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => body.extend_from_slice(&buf[..n]),
                    }
                }
                body.truncate(length);
                self.stats_answer(&head, &body, terms)
            };
            let body = answer;
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }

    /// Sends the jobs to the sessions mining their algorithms, outside the
    /// sessions lock (review H3c); sessions that can't be written to go.
    fn broadcast(&self, jobs: &[Arc<Job>], clean: bool) {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).clone();
        let mut dead = Vec::new();
        for s in sessions {
            let algo = *lock(&s.algo);
            if let Some(job) = jobs.iter().find(|j| Some(j.algo) == algo) {
                if !s.send(&notice(job, clean)) {
                    dead.push(s);
                }
            }
        }
        if !dead.is_empty() {
            lock(&self.sessions).retain(|s| !dead.iter().any(|d| Arc::ptr_eq(s, d)));
        }
    }

    /// Follows the tip, remaking jobs on a new tip (clean) or every 30
    /// seconds, and settles the ledger every minute. Runs until the process
    /// ends.
    pub fn run_jobs(self: &Arc<Self>) {
        let mut last_tip: Option<Hash256> = None;
        let mut last_refresh = Instant::now() - REFRESH;
        let mut last_settle = Instant::now();
        let mut last_windows = Vec::new();
        let mut last_window_save = Instant::now();
        loop {
            if let Ok((tip, _)) = self.chain.tip() {
                let new_tip = last_tip != Some(tip);
                // A real parent's new block makes the ASIC lanes' jobs stale
                // for that parent, as a new KSTD tip does for KSTD.
                let parent_moved = self.asic_parent_moved();
                if new_tip || parent_moved || last_refresh.elapsed() >= REFRESH {
                    let jobs = self.refresh_jobs();
                    let (asic_jobs, switched) = self.refresh_asic_jobs();
                    if !jobs.is_empty() || !asic_jobs.is_empty() {
                        self.broadcast(&jobs, new_tip);
                        self.broadcast_asic(&asic_jobs, new_tip || parent_moved || switched);
                        last_tip = Some(tip);
                        last_refresh = Instant::now();
                    }
                }
            }
            if last_settle.elapsed() >= SETTLE {
                if let Err(e) = self.settle() {
                    eprintln!("kstd-pool: couldn't settle the ledger: {e}");
                }
                self.settle_parents();
                last_settle = Instant::now();
            }
            if last_window_save.elapsed() >= WINDOW_SAVE {
                self.save_windows_if_changed(&mut last_windows);
                last_window_save = Instant::now();
            }
            std::thread::sleep(TIP_POLL);
        }
    }

    fn banned(&self, ip: IpAddr) -> bool {
        let ip = client_key(ip);
        let mut strikes = lock(&self.strikes);
        match strikes.get(&ip).and_then(|s| s.banned_until) {
            Some(until) if Instant::now() < until => true,
            Some(_) => {
                strikes.remove(&ip);
                false
            }
            None => false,
        }
    }

    fn strike(&self, ip: IpAddr) {
        let ip = client_key(ip);
        let mut strikes = lock(&self.strikes);
        let s = strikes.entry(ip).or_default();
        s.count += 1;
        if s.count >= STRIKES_BEFORE_BAN {
            s.banned_until = Some(Instant::now() + BAN);
            s.count = 0;
        }
    }

    /// Accepts miners on `listener` until the process ends.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) {
        self.accept(listener, None);
    }

    /// As [`Self::serve`], each connection TLS with `tls`'s key (ADR 0118).
    /// TLS ends here and the miner's lines go to the same handler as a
    /// plain connection's, with the miner's own address for its limits.
    pub fn serve_tls(self: &Arc<Self>, listener: TcpListener, tls: Arc<rustls::ServerConfig>) {
        self.accept(listener, Some(tls));
    }

    fn accept(self: &Arc<Self>, listener: TcpListener, tls: Option<Arc<rustls::ServerConfig>>) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let Ok(ip) = stream.peer_addr().map(|a| client_key(a.ip())) else {
                continue;
            };
            if self.banned(ip)
                || self.connections.load(Ordering::SeqCst) >= self.cfg.max_connections
            {
                continue;
            }
            {
                let mut per = lock(&self.per_address);
                let n = per.entry(ip).or_insert(0);
                if *n >= MAX_PER_ADDRESS {
                    continue;
                }
                *n += 1;
            }
            self.connections.fetch_add(1, Ordering::SeqCst);
            let pool = Arc::clone(self);
            let tls = tls.clone();
            std::thread::spawn(move || {
                let _ = match tls {
                    Some(config) => pool.handle_tls(stream, ip, config),
                    None => pool.handle(stream, ip),
                };
                pool.connections.fetch_sub(1, Ordering::SeqCst);
                let mut per = lock(&pool.per_address);
                if let Some(n) = per.get_mut(&ip) {
                    *n -= 1;
                    if *n == 0 {
                        per.remove(&ip);
                    }
                }
            });
        }
    }

    /// A TLS connection: the handshake here, within [`HANDSHAKE_TIMEOUT`];
    /// then decryption in a relay thread and the miner's lines in
    /// [`Self::handle`] through a loopback socket, with the miner's own
    /// address. A failed handshake (garbage, a plain client, another
    /// protocol) counts as a strike, as a bad line does; either side
    /// closing ends both.
    fn handle_tls(
        self: &Arc<Self>,
        stream: TcpStream,
        ip: IpAddr,
        config: Arc<rustls::ServerConfig>,
    ) -> std::io::Result<()> {
        use keystead_common::relay;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let connection = rustls::ServerConnection::new(config).map_err(std::io::Error::other)?;
        let mut tls = rustls::StreamOwned::new(connection, stream);
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        while tls.conn.is_handshaking() {
            let left = deadline.saturating_duration_since(Instant::now());
            let step = if left.is_zero() {
                Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
            } else {
                tls.sock
                    .set_read_timeout(Some(left))
                    .and_then(|()| tls.conn.complete_io(&mut tls.sock).map(|_| ()))
            };
            if let Err(e) = step {
                let _ = tls.sock.shutdown(std::net::Shutdown::Both);
                self.strike(ip);
                return Err(e);
            }
        }
        tls.sock.set_read_timeout(Some(relay::POLL))?;
        let (ours, theirs) = relay::local_pair()?;
        let relaying = std::thread::spawn(move || relay::relay(tls, theirs));
        let result = self.handle(ours, ip);
        let _ = relaying.join();
        result
    }

    /// One miner's connection, to its end. The session is removed and its
    /// socket shut however the connection ends (review H3b).
    pub fn handle(self: &Arc<Self>, stream: TcpStream, ip: IpAddr) -> std::io::Result<()> {
        stream.set_read_timeout(Some(IDLE))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let session = Arc::new(Session {
            writer: Mutex::new(stream.try_clone()?),
            algo: Mutex::new(None),
            prefix: self.next_prefix.fetch_add(1, Ordering::Relaxed) & 0xffff,
            seen: Seen::default(),
        });
        let (result, abused) = self.session_loop(&session, stream);
        lock(&self.sessions).retain(|s| !Arc::ptr_eq(s, &session));
        let _ = lock(&session.writer).shutdown(std::net::Shutdown::Both);
        if abused {
            self.strike(ip);
        }
        result
    }

    /// The requests of one connection. Returns how it ended, and whether
    /// it ended for abuse.
    fn session_loop(
        self: &Arc<Self>,
        session: &Arc<Session>,
        stream: TcpStream,
    ) -> (std::io::Result<()>, bool) {
        let mut reader = BufReader::new(stream);
        let mut miner: Option<LockHash> = None;
        let mut worker = worker_tag("");
        let mut bad_in_a_row = 0u32;
        let mut second = Instant::now();
        let (mut lines, mut submits) = (0u32, 0u32);
        loop {
            let mut line = Vec::new();
            let n = match (&mut reader)
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(n) => n,
                Err(e) => return (Err(e), false),
            };
            if n == 0 {
                return (Ok(()), false);
            }
            if line.last() != Some(&b'\n') {
                // Over the limit (or cut short): refused, and the
                // connection closed rather than read past.
                session.send(&protocol::error(&Id(json!(null)), -32600, "line too long"));
                return (Ok(()), true);
            }
            if second.elapsed() >= Duration::from_secs(1) {
                second = Instant::now();
                lines = 0;
                submits = 0;
            }
            lines += 1;
            if lines > MAX_LINES_PER_SECOND {
                session.send(&protocol::error(&Id(json!(null)), 29, "too many requests"));
                return (Ok(()), true);
            }
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let reply = match protocol::parse_request(line) {
                Err(e) => {
                    bad_in_a_row += 1;
                    protocol::error(&Id(json!(null)), e.code(), &e.to_string())
                }
                Ok(Request::Ping { id }) => protocol::result(&id, json!("pong")),
                Ok(Request::Subscribe { id, algo, .. }) => {
                    if !self.cfg.lanes.contains_key(&algo) {
                        protocol::error(&id, 20, "this pool doesn't mine that algorithm")
                    } else {
                        // Listed once, whatever it subscribes to later.
                        let first = lock(&session.algo).replace(algo).is_none();
                        if first {
                            lock(&self.sessions).push(Arc::clone(session));
                        }
                        let reply = protocol::result(
                            &id,
                            json!({
                                "session": format!("{:04x}", session.prefix),
                                "algo": keystead_consensus::multi::algo_name(algo),
                                "nonce_prefix": format!("{:04x}", session.prefix),
                            }),
                        );
                        session.send(&reply);
                        if let Some(job) = lock(&self.jobs).latest(algo) {
                            session.send(&notice(&job, true));
                        }
                        continue;
                    }
                }
                Ok(Request::Authorize {
                    id,
                    address,
                    worker: name,
                }) => match address::decode(self.cfg.network.params().hrp, &address) {
                    Ok(lock_hash) => {
                        miner = Some(LockHash(lock_hash));
                        worker = worker_tag(&name);
                        protocol::result(&id, json!(true))
                    }
                    Err(_) => protocol::error(&id, 24, "not a KSTD address of this network"),
                },
                Ok(Request::Submit {
                    id,
                    job,
                    nonce,
                    mix,
                }) => {
                    submits += 1;
                    let algo = *lock(&session.algo);
                    match (miner, algo) {
                        _ if submits > MAX_SUBMITS_PER_SECOND => {
                            protocol::error(&id, 29, "too many submits")
                        }
                        (None, _) => protocol::error(&id, 24, "not authorized"),
                        (_, None) => protocol::error(&id, 25, "not subscribed"),
                        (Some(m), Some(a)) => {
                            match self.submit_share(
                                m,
                                worker,
                                a,
                                &job,
                                nonce,
                                mix,
                                session.prefix,
                                &session.seen,
                            ) {
                                Ok(_) => {
                                    bad_in_a_row = 0;
                                    protocol::result(&id, json!(true))
                                }
                                Err(e) => {
                                    if e != ShareError::Stale {
                                        bad_in_a_row += 1;
                                    }
                                    let code = match e {
                                        ShareError::Stale => 21,
                                        ShareError::Duplicate => 22,
                                        ShareError::LowDifficulty => 23,
                                        _ => 20,
                                    };
                                    protocol::error(&id, code, &e.to_string())
                                }
                            }
                        }
                    }
                }
            };
            if !session.send(&reply) {
                return (Ok(()), false);
            }
            if bad_in_a_row > MAX_BAD_IN_A_ROW {
                return (Ok(()), true);
            }
        }
    }
}

/// The pool's found blocks (not orphaned) among the `window` chain blocks
/// up to `tip`, as `{ found, of }`; `of` is fewer while the chain is
/// shorter than the window.
fn found_among(ledger: &Ledger, tip: u64, window: u64) -> serde_json::Value {
    let of = tip.min(window);
    // Each height once: a block of ours another one replaced stays in the
    // ledger, not yet orphaned, until it would have matured, so counting
    // blocks could claim more than the window holds (seen with two ASICs
    // racing: 103 of 100).
    let found = ledger
        .blocks
        .iter()
        .filter(|b| {
            b.state != crate::ledger::BlockState::Orphaned && b.height <= tip && b.height > tip - of
        })
        .map(|b| b.height)
        .collect::<std::collections::BTreeSet<u64>>()
        .len();
    json!({ "found": found, "of": of })
}

/// Records a found KSTD block in `ledger`. Never silent: a block the
/// ledger refuses goes uncredited, so the operator must look; the refusal
/// is said on stderr (the block's hash, height and the reason, nothing
/// secret) and returned, for tests (review of 445b87e, M3).
fn record_found(
    ledger: &mut Ledger,
    id: Hash256,
    height: u64,
    algo: u8,
    reward: u64,
    split: fee::Split<LockHash>,
) -> Option<String> {
    let e = ledger.found(id, height, algo, reward, split).err()?;
    let said = format!(
        "kstd-pool: {} lane: KSTD block {id} at height {height} not recorded in the ledger: {e}",
        lane_name(algo)
    );
    eprintln!("{said}");
    Some(said)
}

/// A lane's name for the log.
fn lane_name(algo: u8) -> &'static str {
    keystead_consensus::multi::algo_name(algo).unwrap_or("?")
}

fn notice(job: &Job, clean: bool) -> String {
    protocol::notify(&JobNotice {
        job: &job.id,
        algo: job.algo,
        height: job.height,
        header: &job.header_bytes(),
        target: job.target_bytes(),
        clean,
    })
}

/// The SHA-256 of a read token, hex: only the hash is kept on the pool.
fn token_hash(token: &str) -> String {
    use keystead_btc::bitcoin::hashes::{sha256, Hash};
    hex::encode(sha256::Hash::hash(token.as_bytes()).to_byte_array())
}

#[cfg(test)]
mod tests {
    #[test]
    fn registrations_of_one_kind_dont_crowd_out_another() {
        use super::{RegisterKind, RegisterLimits, MAX_REGISTERS_PER_MINUTE};
        use keystead_consensus::LockHash;
        let now = std::time::Instant::now();
        let mut limits = RegisterLimits::default();
        let miner = |i: usize| {
            let mut bytes = [0u8; 32];
            bytes[..8].copy_from_slice(&(i as u64).to_le_bytes());
            LockHash(bytes)
        };
        // Someone fills the minute re-registering addresses it owns.
        for i in 0..MAX_REGISTERS_PER_MINUTE {
            limits.take(miner(i), RegisterKind::Again, now).unwrap();
        }
        assert!(limits
            .take(miner(1000), RegisterKind::Again, now)
            .unwrap_err()
            .contains("too many"));
        // A new miner and a miner the pool owes still get in.
        limits.take(miner(1001), RegisterKind::First, now).unwrap();
        limits.take(miner(1002), RegisterKind::Owed, now).unwrap();
        // One miner, once a minute, whatever its kind.
        assert!(limits
            .take(miner(1002), RegisterKind::Owed, now)
            .unwrap_err()
            .contains("less than a minute"));
        let later = now + std::time::Duration::from_secs(61);
        limits
            .take(miner(1000), RegisterKind::Again, later)
            .unwrap();
        limits.take(miner(1002), RegisterKind::Owed, later).unwrap();
        // Old entries go, so the state stays small.
        assert_eq!(limits.per_miner.len(), 2);
    }

    use super::*;

    /// A chain that answers nothing: [`Pool::new`] never asks it.
    struct NoChain;

    impl PoolChain for NoChain {
        fn tip(&self) -> Result<(Hash256, u64), String> {
            Err("none".into())
        }
        fn template(&self, _: &str, _: u8) -> Result<(keystead_consensus::Block, u64), String> {
            Err("none".into())
        }
        fn submit(&self, _: &keystead_consensus::Block) -> Result<(), String> {
            Err("none".into())
        }
        fn hash_at(&self, _: u64) -> Result<Option<Hash256>, String> {
            Err("none".into())
        }
        fn voided(&self, _: &Hash256) -> Result<bool, String> {
            Err("none".into())
        }
    }

    fn windows_cfg(ledger: &std::path::Path) -> Config {
        let params = Network::Regtest.params();
        Config {
            network: Network::Regtest,
            pool_address: address::encode(params.hrp, &[7; 32]).unwrap(),
            lanes: [(keystead_consensus::multi::RANDOMX, 1_000u64)]
                .into_iter()
                .collect(),
            asic_lanes: [(
                keystead_consensus::multi::SHA256D,
                AsicLane::starting_at(crate::asic_protocol::Difficulty(1)),
            )]
            .into_iter()
            .collect(),
            window_factor: 2,
            max_connections: 4,
            ledger_path: Some(ledger.to_path_buf()),
            name: None,
            independent: None,
        }
    }

    /// Review of the mainnet ASIC lanes, M4: every payout round stops the
    /// pool, which used to start again with empty PPLNS windows. Saved and
    /// read back, each lane's window is the same: the same credits for the
    /// next block. A file that can't be read is set aside and said, and the
    /// pool still starts.
    #[test]
    fn the_pplns_windows_survive_a_restart() {
        use keystead_consensus::multi::{RANDOMX, SHA256D};
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("pool-ledger.json");
        let pool = Pool::new(windows_cfg(&ledger), Arc::new(NoChain)).unwrap();
        {
            let mut windows = lock(&pool.windows);
            let cpu = windows.get_mut(&RANDOMX).unwrap();
            cpu.keep_at_least(600);
            for i in 0..60u8 {
                cpu.push(LockHash([i % 5; 32]), 10 + u64::from(i));
            }
            let asic = windows.get_mut(&SHA256D).unwrap();
            asic.keep_at_least(1_000_000);
            asic.push(LockHash([9; 32]), 65_536);
            asic.push(LockHash([8; 32]), 262_144);
        }
        let before: Vec<_> = lock(&pool.windows)
            .iter()
            .map(|(a, w)| {
                (
                    *a,
                    w.parts().1.cloned().collect::<Vec<_>>(),
                    w.credits(500),
                    w.credits(10_000_000),
                )
            })
            .collect();
        pool.save_windows().unwrap();
        drop(pool);

        let again = Pool::new(windows_cfg(&ledger), Arc::new(NoChain)).unwrap();
        let after: Vec<_> = lock(&again.windows)
            .iter()
            .map(|(a, w)| {
                (
                    *a,
                    w.parts().1.cloned().collect::<Vec<_>>(),
                    w.credits(500),
                    w.credits(10_000_000),
                )
            })
            .collect();
        assert_eq!(after, before);
        drop(again);

        // A damaged file: set aside, empty windows, the pool starts.
        std::fs::write(
            windows_path(&ledger),
            "{\"version\": 1, \"lanes\": [{\"algo\": 0",
        )
        .unwrap();
        let third = Pool::new(windows_cfg(&ledger), Arc::new(NoChain)).unwrap();
        assert!(lock(&third.windows).values().all(|w| w.is_empty()));
        assert!(windows_path(&ledger)
            .with_extension("json.unreadable")
            .exists());
        assert!(!windows_path(&ledger).exists());
    }

    fn mainnet_cfg(scrypt_start: u64) -> Config {
        let params = Network::Mainnet.params();
        Config {
            network: Network::Mainnet,
            pool_address: address::encode(params.hrp, &[7; 32]).unwrap(),
            lanes: Default::default(),
            asic_lanes: [(
                keystead_consensus::multi::SCRYPT,
                AsicLane::starting_at(
                    crate::asic_protocol::Difficulty::from_json(
                        &serde_json::json!(scrypt_start),
                        true,
                    )
                    .unwrap(),
                ),
            )]
            .into_iter()
            .collect(),
            window_factor: 2,
            max_connections: 4,
            ledger_path: None,
            name: None,
            independent: None,
        }
    }

    /// Review of the mainnet ASIC lanes, L1: an ASIC lane whose vardiff
    /// floor (a 1,024th of its start) is easier than the network's share
    /// limit is refused at start, not left to refuse honest shares. On
    /// mainnet Scrypt's limit is Litecoin difficulty 16: a start of 65,536
    /// (floor 64) is taken, 1,000 (floor about 1) isn't.
    #[test]
    fn an_asic_lane_starting_too_low_is_refused_at_start() {
        assert!(Pool::new(mainnet_cfg(65_536), Arc::new(NoChain)).is_ok());
        let refused = Pool::new(mainnet_cfg(1_000), Arc::new(NoChain))
            .err()
            .unwrap();
        assert!(refused.contains("lowest difficulty"), "{refused}");
    }

    /// Review of the mainnet ASIC lanes, L2: on mainnet nothing is paid in
    /// BTC or LTC, so no payout address for them is taken.
    #[test]
    fn mainnet_takes_no_parent_payout_address() {
        let pool = Pool::new(mainnet_cfg(65_536), Arc::new(NoChain)).unwrap();
        let miner = address::encode(Network::Mainnet.params().hrp, &[9; 32]).unwrap();
        let refused = pool
            .register_addresses(&miner, br#"{"btc": null, "ltc": null}"#, 1_800_000_000)
            .unwrap_err();
        assert!(refused.contains("KSTD only"), "{refused}");
        assert!(pool.parent_ledger().addresses.is_empty());
    }

    /// IPv6 (owner, 2026-12-20): an IPv4 client on the IPv6 socket counts
    /// as itself, and IPv6 clients count by their /64.
    #[test]
    fn clients_count_as_ipv4_or_by_their_ipv6_64() {
        let ip = |t: &str| t.parse::<IpAddr>().unwrap();
        assert_eq!(client_key(ip("::ffff:203.0.113.9")), ip("203.0.113.9"));
        assert_eq!(client_key(ip("203.0.113.9")), ip("203.0.113.9"));
        assert_eq!(client_key(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
        assert_eq!(
            client_key(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")),
            client_key(ip("2001:db8:1:2::7"))
        );
        assert_ne!(
            client_key(ip("2001:db8:1:3::7")),
            client_key(ip("2001:db8:1:2::7"))
        );
    }

    /// Re-review of M4: the saving the pool does by itself, through its
    /// change check, keeps up with a full window turning over (same total,
    /// same length), and a restart restores the latest state, not the first.
    #[test]
    fn a_window_turning_over_is_saved_by_the_change_check() {
        use keystead_consensus::multi::RANDOMX;
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("pool-ledger.json");
        let pool = Pool::new(windows_cfg(&ledger), Arc::new(NoChain)).unwrap();
        let mut last = Vec::new();
        {
            let mut windows = lock(&pool.windows);
            let cpu = windows.get_mut(&RANDOMX).unwrap();
            cpu.keep_at_least(30);
            for i in 0..3u8 {
                cpu.push(LockHash([i; 32]), 10);
            }
        }
        pool.save_windows_if_changed(&mut last);
        // Full: every share now takes the place of one of the same weight.
        for i in 3..9u8 {
            lock(&pool.windows)
                .get_mut(&RANDOMX)
                .unwrap()
                .push(LockHash([i; 32]), 10);
            pool.save_windows_if_changed(&mut last);
        }
        let latest: Vec<_> = lock(&pool.windows)[&RANDOMX].parts().1.cloned().collect();
        assert_eq!(latest.len(), 3);
        drop(pool);
        let again = Pool::new(windows_cfg(&ledger), Arc::new(NoChain)).unwrap();
        let restored: Vec<_> = lock(&again.windows)[&RANDOMX].parts().1.cloned().collect();
        assert_eq!(
            restored, latest,
            "the latest window, not the first full one"
        );
    }

    /// The saved text refuses what it can't hold: an index past the miners,
    /// a zero weight, a lane twice.
    #[test]
    fn a_saved_window_is_checked_when_read() {
        let miner = hex::encode([3u8; 32]);
        let one = |shares: &str| {
            format!(
                r#"{{"version":1,"lanes":[{{"algo":0,"keep":"10","miners":["{miner}"],"shares":{shares}}}]}}"#
            )
        };
        assert!(windows_from_json(&one("[[0,5]]")).is_ok());
        assert!(windows_from_json(&one("[[1,5]]")).is_err());
        assert!(windows_from_json(&one("[[0,0]]")).is_err());
        let twice = r#"{"version":1,"lanes":[{"algo":0,"keep":"1","miners":[],"shares":[]},{"algo":0,"keep":"1","miners":[],"shares":[]}]}"#;
        assert!(windows_from_json(twice).is_err());
        assert!(windows_from_json(r#"{"version":2,"lanes":[]}"#).is_err());
    }
    use crate::ledger::{BlockState, FoundBlock};

    fn found(height: u64, state: BlockState) -> FoundBlock {
        FoundBlock {
            hash: Hash256([height as u8; 32]),
            height,
            algo: 0,
            reward: 0,
            dev: 0,
            lp: 0,
            operator: 0,
            miners: BTreeMap::new(),
            state,
            found_at: None,
        }
    }

    /// `blocks_last_day` counts the pool's blocks over the last 1,440
    /// chain blocks as `recent_blocks` does over 100: orphans left out,
    /// and `of` shorter while the chain is.
    #[test]
    fn blocks_of_the_last_day_are_counted_like_recent_blocks() {
        let tip = 5_000;
        let ledger = Ledger {
            blocks: vec![
                found(tip, BlockState::Pending),
                found(tip - 50, BlockState::Credited),
                // Outside the last 100, inside the last 1,440.
                found(tip - 500, BlockState::Credited),
                found(tip - DAY_BLOCKS + 1, BlockState::Credited),
                // Orphaned, and just outside the day.
                found(tip - 20, BlockState::Orphaned),
                found(tip - DAY_BLOCKS, BlockState::Credited),
                // Above the tip (a reorg back): not counted.
                found(tip + 1, BlockState::Pending),
            ],
            ..Ledger::default()
        };
        assert_eq!(
            found_among(&ledger, tip, RECENT_BLOCKS),
            json!({"found": 2, "of": 100})
        );
        assert_eq!(
            found_among(&ledger, tip, DAY_BLOCKS),
            json!({"found": 4, "of": 1_440})
        );
        // A young chain: the window is the whole chain.
        assert_eq!(
            found_among(&ledger, 600, DAY_BLOCKS),
            json!({"found": 0, "of": 600})
        );
    }

    /// The stats' `workers`: distinct `address.worker` logins among a
    /// lane's recent shares, however many shares each sent.
    #[test]
    fn workers_count_each_login_once() {
        let (a, b) = (LockHash([1; 32]), LockHash([2; 32]));
        let now = Instant::now();
        let mut lane = Recent::new();
        assert_eq!(workers_in(&lane), 0);
        for _ in 0..5 {
            lane.push_back((now, 1, a, worker_tag("rig-1")));
        }
        lane.push_back((now, 1, a, worker_tag("rig-2")));
        lane.push_back((now, 1, b, worker_tag("rig-1")));
        // No worker name is a worker of its own.
        lane.push_back((now, 1, b, worker_tag("")));
        assert_eq!(workers_in(&lane), 4);
        assert_ne!(worker_tag("rig-1"), worker_tag("rig-2"));
    }

    /// Two of the pool's blocks at one height (one replaced, not yet found
    /// orphaned) count once: the share can't go past the window.
    #[test]
    fn a_height_counts_once() {
        let tip = 5_000;
        let mut replaced = found(tip, BlockState::Pending);
        replaced.hash = Hash256([7; 32]);
        let ledger = Ledger {
            blocks: vec![found(tip, BlockState::Pending), replaced],
            ..Ledger::default()
        };
        assert_eq!(found_among(&ledger, tip, 1), json!({"found": 1, "of": 1}));
    }

    /// Review of 445b87e, L2: the official name is caught however it is
    /// spaced, punctuated or cased, and invisible characters are refused
    /// outright; the 1 to 64 length rule stays.
    #[test]
    fn an_independent_name_never_claims_to_be_official() {
        let ind = PoolMode::Independent;
        for name in [
            "Keystead Official",
            "Keystead-Official",
            "keystead  official",
            "KeysteadOfficial",
            "the KEYSTEAD_official pool!",
            "Keystead.Official",
        ] {
            assert!(check_name(name, ind).is_err(), "{name}");
            assert!(check_name(name, PoolMode::Official).is_ok(), "{name}");
        }
        for hidden in [
            "Keystead\u{200B} Official",
            "Key\u{200D}stead pool",
            "\u{FEFF}my pool",
            "my\u{2028}pool",
            "my\u{2029}pool",
            "my\u{00AD}pool",
            "my\u{E0041}pool",
        ] {
            let refused = check_name(hidden, ind).unwrap_err();
            assert!(refused.contains("plain text"), "{hidden:?}: {refused}");
            assert!(
                check_name(hidden, PoolMode::Official).is_err(),
                "{hidden:?}"
            );
        }
        for fine in ["Keystead fans", "Official pool", "Steady Pool 1", "池"] {
            assert!(check_name(fine, ind).is_ok(), "{fine}");
        }
        assert!(check_name("", ind).is_err());
        assert!(check_name("   ", ind).is_err());
        assert!(check_name(&"a".repeat(64), ind).is_ok());
        assert!(check_name(&"a".repeat(65), ind).is_err());
    }

    /// Review of 445b87e, M3: a found block the ledger refuses (here, a
    /// split of the other mode's kind, then a repeat) is said, with its
    /// hash, height and the reason, never dropped silently.
    #[test]
    fn a_block_the_ledger_refuses_is_said() {
        let mut ledger = Ledger::new(PoolMode::Official);
        let miner = LockHash([1; 32]);
        let id = Hash256([9; 32]);
        let independent = FeePolicy::Independent { bp: 100 }.split(1_000, &[(miner, 1)]);
        let said = record_found(&mut ledger, id, 77, 0, 1_000, independent).unwrap();
        assert!(said.contains(&id.to_string()), "{said}");
        assert!(said.contains("height 77"), "{said}");
        assert!(said.contains("never switches mode"), "{said}");
        assert!(ledger.blocks.is_empty());
        let official = FeePolicy::Official.split(1_000, &[(miner, 1)]);
        assert_eq!(
            record_found(&mut ledger, id, 77, 0, 1_000, official.clone()),
            None
        );
        let again = record_found(&mut ledger, id, 77, 0, 1_000, official).unwrap();
        assert!(again.contains("not recorded"), "{again}");
        assert_eq!(ledger.blocks.len(), 1);
    }
}
