//! Pool mining in the wallet (roadmap phase 6; WIRING.md, Mine): the pool
//! list Mine shows, and the pool addresses Start mines for.
//!
//! - **The list.** On test networks, the official pool's row comes from
//!   its own read-only stats (`kstd-pool serve --stats`, `GET /stats`):
//!   power per lane, miners, its share of recent blocks, fee and minimum
//!   payout. No made-up pools: a figure that can't be had is "–". On
//!   Keystead mainnet the list is empty (pool mining isn't open there), and
//!   Mine keeps its preview.
//! - **The stats are another party's answer.** The body is bounded, every
//!   number is range-checked, a pool on another network is not listed as
//!   reachable, and nothing it sends is shown but numbers formatted here.
//! - **Mining for a pool** needs only this wallet's receive address: the
//!   pool pays it, and no key is shared (`keystead_miner::pool::PoolWork`).
//!   The pool's address is checked here before anything connects.
//! - **Mining machines (ASICs)** connect to the pool themselves: the list
//!   says where (each ASIC lane's address and difficulty, from the stats),
//!   and the wallet never drives them (docs/plans/asic-lanes.md, part 7).
//!   Where the pool pays the parent coins they earn (BTC, LTC) is linked
//!   separately: the wallet signs a plain-words message with the mining
//!   address's KSTD key, after the user approves its exact text, and posts
//!   it to the pool (`POST /miner/<address>/addresses`). A machine's login
//!   can't set it: anyone can log in as any address (review of part B).
//!   The pool answers with a read token, kept in `pool-links.json`.
//! - **What the pool holds for this wallet** (`GET /miner/<address>`): KSTD
//!   for the current mining address and each linked one, and the parent
//!   coins only for a linked address, with its token. Another party's
//!   answer like the stats: bounded, range-checked, numbers only.

use std::io::Read;
use std::time::Duration;

use keystead_common::Amount;
use keystead_consensus::Network;
use serde::{Deserialize, Serialize};

use crate::UserError;

/// Where the pool's stats are read instead of the network's official pool
/// (a pool someone runs themselves). Its stats then say its port and
/// address: the person who set this chose that pool.
pub const POOL_STATS_ENV: &str = "KEYSTEAD_POOL_STATS";
/// The pool on regtest: a `kstd-pool serve --stats` on this computer,
/// whose stats say its port and address.
const REGTEST_POOL_STATS: &str = "http://127.0.0.1:3380";

/// A network's official pool, fixed in the signed release (report by
/// squ11z1, the pool endpoints review). Where Start
/// connects and the pool a signed link names come from here only; the
/// pool's `/stats` answer is shown, never trusted for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OfficialPool {
    /// `/stats` and `/miner/`, over HTTPS only.
    api: &'static str,
    /// The stratum server: CPU and GPU lanes on `port`.
    host: &'static str,
    port: u16,
    /// The lanes for mining machines: algorithm, port, parent coin.
    asic: &'static [(&'static str, u16, Option<&'static str>)],
    /// The pool's own KSTD address, which a signed link names.
    address: &'static str,
    /// Stratum over TLS for the CPU and GPU lanes (ADR 0118): its port,
    /// and the SHA-256 of the pool's certificate, which the miner pins.
    tls: Option<(u16, &'static str)>,
}

/// The official testnet pool (tools/seed-node/README.md, the pool server
/// since 2026-11-18). Stratum by address, as the seeds are; its HTTP side
/// through the Cloudflare tunnel, as the explorer API is.
const TESTNET_POOL: OfficialPool = OfficialPool {
    api: "https://pool.keysteadcoin.com",
    host: keystead_miner::official_pool::TESTNET.host,
    port: keystead_miner::official_pool::TESTNET.plain_port,
    asic: &[
        ("sha256d", 3334, Some("BTC")),
        ("scrypt", 3335, Some("LTC")),
    ],
    address: "tkstd1qpv2pyn88j68pdfgdxyrwdyp0nh8lv3d0ra0tpekm8gz99t4w866yjj37yl",
    // Shared with kstd-miner, so the two pin the same certificate.
    tls: Some((
        keystead_miner::official_pool::TESTNET.tls_port,
        keystead_miner::official_pool::TESTNET.tls_pin,
    )),
};

/// The official mainnet pool (DECISION #89, settled by ADR 0105's addendum
/// of 2026-12-16: it runs from genesis). Stratum by name, its HTTP side
/// through a Cloudflare tunnel as testnet's. The ASIC lanes have no parent
/// coin: a standalone parent, KSTD only (owner, 2026-12-20). The address
/// is the pool server's payout key's, from its `keys` phase (2026-12-20).
const MAINNET_POOL: Option<OfficialPool> = Some(OfficialPool {
    api: "https://mainnet-pool-api.keysteadcoin.com",
    host: keystead_miner::official_pool::MAINNET.host,
    port: keystead_miner::official_pool::MAINNET.plain_port,
    asic: &[("sha256d", 3334, None), ("scrypt", 3335, None)],
    address: "kstd1qqtaeqwz2kxpves55vvsjlmdq6lkzratw2r4l49rfuxl438kjpaqs9lmg94",
    tls: Some((
        keystead_miner::official_pool::MAINNET.tls_port,
        keystead_miner::official_pool::MAINNET.tls_pin,
    )),
});

/// Refused on mainnet for any pool but the official one over TLS.
const MAINNET_OFFICIAL_ONLY: &str =
    "On mainnet the wallet mines only for the official pool for now, over its encrypted address.";

/// Whether `network` has a pool to mine for (the official one, or on test
/// networks one chosen by [`POOL_STATS_ENV`]).
pub fn has_pool(network: Network) -> bool {
    source(network).is_some()
}

/// Where a network's pool details come from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// Fixed in this release: `/stats` is for display only.
    Official(OfficialPool),
    /// A pool on this computer (regtest) or the one [`POOL_STATS_ENV`]
    /// names: its stats say its port, lanes and address.
    Chosen { base: String },
}

impl Source {
    /// The base for `/stats` and `/miner/`. The official pool's is used only
    /// over HTTPS, so a network attacker can't answer for it.
    fn api(&self) -> Option<&str> {
        match self {
            Source::Official(pool) => pool.api.starts_with("https://").then_some(pool.api),
            Source::Chosen { base } => Some(base),
        }
    }
}

/// The pool details on `network`, if it has a pool.
fn source(network: Network) -> Option<Source> {
    let official = match network {
        Network::Regtest => None,
        Network::Testnet => Some(TESTNET_POOL),
        Network::Mainnet => MAINNET_POOL,
    };
    // The override is for test networks only, as pool mining is for now.
    if network != Network::Mainnet {
        if let Ok(url) = std::env::var(POOL_STATS_ENV) {
            let base = url.trim().trim_end_matches('/').to_string();
            return (!base.is_empty()).then_some(Source::Chosen { base });
        }
    }
    match (network, official) {
        (_, Some(pool)) => Some(Source::Official(pool)),
        (Network::Regtest, None) => Some(Source::Chosen {
            base: REGTEST_POOL_STATS.to_string(),
        }),
        _ => None,
    }
}
/// What the wallet's miner tells a pool it is.
pub const WORKER: &str = "keystead-wallet";
const STATS_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_STATS_BYTES: u64 = 64 * 1024;
/// The longest pool address typed or read.
const MAX_ADDRESS: usize = 255;
/// Shown where a figure can't be had.
const NONE: &str = "–";

/// One pool as Mine lists it (`MiningPool` in `MiningPools.data.ts`).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MiningPoolInfo {
    pub id: String,
    pub name: String,
    pub note: String,
    /// Pool power per lane, formatted ("411 kH/s"), or "–".
    pub cpu_rate: String,
    pub gpu_rate: String,
    pub fee_bp: Option<u32>,
    /// Its share of the last blocks, in basis points.
    pub share_bp: Option<u32>,
    pub miners: Option<u64>,
    /// "10 KSTD", or "–".
    pub min_payout: String,
    pub official: bool,
    /// Where the miner connects per lane (one port serves every lane);
    /// empty when the pool has no address on this network.
    pub cpu_url: String,
    pub gpu_url: String,
    /// The pool's lanes for mining machines (SHA-256, Scrypt), if any.
    pub asic: Vec<AsicLaneInfo>,
}

/// A pool lane for mining machines, as Mine shows it.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AsicLaneInfo {
    /// "sha256d" or "scrypt".
    pub algo: String,
    /// "stratum+tcp://host:port".
    pub url: String,
    /// The lane's pool power, formatted, or "-".
    pub rate: String,
    /// Where a machine starts and the least it is moved down to, in the
    /// lane's own units (Bitcoin's, or Litecoin's for Scrypt), formatted.
    pub start_difficulty: String,
    pub min_difficulty: String,
    /// The real parent chain the lane also mines ("BTC" or "LTC"), or
    /// none for a lane that mines Keystead alone.
    pub parent: Option<String>,
}

/// What the pool holds in one coin, formatted ("1.25"), in that coin.
#[derive(Serialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct HeldCoin {
    /// "KSTD", "BTC" or "LTC".
    pub coin: String,
    /// Its part of found blocks not yet mature.
    pub maturing: String,
    /// Matured, waiting for the next payout.
    pub owed: String,
    /// In a payout made and not yet confirmed paid.
    pub in_payout: String,
    /// Whether anything at all is held.
    pub any: bool,
    /// For a parent coin: whether the pool has an address to pay it to.
    pub address_set: bool,
}

/// What the official pool holds for this wallet's addresses.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PoolHoldings {
    /// KSTD first, then each parent coin the pool mines or holds.
    pub coins: Vec<HeldCoin>,
}

/// The most of a coin's base units an answer may claim: more than any of
/// KSTD, BTC or LTC can ever exist.
const MAX_HELD_UNITS: u64 = 10_000_000_000_000_000;
/// The wallet addresses asked about, at most: the current mining address
/// and the linked ones, newest first (the address a machine was set up with
/// moves on once it is paid).
pub const MAX_HOLDINGS_ADDRESSES: usize = 4;
/// Where the links to the pool are kept, beside the wallet.
pub const POOL_LINKS_FILE: &str = "pool-links.json";
/// Links kept, at most (the newest).
const MAX_LINKS: usize = 8;
/// The largest answer to a link read.
const MAX_LINK_ANSWER_BYTES: u64 = 4 * 1024;

/// One mining address linked to the official pool: the parent addresses
/// its signed message gave, and the token that reads its parent figures.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PoolLink {
    pub address: String,
    /// The pool linked to (its KSTD address, as its signed message named).
    #[serde(default)]
    pub pool: String,
    pub token: String,
    pub btc: Option<String>,
    pub ltc: Option<String>,
    pub time: u64,
}

/// Every link, newest first.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct PoolLinks {
    pub links: Vec<PoolLink>,
}

impl PoolLinks {
    pub fn load(wallet_dir: &std::path::Path) -> Self {
        std::fs::read(wallet_dir.join(POOL_LINKS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Saved whole or not at all, readable by this account only: it holds
    /// the read tokens and which BTC/LTC addresses go with which mining
    /// address (re-review of part B, info).
    pub fn save(&self, wallet_dir: &std::path::Path) -> Result<(), UserError> {
        use std::io::Write;
        let failed = |_| UserError::from("Could not save the link to the pool.");
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let path = wallet_dir.join(POOL_LINKS_FILE);
        let tmp = wallet_dir.join(format!("{POOL_LINKS_FILE}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut file =
            keystead_wallet_core::private_file::create_new_private(&tmp).map_err(failed)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(failed)?;
        drop(file);
        std::fs::rename(&tmp, &path).map_err(failed)
    }

    /// Records `link`, replacing an older one for the same address.
    pub fn put(&mut self, link: PoolLink) {
        self.links.retain(|l| l.address != link.address);
        self.links.insert(0, link);
        self.links.truncate(MAX_LINKS);
    }

    pub fn get(&self, address: &str) -> Option<&PoolLink> {
        self.links.iter().find(|l| l.address == address)
    }
}

/// What Mine shows about the link for the current mining address.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PoolLinkInfo {
    /// The parent addresses the pool has for it, if linked.
    pub linked_btc: Option<String>,
    pub linked_ltc: Option<String>,
    pub linked: bool,
    /// This wallet's addresses now (for coins turned on): what a new link
    /// would give.
    pub btc: Option<String>,
    pub ltc: Option<String>,
    /// Whether the pool still takes the link's token: `None` when it
    /// couldn't be asked. "Linked" is never only this wallet's word.
    pub confirmed: Option<bool>,
}

/// The pool's own KSTD address, which a signed link names so it can't be
/// taken to another pool: the official pool's is fixed in this release and
/// never read from the network; a chosen pool's comes from its stats.
pub fn pool_identity(network: Network) -> Result<String, UserError> {
    match source(network) {
        Some(Source::Official(pool)) => Ok(pool.address.to_string()),
        Some(Source::Chosen { base }) => fetch_stats(&base, network)
            .and_then(|s| s.pool_address)
            .ok_or_else(|| "Couldn't reach the pool. Try again later.".into()),
        None => Err("There is no pool to link to on this network.".into()),
    }
}

/// The base for `/stats` and `/miner/` on `network`.
fn api_base(network: Network) -> Option<String> {
    source(network)?.api().map(str::to_string)
}

/// Whether a link to the pool, and its read token, travel over HTTPS.
pub fn link_is_encrypted(network: Network) -> bool {
    api_base(network).is_some_and(|base| base.starts_with("https://"))
}

/// Whether the pool still takes `token` for `address`: its answer shows the
/// parent coins only to the token's holder. `None` when it can't be asked.
pub fn link_confirmed(network: Network, address: &str, token: &str) -> Option<bool> {
    let base = api_base(network)?;
    if !plain_address(address) {
        return None;
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(STATS_TIMEOUT)
        .redirects(0)
        .build();
    let response = agent
        .get(&format!("{base}/miner/{address}"))
        .set("X-Keystead-Token", token)
        .call()
        .ok()?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_STATS_BYTES)
        .read_to_end(&mut body)
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&body).ok()?;
    if v.get("network")?.as_str()? != network.name() {
        return None;
    }
    Some(v.get("parents")?.is_array())
}

/// Posts a signed link to the official pool; its read token back.
pub fn post_link(
    network: Network,
    address: &str,
    btc: Option<&str>,
    ltc: Option<&str>,
    time: u64,
    signature: &str,
) -> Result<String, UserError> {
    let base = api_base(network)
        .ok_or_else(|| UserError::from("There is no pool to link to on this network."))?;
    if !plain_address(address) {
        return Err("That isn't one of this wallet's addresses.".into());
    }
    let agent = ureq::AgentBuilder::new()
        .timeout(STATS_TIMEOUT)
        .redirects(0)
        .build();
    let body = serde_json::json!({"btc": btc, "ltc": ltc, "time": time, "signature": signature});
    let response = match agent
        .post(&format!("{base}/miner/{address}/addresses"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
    {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => {
            // The pool's reason is another party's text: not shown.
            drop(r);
            return Err("The pool refused the link. Try again in a minute.".into());
        }
        Err(_) => return Err("Couldn't reach the pool. Try again later.".into()),
    };
    let mut answer = Vec::new();
    response
        .into_reader()
        .take(MAX_LINK_ANSWER_BYTES)
        .read_to_end(&mut answer)
        .map_err(|_| UserError::from("Couldn't read the pool's answer."))?;
    let v: serde_json::Value = serde_json::from_slice(&answer)
        .map_err(|_| UserError::from("The pool's answer wasn't understood."))?;
    v.get("token")
        .and_then(|t| t.as_str())
        .filter(|t| t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
        .ok_or_else(|| "The pool's answer wasn't understood.".into())
}

/// Only an address of this wallet's own form (lowercase bech32) goes into
/// a request's path.
fn plain_address(address: &str) -> bool {
    !address.is_empty()
        && address.len() <= 128
        && address
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Per coin: [maturing, owed, in payout], and whether an address is set.
type Held = (&'static str, [u64; 3], bool);

/// One coin's amounts in an answer, range-checked.
fn held_units(v: &serde_json::Value) -> Option<[u64; 3]> {
    let get = |name: &str| v.get(name)?.as_u64().filter(|u| *u <= MAX_HELD_UNITS);
    Some([get("maturing")?, get("owed")?, get("in_payout")?])
}

/// Reads one `/miner/` answer, refusing anything malformed, out of range,
/// or of another network.
fn parse_holdings(body: &[u8], network: Network) -> Option<Vec<Held>> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v.get("network")?.as_str()? != network.name() {
        return None;
    }
    let mut out = vec![("KSTD", held_units(v.get("kstd")?)?, true)];
    // Null without the address's read token: KSTD only.
    let parents = match v.get("parents")? {
        serde_json::Value::Null => return Some(out),
        p => p.as_array()?,
    };
    for p in parents.iter().take(4) {
        let coin = match p.get("coin")?.as_str()? {
            "btc" => "BTC",
            "ltc" => "LTC",
            _ => continue,
        };
        if out.iter().any(|(c, _, _)| *c == coin) {
            continue;
        }
        let set = p.get("address_set")?.as_bool()?;
        out.push((coin, held_units(p)?, set));
    }
    Some(out)
}

/// Adds one address's answer into the running sums.
fn add_held(sums: &mut Vec<Held>, answer: Vec<Held>) {
    for (coin, units, set) in answer {
        match sums.iter_mut().find(|(c, _, _)| *c == coin) {
            Some((_, sum, any_set)) => {
                for (s, u) in sum.iter_mut().zip(units) {
                    *s = s.saturating_add(u);
                }
                *any_set |= set;
            }
            None => sums.push((coin, units, set)),
        }
    }
}

/// What the official pool holds for `addresses` (the current mining
/// address and the linked ones, each with its read token if linked), added
/// up per coin; `None` when there is no pool on this network or it can't be
/// read. A parent coin counts as having an address when any of them gave
/// one.
pub fn pool_holdings(
    network: Network,
    addresses: &[(String, Option<String>)],
) -> Option<PoolHoldings> {
    let base = api_base(network)?;
    let agent = ureq::AgentBuilder::new()
        .timeout(STATS_TIMEOUT)
        .redirects(0)
        .build();
    let mut sums: Vec<Held> = Vec::new();
    for (address, token) in addresses.iter().take(MAX_HOLDINGS_ADDRESSES) {
        if !plain_address(address) {
            continue;
        }
        let mut request = agent.get(&format!("{base}/miner/{address}"));
        if let Some(token) = token {
            request = request.set("X-Keystead-Token", token);
        }
        let response = request.call().ok()?;
        let mut body = Vec::new();
        response
            .into_reader()
            .take(MAX_STATS_BYTES)
            .read_to_end(&mut body)
            .ok()?;
        add_held(&mut sums, parse_holdings(&body, network)?);
    }
    Some(holdings_of(&sums))
}

fn holdings_of(sums: &[Held]) -> PoolHoldings {
    // Every coin here has 8 decimals, as KSTD has.
    let text = |u: u64| Amount::from_units(u).to_kstd_string();
    PoolHoldings {
        coins: sums
            .iter()
            .map(|(coin, [maturing, owed, in_payout], set)| HeldCoin {
                coin: (*coin).to_string(),
                maturing: text(*maturing),
                owed: text(*owed),
                in_payout: text(*in_payout),
                any: *maturing > 0 || *owed > 0 || *in_payout > 0,
                address_set: *set,
            })
            .collect(),
    }
}

/// How an encrypted pool address starts (ADR 0118).
pub const TLS_SCHEME: &str = "stratum+ssl://";

/// Where a lane connects: `host:port`, and the certificate it pins when
/// the connection is TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolTarget {
    pub addr: String,
    pub pin: Option<keystead_miner::tls::Fingerprint>,
}

impl std::fmt::Display for PoolTarget {
    /// As the log shows it: "162.35.47.84:3443 (encrypted)".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pin {
            Some(_) => write!(f, "{} (encrypted)", self.addr),
            None => f.write_str(&self.addr),
        }
    }
}

/// Where a lane mines for `url` on `network`. A `stratum+ssl://` address
/// must be the official pool's TLS port, whose certificate this release
/// pins; any other TLS address is refused (no other pool's key is known
/// to the wallet). A plain address is checked as [`stratum_address`].
pub fn pool_target(network: Network, url: &str) -> Result<PoolTarget, UserError> {
    let url = url.trim();
    let Some(rest) = url.strip_prefix(TLS_SCHEME) else {
        let addr = stratum_address(url)?;
        // The official pool's miners connect encrypted: its plain port is
        // never used from here, even if typed (ADR 0118, review L).
        if let Some(Source::Official(pool)) = source(network) {
            if let Some((port, _)) = pool.tls {
                if addr == format!("{}:{}", pool.host, pool.port) {
                    return Err(format!(
                        "The official pool's miners connect encrypted. Use {TLS_SCHEME}{}:{port}.",
                        pool.host
                    ));
                }
            }
        }
        // On mainnet only the official pool, encrypted and pinned, until
        // other pools come with their own pin (ADR 0124: over plain stratum
        // the payout address can be rewritten on the way).
        if network == Network::Mainnet {
            return Err(MAINNET_OFFICIAL_ONLY.into());
        }
        return Ok(PoolTarget { addr, pin: None });
    };
    let addr = stratum_address(rest)?;
    let official = match source(network) {
        Some(Source::Official(pool)) => pool.tls.and_then(|(port, pin)| {
            (addr == format!("{}:{port}", pool.host))
                .then(|| keystead_miner::tls::parse_fingerprint(pin))
                .flatten()
        }),
        _ => None,
    };
    match official {
        Some(pin) => Ok(PoolTarget {
            addr,
            pin: Some(pin),
        }),
        None => Err(
            "An encrypted (stratum+ssl) pool address can only be the official pool's for now."
                .into(),
        ),
    }
}

/// `host:port` from a pool address as typed ("stratum+tcp://host:port" or
/// "host:port"). Refused unless it is a plain host name or IPv4 address
/// and a port: nothing else reaches the network.
pub fn stratum_address(url: &str) -> Result<String, UserError> {
    let bad = || -> UserError {
        "That pool address can't be used. It looks like stratum+tcp://pool.example:3333.".into()
    };
    let url = url.trim();
    if url.is_empty() {
        return Err("This pool has no address on this network yet.".into());
    }
    if url.len() > MAX_ADDRESS {
        return Err(bad());
    }
    let rest = url.strip_prefix("stratum+tcp://").unwrap_or(url);
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = rest.rsplit_once(':').ok_or_else(bad)?;
    let port: u16 = port.parse().map_err(|_| bad())?;
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && !host.starts_with(['-', '.'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !host_ok || port == 0 {
        return Err(bad());
    }
    Ok(format!("{host}:{port}"))
}

/// Tries per second, as the list shows it: three figures and a unit.
pub fn rate_text(per_second: u64) -> String {
    const UNITS: [&str; 6] = ["H/s", "kH/s", "MH/s", "GH/s", "TH/s", "PH/s"];
    let mut value = per_second as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    let text = if unit == 0 || value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    };
    format!("{text} {}", UNITS[unit])
}

/// The host of a chosen pool's `http://host:port` (or `https://`) URL: its
/// stratum server is on the same host.
fn host_of(base: &str) -> Option<&str> {
    let rest = base
        .strip_prefix("http://")
        .or_else(|| base.strip_prefix("https://"))?;
    let authority = rest.split('/').next()?;
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    (!host.is_empty()).then_some(host)
}

/// What the official pool's stats say, checked.
#[derive(Debug, PartialEq)]
struct Stats {
    fee_bp: u32,
    min_payout: u64,
    stratum_port: u16,
    miners: u64,
    share_bp: Option<u32>,
    cpu: Option<u64>,
    gpu: Option<u64>,
    /// Whether the pool mines each lane at all (it lists the lane).
    has_cpu: bool,
    has_gpu: bool,
    asic: Vec<AsicStats>,
    /// The pool's own KSTD address, if it gives one of plain form.
    pool_address: Option<String>,
}

/// An ASIC lane in the stats, checked.
#[derive(Debug, PartialEq)]
struct AsicStats {
    algo: &'static str,
    port: u16,
    rate: Option<u64>,
    start: f64,
    min: f64,
    parent: Option<&'static str>,
}

/// A difficulty a pool sent: a positive, finite number of sane size.
fn difficulty_of(v: Option<&serde_json::Value>) -> Option<f64> {
    v?.as_f64()
        .filter(|d| d.is_finite() && *d > 0.0 && *d < 1e18)
}

/// A difficulty for people: whole numbers with separators ("65,536"), and
/// small ones to a few figures ("0.0039").
pub fn difficulty_text(d: f64) -> String {
    if d >= 1.0 && d.fract() == 0.0 {
        let digits = format!("{d:.0}");
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(c);
        }
        out
    } else if d >= 1.0 {
        format!("{d:.2}")
    } else {
        format!("{d:.6}").trim_end_matches('0').to_string()
    }
}

/// Reads a stats body, refusing anything malformed, out of range, or of
/// another network.
fn parse_stats(body: &[u8], network: Network) -> Option<Stats> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if v.get("network")?.as_str()? != network.name() {
        return None;
    }
    let fee_bp = u32::try_from(v.get("fee_bp")?.as_u64()?)
        .ok()
        .filter(|f| *f <= 10_000)?;
    let min_payout = v.get("min_payout")?.as_u64()?;
    let stratum_port = u16::try_from(v.get("stratum_port")?.as_u64()?)
        .ok()
        .filter(|p| *p != 0)?;
    let miners = v.get("miners")?.as_u64()?;
    let share_bp = v.get("recent_blocks").and_then(|r| {
        let found = r.get("found")?.as_u64()?;
        let of = r.get("of")?.as_u64()?;
        // u128: a hostile count can't overflow (review L1).
        (of > 0 && found <= of).then(|| (u128::from(found) * 10_000 / u128::from(of)) as u32)
    });
    let find = |name: &str| {
        v.get("lanes")?
            .as_array()?
            .iter()
            .take(8)
            .find(|l| l.get("algo").and_then(|a| a.as_str()) == Some(name))
    };
    let lane = |name: &str| find(name)?.get("hashes_per_second")?.as_u64();
    // The ASIC lanes: each field checked, a lane with anything amiss left
    // out (not the whole pool).
    let asic = v
        .get("lanes")
        .and_then(|l| l.as_array())
        .map(|lanes| {
            lanes
                .iter()
                .take(8)
                .filter(|l| l.get("asic").and_then(|a| a.as_bool()) == Some(true))
                .filter_map(|l| {
                    let algo = match l.get("algo")?.as_str()? {
                        "sha256d" => "sha256d",
                        "scrypt" => "scrypt",
                        _ => return None,
                    };
                    let port = u16::try_from(l.get("port")?.as_u64()?)
                        .ok()
                        .filter(|p| *p != 0)?;
                    Some(AsicStats {
                        algo,
                        port,
                        rate: l.get("hashes_per_second").and_then(|r| r.as_u64()),
                        start: difficulty_of(l.get("start_difficulty"))?,
                        min: difficulty_of(l.get("min_difficulty"))?,
                        parent: match l.get("parent").and_then(|p| p.as_str()) {
                            Some("BTC") => Some("BTC"),
                            Some("LTC") => Some("LTC"),
                            _ => None,
                        },
                    })
                })
                .take(2)
                .collect()
        })
        .unwrap_or_default();
    let pool_address = v
        .get("pool_address")
        .and_then(|a| a.as_str())
        .filter(|a| plain_address(a))
        .map(str::to_string);
    Some(Stats {
        pool_address,
        fee_bp,
        min_payout,
        stratum_port,
        miners,
        share_bp,
        cpu: lane("randomx"),
        gpu: lane("kawpow"),
        has_cpu: find("randomx").is_some(),
        has_gpu: find("kawpow").is_some(),
        asic,
    })
}

fn fetch_stats(base: &str, network: Network) -> Option<Stats> {
    let agent = ureq::AgentBuilder::new()
        .timeout(STATS_TIMEOUT)
        .redirects(0)
        .build();
    let response = agent.get(&format!("{base}/stats")).call().ok()?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_STATS_BYTES)
        .read_to_end(&mut body)
        .ok()?;
    parse_stats(&body, network)
}

/// Where a pool's miners connect, per lane: never from the official pool's
/// stats (squ11z1).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoints {
    host: String,
    port: u16,
    /// Whether the CPU (RandomX) and GPU (KawPow) lanes are mined there.
    cpu: bool,
    gpu: bool,
    /// The lanes for mining machines: algorithm, port, parent coin.
    asic: Vec<(&'static str, u16, Option<&'static str>)>,
    /// The CPU and GPU lanes over TLS on this port instead of `port`.
    tls_port: Option<u16>,
}

impl Endpoints {
    /// The official pool's, as this release fixes them.
    fn official(pool: &OfficialPool) -> Self {
        Endpoints {
            host: pool.host.to_string(),
            port: pool.port,
            cpu: true,
            gpu: true,
            asic: pool.asic.to_vec(),
            tls_port: pool.tls.map(|(port, _)| port),
        }
    }

    /// A chosen pool's on `host`, from its own stats, or its usual port
    /// (for Advanced to show and edit) without them.
    fn chosen(host: &str, stats: Option<&Stats>) -> Self {
        match stats {
            Some(s) => Endpoints {
                host: host.to_string(),
                port: s.stratum_port,
                // A lane the pool doesn't mine gets no address, so Start
                // doesn't send it there (review L2).
                cpu: s.has_cpu,
                gpu: s.has_gpu,
                asic: s.asic.iter().map(|a| (a.algo, a.port, a.parent)).collect(),
                tls_port: None,
            },
            None => Endpoints {
                host: host.to_string(),
                port: 3333,
                cpu: true,
                gpu: true,
                asic: Vec::new(),
                tls_port: None,
            },
        }
    }
}

/// Why the official pool's stats are left out: they name a port, a lane or
/// an address other than the ones this release fixes. Such an answer may be
/// a network attacker's, so none of it is shown.
fn disagreement(pool: &OfficialPool, s: &Stats) -> Option<String> {
    if s.stratum_port != pool.port {
        return Some(format!(
            "stratum port {} instead of {}",
            s.stratum_port, pool.port
        ));
    }
    if s.pool_address.as_deref().is_some_and(|a| a != pool.address) {
        return Some("another pool address".into());
    }
    s.asic
        .iter()
        .find(|a| {
            !pool
                .asic
                .iter()
                .any(|(algo, port, _)| *algo == a.algo && *port == a.port)
        })
        .map(|a| format!("its {} lane on port {}", a.algo, a.port))
}

/// The official pool's row: addresses from `endpoints` only, figures from
/// `stats` (or "–" throughout without).
fn official_row(endpoints: Option<&Endpoints>, stats: Option<&Stats>) -> MiningPoolInfo {
    let url = endpoints.map_or_else(String::new, |e| match e.tls_port {
        Some(port) => format!("{TLS_SCHEME}{}:{port}", e.host),
        None => format!("stratum+tcp://{}:{}", e.host, e.port),
    });
    let rate = |r: Option<u64>| r.map_or_else(|| NONE.to_string(), rate_text);
    let lane_stats = |algo: &str| stats.and_then(|s| s.asic.iter().find(|a| a.algo == algo));
    MiningPoolInfo {
        id: "official".into(),
        name: "Keystead official pool".into(),
        note: "Fee funds dev and liquidity · PPLNS".into(),
        cpu_rate: rate(stats.and_then(|s| s.cpu)),
        gpu_rate: rate(stats.and_then(|s| s.gpu)),
        fee_bp: stats.map(|s| s.fee_bp),
        share_bp: stats.and_then(|s| s.share_bp),
        miners: stats.map(|s| s.miners),
        min_payout: stats.map_or_else(
            || NONE.to_string(),
            |s| format!("{} KSTD", Amount::from_units(s.min_payout).to_kstd_string()),
        ),
        official: true,
        cpu_url: if endpoints.is_some_and(|e| e.cpu) {
            url.clone()
        } else {
            String::new()
        },
        gpu_url: if endpoints.is_some_and(|e| e.gpu) {
            url
        } else {
            String::new()
        },
        asic: endpoints
            .map(|e| {
                e.asic
                    .iter()
                    .map(|&(algo, port, parent)| {
                        let figures = lane_stats(algo);
                        AsicLaneInfo {
                            algo: algo.to_string(),
                            url: format!("stratum+tcp://{}:{port}", e.host),
                            rate: rate(figures.and_then(|a| a.rate)),
                            start_difficulty: figures
                                .map_or_else(|| NONE.to_string(), |a| difficulty_text(a.start)),
                            min_difficulty: figures
                                .map_or_else(|| NONE.to_string(), |a| difficulty_text(a.min)),
                            parent: parent.map(str::to_string),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The official pool's row: its fixed addresses, with `stats`' figures
/// unless they disagree (then why, for the log).
fn official_listing(
    pool: &OfficialPool,
    stats: Option<&Stats>,
) -> (MiningPoolInfo, Option<String>) {
    let why = stats.and_then(|s| disagreement(pool, s));
    let shown = if why.is_some() { None } else { stats };
    (official_row(Some(&Endpoints::official(pool)), shown), why)
}

/// The last disagreement logged: the list is read every few seconds while
/// Mine is open, and the log says it once.
static LAST_IGNORED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// `why` as a log line, only when it differs from the last one.
fn log_once(why: Option<String>) -> Option<String> {
    let mut last = LAST_IGNORED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *last == why {
        return None;
    }
    last.clone_from(&why);
    why.map(|why| {
        format!("The pool's stats disagreed with this release's pool details ({why}), so they were ignored.")
    })
}

/// The pools Mine lists on `network`, and a line for the log when the
/// official pool's stats were ignored.
pub fn mining_pools(network: Network) -> (Vec<MiningPoolInfo>, Option<String>) {
    let Some(source) = source(network) else {
        return (Vec::new(), None);
    };
    let stats = source.api().and_then(|base| fetch_stats(base, network));
    match source {
        Source::Official(pool) => {
            let (row, why) = official_listing(&pool, stats.as_ref());
            // A failed read says nothing either way: it neither logs nor
            // forgets the last disagreement (review L).
            let line = if stats.is_some() { log_once(why) } else { None };
            (vec![row], line)
        }
        Source::Chosen { base } => {
            let endpoints = host_of(&base).map(|host| Endpoints::chosen(host, stats.as_ref()));
            (vec![official_row(endpoints.as_ref(), stats.as_ref())], None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::COIN as ONE;

    /// Whether a test may read the network's own source: not when someone
    /// running the tests set the override.
    fn no_override() -> bool {
        std::env::var_os(POOL_STATS_ENV).is_none()
    }

    #[test]
    fn the_official_pool_is_fixed_in_the_release_and_read_over_https() {
        assert_eq!(TESTNET_POOL.host, "162.35.47.84");
        assert_eq!(TESTNET_POOL.port, 3333);
        assert!(TESTNET_POOL.api.starts_with("https://"));
        assert!(TESTNET_POOL.address.starts_with("tkstd1q"));
        assert!(plain_address(TESTNET_POOL.address));
        // An official pool's API given over plain HTTP is never used.
        let plain = OfficialPool {
            api: "http://pool.keysteadcoin.com",
            ..TESTNET_POOL
        };
        assert_eq!(Source::Official(plain).api(), None);
        assert_eq!(
            Source::Official(TESTNET_POOL).api(),
            Some("https://pool.keysteadcoin.com")
        );
        if no_override() {
            assert_eq!(
                source(Network::Testnet),
                Some(Source::Official(TESTNET_POOL))
            );
            assert!(link_is_encrypted(Network::Testnet));
            // Regtest's pool is the one on this computer, its stats trusted.
            assert_eq!(
                source(Network::Regtest),
                Some(Source::Chosen {
                    base: REGTEST_POOL_STATS.into()
                })
            );
            assert!(!link_is_encrypted(Network::Regtest));
        }
        assert_eq!(source(Network::Mainnet), MAINNET_POOL.map(Source::Official));
    }

    /// The mainnet pool fixed in this release (2026-12-20): a mainnet
    /// address, the pinned certificate, the API over HTTPS, ASIC lanes on a
    /// standalone parent, and its plain port refused to this wallet.
    #[test]
    fn the_mainnet_pool_is_the_one_its_server_made() {
        let pool = MAINNET_POOL.expect("mainnet has its official pool");
        let params = Network::Mainnet.params();
        assert!(keystead_common::address::decode(params.hrp, pool.address).is_ok());
        assert_eq!(
            pool.address,
            "kstd1qqtaeqwz2kxpves55vvsjlmdq6lkzratw2r4l49rfuxl438kjpaqs9lmg94"
        );
        assert!(pool.api.starts_with("https://"));
        assert_eq!(pool.host, "mainnet-pool.keysteadcoin.com");
        assert_eq!(pool.port, 3333);
        assert_eq!(
            pool.asic,
            &[("sha256d", 3334, None), ("scrypt", 3335, None)]
        );
        let (tls_port, pin) = pool.tls.unwrap();
        assert_eq!(tls_port, 3443);
        assert!(keystead_miner::tls::parse_fingerprint(pin).is_some());
        assert!(has_pool(Network::Mainnet));
        // Encrypted and pinned; the plain port refused.
        let target = pool_target(
            Network::Mainnet,
            "stratum+ssl://mainnet-pool.keysteadcoin.com:3443",
        )
        .unwrap();
        assert_eq!(target.addr, "mainnet-pool.keysteadcoin.com:3443");
        assert_eq!(target.pin, keystead_miner::tls::parse_fingerprint(pin));
        assert!(pool_target(
            Network::Mainnet,
            "stratum+tcp://mainnet-pool.keysteadcoin.com:3333"
        )
        .is_err());
        // No other pool on mainnet yet, plain or encrypted (ADR 0124: other
        // pools need their own pin first).
        for other in [
            "stratum+tcp://pool.example:3333",
            "stratum+ssl://pool.example:3443",
            "stratum+ssl://mainnet-pool.keysteadcoin.com:3444",
        ] {
            assert!(pool_target(Network::Mainnet, other).is_err(), "{other}");
        }
        // The pool its identity names.
        assert_eq!(pool_identity(Network::Mainnet).unwrap(), pool.address);
    }

    #[test]
    fn a_spoofed_pool_address_never_reaches_the_signed_link() {
        // The official pool's address is the release's, read with no network
        // call at all: a forged /stats answer has nothing to change.
        if no_override() {
            assert_eq!(
                pool_identity(Network::Testnet).unwrap(),
                TESTNET_POOL.address
            );
        }
    }

    /// A testnet stats answer, as the official pool sends it.
    fn testnet_stats(edit: impl FnOnce(&mut serde_json::Value)) -> Stats {
        let mut v = serde_json::json!({
            "network": "testnet", "fee_bp": 100, "min_payout": 10 * ONE,
            "stratum_port": 3333, "miners": 3,
            "recent_blocks": {"found": 68, "of": 100},
            "pool_address": TESTNET_POOL.address,
            "lanes": [
                {"algo": "randomx", "hashes_per_second": 411_000},
                {"algo": "kawpow", "hashes_per_second": 1_900_000_000u64},
                {"algo": "sha256d", "asic": true, "port": 3334, "hashes_per_second": 658_000_000_000u64,
                 "start_difficulty": 4096, "min_difficulty": 4, "parent": "BTC"},
                {"algo": "scrypt", "asic": true, "port": 3335, "hashes_per_second": 9_000_000u64,
                 "start_difficulty": 8192, "min_difficulty": 8, "parent": "LTC"},
            ],
        });
        edit(&mut v);
        parse_stats(v.to_string().as_bytes(), Network::Testnet).unwrap()
    }

    fn assert_official_addresses(row: &MiningPoolInfo) {
        // The CPU and GPU lanes over TLS (ADR 0118); the ASIC lanes plain.
        assert_eq!(row.cpu_url, "stratum+ssl://162.35.47.84:3443");
        assert_eq!(row.gpu_url, "stratum+ssl://162.35.47.84:3443");
        let asic: Vec<_> = row
            .asic
            .iter()
            .map(|a| (a.algo.as_str(), a.url.as_str()))
            .collect();
        assert_eq!(
            asic,
            [
                ("sha256d", "stratum+tcp://162.35.47.84:3334"),
                ("scrypt", "stratum+tcp://162.35.47.84:3335")
            ]
        );
    }

    #[test]
    fn a_spoofed_stats_answer_cant_change_where_the_wallet_connects() {
        // The real answer: its figures shown, the addresses the release's.
        let (row, why) = official_listing(&TESTNET_POOL, Some(&testnet_stats(|_| {})));
        assert_eq!(why, None);
        assert_official_addresses(&row);
        assert_eq!(row.cpu_rate, "411 kH/s");
        assert_eq!(row.asic[0].start_difficulty, "4,096");
        assert_eq!(row.asic[1].parent.as_deref(), Some("LTC"));
        // Forged answers: another port, another pool address, an ASIC lane
        // moved. Each is ignored whole, with a reason for the log.
        let forged = [
            testnet_stats(|v| v["stratum_port"] = 4444.into()),
            testnet_stats(|v| v["pool_address"] = "tkstd1qattacker".into()),
            testnet_stats(|v| v["lanes"][2]["port"] = 9999.into()),
        ];
        for stats in &forged {
            let (row, why) = official_listing(&TESTNET_POOL, Some(stats));
            assert!(why.is_some(), "{stats:?}");
            assert_official_addresses(&row);
            assert_eq!(row.fee_bp, None, "none of a forged answer is shown");
            assert_eq!(row.cpu_rate, NONE);
        }
        // An answer that drops lanes can't take the CPU or GPU off the pool.
        let fewer = testnet_stats(|v| v["lanes"] = serde_json::json!([]));
        let (row, why) = official_listing(&TESTNET_POOL, Some(&fewer));
        assert_eq!(why, None);
        assert_official_addresses(&row);
        // No answer at all: the same addresses, dashes for figures.
        let (row, why) = official_listing(&TESTNET_POOL, None);
        assert_eq!(why, None);
        assert_official_addresses(&row);
        assert_eq!(row.asic[0].rate, NONE);
        assert_eq!(row.asic[0].start_difficulty, NONE);
    }

    #[test]
    fn the_official_tls_address_is_pinned_and_no_other_tls_address_is_taken() {
        let (port, pin) = TESTNET_POOL.tls.unwrap();
        let pin = keystead_miner::tls::parse_fingerprint(pin).expect("64 hex digits");
        if no_override() {
            let official = format!("stratum+ssl://162.35.47.84:{port}");
            assert_eq!(
                pool_target(Network::Testnet, &official).unwrap(),
                PoolTarget {
                    addr: format!("162.35.47.84:{port}"),
                    pin: Some(pin)
                }
            );
            assert!(pool_target(Network::Testnet, &official)
                .unwrap()
                .to_string()
                .ends_with("(encrypted)"));
            // Another host or port over TLS: no key known for it.
            for other in [
                "stratum+ssl://162.35.47.85:3443",
                "stratum+ssl://162.35.47.84:3444",
                "stratum+ssl://pool.example:3443",
            ] {
                assert!(pool_target(Network::Testnet, other)
                    .unwrap_err()
                    .contains("official pool"));
            }
            // Regtest has no official pool: TLS refused there.
            assert!(pool_target(Network::Regtest, &official).is_err());
        }
        if no_override() {
            // The official pool's plain port is refused: no fallback.
            assert!(
                pool_target(Network::Testnet, "stratum+tcp://162.35.47.84:3333")
                    .unwrap_err()
                    .contains("stratum+ssl://162.35.47.84:3443")
            );
        }
        // A plain address the user typed stays plain, no pin.
        assert_eq!(
            pool_target(Network::Testnet, "stratum+tcp://pool.example:3333").unwrap(),
            PoolTarget {
                addr: "pool.example:3333".into(),
                pin: None
            }
        );
        // A malformed TLS address is refused before any lookup.
        assert!(pool_target(Network::Testnet, "stratum+ssl://").is_err());
        assert!(stratum_address("stratum+ssl://pool.example:3443").is_err());
    }

    #[test]
    fn a_disagreement_is_logged_once() {
        assert!(log_once(Some("stratum port 4444 instead of 3333".into()))
            .unwrap()
            .contains("so they were ignored"));
        assert_eq!(
            log_once(Some("stratum port 4444 instead of 3333".into())),
            None
        );
        assert_eq!(log_once(None), None);
        assert!(log_once(Some("another pool address".into())).is_some());
        let _ = log_once(None);
    }

    #[test]
    fn pool_addresses_are_checked_before_anything_connects() {
        assert_eq!(
            stratum_address("stratum+tcp://pool.example:3333").unwrap(),
            "pool.example:3333"
        );
        assert_eq!(
            stratum_address(" 127.0.0.1:3333 ").unwrap(),
            "127.0.0.1:3333"
        );
        assert!(stratum_address("")
            .unwrap_err()
            .contains("no address on this network"));
        for bad in [
            "pool.example",
            "pool.example:0",
            "pool.example:99999",
            "http://pool.example:3333",
            "stratum+tcp://:3333",
            "stratum+tcp://-x:3333",
            "pool example:3333",
            "pool.example:3333/../x",
            "user@pool.example:3333",
            "[::1]:3333",
        ] {
            assert!(stratum_address(bad).is_err(), "{bad}");
        }
        assert!(stratum_address(&format!("{}:1", "a".repeat(300))).is_err());
    }

    #[test]
    fn links_keep_the_newest_per_address() {
        let link = |address: &str, time| PoolLink {
            address: address.into(),
            pool: "p".into(),
            token: "t".into(),
            btc: None,
            ltc: Some("tltc1q".into()),
            time,
        };
        let mut links = PoolLinks::default();
        links.put(link("a", 1));
        links.put(link("b", 2));
        links.put(link("a", 3));
        assert_eq!(links.links.len(), 2);
        assert_eq!(links.get("a").unwrap().time, 3);
        assert_eq!(links.links[0].address, "a");
        for n in 0..20 {
            links.put(link(&format!("x{n}"), n));
        }
        assert_eq!(links.links.len(), MAX_LINKS);
        let dir = tempfile::tempdir().unwrap();
        links.save(dir.path()).unwrap();
        assert_eq!(PoolLinks::load(dir.path()), links);
        assert!(!plain_address("tkstd1q/../x"));
        assert!(!plain_address("TKSTD1Q"));
    }

    #[test]
    fn the_pools_own_address_is_read_only_in_plain_form() {
        let with = |address: &str| {
            let mut v: serde_json::Value = serde_json::from_str(&body("regtest")).unwrap();
            v["pool_address"] = serde_json::json!(address);
            parse_stats(v.to_string().as_bytes(), Network::Regtest).unwrap()
        };
        assert_eq!(
            with("rkstd1qpool").pool_address.as_deref(),
            Some("rkstd1qpool")
        );
        assert_eq!(with("rkstd1q\nTime: 9").pool_address, None);
        assert_eq!(with("RKSTD1Q").pool_address, None);
        assert_eq!(
            parse_stats(body("regtest").as_bytes(), Network::Regtest)
                .unwrap()
                .pool_address,
            None
        );
    }

    #[test]
    fn without_a_token_only_kstd_is_read() {
        let body = serde_json::json!({
            "network": "testnet",
            "kstd": {"maturing": 5, "owed": 0, "in_payout": 0},
            "parents": null,
        })
        .to_string();
        let held = parse_holdings(body.as_bytes(), Network::Testnet).unwrap();
        assert_eq!(held, vec![("KSTD", [5, 0, 0], true)]);
    }

    #[test]
    fn holdings_are_checked_and_added_up() {
        let answer = |kstd: u64, ltc: u64, set: bool| {
            serde_json::json!({
                "network": "testnet",
                "kstd": {"maturing": kstd, "owed": 0, "in_payout": 0},
                "parents": [
                    {"coin": "ltc", "maturing": 0, "owed": ltc, "in_payout": 0, "address_set": set},
                    {"coin": "doge", "maturing": 1, "owed": 1, "in_payout": 1, "address_set": true},
                    {"coin": "ltc", "maturing": 9, "owed": 9, "in_payout": 9, "address_set": true},
                ],
            })
            .to_string()
        };
        let mut sums = Vec::new();
        add_held(
            &mut sums,
            parse_holdings(answer(150_000_000, 0, false).as_bytes(), Network::Testnet).unwrap(),
        );
        add_held(
            &mut sums,
            parse_holdings(answer(0, 2_500_000, true).as_bytes(), Network::Testnet).unwrap(),
        );
        let held = holdings_of(&sums);
        assert_eq!(
            held.coins.len(),
            2,
            "KSTD and LTC; DOGE and the repeat left out"
        );
        assert_eq!(held.coins[0].coin, "KSTD");
        assert_eq!(held.coins[0].maturing, "1.5");
        assert!(held.coins[0].any);
        assert_eq!(held.coins[1].coin, "LTC");
        assert_eq!(held.coins[1].owed, "0.025");
        // Nothing is written "0", as the screen checks.
        assert_eq!(held.coins[1].maturing, "0");
        assert!(held.coins[1].address_set);
        // Another network, an absurd amount, a malformed field: refused.
        assert!(parse_holdings(answer(1, 1, true).as_bytes(), Network::Regtest).is_none());
        assert!(parse_holdings(
            answer(MAX_HELD_UNITS + 1, 1, true).as_bytes(),
            Network::Testnet
        )
        .is_none());
        let bad = answer(1, 1, true).replace("\"address_set\":false", "\"address_set\":1");
        assert!(parse_holdings(
            bad.replace("\"owed\":0", "\"owed\":-1").as_bytes(),
            Network::Testnet
        )
        .is_none());
        assert!(parse_holdings(b"{}", Network::Testnet).is_none());
    }

    #[test]
    fn rates_read_as_three_figures() {
        assert_eq!(rate_text(0), "0 H/s");
        assert_eq!(rate_text(950), "950 H/s");
        assert_eq!(rate_text(411_000), "411 kH/s");
        assert_eq!(rate_text(1_900_000_000), "1.90 GH/s");
        assert_eq!(rate_text(12_340), "12.3 kH/s");
        assert!(rate_text(u64::MAX).ends_with("H/s"));
    }

    fn body(network: &str) -> String {
        serde_json::json!({
            "network": network, "fee_bp": 100, "min_payout": 10 * ONE,
            "payout_every_secs": 21600, "stratum_port": 3333, "miners": 4,
            "recent_blocks": {"found": 34, "of": 100},
            "lanes": [{"algo": "randomx", "hashes_per_second": 411_000},
                      {"algo": "kawpow", "hashes_per_second": 1_900_000_000u64}],
        })
        .to_string()
    }

    #[test]
    fn the_official_row_comes_from_the_pools_own_stats() {
        let stats = parse_stats(body("regtest").as_bytes(), Network::Regtest).unwrap();
        let row = official_row(
            Some(&Endpoints::chosen("127.0.0.1", Some(&stats))),
            Some(&stats),
        );
        assert_eq!(row.cpu_rate, "411 kH/s");
        assert_eq!(row.gpu_rate, "1.90 GH/s");
        assert_eq!(row.fee_bp, Some(100));
        assert_eq!(row.share_bp, Some(3400));
        assert_eq!(row.miners, Some(4));
        assert_eq!(row.min_payout, "10 KSTD");
        assert_eq!(row.cpu_url, "stratum+tcp://127.0.0.1:3333");
        // A pool without a KawPow lane gives the graphics card no address.
        let cpu_only = r#"{"network":"regtest","fee_bp":100,"min_payout":1,"stratum_port":3333,"miners":0,"lanes":[{"algo":"randomx","hashes_per_second":0}]}"#;
        let stats_cpu = parse_stats(cpu_only.as_bytes(), Network::Regtest).unwrap();
        let row = official_row(
            Some(&Endpoints::chosen("127.0.0.1", Some(&stats_cpu))),
            Some(&stats_cpu),
        );
        assert_eq!(row.cpu_url, "stratum+tcp://127.0.0.1:3333");
        assert_eq!(row.gpu_url, "");
        assert_eq!(row.gpu_rate, NONE);
        // A huge share count from a hostile pool doesn't overflow.
        let huge = r#"{"network":"regtest","fee_bp":100,"min_payout":1,"stratum_port":1,"miners":1,"recent_blocks":{"found":1152921504606846976,"of":1152921504606846976}}"#;
        assert_eq!(
            parse_stats(huge.as_bytes(), Network::Regtest)
                .unwrap()
                .share_bp,
            Some(10_000)
        );
        // A pool that doesn't answer: dashes, never sample figures.
        let row = official_row(Some(&Endpoints::chosen("127.0.0.1", None)), None);
        assert_eq!(
            (row.cpu_rate.as_str(), row.fee_bp, row.share_bp, row.miners),
            (NONE, None, None, None)
        );
        assert_eq!(row.min_payout, NONE);
        // No pool on this network: no address to mine for.
        assert_eq!(official_row(None, None).cpu_url, "");
        if MAINNET_POOL.is_none() {
            assert!(mining_pools(Network::Mainnet).0.is_empty());
        }
    }

    #[test]
    fn the_asic_lanes_come_from_the_stats_each_checked() {
        let with_asic = serde_json::json!({
            "network": "regtest", "fee_bp": 100, "min_payout": 1, "stratum_port": 3333, "miners": 2,
            "lanes": [
                {"algo": "sha256d", "asic": true, "port": 3334,
                 "hashes_per_second": 120_000_000_000_000u64,
                 "start_difficulty": 65536, "min_difficulty": 64, "parent": "BTC"},
                {"algo": "scrypt", "asic": true, "port": 3335,
                 "hashes_per_second": 9_000_000_000u64,
                 "start_difficulty": 1024, "min_difficulty": 1, "parent": "DOGE"},
                // Each of these is left out.
                {"algo": "randomx", "asic": true, "port": 3336,
                 "start_difficulty": 1, "min_difficulty": 1},
                {"algo": "sha256d", "asic": true, "port": 0,
                 "start_difficulty": 1, "min_difficulty": 1},
                {"algo": "scrypt", "asic": true, "port": 3337,
                 "start_difficulty": -1, "min_difficulty": 1},
            ],
        })
        .to_string();
        let stats = parse_stats(with_asic.as_bytes(), Network::Regtest).unwrap();
        let row = official_row(
            Some(&Endpoints::chosen("pool.example", Some(&stats))),
            Some(&stats),
        );
        assert_eq!(row.asic.len(), 2);
        assert_eq!(row.asic[0].algo, "sha256d");
        assert_eq!(row.asic[0].url, "stratum+tcp://pool.example:3334");
        assert_eq!(row.asic[0].rate, "120 TH/s");
        assert_eq!(row.asic[0].start_difficulty, "65,536");
        assert_eq!(row.asic[0].min_difficulty, "64");
        assert_eq!(row.asic[1].url, "stratum+tcp://pool.example:3335");
        assert_eq!(row.asic[1].start_difficulty, "1,024");
        // The real parent each mines; an unknown one is none.
        assert_eq!(row.asic[0].parent.as_deref(), Some("BTC"));
        assert_eq!(row.asic[1].parent, None);
        // No ASIC lanes, or no host: none listed.
        let plain = parse_stats(body("regtest").as_bytes(), Network::Regtest).unwrap();
        assert!(official_row(
            Some(&Endpoints::chosen("pool.example", Some(&plain))),
            Some(&plain)
        )
        .asic
        .is_empty());
        assert!(official_row(None, Some(&stats)).asic.is_empty());
    }

    #[test]
    fn difficulties_read_plainly() {
        assert_eq!(difficulty_text(65_536.0), "65,536");
        assert_eq!(difficulty_text(1_000_000.0), "1,000,000");
        assert_eq!(difficulty_text(512.0), "512");
        assert_eq!(difficulty_text(1.5), "1.50");
        assert_eq!(difficulty_text(1.0 / 256.0), "0.003906");
        assert_eq!(difficulty_text(0.5), "0.5");
    }

    #[test]
    fn hostile_or_foreign_stats_are_refused() {
        // Another network's pool.
        assert!(parse_stats(body("testnet").as_bytes(), Network::Regtest).is_none());
        for bad in [
            "",
            "[]",
            "not json",
            r#"{"network":"regtest"}"#,
            r#"{"network":"regtest","fee_bp":20000,"min_payout":1,"stratum_port":1,"miners":1}"#,
            r#"{"network":"regtest","fee_bp":100,"min_payout":1,"stratum_port":0,"miners":1}"#,
            r#"{"network":"regtest","fee_bp":100,"min_payout":-1,"stratum_port":1,"miners":1}"#,
        ] {
            assert!(
                parse_stats(bad.as_bytes(), Network::Regtest).is_none(),
                "{bad}"
            );
        }
        // A share of blocks that can't be is left out, not trusted.
        let odd = r#"{"network":"regtest","fee_bp":100,"min_payout":1,"stratum_port":1,"miners":1,"recent_blocks":{"found":5,"of":2}}"#;
        assert_eq!(
            parse_stats(odd.as_bytes(), Network::Regtest)
                .unwrap()
                .share_bp,
            None
        );
        assert_eq!(host_of("http://10.0.0.2:3380"), Some("10.0.0.2"));
        assert_eq!(host_of("http://pool.example"), Some("pool.example"));
        assert_eq!(host_of("https://pool.example"), Some("pool.example"));
        assert_eq!(host_of("ftp://pool.example"), None);
    }
}
