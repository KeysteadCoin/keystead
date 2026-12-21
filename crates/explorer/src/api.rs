//! The API's answers, one per [`Route`], from the node's read-only RPC
//! calls. Shapes follow `docs/design/public-api.md`, with the owner's
//! changes of 2026-11-01: hashrates and difficulties are decimal strings,
//! algorithm names are the code's own (`sha256d`, `scrypt`, `randomx`,
//! `kawpow`), and `/supply` and `/supply/total` give the coins issued.
//!
//! Amounts are exact KSTD decimal strings (`Amount::to_kstd_string`),
//! never floats. Anything the node doesn't answer, or answers in a shape
//! not expected, is a 503 "node unavailable": no RPC message is passed on.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use keystead_common::netstats::DayCounts;

use keystead_common::{address, Amount, Decode, Hash256};
use keystead_consensus::multi::{algo_name, ALGOS};
use keystead_consensus::pow::HeaderInfo;
use keystead_consensus::subsidy::{block_subsidy, subsidy_parts, DEV_FUND_PER_MILLE};
use keystead_consensus::{Block, Params};
use serde_json::{json, Value};

use crate::backend::{Backend, BackendError};
use crate::index::Index;
use crate::lanes::{difficulty, lane_rates, MAX_WALK};
use crate::pools::{pool_json, Pool};
use crate::route::{Cursor, Route};

/// Blocks one `getblocksummaries` call gives at most (the node's
/// `rpc::MAX_SUMMARIES`).
pub const SUMMARIES_PER_CALL: u64 = 200;
/// Transactions a block's answer lists at most.
pub const MAX_TXIDS: usize = 200;
/// Outputs a transaction's answer lists at most (and a block's coinbase
/// outputs).
pub const MAX_OUTPUTS: usize = 200;
/// Inputs a transaction's answer lists at most.
pub const MAX_INPUTS: usize = 200;

/// A response body.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Json(Value),
    /// `text/plain` (`/supply/total`, `/supply/circulating`, the aliases'
    /// bare numbers).
    Text(String),
}

/// An answer: its HTTP status and body.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub body: Body,
}

impl Answer {
    pub fn json(status: u16, body: Value) -> Self {
        Answer {
            status,
            body: Body::Json(body),
        }
    }

    /// A bare `text/plain` value.
    pub fn text(value: String) -> Self {
        Answer {
            status: 200,
            body: Body::Text(value),
        }
    }

    pub fn not_found() -> Self {
        Answer::json(404, json!({"error": "not found"}))
    }

    pub fn unavailable() -> Self {
        Answer::json(503, json!({"error": "node unavailable"}))
    }

    /// The answer with `key` set, if its body is a JSON object.
    fn with_field(mut self, key: &str, value: Value) -> Self {
        if let Body::Json(Value::Object(map)) = &mut self.body {
            map.insert(key.into(), value);
        }
        self
    }
}

type Result<T> = std::result::Result<T, BackendError>;

/// A field the node always sends; missing or mistyped means the reply
/// can't be trusted, so the answer is "unavailable".
fn u64_of(v: &Value, key: &str) -> Result<u64> {
    v[key].as_u64().ok_or(BackendError::Unavailable)
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn kstd(units: u64) -> String {
    Amount::from_units(units).to_kstd_string()
}

/// A change in an address's coins, signed: "-1.5" for coins spent.
fn signed_kstd(change: i64) -> String {
    let text = kstd(change.unsigned_abs());
    if change < 0 {
        format!("-{text}")
    } else {
        text
    }
}

/// A sum of amounts; past `u64` the node's answer can't be right.
fn total(units: impl IntoIterator<Item = u64>) -> Result<u64> {
    units
        .into_iter()
        .try_fold(0u64, |sum, a| sum.checked_add(a))
        .ok_or(BackendError::Unavailable)
}

fn algo_text(algo: u8) -> &'static str {
    algo_name(algo).unwrap_or("unknown")
}

/// `part` of `whole` as a percentage with four decimals ("0.0690"),
/// integer math only.
fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "0.0000".to_string();
    }
    let n = u128::from(part) * 1_000_000 / u128::from(whole);
    format!("{}.{:04}", n / 10_000, n % 10_000)
}

/// One block of `getblocksummaries`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Summary {
    height: u64,
    hash: String,
    time: u64,
    bits: u32,
    algo: u8,
    tx_count: u64,
    votes: u64,
}

impl Summary {
    fn from_json(v: &Value) -> Result<Summary> {
        let hash = v["hash"]
            .as_str()
            .filter(|h| hex64(h))
            .ok_or(BackendError::Unavailable)?
            .to_ascii_lowercase();
        let bits = v["bits"]
            .as_str()
            .filter(|b| b.len() == 8)
            .and_then(|b| u32::from_str_radix(b, 16).ok())
            .ok_or(BackendError::Unavailable)?;
        Ok(Summary {
            height: u64_of(v, "height")?,
            hash,
            time: u64_of(v, "time")?,
            bits,
            algo: u8::try_from(u64_of(v, "algo")?).map_err(|_| BackendError::Unavailable)?,
            tx_count: u64_of(v, "tx_count")?,
            votes: u64_of(v, "votes")?,
        })
    }
}

/// One mining lane's figures, for `/summary`, `/stats` and the aliases.
#[derive(Clone, Debug)]
struct Lane {
    algo: &'static str,
    hashrate_hps: String,
    difficulty: String,
    share_bp: u64,
}

impl Lane {
    fn summary_json(&self) -> Value {
        json!({
            "algo": self.algo,
            "hashrate_hps": self.hashrate_hps,
            "difficulty": self.difficulty,
            "share_bp": self.share_bp,
        })
    }
}

/// The chain's tip and recent blocks, as `/summary`, `/stats` and the
/// aliases read them.
struct ChainView {
    info: Value,
    height: u64,
    tip: Summary,
    lanes: Vec<Lane>,
    /// The blocks averaged over, and the average spacing in seconds
    /// ("60.25"); `None` at genesis.
    avg_block_secs: Option<(u64, String)>,
}

/// Blocks `/stats`' average block time is taken over.
pub const AVERAGE_WINDOW: u64 = 100;

/// Hundredths as a decimal with two places ("6025" → "60.25").
fn hundredths(n: u128) -> String {
    format!("{}.{:02}", n / 100, n % 100)
}

/// How the circulating supply is counted (ADR 0125, settling DECISION
/// #90): coins issued, less what the dev fund and the LP fund hold. `false`
/// would count every coin issued.
pub const CIRCULATING_EXCLUDES_FUNDS: bool = true;

/// What each supply figure means, in every `/supply` answer, so a listing
/// site needn't guess.
fn supply_definitions() -> Value {
    json!({
        "max": "The hard cap enforced in consensus: 21,000,000 KSTD. There was no premine: the genesis block pays nothing.",
        "total": "Every coin issued so far: block rewards and staking rewards paid out (the node's minted coins). The Staking Reserve is never counted.",
        "circulating": if CIRCULATING_EXCLUDES_FUNDS {
            "Coins issued, less the dev fund's and the LP fund's balances: what holders other than the project hold."
        } else {
            "Every coin issued."
        },
        "staking_reserve": "Staking budget not yet paid out (yield above the 35% APR ceiling, kept to top the rate up to 1% later). Unissued: not part of total or circulating.",
        "dev_fund": "The dev fund's balance: its 0.5% of every block reward, fee and staking reward, at the address fixed in consensus.",
        "lp_fund": "The liquidity-pool fund's balance: its 0.5% of every block reward, fee and staking reward, at the address fixed in consensus.",
    })
}

/// What the API answers from.
pub struct Api {
    backend: Arc<dyn Backend>,
    params: &'static Params,
    pools: Vec<Pool>,
    /// The transaction and address index (ADR 0110), if this server
    /// keeps one: without it, mined transactions and addresses are "not
    /// found".
    index: Option<Arc<Index>>,
    /// Where the seed servers' daily node counts are copied to, one folder
    /// per seed (`--stats-from`; docs/design/network-stats.md).
    stats: Option<PathBuf>,
    /// Active addresses at a tip height, so the 30-day count runs once a
    /// block rather than once a request.
    active: Mutex<Option<(u64, u64)>>,
}

/// The window active addresses are counted over.
pub const ACTIVE_SECS: u64 = 30 * 86_400;
/// Seed folders read at most, and the largest day file taken from one.
const MAX_SEEDS: usize = 16;
const MAX_DAY_FILE: u64 = 4 << 20;

impl Api {
    pub fn new(backend: Arc<dyn Backend>, params: &'static Params, pools: Vec<Pool>) -> Self {
        Api {
            backend,
            params,
            pools,
            index: None,
            stats: None,
            active: Mutex::new(None),
        }
    }

    /// Serves `/network` from the seeds' day files under `dir`.
    pub fn with_stats(mut self, dir: PathBuf) -> Self {
        self.stats = Some(dir);
        self
    }

    /// Answers mined transactions and addresses from `index`.
    pub fn with_index(mut self, index: Arc<Index>) -> Self {
        self.index = Some(index);
        self
    }

    /// The answer to `route`. Never an RPC error's text.
    pub fn answer(&self, route: &Route) -> Answer {
        let answer = match route {
            Route::Summary => self.summary(),
            Route::Blocks { limit, before } => self.blocks(*limit, *before),
            Route::Block { height } => self.block(*height),
            Route::BlockHash { hash } => self
                .block_by_hash(hash)
                .map(|b| b.unwrap_or_else(Answer::not_found)),
            Route::Tx { txid } => self.tx(txid),
            Route::Search { hash } => self.search(hash),
            Route::Address {
                lock,
                limit,
                before,
            } => self.address(lock, *limit, *before),
            Route::Stake => self.stake(),
            Route::Funds => self.funds(),
            Route::Pools => Ok(self.pools()),
            Route::Supply => self.supply(),
            Route::SupplyTotal => self.supply_total(),
            Route::SupplyCirculating => self.supply_circulating(),
            Route::Stats => self.stats(),
            Route::BlockCount => self.block_count(),
            Route::TipHash => self.tip_hash(),
            Route::Difficulty { algo } => self.per_lane(*algo, |l| l.difficulty.clone()),
            Route::NetworkHashps { algo } => self.per_lane(*algo, |l| l.hashrate_hps.clone()),
            Route::MoneySupply => self.supply_total(),
            Route::Network => self.network(unix_now()),
        };
        answer.unwrap_or_else(|_| Answer::unavailable())
    }

    fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        self.backend.rpc(method, params)
    }

    fn index_err<T>(r: std::result::Result<T, crate::index::IndexError>) -> Result<T> {
        r.map_err(|_| BackendError::Unavailable)
    }

    /// Active-chain blocks from `from` for `count`, in calls of at most
    /// [`SUMMARIES_PER_CALL`], oldest first. Fewer if the tip is lower.
    fn summaries(&self, from: u64, count: u64) -> Result<Vec<Summary>> {
        let mut out = Vec::new();
        let end = from.saturating_add(count);
        let mut next = from;
        while next < end {
            let n = (end - next).min(SUMMARIES_PER_CALL);
            let got = self.rpc("getblocksummaries", json!([next, n]))?;
            let got = got.as_array().ok_or(BackendError::Unavailable)?;
            if got.len() as u64 > n {
                return Err(BackendError::Unavailable);
            }
            for (i, v) in got.iter().enumerate() {
                let s = Summary::from_json(v)?;
                if s.height != next + i as u64 {
                    return Err(BackendError::Unavailable);
                }
                out.push(s);
            }
            if (got.len() as u64) < n {
                break;
            }
            next += n;
        }
        Ok(out)
    }

    /// The tip and up to [`MAX_WALK`] - 1 blocks before it, as the
    /// wallet's network strip walks them, with each lane's figures.
    fn chain_view(&self) -> Result<ChainView> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let height = u64_of(&info, "height")?;
        let from = height.saturating_sub(MAX_WALK - 1);
        let blocks = self.summaries(from, height - from + 1)?;
        let tip = blocks
            .last()
            .filter(|b| b.height == height)
            .ok_or(BackendError::Unavailable)?
            .clone();
        let headers: Vec<HeaderInfo> = blocks
            .iter()
            .filter(|b| b.height > 0)
            .map(|b| HeaderInfo {
                time: b.time,
                bits: b.bits,
                algo: b.algo,
            })
            .collect();
        let lanes = lane_rates(&headers, self.params.algo_spacing)
            .into_iter()
            .enumerate()
            .map(|(algo, rate)| {
                let difficulty = headers
                    .iter()
                    .rev()
                    .find(|h| usize::from(h.algo) == algo)
                    .zip(self.params.pow_limits.get(algo))
                    .map_or_else(|| "0".to_string(), |(h, limit)| difficulty(h.bits, *limit));
                Lane {
                    algo: rate.algo,
                    hashrate_hps: rate.hashes_per_second,
                    difficulty,
                    // Blocks of the last 100, in basis points of 100 blocks.
                    share_bp: u64::from(rate.blocks_of_last_100) * 100,
                }
            })
            .collect();
        // The average spacing over the last AVERAGE_WINDOW blocks (fewer
        // near genesis): the tip's time less the time of the block that
        // many below it, over the count. Timestamps may run backwards
        // inside the window; the span saturates at zero.
        let n = height.min(AVERAGE_WINDOW);
        let avg_block_secs = (n > 0)
            .then(|| {
                let base = blocks.iter().find(|b| b.height == height - n)?;
                let span = tip.time.saturating_sub(base.time);
                Some((n, hundredths(u128::from(span) * 100 / u128::from(n))))
            })
            .flatten();
        Ok(ChainView {
            info,
            height,
            tip,
            lanes,
            avg_block_secs,
        })
    }

    fn summary(&self) -> Result<Answer> {
        let view = self.chain_view()?;
        let (info, height, tip) = (&view.info, view.height, &view.tip);
        let minted = u64_of(info, "minted_units")?;
        let stake = self.rpc("getstakeinfo", json!([]))?;
        let lanes: Vec<Value> = view.lanes.iter().map(Lane::summary_json).collect();
        let mut out = json!({
            "height": height,
            "time": tip.time,
            "supply": kstd(minted),
            "lanes": lanes,
        });
        if let Some(f) = info["final_height"].as_u64() {
            out["finalized_height"] = json!(f);
        }
        // Stake locked whether or not voting has started: what the
        // explorer's "Staked" tile shows.
        if let Some(units) = stake["staked_units"].as_u64() {
            out["total_staked"] = json!(kstd(units));
        }
        if let Some(n) = stake["stakes"].as_u64() {
            out["stake_count"] = json!(n);
        }
        if let Some(n) = stake["eligible_stakes"].as_u64() {
            out["validator_count"] = json!(n);
        }
        // Only once staking has started (voting in force).
        if stake["voting_active"] == true {
            out["staked"] = json!(kstd(u64_of(&stake, "staked_units")?));
            out["apr_bp"] = json!(u64_of(&stake, "staking_apr_basis_points")?);
        }
        if let Some(active) = self.active_wallets(height, tip.time, &stake) {
            out["active_wallets"] = active;
        }
        Ok(Answer::json(200, out))
    }

    /// The post-launch triggers' active wallets, as counted from the chain:
    /// addresses that moved coins in the last 30 days of blocks, and
    /// unspent stakes. Needs the index; `None` without it.
    fn active_wallets(&self, height: u64, tip_time: u64, stake: &Value) -> Option<Value> {
        let index = self.index.as_ref()?;
        let stakes = stake["stakes"].as_u64()?;
        let mut cached = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let addresses = match *cached {
            Some((at, n)) if at == height => n,
            _ => {
                let n = index
                    .active_addresses(tip_time.saturating_sub(ACTIVE_SECS))
                    .ok()?;
                *cached = Some((height, n));
                n
            }
        };
        Some(json!({ "addresses_30d": addresses, "unspent_stakes": stakes }))
    }

    /// The network page's node counts for the last complete UTC day: each
    /// seed's day file merged (a node seen by several counts once), totals
    /// only, small countries folded into "other". Not found until a seed's
    /// file for that day is there.
    fn network(&self, now: u64) -> Result<Answer> {
        let Some(dir) = &self.stats else {
            return Ok(Answer::not_found());
        };
        let day = (now / 86_400).saturating_sub(1);
        let (merged, seeds) = read_seed_days(dir, day);
        if seeds == 0 {
            return Ok(Answer::not_found());
        }
        let report = merged.report();
        let mut out = json!({
            "window_secs": 86_400,
            "day": civil_date(day),
            // The community's nodes, and the project's own apart.
            "nodes": {
                "total": report.nodes.saturating_add(report.founder),
                "community": report.nodes,
                "founder": report.founder,
                // Community nodes a seed could connect to from outside.
                "reachable": report.reachable,
                "seeds": seeds,
            },
            "countries": report.countries.iter()
                .map(|(code, count)| json!({ "code": code, "count": count }))
                .collect::<Vec<_>>(),
            "versions": report.releases.iter()
                .map(|(version, share)| json!({ "version": version, "share_bp": share }))
                .collect::<Vec<_>>(),
        });
        if let (Ok(info), Ok(stake)) = (
            self.rpc("getblockchaininfo", json!([])),
            self.rpc("getstakeinfo", json!([])),
        ) {
            let tip = info["height"].as_u64().and_then(|h| {
                let s = self.summaries(h, 1).ok()?;
                s.first().map(|b| (h, b.time))
            });
            if let Some((height, time)) = tip {
                if let Some(active) = self.active_wallets(height, time, &stake) {
                    out["active_wallets"] = active;
                }
            }
        }
        Ok(Answer::json(200, out))
    }

    fn blocks(&self, limit: u64, before: Option<u64>) -> Result<Answer> {
        let tip = self
            .rpc("getblockcount", json!([]))?
            .as_u64()
            .ok_or(BackendError::Unavailable)?;
        let top = match before {
            None => tip,
            // Nothing below genesis.
            Some(0) => return Ok(Answer::json(200, json!([]))),
            Some(b) => (b - 1).min(tip),
        };
        let from = top.saturating_sub(limit.saturating_sub(1));
        let list: Vec<Value> = self
            .summaries(from, top - from + 1)?
            .iter()
            .rev()
            .map(|b| {
                json!({
                    "height": b.height,
                    "hash": b.hash,
                    "algo": algo_text(b.algo),
                    "tx_count": b.tx_count,
                    "time": b.time,
                })
            })
            .collect();
        Ok(Answer::json(200, Value::Array(list)))
    }

    /// The block shape, from `getblock`'s answer for an active-chain block
    /// and `getblockchaininfo`'s.
    fn block_json(&self, got: &Value, info: &Value) -> Result<Value> {
        let height = u64_of(got, "height")?;
        let tip = u64_of(info, "height")?;
        let final_height = info["final_height"].as_u64();
        let hash: Hash256 = got["hash"]
            .as_str()
            .filter(|h| hex64(h))
            .and_then(|h| h.parse().ok())
            .ok_or(BackendError::Unavailable)?;
        let bytes = got["hex"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .ok_or(BackendError::Unavailable)?;
        let block = Block::from_bytes(&bytes).map_err(|_| BackendError::Unavailable)?;
        if block.id() != hash {
            return Err(BackendError::Unavailable);
        }
        let header = &block.header;
        let spent: Option<BTreeMap<Hash256, u64>> = match &self.index {
            Some(index) => Self::index_err(index.block_spent(height, &hash))?,
            None => None,
        };
        let dev = self.params.dev_fund_lock.0;
        let lp = self.params.lp_lock.0;
        let coinbase = block.txs.first().filter(|t| t.is_coinbase());
        let reward = total(
            coinbase
                .iter()
                .flat_map(|t| t.outputs.iter().map(|o| o.amount.units())),
        )?;
        let miner_outputs: Vec<Value> = coinbase
            .iter()
            .flat_map(|t| t.outputs.iter())
            .take(MAX_OUTPUTS)
            .map(|o| {
                // Block 1's launch beacon (ADR 0126): the drand signature
                // that proves nothing was mined before launch, not a payout.
                if let Some(data) = o.kind.data_bytes() {
                    let round = self.params.launch_beacon.map(|b| b.round);
                    return json!({
                        "role": "launch_beacon",
                        "drand_round": round,
                        "data": hex::encode(data),
                        "amount": kstd(o.amount.units()),
                    });
                }
                let role = if o.lock.0 == dev {
                    "dev_fund"
                } else if o.lock.0 == lp {
                    "lp_fund"
                } else {
                    "payout"
                };
                json!({
                    "address": address::encode(self.params.hrp, &o.lock.0).ok(),
                    "amount": kstd(o.amount.units()),
                    "role": role,
                })
            })
            .collect();
        let txs = block
            .txs
            .iter()
            .take(MAX_TXIDS)
            .map(|t| {
                let txid = t.txid();
                let out = total(t.outputs.iter().map(|o| o.amount.units()))?;
                let fee = if t.is_coinbase() {
                    Some(0)
                } else {
                    spent
                        .as_ref()
                        .and_then(|s| s.get(&txid))
                        .and_then(|s| s.checked_sub(out))
                };
                Ok(json!({
                    "txid": txid.to_string(),
                    "kind": if t.is_coinbase() { "coinbase" } else { "standard" },
                    "amount": kstd(out),
                    "fee": fee.map(kstd),
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let algo = header.algo;
        Ok(json!({
            "kind": "block",
            "height": height,
            "hash": hash.to_string(),
            "parent_hash": header.prev_hash.to_string(),
            "time": header.time,
            "algo": algo_text(algo),
            "difficulty": self
                .params
                .pow_limits
                .get(usize::from(algo))
                .map_or_else(|| "0".to_string(), |limit| difficulty(header.bits, *limit)),
            "size": bytes.len(),
            "confirmations": (tip + 1).saturating_sub(height),
            "final": final_height.is_some_and(|f| height <= f),
            "cancelled": got["transactions_cancelled"] == true,
            "votes": block.votes.len(),
            "reward": kstd(reward),
            "miner_outputs": miner_outputs,
            "tx_count": block.txs.len(),
            "txids": txs.iter().map(|t| t["txid"].clone()).collect::<Vec<_>>(),
            "txs": txs,
        }))
    }

    fn block(&self, height: u64) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        if height > u64_of(&info, "height")? {
            return Ok(Answer::not_found());
        }
        let Some(summary) = self.summaries(height, 1)?.pop() else {
            return Ok(Answer::not_found());
        };
        let got = self.rpc("getblock", json!([summary.hash]))?;
        if got["height"].as_u64() != Some(height) {
            return Err(BackendError::Unavailable);
        }
        Ok(Answer::json(200, self.block_json(&got, &info)?))
    }

    /// An active-chain block by hash; `None` if there is none (a block off
    /// the active chain isn't listed). The hash is the block's id; failing
    /// that, with an index, a header's commitment (what a pool shows, ADR
    /// 0114), and the answer says so in `matched_commitment`.
    fn block_by_hash(&self, hash: &str) -> Result<Option<Answer>> {
        if let Some(found) = self.block_by_id(hash)? {
            return Ok(Some(found));
        }
        let Some(index) = &self.index else {
            return Ok(None);
        };
        let Ok(commitment) = hash.parse::<Hash256>() else {
            return Ok(None);
        };
        for id in Self::index_err(index.by_commitment(&commitment))? {
            if let Some(found) = self.block_by_id(&id.to_string())? {
                return Ok(Some(found.with_field("matched_commitment", json!(hash))));
            }
        }
        Ok(None)
    }

    /// An active-chain block by its id; `None` if there is none.
    fn block_by_id(&self, hash: &str) -> Result<Option<Answer>> {
        match self.rpc("getblock", json!([hash])) {
            Ok(got) => {
                if got["height"].as_u64().is_some() && got["in_active_chain"] == true {
                    let info = self.rpc("getblockchaininfo", json!([]))?;
                    return Ok(Some(Answer::json(200, self.block_json(&got, &info)?)));
                }
                Ok(None)
            }
            Err(e) if e.is_block_not_found() => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn search(&self, hash: &str) -> Result<Answer> {
        if let Some(block) = self.block_by_hash(hash)? {
            return Ok(block);
        }
        self.tx(hash)
    }

    /// A transaction: mined (from the index), else waiting to be mined.
    /// One only in a cancelled block did not happen, and isn't found.
    fn tx(&self, hash: &str) -> Result<Answer> {
        if let Some(mined) = self.mined_tx(hash)? {
            return Ok(mined);
        }
        let entry = self.rpc("getmempoolentry", json!([hash]))?;
        if entry.is_null() {
            return Ok(Answer::not_found());
        }
        let outputs = entry["outputs"]
            .as_array()
            .ok_or(BackendError::Unavailable)?;
        let listed = outputs
            .iter()
            .take(MAX_OUTPUTS)
            .enumerate()
            .map(|(n, o)| {
                Ok(json!({
                    "n": n,
                    "address": o["address"].as_str(),
                    "amount": kstd(u64_of(o, "amount_units")?),
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Answer::json(
            200,
            json!({
                // The mempool never holds a coinbase.
                "kind": "standard",
                "txid": hash,
                "block_height": null,
                "block_hash": null,
                "time": null,
                "confirmations": 0,
                "final": false,
                // The node's mempool entry doesn't give them; they show
                // once the transaction is mined.
                "inputs": null,
                "input_count": null,
                "outputs": listed,
                "output_count": outputs.len(),
                "fee": kstd(u64_of(&entry, "fee_units")?),
                "size": null,
            }),
        ))
    }

    /// A mined transaction, from the index (ADR 0110); `None` without
    /// an index or if it isn't there.
    fn mined_tx(&self, hash: &str) -> Result<Option<Answer>> {
        let Some(index) = &self.index else {
            return Ok(None);
        };
        let txid: Hash256 = hash.parse().map_err(|_| BackendError::Unavailable)?;
        let Some(tx) = Self::index_err(index.tx(&txid))? else {
            return Ok(None);
        };
        // The index can be a moment behind the node, and just after a
        // reorganisation ahead of it or on the branch it left: only a block
        // the node has at that height counts. Otherwise the transaction is
        // looked for in the mempool, where a reorganisation puts it back.
        match self.rpc("getblockhash", json!([tx.height])) {
            Ok(h) if h.as_str() == Some(tx.block_hash.to_string().as_str()) => {}
            Ok(_) | Err(BackendError::Rpc { .. }) => return Ok(None),
            Err(e) => return Err(e),
        }
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let tip = u64_of(&info, "height")?;
        let final_height = info["final_height"].as_u64();
        let hrp = self.params.hrp;
        let inputs: Vec<Value> = tx
            .inputs
            .iter()
            .take(MAX_INPUTS)
            .map(|i| {
                json!({
                    "txid": i.prev_txid.to_string(),
                    "vout": i.prev_vout,
                    "address": address::encode(hrp, &i.lock).ok(),
                    "amount": kstd(i.amount),
                })
            })
            .collect();
        let outputs: Vec<Value> = tx
            .outputs
            .iter()
            .take(MAX_OUTPUTS)
            .enumerate()
            .map(|(n, o)| {
                // A data output pays no one.
                let address = (o.kind != "data")
                    .then(|| address::encode(hrp, &o.lock).ok())
                    .flatten();
                json!({
                    "n": n,
                    "address": address,
                    "amount": kstd(o.amount),
                    "kind": o.kind,
                })
            })
            .collect();
        Ok(Some(Answer::json(
            200,
            json!({
                "kind": if tx.coinbase { "coinbase" } else { "standard" },
                "txid": hash,
                "block_height": tx.height,
                "block_hash": tx.block_hash.to_string(),
                "time": tx.time,
                "confirmations": (tip + 1).saturating_sub(tx.height),
                "final": final_height.is_some_and(|f| tx.height <= f),
                "inputs": inputs,
                "input_count": tx.inputs.len(),
                "outputs": outputs,
                "output_count": tx.outputs.len(),
                "fee": kstd(tx.fee),
                "size": tx.size,
            }),
        )))
    }

    /// An address's coins and a page of its transactions, from the index
    /// (ADR 0110). Mined transactions only: one waiting to be mined
    /// shows once it is in a block.
    fn address(&self, lock: &[u8; 32], limit: u64, before: Option<Cursor>) -> Result<Answer> {
        let Some(index) = &self.index else {
            return Ok(Answer::not_found());
        };
        let limit = usize::try_from(limit).map_err(|_| BackendError::Unavailable)?;
        let Some(info) = Self::index_err(index.address_page(lock, limit, before))? else {
            return Ok(Answer::not_found());
        };
        let text = address::encode(self.params.hrp, lock).map_err(|_| BackendError::Unavailable)?;
        let txs = info
            .txs
            .iter()
            .map(|t| {
                json!({
                    "txid": t.txid.to_string(),
                    "height": t.height,
                    "time": t.time,
                    "amount": signed_kstd(t.change),
                })
            })
            .collect::<Vec<_>>();
        let next = info
            .txs
            .last()
            .filter(|_| info.more)
            .map(|t| t.cursor().text());
        Ok(Answer::json(
            200,
            json!({
                "kind": "address",
                "address": text,
                "balance": kstd(info.balance),
                "total_received": kstd(info.total_received),
                "total_sent": kstd(info.total_sent),
                "tx_count": info.tx_count,
                "txs": txs,
                "next": next,
            }),
        ))
    }

    fn stake(&self) -> Result<Answer> {
        let stake = self.rpc("getstakeinfo", json!([]))?;
        let active = stake["voting_active"]
            .as_bool()
            .ok_or(BackendError::Unavailable)?;
        Ok(Answer::json(
            200,
            json!({
                "total_staked": kstd(u64_of(&stake, "staked_units")?),
                "stake_count": u64_of(&stake, "stakes")?,
                // Stakes old enough to be drawn for a block's committee.
                "validator_count": u64_of(&stake, "eligible_stakes")?,
                "eligible_staked": kstd(u64_of(&stake, "eligible_units")?),
                "voting_active": active,
                "apr_bp": if active {
                    Some(u64_of(&stake, "staking_apr_basis_points")?)
                } else {
                    None
                },
                "min_voting_stakes": u64_of(&stake, "min_voting_stakes")?,
                "voting_starts_height": u64_of(&stake, "first_voting_height")?,
            }),
        ))
    }

    /// One fund: its address from this network's parameters, its balance
    /// from the node (which must name the same address), and what it has
    /// ever received, from the index.
    fn fund(&self, lock: &[u8; 32], node: &Value) -> Result<Value> {
        let text = address::encode(self.params.hrp, lock).map_err(|_| BackendError::Unavailable)?;
        if node["address"].as_str() != Some(text.as_str()) {
            return Err(BackendError::Unavailable);
        }
        let received = match &self.index {
            Some(index) => {
                Some(Self::index_err(index.address_totals(lock))?.map_or(0, |a| a.total_received))
            }
            None => None,
        };
        Ok(json!({
            "address": text,
            "balance": kstd(u64_of(node, "total_units")?),
            "spendable": kstd(u64_of(node, "spendable_units")?),
            "total_received": received.map(kstd),
        }))
    }

    fn funds(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let height = u64_of(&info, "height")?;
        let minted = u64_of(&info, "minted_units")?;
        let max = u64_of(&info, "max_supply_units")?;
        let funds = self.rpc("getfundinfo", json!([]))?;
        let next = height + 1;
        let parts = subsidy_parts(next, self.params);
        let interval = self.params.halving_interval.max(1);
        let next_halving = (height / interval + 1) * interval;
        Ok(Answer::json(
            200,
            json!({
                "height": height,
                "dev_fund": self.fund(&self.params.dev_fund_lock.0, &funds["dev_fund"])?,
                "lp_fund": self.fund(&self.params.lp_lock.0, &funds["liquidity_pool"])?,
                // The next block's: its whole subsidy, the 70% paid
                // through the coinbase (before fees, and before any
                // scaling by votes while voting is in force), and the 30%
                // staking budget.
                "block_subsidy": kstd(block_subsidy(next, self.params).units()),
                "block_reward": kstd(parts.pow.units()),
                "staking_budget": kstd(parts.staking.units()),
                // Each fund's share of every coinbase, in basis points.
                "fund_share_bp": DEV_FUND_PER_MILLE * 10,
                "halving_interval": interval,
                "next_halving_height": next_halving,
                "blocks_to_halving": next_halving - height,
                "issued": kstd(minted),
                "max": kstd(max),
                "issued_pct": percent(minted, max),
                // Unissued (not part of `issued`): staking yield above
                // the 35% ceiling, kept to top the rate up to 1% later.
                "staking_reserve": kstd(u64_of(&info, "staking_reserve_units")?),
            }),
        ))
    }

    fn pools(&self) -> Answer {
        let network = self.params.network.name();
        let list = self
            .pools
            .iter()
            .map(|pool| {
                let stats = pool
                    .stats_url
                    .as_deref()
                    .and_then(|url| self.backend.pool_stats(url));
                pool_json(pool, stats.as_ref(), network)
            })
            .collect();
        Answer::json(200, Value::Array(list))
    }

    /// The two funds' balances, from the node, each checked against the
    /// address this network's parameters fix for it.
    fn fund_balances(&self) -> Result<(u64, u64)> {
        let funds = self.rpc("getfundinfo", json!([]))?;
        let balance = |lock: &[u8; 32], node: &Value| -> Result<u64> {
            let text =
                address::encode(self.params.hrp, lock).map_err(|_| BackendError::Unavailable)?;
            if node["address"].as_str() != Some(text.as_str()) {
                return Err(BackendError::Unavailable);
            }
            u64_of(node, "total_units")
        };
        Ok((
            balance(&self.params.dev_fund_lock.0, &funds["dev_fund"])?,
            balance(&self.params.lp_lock.0, &funds["liquidity_pool"])?,
        ))
    }

    /// The circulating figure (ADR 0125) from coins issued and the
    /// funds' balances. Funds holding more than was ever issued can't be
    /// right: unavailable.
    fn circulating_of(minted: u64, dev: u64, lp: u64) -> Result<u64> {
        if !CIRCULATING_EXCLUDES_FUNDS {
            return Ok(minted);
        }
        minted
            .checked_sub(total([dev, lp])?)
            .ok_or(BackendError::Unavailable)
    }

    fn supply(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let minted = u64_of(&info, "minted_units")?;
        let (dev, lp) = self.fund_balances()?;
        let circulating = Self::circulating_of(minted, dev, lp)?;
        Ok(Answer::json(
            200,
            json!({
                "height": u64_of(&info, "height")?,
                // Coins issued so far; the Staking Reserve is unissued and
                // not part of it.
                "total": kstd(minted),
                "circulating": kstd(circulating),
                "max": kstd(u64_of(&info, "max_supply_units")?),
                "staking_reserve": kstd(u64_of(&info, "staking_reserve_units")?),
                "dev_fund": kstd(dev),
                "lp_fund": kstd(lp),
                "circulating_rule": if CIRCULATING_EXCLUDES_FUNDS {
                    "total_less_funds"
                } else {
                    "total"
                },
                "definitions": supply_definitions(),
            }),
        ))
    }

    fn supply_total(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        Ok(Answer::text(kstd(u64_of(&info, "minted_units")?)))
    }

    fn supply_circulating(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let minted = u64_of(&info, "minted_units")?;
        let (dev, lp) = self.fund_balances()?;
        Ok(Answer::text(kstd(Self::circulating_of(minted, dev, lp)?)))
    }

    /// The figures coin trackers and listing sites read, in one answer.
    fn stats(&self) -> Result<Answer> {
        let view = self.chain_view()?;
        let stake = self.rpc("getstakeinfo", json!([]))?;
        let voting = stake["voting_active"]
            .as_bool()
            .ok_or(BackendError::Unavailable)?;
        let best_hash = view.info["best_block_hash"]
            .as_str()
            .filter(|h| hex64(h))
            .map(str::to_ascii_lowercase)
            .ok_or(BackendError::Unavailable)?;
        // The node's best block and the walk's tip must agree, or the two
        // calls straddled a new block: unavailable, asked again next time.
        if best_hash != view.tip.hash {
            return Err(BackendError::Unavailable);
        }
        let (avg_window, avg_secs) = match &view.avg_block_secs {
            Some((n, secs)) => (Some(*n), Some(secs.clone())),
            None => (None, None),
        };
        Ok(Answer::json(
            200,
            json!({
                "network": self.params.network.name(),
                "height": view.height,
                "best_block_hash": best_hash,
                "best_block_time": view.tip.time,
                "avg_block_secs": avg_secs,
                "avg_block_window": avg_window,
                "target_block_secs": self.params.algo_spacing / ALGOS as u64,
                "lanes": view.lanes.iter().map(|l| json!({
                    "algo": l.algo,
                    "difficulty": l.difficulty,
                    "hashrate_hps": l.hashrate_hps,
                    "share_bp": l.share_bp,
                })).collect::<Vec<_>>(),
                "total_staked": kstd(u64_of(&stake, "staked_units")?),
                "stake_count": u64_of(&stake, "stakes")?,
                "voting_active": voting,
                "apr_bp": if voting {
                    Some(u64_of(&stake, "staking_apr_basis_points")?)
                } else {
                    None
                },
                "finalized_height": view.info["final_height"].as_u64(),
            }),
        ))
    }

    fn block_count(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        Ok(Answer::text(u64_of(&info, "height")?.to_string()))
    }

    fn tip_hash(&self) -> Result<Answer> {
        let info = self.rpc("getblockchaininfo", json!([]))?;
        let hash = info["best_block_hash"]
            .as_str()
            .filter(|h| hex64(h))
            .ok_or(BackendError::Unavailable)?;
        Ok(Answer::text(hash.to_ascii_lowercase()))
    }

    /// A per-lane alias: every lane's figure by algorithm name (JSON), or
    /// one lane's as a bare number.
    fn per_lane(&self, algo: Option<u8>, figure: impl Fn(&Lane) -> String) -> Result<Answer> {
        let view = self.chain_view()?;
        match algo {
            Some(a) => view
                .lanes
                .get(usize::from(a))
                .map(|l| Answer::text(figure(l)))
                .ok_or(BackendError::Unavailable),
            None => {
                let map: serde_json::Map<String, Value> = view
                    .lanes
                    .iter()
                    .map(|l| (l.algo.to_string(), Value::String(figure(l))))
                    .collect();
                Ok(Answer::json(200, Value::Object(map)))
            }
        }
    }
}

/// Each seed folder's file for `day` under `dir`, merged, and how many
/// were read. A file that doesn't check out is left out (it came from
/// another machine: [`DayCounts::from_bytes`] checks everything).
pub fn read_seed_days(dir: &std::path::Path, day: u64) -> (DayCounts, usize) {
    let mut merged = DayCounts::new(day);
    let mut seeds = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (merged, 0);
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort();
    for folder in folders.into_iter().take(MAX_SEEDS) {
        let file = folder.join(format!("day-{day}.counts"));
        let fits = std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= MAX_DAY_FILE);
        if !fits {
            continue;
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        if let Ok(counts) = DayCounts::from_bytes(&bytes) {
            if counts.day == day {
                merged.merge(&counts);
                seeds += 1;
            }
        }
    }
    (merged, seeds)
}

/// `day` (days since 1970-01-01) as "YYYY-MM-DD" (UTC), by the usual
/// civil-from-days arithmetic.
pub fn civil_date(day: u64) -> String {
    let z = day as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages_are_exact_to_four_places() {
        assert_eq!(percent(0, 100), "0.0000");
        assert_eq!(percent(1_450_492_291_944, 2_100_000_000_000_000), "0.0690");
        assert_eq!(percent(21, 21), "100.0000");
        assert_eq!(percent(1, 3), "33.3333");
        assert_eq!(percent(5, 0), "0.0000");
    }
}
