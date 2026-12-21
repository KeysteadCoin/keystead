//! `kstd-miner`: the standalone Keystead miner.
//!
//! This binary only parses settings and prints progress. All mining logic
//! is in the `keystead-miner` crate, shared with the wallet's miner tab.
//!
//! - It needs a payout address and nothing else from you: no private keys,
//!   no wallet files.
//! - It has no developer fee. Every block it finds pays your address the
//!   full finder's share.
//!
//! Exit codes, for watchdog scripts:
//! - 0: finished normally (`bench`, `init`, or `solo`/`pool` stopped with
//!   Ctrl-C)
//! - 2: bad settings (invalid address, unknown network, unreadable config)
//! - 3: the node could not be reached, or is on a different network; or
//!   the pool could not be reached

mod api;

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use keystead_common::address;
use keystead_consensus::{LockHash, Network};
use keystead_miner::engine::available_threads;
use keystead_miner::gpu::GpuBackend;
use keystead_miner::official_pool::official_pool;
use keystead_miner::opencl::OpenClKawPow;
use keystead_miner::pool::PoolWork;
use keystead_miner::rpc::{plain_text, RpcWork, MAX_NODE_TEXT_CHARS};
use keystead_miner::{
    benchmark_randomx, default_threads, ConfigFile, Miner, MinerConfig, MinerStatus, PauseReason,
    RandomXMode, SystemEnvironment, Threads,
};

use api::{ApiSettings, Lanes, RunInfo, MIN_TOKEN_CHARS, MIN_TOKEN_DISTINCT_CHARS};
use serde::Deserialize;
use serde_json::json;

const EXIT_BAD_SETTINGS: u8 = 2;
const EXIT_NODE_UNREACHABLE: u8 = 3;
const DEFAULT_CONFIG: &str = "kstd-miner.toml";
const STATUS_EVERY: Duration = Duration::from_secs(10);
/// What the pool is told this rig is, unless `--worker` says otherwise.
const DEFAULT_WORKER: &str = "kstd-miner";
const MAX_WORKER_CHARS: usize = 32;
/// How long `pool` waits for its first connection before giving up.
const POOL_FIRST_CONNECT: Duration = Duration::from_secs(25);

/// The commented example config `init` writes: the shared writer, so the
/// wallet's "export my settings" produces exactly this format.
fn example_config() -> String {
    ConfigFile {
        address: None,
        network: "regtest".into(),
        threads: None,
        pause_on_battery: true,
        max_temperature: 85.0,
    }
    .to_toml()
}

#[derive(Parser)]
#[command(
    name = "kstd-miner",
    version,
    about = "Keystead standalone miner. No developer fee, no private keys."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at start-up, so the size difference between variants does
// not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Mine against your own node and keep the whole reward.
    Solo(SoloArgs),
    /// Mine for the official pool, over an encrypted connection to the
    /// pool this release names (no node needed; the pool pays your
    /// address).
    Pool(PoolArgs),
    /// Measure this machine's speed without connecting to anything.
    Bench {
        /// Mining threads: a number, or `cores` for one per physical core.
        #[arg(long, value_parser = parse_threads)]
        threads: Option<Threads>,
        /// Don't try large pages for RandomX's dataset.
        #[arg(long)]
        no_large_pages: bool,
        #[arg(long, default_value_t = 5)]
        seconds: u64,
        /// RandomX's low-memory mode (256 MB instead of 2.3 GB): slower.
        #[arg(long)]
        light: bool,
        /// Measure KawPow on this GPU (its number from `kstd-miner gpus`)
        /// instead of RandomX on the processor.
        #[arg(long)]
        gpu: Option<usize>,
    },
    /// List the GPUs that can mine KawPow (OpenCL).
    Gpus,
    /// Write a commented example config file.
    Init {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        path: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
enum LogFormat {
    Text,
    Json,
}

/// `solo`: the miner's settings and where its node is.
#[derive(clap::Args, Default)]
struct SoloArgs {
    #[command(flatten)]
    miner: MinerArgs,
    #[command(flatten)]
    node: NodeArgs,
}

/// `pool`: the miner's settings and the name the pool knows this rig by.
#[derive(clap::Args, Default)]
struct PoolArgs {
    #[command(flatten)]
    miner: MinerArgs,
    /// The name the pool shows for this rig (letters, digits, `-`, `_`
    /// and `.`; up to 32). Defaults to kstd-miner.
    #[arg(long, env = "KSTD_WORKER")]
    worker: Option<String>,
}

/// How `solo` reaches its node.
#[derive(clap::Args, Default)]
struct NodeArgs {
    /// Node RPC, e.g. http://127.0.0.1:39332/. Plain HTTP: for a node on
    /// another computer, use an SSH tunnel
    /// (`ssh -N -L 39332:127.0.0.1:39332 user@node-host`) and point this
    /// at 127.0.0.1, rather than --rpc-allow-remote.
    #[arg(long, env = "KSTD_RPC_URL")]
    rpc_url: Option<String>,
    /// Allow an --rpc-url on another computer. Its RPC token and the work
    /// it sends then cross the network unencrypted.
    #[arg(long)]
    rpc_allow_remote: bool,
    #[arg(long, env = "KSTD_RPC_TOKEN", hide_env_values = true)]
    rpc_token: Option<String>,
    /// The node's data directory, to read its RPC token from. Defaults to
    /// the node's own default (this account's application data folder).
    #[arg(long, env = "KSTD_DATADIR")]
    datadir: Option<PathBuf>,
}

/// Settings as given on the command line or in the environment, for
/// `solo` and `pool` alike. Everything is optional here so the config
/// file can fill the gaps.
#[derive(clap::Args, Default)]
struct MinerArgs {
    /// Config file. Defaults to ./kstd-miner.toml if it exists.
    #[arg(long, env = "KSTD_MINER_CONFIG")]
    config: Option<PathBuf>,
    /// Address your rewards are paid to.
    #[arg(long, env = "KSTD_ADDRESS")]
    address: Option<String>,
    #[arg(long, env = "KSTD_NETWORK")]
    network: Option<String>,
    /// Mining threads: a number, or `cores` for one per physical core
    /// (best on a machine given over to mining). Leave out for half of
    /// what you have.
    #[arg(long, env = "KSTD_THREADS", value_parser = parse_threads)]
    threads: Option<Threads>,
    /// Don't try large pages for RandomX's dataset (they're tried by
    /// default, and normal pages used if the machine doesn't allow them).
    #[arg(long)]
    no_large_pages: bool,
    /// Keep mining on battery power.
    #[arg(long)]
    no_battery_pause: bool,
    /// Pause above this processor temperature in Celsius.
    #[arg(long, env = "KSTD_MAX_TEMPERATURE")]
    max_temperature: Option<f32>,
    #[arg(long, value_enum, env = "KSTD_LOG_FORMAT")]
    log_format: Option<LogFormat>,
    /// Serve read-only status for watchdogs, e.g. 127.0.0.1:4068.
    #[arg(long, env = "KSTD_API")]
    api: Option<String>,
    /// Allow pause and resume over the API with this token (16+ characters).
    #[arg(long, env = "KSTD_API_TOKEN", hide_env_values = true)]
    api_token: Option<String>,
    /// Allow the API on an address other computers can reach.
    #[arg(long)]
    api_allow_remote: bool,
    /// Also mine KawPow on this GPU (its number from `kstd-miner gpus`):
    /// the GPU lane, beside RandomX on the processor (ADR 0067).
    #[arg(long, env = "KSTD_GPU")]
    gpu: Option<usize>,
}

/// The same settings as they appear in the config file.
#[derive(Deserialize, Default, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    address: Option<String>,
    network: Option<String>,
    rpc_url: Option<String>,
    rpc_allow_remote: Option<bool>,
    rpc_token: Option<String>,
    datadir: Option<PathBuf>,
    threads: Option<FileThreads>,
    large_pages: Option<bool>,
    pause_on_battery: Option<bool>,
    max_temperature: Option<f32>,
    log_format: Option<LogFormat>,
    api: Option<String>,
    api_token: Option<String>,
    api_allow_remote: Option<bool>,
    /// `pool` only; `solo` ignores it.
    worker: Option<String>,
}

/// `threads` in the config file: a number, or `"cores"`.
#[derive(Deserialize, Debug, PartialEq)]
#[serde(untagged)]
enum FileThreads {
    Count(usize),
    Word(String),
}

impl FileThreads {
    fn threads(&self) -> Result<Threads, String> {
        match self {
            FileThreads::Count(n) => Ok(Threads::Count(*n)),
            FileThreads::Word(word) => word.parse(),
        }
    }
}

/// `--threads`: a number, or `cores`.
fn parse_threads(text: &str) -> Result<Threads, String> {
    text.parse()
}

/// The host an `http://` RPC URL names (an IPv6 address without its
/// brackets). Anything else is refused: the client has no TLS, so
/// `https://` could only fail later and less clearly.
fn rpc_host(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    let scheme_end = trimmed
        .find("://")
        .ok_or_else(|| format!("RPC URL `{trimmed}` should look like http://127.0.0.1:39332/"))?;
    if !trimmed[..scheme_end].eq_ignore_ascii_case("http") {
        return Err(format!(
            "RPC URL `{trimmed}`: only http:// is supported (for a node elsewhere, use an \
             SSH tunnel; see --help)"
        ));
    }
    let rest = &trimmed[scheme_end + 3..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Credentials before an `@` are not the host.
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    };
    if host.is_empty() {
        return Err(format!("RPC URL `{trimmed}` names no host"));
    }
    Ok(host.to_string())
}

/// Whether `host` is this computer: a loopback address, or `localhost`.
fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Where work comes from.
#[derive(Debug)]
enum Source {
    /// The user's own node (`solo`).
    Node {
        url: String,
        /// The node is on another computer (allowed with
        /// --rpc-allow-remote).
        remote: bool,
        token: String,
    },
    /// The official pool, over TLS pinned to the certificate this release
    /// names (ADR 0118). There is no plain-text pool mode: on the way, a
    /// plain connection's payout address could be rewritten.
    Pool {
        addr: String,
        pin: keystead_miner::tls::Fingerprint,
        worker: String,
    },
}

/// Fully resolved settings.
#[derive(Debug)]
struct Settings {
    network: Network,
    /// The payout address as checked, which a pool is told.
    address: String,
    finder: LockHash,
    source: Source,
    threads: usize,
    large_pages: bool,
    pause_on_battery: bool,
    max_temperature: f32,
    log_format: LogFormat,
    api: Option<ApiSettings>,
}

/// A problem with what the user asked for, in words they can act on.
#[derive(Debug)]
struct BadSettings(String);

fn bad(message: impl Into<String>) -> BadSettings {
    BadSettings(message.into())
}

fn load_file(explicit: Option<&Path>) -> Result<FileConfig, BadSettings> {
    let path = match explicit {
        Some(path) => path.to_path_buf(),
        // The default file is optional; one named explicitly must exist.
        None if Path::new(DEFAULT_CONFIG).exists() => PathBuf::from(DEFAULT_CONFIG),
        None => return Ok(FileConfig::default()),
    };
    let text = fs::read_to_string(&path)
        .map_err(|e| bad(format!("cannot read config file {}: {e}", path.display())))?;
    toml::from_str(&text).map_err(|e| bad(format!("config file {}: {e}", path.display())))
}

/// `solo`'s settings: flags and environment (already combined by clap,
/// flags winning) over the config file, validated.
fn resolve(args: SoloArgs, file: FileConfig) -> Result<Settings, BadSettings> {
    let node = args.node;
    resolve_with(args.miner, &file, |network| {
        node_source(node, &file, network)
    })
}

/// `pool`'s settings, as [`resolve`].
fn resolve_pool(args: PoolArgs, file: FileConfig) -> Result<Settings, BadSettings> {
    let worker = args.worker;
    resolve_with(args.miner, &file, |network| {
        pool_source(worker, &file, network)
    })
}

/// The pool a `pool` run mines for: the official one, over TLS.
fn pool_source(
    worker: Option<String>,
    file: &FileConfig,
    network: Network,
) -> Result<Source, BadSettings> {
    let pool = official_pool(network).ok_or_else(|| {
        bad(format!(
            "there is no official pool on {} yet; mine against your own node with              `kstd-miner solo`",
            network.name()
        ))
    })?;
    let pin = pool
        .pin()
        .ok_or_else(|| bad("this release's pool certificate pin can't be read"))?;
    let worker = worker
        .or_else(|| file.worker.clone())
        .map(|w| w.trim().to_string())
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| DEFAULT_WORKER.into());
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if worker.chars().count() > MAX_WORKER_CHARS || !worker.chars().all(allowed) {
        return Err(bad(format!(
            "worker name `{}`: use up to {MAX_WORKER_CHARS} letters, digits, `-`, `_` or `.`",
            plain_text(&worker, 64)
        )));
    }
    Ok(Source::Pool {
        addr: pool.tls_addr(),
        pin,
        worker,
    })
}

/// The node a `solo` run mines on.
fn node_source(args: NodeArgs, file: &FileConfig, network: Network) -> Result<Source, BadSettings> {
    let params = network.params();
    let rpc_url = args
        .rpc_url
        .or_else(|| file.rpc_url.clone())
        .unwrap_or_else(|| format!("http://127.0.0.1:{}/", params.default_rpc_port));
    // Pentest F-34: the client has no TLS, so a node elsewhere gets its
    // RPC token in the clear on every call, and anyone on the way can feed
    // the miner hostile work. Only when asked for, as with the API.
    let rpc_host = rpc_host(&rpc_url).map_err(bad)?;
    let rpc_remote = !is_loopback_host(&rpc_host);
    if rpc_remote && !(args.rpc_allow_remote || file.rpc_allow_remote.unwrap_or(false)) {
        return Err(bad(format!(
            "the node's RPC at {rpc_host} is on another computer, and its token and work \
             would cross the network unencrypted; use an SSH tunnel to 127.0.0.1 \
             (see --help), or add --rpc-allow-remote if you mean it"
        )));
    }

    let rpc_token = match args.rpc_token.or_else(|| file.rpc_token.clone()) {
        Some(token) => token,
        None => {
            // The node's own default folder (ADR 0086 item 10).
            let datadir = args
                .datadir
                .or_else(|| file.datadir.clone())
                .or_else(|| keystead_miner::node_dir::default_node_dir(network.name()))
                .ok_or_else(|| {
                    bad("no home or application data folder for this account; pass \
                         --rpc-token or --datadir")
                })?;
            let cookie = datadir.join(".cookie");
            fs::read_to_string(&cookie).map_err(|e| {
                bad(format!(
                    "cannot read the node's RPC token from {} ({e}). Is the node running? \
                     Otherwise pass --rpc-token or --datadir.",
                    cookie.display()
                ))
            })?
        }
    };
    Ok(Source::Node {
        url: rpc_url,
        remote: rpc_remote,
        token: rpc_token.trim().to_string(),
    })
}

/// The settings `solo` and `pool` share, with `source` saying where work
/// comes from.
fn resolve_with(
    args: MinerArgs,
    file: &FileConfig,
    source: impl FnOnce(Network) -> Result<Source, BadSettings>,
) -> Result<Settings, BadSettings> {
    let network_name = args
        .network
        .or_else(|| file.network.clone())
        .unwrap_or_else(|| "regtest".into());
    let network = Network::from_name(&network_name).ok_or_else(|| {
        bad(format!(
            "unknown network `{network_name}` (use mainnet, testnet, or regtest)"
        ))
    })?;
    let params = network.params();

    let address_text = args
        .address
        .or_else(|| file.address.clone())
        .filter(|a| !a.trim().is_empty())
        .ok_or_else(|| {
            bad("a payout address is required (--address, KSTD_ADDRESS, or the config file)")
        })?;
    // Checked before any work starts: mining to a mistyped address would
    // burn every reward.
    let finder = address::decode(params.hrp, address_text.trim())
        .map(LockHash)
        .map_err(|e| bad(format!("payout address `{}`: {e}", address_text.trim())))?;

    let source = source(network)?;

    let file_threads = file.threads.as_ref().map(FileThreads::threads).transpose();
    let threads = args
        .threads
        .or(file_threads.map_err(|e| bad(format!("threads in the config file: {e}")))?)
        .map_or_else(default_threads, Threads::count);
    if threads == 0 || threads > available_threads() * 2 {
        return Err(bad(format!(
            "threads must be between 1 and {} on this machine",
            available_threads() * 2
        )));
    }
    let max_temperature = args
        .max_temperature
        .or(file.max_temperature)
        .unwrap_or(85.0);
    if !(30.0..=110.0).contains(&max_temperature) {
        return Err(bad(
            "max temperature must be between 30 and 110 degrees Celsius",
        ));
    }

    let allow_remote = args.api_allow_remote || file.api_allow_remote.unwrap_or(false);
    let token = args
        .api_token
        .or_else(|| file.api_token.clone())
        .filter(|t| !t.trim().is_empty());
    let api = match args.api.or_else(|| file.api.clone()) {
        None => {
            if token.is_some() {
                return Err(bad("api_token is set but the API is off; set --api too"));
            }
            None
        }
        Some(text) => {
            let addr: SocketAddr = text.trim().parse().map_err(|_| {
                bad(format!(
                    "API address `{}` is not an address like 127.0.0.1:4068",
                    text.trim()
                ))
            })?;
            if !addr.ip().is_loopback() && !allow_remote {
                return Err(bad(format!(
                    "the API would be reachable from other computers on {addr}; \
                     use 127.0.0.1, or add --api-allow-remote if you mean it"
                )));
            }
            if let Some(token) = &token {
                let token = token.trim();
                if token.chars().count() < MIN_TOKEN_CHARS {
                    return Err(bad(format!(
                        "the API token must be at least {MIN_TOKEN_CHARS} characters"
                    )));
                }
                // Pentest F-36: `aaaaaaaaaaaaaaaa` was accepted.
                let distinct: std::collections::BTreeSet<char> = token.chars().collect();
                if distinct.len() < MIN_TOKEN_DISTINCT_CHARS {
                    return Err(bad(format!(
                        "the API token must use at least {MIN_TOKEN_DISTINCT_CHARS} different \
                         characters; a random one is best"
                    )));
                }
            }
            Some(ApiSettings {
                addr,
                token: token.map(|t| t.trim().to_string()),
                allow_remote,
            })
        }
    };

    Ok(Settings {
        network,
        address: address_text.trim().to_string(),
        finder,
        source,
        threads,
        large_pages: !args.no_large_pages && file.large_pages.unwrap_or(true),
        pause_on_battery: !args.no_battery_pause && file.pause_on_battery.unwrap_or(true),
        max_temperature,
        log_format: args
            .log_format
            .or(file.log_format)
            .unwrap_or(LogFormat::Text),
        api,
    })
}

fn rate_text(hashes_per_second: u64) -> String {
    match hashes_per_second {
        h if h >= 1_000_000_000 => format!("{:.2} GH/s", h as f64 / 1e9),
        h if h >= 1_000_000 => format!("{:.2} MH/s", h as f64 / 1e6),
        h if h >= 1_000 => format!("{:.2} kH/s", h as f64 / 1e3),
        h => format!("{h} H/s"),
    }
}

/// What a lane is getting ready: the GPU lane builds KawPow's dataset
/// (DAG), the CPU lane RandomX's cache or dataset.
fn preparing_label(status: &MinerStatus) -> &'static str {
    if status.device.is_some() {
        "building DAG"
    } else {
        "preparing RandomX"
    }
}

fn print_status(status: &MinerStatus, format: LogFormat) {
    let paused = status.paused.map(|reason| match reason {
        PauseReason::OnBattery => "on battery",
        PauseReason::TooHot => "too hot",
        PauseReason::ByUser => "by request",
    });
    let mode = status.randomx_mode.map(|m| match m {
        RandomXMode::Fast { large_pages: true } => "fast, large pages",
        RandomXMode::Fast { large_pages: false } => "fast",
        RandomXMode::Light { low_memory: true } => "low-memory (not 2.3 GB free)",
        RandomXMode::Light { low_memory: false } => "low-memory",
    });
    match format {
        LogFormat::Json => println!(
            "{}",
            json!({
                "event": "status",
                "device": status.device,
                "algorithm": keystead_consensus::multi::algo_name(status.algo),
                "randomx_mode": mode,
                "preparing": status.preparing,
                "hashes_per_second": status.hashes_per_second,
                "threads": status.threads,
                "blocks_found": status.blocks_found,
                "paused": paused,
                "temperature_c": status.temperature,
                "error": status
                    .last_error
                    .as_deref()
                    .map(|e| plain_text(e, MAX_NODE_TEXT_CHARS)),
            })
        ),
        LogFormat::Text => {
            let mut line = match &status.device {
                Some(device) => format!(
                    "GPU {device} | {} | blocks found: {}",
                    rate_text(status.hashes_per_second),
                    status.blocks_found
                ),
                None => format!(
                    "CPU | {} | {} threads | blocks found: {}",
                    rate_text(status.hashes_per_second),
                    status.threads,
                    status.blocks_found
                ),
            };
            if status.preparing {
                line.push_str(&format!(" | {}", preparing_label(status)));
            } else if let Some(mode) = mode {
                line.push_str(&format!(" | RandomX {mode}"));
            }
            if let Some(reason) = paused {
                line.push_str(&format!(" | PAUSED ({reason})"));
            }
            if let Some(temperature) = status.temperature {
                line.push_str(&format!(" | {temperature:.0} C"));
            }
            if let Some(error) = &status.last_error {
                // Pentest F-36: a node's (or a driver's) text, so no escape
                // sequences reach the terminal, and not megabytes of it.
                let error = plain_text(error, MAX_NODE_TEXT_CHARS);
                line.push_str(&format!(" | problem: {error}"));
            }
            println!("{line}");
        }
    }
}

/// Command-line arguments are visible to other programs (process lists,
/// rig dashboards); the environment and the config file are not.
fn warn_about_token_flag() {
    if std::env::args().any(|a| a == "--api-token" || a.starts_with("--api-token=")) {
        eprintln!(
            "warning: --api-token is visible to other programs in the process list; \
             prefer KSTD_API_TOKEN or api_token in the config file"
        );
    }
}

fn solo(args: SoloArgs) -> Result<ExitCode, BadSettings> {
    let file = load_file(args.miner.config.as_deref())?;
    warn_about_token_flag();
    let gpu = args.miner.gpu;
    run(resolve(args, file)?, gpu)
}

fn pool(args: PoolArgs) -> Result<ExitCode, BadSettings> {
    let file = load_file(args.miner.config.as_deref())?;
    warn_about_token_flag();
    let gpu = args.miner.gpu;
    run(resolve_pool(args, file)?, gpu)
}

/// Where each lane gets its work, and the pool connections to report on.
struct Sources {
    cpu: Arc<dyn keystead_miner::WorkSource>,
    gpu: Arc<dyn keystead_miner::WorkSource>,
    pools: Vec<(&'static str, Arc<PoolWork>)>,
    /// For the banner: "solo on <node>" or "pool <addr> (encrypted) ...".
    label: String,
}

/// Connects to the node or the pool. `Err` is the exit code when it can't
/// be reached, after saying why.
fn connect(settings: &Settings, gpu: bool) -> Result<Sources, ExitCode> {
    match &settings.source {
        Source::Node { url, remote, token } => {
            if *remote {
                eprintln!(
                    "warning: the node's RPC at {url} is on another computer: its token and \
                     the work it sends cross the network unencrypted (an SSH tunnel to \
                     127.0.0.1 avoids that; see --help)"
                );
            }
            let work = RpcWork::new(url.clone(), token.clone(), settings.network.params().hrp);
            // Fail fast, with a distinct exit code, if the node is not there.
            match work.network_name() {
                Ok(name) if name == settings.network.name() => {}
                Ok(name) => {
                    eprintln!(
                        "the node at {url} is on {name}, but the miner is set to {}",
                        settings.network.name()
                    );
                    return Err(ExitCode::from(EXIT_NODE_UNREACHABLE));
                }
                Err(e) => {
                    eprintln!("cannot use the node at {url}: {e}");
                    return Err(ExitCode::from(EXIT_NODE_UNREACHABLE));
                }
            }
            let work: Arc<dyn keystead_miner::WorkSource> = Arc::new(work);
            Ok(Sources {
                cpu: Arc::clone(&work),
                gpu: work,
                pools: Vec::new(),
                label: format!("solo on {url}"),
            })
        }
        Source::Pool { addr, pin, worker } => {
            // One connection per lane, as the wallet's miner does: the pool
            // sends each its own algorithm's jobs.
            let connect = |algo| {
                Arc::new(PoolWork::connect_tls(
                    addr,
                    *pin,
                    &settings.address,
                    worker,
                    algo,
                ))
            };
            let cpu = connect(keystead_consensus::multi::RANDOMX);
            let mut pools = vec![("CPU", Arc::clone(&cpu))];
            let gpu_work = gpu.then(|| connect(keystead_consensus::multi::KAWPOW));
            if let Some(g) = &gpu_work {
                pools.push(("GPU", Arc::clone(g)));
            }
            // Fail fast, as for a node: a wrong certificate or no route
            // should say so, not sit waiting.
            // Every lane: "connected" means a first job came (review L).
            let waited = Instant::now();
            while !pools.iter().all(|(_, p)| p.connected()) && waited.elapsed() < POOL_FIRST_CONNECT
            {
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Some((lane, down)) = pools.iter().find(|(_, p)| !p.connected()) {
                let why = down
                    .last_error()
                    .map(|e| plain_text(&e, MAX_NODE_TEXT_CHARS))
                    .unwrap_or_else(|| "no answer".into());
                eprintln!(
                    "no work from the official pool at {addr} for the {lane} lane \
                     (unreachable, or it refused this address or worker): {why}"
                );
                return Err(ExitCode::from(EXIT_NODE_UNREACHABLE));
            }
            let cpu_source: Arc<dyn keystead_miner::WorkSource> = cpu;
            let gpu_source: Arc<dyn keystead_miner::WorkSource> = match gpu_work {
                Some(g) => g,
                None => Arc::clone(&cpu_source),
            };
            Ok(Sources {
                cpu: cpu_source,
                gpu: gpu_source,
                pools,
                label: format!("pool {addr} (encrypted) as {worker}"),
            })
        }
    }
}

fn run(settings: Settings, gpu: Option<usize>) -> Result<ExitCode, BadSettings> {
    let mut config = MinerConfig::new(settings.finder, settings.network);
    config.threads = settings.threads;
    config.randomx_large_pages = settings.large_pages;
    // The GPU lane needs a core to feed the GPU (ADR 0067).
    if gpu.is_some() {
        config.threads = config
            .threads
            .min(available_threads().saturating_sub(1))
            .max(1);
    }
    let gpu_device = match gpu {
        None => None,
        Some(index) => match OpenClKawPow::open(index, 1 << 22) {
            Ok(device) => Some(Arc::new(device)),
            Err(e) => {
                eprintln!("error: GPU {index} can't mine: {e} (see `kstd-miner gpus`)");
                return Ok(ExitCode::from(EXIT_BAD_SETTINGS));
            }
        },
    };
    config.pause_on_battery = settings.pause_on_battery;
    config.max_temperature = settings.max_temperature;

    // The API port is taken before mining starts, so a clash is reported
    // up front rather than after the miner is running.
    let bound = match &settings.api {
        None => None,
        Some(api_settings) => match api::Bound::bind(api_settings.addr) {
            Ok(bound) => Some(bound),
            Err(message) => {
                eprintln!("error: {message}");
                return Ok(ExitCode::from(EXIT_BAD_SETTINGS));
            }
        },
    };
    // Only then the node or the pool (review M): a missing GPU or a taken
    // port is a settings error, said at once, before logging in anywhere.
    let sources = match connect(&settings, gpu.is_some()) {
        Ok(sources) => sources,
        Err(code) => return Ok(code),
    };
    if settings.log_format == LogFormat::Text {
        println!(
            "kstd-miner {} | {} | {} | {} threads | 0% miner fee",
            env!("CARGO_PKG_VERSION"),
            settings.network.name(),
            sources.label,
            settings.threads
        );
    }

    // Ctrl-C stops cleanly, with a last summary; a second Ctrl-C quits at
    // once (exit 130), whatever is happening.
    let (interrupted, interrupt) = mpsc::channel();
    let presses = AtomicUsize::new(0);
    ctrlc::set_handler(move || {
        if presses.fetch_add(1, Ordering::SeqCst) > 0 {
            std::process::exit(130);
        }
        let _ = interrupted.send(());
    })
    .map_err(|e| bad(format!("cannot watch for Ctrl-C: {e}")))?;

    let started = Instant::now();
    let environment = Arc::new(SystemEnvironment::new());
    let gpu_miner = gpu_device.map(|device| {
        if settings.log_format == LogFormat::Text {
            match device.temperature() {
                Some(celsius) => println!(
                    "GPU lane: KawPow on {} ({celsius:.0} C now; it pauses at {:.0} C)",
                    device.name(),
                    settings.max_temperature
                ),
                None => println!(
                    "GPU lane: KawPow on {} (its driver doesn't report its temperature; \
                     watch it yourself)",
                    device.name()
                ),
            }
        }
        Arc::new(Miner::start_gpu(
            Arc::clone(&sources.gpu),
            environment.clone(),
            config.clone(),
            device,
        ))
    });
    let miner = Arc::new(Miner::start(Arc::clone(&sources.cpu), environment, config));
    let api = bound
        .zip(settings.api.clone())
        .map(|(bound, api_settings)| {
            if !api_settings.addr.ip().is_loopback() {
                eprintln!(
                    "warning: the status API on {} can be reached by other computers, \
                 and its traffic (including any token) is not encrypted",
                    api_settings.addr
                );
            }
            let info = RunInfo {
                version: env!("CARGO_PKG_VERSION"),
                network: settings.network.name(),
                started,
            };
            // Both lanes (pentest F-36: a watchdog's pause left the GPU
            // hashing, and the GPU lane was missing from its view).
            let lanes = Lanes {
                cpu: Arc::clone(&miner),
                gpu: gpu_miner.clone(),
            };
            let api = bound.serve(api_settings, Arc::new(lanes), info);
            if settings.log_format == LogFormat::Text {
                println!("status API on http://{}/summary", api.addr);
            }
            api
        });
    while let Err(RecvTimeoutError::Timeout) = interrupt.recv_timeout(STATUS_EVERY) {
        print_status(&miner.status(), settings.log_format);
        if let Some(gpu) = &gpu_miner {
            // Every GPU failure since the last report, not just the latest
            // (the status line's "problem" clears once the lane recovers).
            for failure in gpu.take_failures() {
                match settings.log_format {
                    LogFormat::Json => {
                        println!("{}", json!({"event": "gpu_failure", "text": failure}))
                    }
                    LogFormat::Text => println!("GPU failure: {failure}"),
                }
            }
            print_status(&gpu.status(), settings.log_format);
        }
        for (lane, pool) in &sources.pools {
            print_pool(lane, pool, settings.log_format);
        }
    }
    if let Some(api) = api {
        api.stop();
    }
    // The API thread is gone, so these are the only handles: stop and wait.
    if let Some(gpu) = gpu_miner {
        match Arc::try_unwrap(gpu) {
            Ok(gpu) => gpu.stop(),
            Err(gpu) => drop(gpu),
        }
    }
    let last = miner.status();
    match Arc::try_unwrap(miner) {
        Ok(miner) => miner.stop(),
        Err(miner) => drop(miner),
    }
    print_stopped(&last, started.elapsed(), settings.log_format);
    Ok(ExitCode::SUCCESS)
}

/// A pool connection's state: whether it is up, and its shares.
fn print_pool(lane: &str, pool: &PoolWork, format: LogFormat) {
    let accepted = pool.stats().accepted.load(Ordering::Relaxed);
    let rejected = pool.stats().rejected.load(Ordering::Relaxed);
    let connected = pool.connected();
    // Pentest F-36, as for a node's text: the pool's words reach the
    // terminal only as plain text, and briefly.
    let problem = (!connected)
        .then(|| pool.last_error())
        .flatten()
        .map(|e| plain_text(&e, MAX_NODE_TEXT_CHARS));
    match format {
        LogFormat::Json => println!(
            "{}",
            json!({
                "event": "pool",
                "lane": lane,
                "connected": connected,
                "shares_accepted": accepted,
                "shares_rejected": rejected,
                "error": problem,
            })
        ),
        LogFormat::Text => {
            let state = if connected {
                "connected"
            } else {
                "reconnecting"
            };
            let mut line = format!(
                "{lane} pool | {state} | shares accepted: {accepted}, rejected: {rejected}"
            );
            if let Some(problem) = problem {
                line.push_str(&format!(" | problem: {problem}"));
            }
            println!("{line}");
        }
    }
}

fn print_stopped(status: &MinerStatus, ran: Duration, format: LogFormat) {
    match format {
        LogFormat::Json => println!(
            "{}",
            json!({
                "event": "stopped",
                "seconds": ran.as_secs(),
                "blocks_found": status.blocks_found,
                "total_hashes": status.total_hashes,
            })
        ),
        LogFormat::Text => println!(
            "stopped after {} s | blocks found: {} | {} tries in total",
            ran.as_secs(),
            status.blocks_found,
            status.total_hashes
        ),
    }
}

fn gpus() -> ExitCode {
    let found = keystead_miner::opencl::gpus();
    if found.is_empty() {
        println!("no GPU that can mine KawPow was found (OpenCL is missing or offers none)");
    }
    for gpu in found {
        println!(
            "{}: {} ({}), {} MB",
            gpu.index,
            gpu.name,
            gpu.vendor,
            gpu.memory >> 20
        );
    }
    ExitCode::SUCCESS
}

fn bench_gpu(index: usize, seconds: u64) -> ExitCode {
    println!("building KawPow's dataset on GPU {index} (about 1 GB)...");
    match keystead_miner::opencl::benchmark_kawpow(index, seconds as f32) {
        Ok(rate) => {
            println!(
                "KawPow on GPU {index}: {} over {seconds} s",
                rate_text(rate)
            );
            // Its temperature at the end of the run, from its driver.
            let temperature = keystead_miner::opencl::gpus()
                .into_iter()
                .find(|g| g.index == index)
                .and_then(|g| g.bus)
                .and_then(|(vendor, bus)| keystead_miner::gpu_temp::read(vendor, bus));
            match temperature {
                Some(celsius) => println!("GPU {index} temperature: {celsius:.0} C"),
                None => println!("GPU {index} temperature: its driver doesn't report it"),
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("GPU {index} can't mine: {e}");
            ExitCode::FAILURE
        }
    }
}

fn bench(threads: Option<Threads>, seconds: u64, light: bool, large_pages: bool) -> ExitCode {
    let threads = threads
        .map_or_else(available_threads, Threads::count)
        .max(1);
    let seconds = seconds.clamp(1, 600);
    println!("preparing RandomX on {threads} threads...");
    let environment = SystemEnvironment::new();
    match benchmark_randomx(
        threads,
        Duration::from_secs(seconds),
        !light,
        large_pages,
        &environment,
    ) {
        Ok((rate, mode)) => {
            let mode = match mode {
                RandomXMode::Fast { large_pages: true } => "fast mode, large pages".to_string(),
                RandomXMode::Fast { large_pages: false } => "fast mode".to_string(),
                RandomXMode::Light { low_memory: true } => {
                    "low-memory mode: this computer doesn't have 2.3 GB free".to_string()
                }
                RandomXMode::Light { low_memory: false } => "low-memory mode".to_string(),
            };
            println!(
                "RandomX ({mode}): {} total, {} per thread over {seconds} s",
                rate_text(rate),
                rate_text(rate / threads as u64)
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("RandomX couldn't be prepared: {e}");
            ExitCode::FAILURE
        }
    }
}

fn init(path: &Path) -> Result<ExitCode, BadSettings> {
    if path.exists() {
        return Err(bad(format!(
            "{} already exists; not overwriting it",
            path.display()
        )));
    }
    fs::write(path, example_config())
        .map_err(|e| bad(format!("cannot write {}: {e}", path.display())))?;
    println!(
        "wrote {}. Set `address`, then run: kstd-miner solo",
        path.display()
    );
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let outcome = match Cli::parse().command {
        Command::Solo(args) => solo(args),
        Command::Pool(args) => pool(args),
        Command::Bench {
            gpu: Some(index),
            seconds,
            ..
        } => Ok(bench_gpu(index, seconds.clamp(1, 600))),
        Command::Bench {
            threads,
            seconds,
            light,
            no_large_pages,
            gpu: None,
        } => Ok(bench(threads, seconds, light, !no_large_pages)),
        Command::Gpus => Ok(gpus()),
        Command::Init { path } => init(&path),
    };
    match outcome {
        Ok(code) => code,
        Err(BadSettings(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(EXIT_BAD_SETTINGS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGTEST_ADDRESS: &str =
        "rkstd1qzyu87tmh67uht2muvvak655ztehn5whqc2dfqf27ymdph2qrv77srt4m84";
    const MAINNET_ADDRESS: &str =
        "kstd1qzlqtmc449nec4mx8pvkcq90r4rza0fyen6zdw0we60cze6vkww7cyg8ank";

    fn args(address: &str) -> SoloArgs {
        SoloArgs {
            miner: MinerArgs {
                address: Some(address.into()),
                ..MinerArgs::default()
            },
            node: NodeArgs {
                rpc_token: Some("token".into()),
                ..NodeArgs::default()
            },
        }
    }

    /// The node part of `solo`'s settings.
    fn node(settings: &Settings) -> (&str, bool) {
        match &settings.source {
            Source::Node { url, remote, .. } => (url, *remote),
            Source::Pool { .. } => panic!("solo resolved to a pool"),
        }
    }

    #[test]
    fn a_gpu_lane_getting_ready_says_it_builds_its_dag() {
        let lane = |device: Option<&str>| MinerStatus {
            algo: 3,
            device: device.map(String::from),
            randomx_mode: None,
            preparing: true,
            low_memory: None,
            threads: 1,
            hashes_per_second: 0,
            total_hashes: 0,
            blocks_found: 0,
            shares_sent: 0,
            paused: None,
            temperature: None,
            last_error: None,
            capped: false,
        };
        assert_eq!(preparing_label(&lane(Some("a GPU"))), "building DAG");
        assert_eq!(preparing_label(&lane(None)), "preparing RandomX");
    }

    #[test]
    fn example_config_is_valid_and_needs_only_an_address() {
        let file: FileConfig = toml::from_str(&example_config()).unwrap();
        assert_eq!(file.network.as_deref(), Some("regtest"));
        assert_eq!(file.pause_on_battery, Some(true));
        // The empty placeholder address is not accepted as an address.
        let err = resolve(
            SoloArgs {
                node: NodeArgs {
                    rpc_token: Some("t".into()),
                    ..NodeArgs::default()
                },
                ..SoloArgs::default()
            },
            file,
        )
        .unwrap_err();
        assert!(err.0.contains("payout address is required"));
    }

    #[test]
    fn flags_override_the_file_and_defaults_fill_the_rest() {
        let file: FileConfig = toml::from_str(
            r#"
            address = "will-be-overridden"
            threads = 1
            max_temperature = 70.0
            rpc_url = "http://10.0.0.5:39332/"
            rpc_allow_remote = true
            "#,
        )
        .unwrap();
        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.max_temperature = Some(75.0);
        let settings = resolve(cli, file).unwrap();
        assert_eq!(settings.network, Network::Regtest);
        assert_eq!(settings.threads, 1); // from the file
        assert_eq!(settings.max_temperature, 75.0); // flag wins
        assert_eq!(node(&settings).0, "http://10.0.0.5:39332/");
        assert!(node(&settings).1);
        assert!(settings.pause_on_battery);
        assert_eq!(settings.log_format, LogFormat::Text);

        // With nothing set, the RPC address follows the network.
        let settings = resolve(args(REGTEST_ADDRESS), FileConfig::default()).unwrap();
        assert_eq!(node(&settings).0, "http://127.0.0.1:39332/");
        assert_eq!(settings.threads, default_threads());
    }

    #[test]
    fn refuses_addresses_that_would_lose_the_rewards() {
        let wrong_network = resolve(args(MAINNET_ADDRESS), FileConfig::default()).unwrap_err();
        assert!(wrong_network.0.contains("different network"));

        let mut typo = REGTEST_ADDRESS.to_string();
        typo.pop();
        typo.push('q');
        assert!(resolve(args(&typo), FileConfig::default()).is_err());

        // The same mainnet address is fine once the network is mainnet.
        let mut cli = args(MAINNET_ADDRESS);
        cli.miner.network = Some("mainnet".into());
        assert_eq!(
            resolve(cli, FileConfig::default()).unwrap().network,
            Network::Mainnet
        );
    }

    #[test]
    fn rejects_bad_values_with_clear_messages() {
        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.network = Some("moonnet".into());
        assert!(resolve(cli, FileConfig::default())
            .unwrap_err()
            .0
            .contains("unknown network"));

        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.threads = Some(Threads::Count(0));
        assert!(resolve(cli, FileConfig::default())
            .unwrap_err()
            .0
            .contains("threads"));

        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.max_temperature = Some(500.0);
        assert!(resolve(cli, FileConfig::default()).is_err());

        // A config key the miner does not know (a typo) is an error, not
        // silently ignored.
        assert!(toml::from_str::<FileConfig>("adress = \"x\"").is_err());

        // No token and no readable cookie.
        let mut cli = args(REGTEST_ADDRESS);
        cli.node.rpc_token = None;
        cli.node.datadir = Some(PathBuf::from("definitely/not/a/real/dir"));
        assert!(resolve(cli, FileConfig::default())
            .unwrap_err()
            .0
            .contains("RPC token"));
    }

    #[test]
    fn battery_pause_can_be_turned_off_either_way() {
        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.no_battery_pause = true;
        assert!(
            !resolve(cli, FileConfig::default())
                .unwrap()
                .pause_on_battery
        );
        let file: FileConfig = toml::from_str("pause_on_battery = false").unwrap();
        assert!(
            !resolve(args(REGTEST_ADDRESS), file)
                .unwrap()
                .pause_on_battery
        );
    }

    #[test]
    fn threads_can_be_one_per_physical_core_from_the_flag_or_the_file() {
        let cores = keystead_miner::physical_cores();
        let Command::Solo(cli) = Cli::try_parse_from(["kstd-miner", "solo", "--threads", "cores"])
            .unwrap()
            .command
        else {
            panic!("not solo");
        };
        assert_eq!(cli.miner.threads, Some(Threads::PhysicalCores));
        let threads = cli.miner.threads;
        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.threads = threads;
        assert_eq!(resolve(cli, FileConfig::default()).unwrap().threads, cores);

        let file: FileConfig = toml::from_str("threads = \"Cores\"").unwrap();
        assert_eq!(resolve(args(REGTEST_ADDRESS), file).unwrap().threads, cores);
        // A number on the command line wins over the file's word.
        let file: FileConfig = toml::from_str("threads = \"cores\"").unwrap();
        cli = args(REGTEST_ADDRESS);
        cli.miner.threads = Some(Threads::Count(1));
        assert_eq!(resolve(cli, file).unwrap().threads, 1);

        // Anything else is refused, with the reason.
        assert!(Cli::try_parse_from(["kstd-miner", "solo", "--threads", "all"]).is_err());
        let file: FileConfig = toml::from_str("threads = \"lots\"").unwrap();
        assert!(resolve(args(REGTEST_ADDRESS), file)
            .unwrap_err()
            .0
            .contains("threads in the config file"));
    }

    #[test]
    fn large_pages_are_tried_unless_turned_off_either_way() {
        assert!(
            resolve(args(REGTEST_ADDRESS), FileConfig::default())
                .unwrap()
                .large_pages
        );
        let mut cli = args(REGTEST_ADDRESS);
        cli.miner.no_large_pages = true;
        assert!(!resolve(cli, FileConfig::default()).unwrap().large_pages);
        let file: FileConfig = toml::from_str("large_pages = false").unwrap();
        assert!(!resolve(args(REGTEST_ADDRESS), file).unwrap().large_pages);

        let Command::Bench {
            threads,
            no_large_pages,
            ..
        } = Cli::try_parse_from([
            "kstd-miner",
            "bench",
            "--threads",
            "cores",
            "--no-large-pages",
        ])
        .unwrap()
        .command
        else {
            panic!("not bench");
        };
        assert_eq!(
            (threads, no_large_pages),
            (Some(Threads::PhysicalCores), true)
        );
    }

    #[test]
    fn the_status_api_is_local_unless_asked_and_control_needs_a_real_token() {
        let with = |api: Option<&str>, token: Option<&str>, remote: bool| {
            let mut cli = args(REGTEST_ADDRESS);
            cli.miner.api = api.map(String::from);
            cli.miner.api_token = token.map(String::from);
            cli.miner.api_allow_remote = remote;
            resolve(cli, FileConfig::default())
        };
        assert!(with(None, None, false).unwrap().api.is_none());
        let local = with(Some("127.0.0.1:4068"), None, false)
            .unwrap()
            .api
            .unwrap();
        assert_eq!(
            (local.addr.port(), local.token, local.allow_remote),
            (4068, None, false)
        );
        // Reachable from other computers only when asked for.
        assert!(with(Some("0.0.0.0:4068"), None, false)
            .unwrap_err()
            .0
            .contains("--api-allow-remote"));
        assert!(
            with(Some("0.0.0.0:4068"), None, true)
                .unwrap()
                .api
                .unwrap()
                .allow_remote
        );
        assert!(with(Some("not an address"), None, false)
            .unwrap_err()
            .0
            .contains("127.0.0.1:4068"));
        assert!(with(Some("127.0.0.1:4068"), Some("short"), false)
            .unwrap_err()
            .0
            .contains("16"));
        assert!(with(None, Some("0123456789abcdef"), false)
            .unwrap_err()
            .0
            .contains("--api"));
        // The same keys work in the config file.
        let file: FileConfig =
            toml::from_str("api = \"127.0.0.1:4068\"\napi_token = \"0123456789abcdef\"").unwrap();
        let api = resolve(args(REGTEST_ADDRESS), file).unwrap().api.unwrap();
        assert_eq!(api.token.as_deref(), Some("0123456789abcdef"));
    }

    /// What the wallet exports (the shared writer, filled in) is a valid
    /// config here, needing nothing more than the node's token.
    #[test]
    fn the_wallets_export_is_a_valid_config() {
        let text = ConfigFile {
            address: Some(REGTEST_ADDRESS.into()),
            network: "regtest".into(),
            threads: Some(2),
            pause_on_battery: false,
            max_temperature: 80.0,
        }
        .to_toml();
        let file: FileConfig = toml::from_str(&text).unwrap();
        let cli = SoloArgs {
            node: NodeArgs {
                rpc_token: Some("t".into()),
                ..NodeArgs::default()
            },
            ..SoloArgs::default()
        };
        let settings = resolve(cli, file).unwrap();
        assert_eq!((settings.threads, settings.pause_on_battery), (2, false));
        assert_eq!(settings.max_temperature, 80.0);
        assert!(settings.api.is_none());
    }

    /// Pentest F-34: a node on another computer would get its RPC token in
    /// the clear, so it needs --rpc-allow-remote (or the config key).
    #[test]
    fn a_remote_rpc_url_needs_to_be_allowed() {
        let with = |url: &str, allow: bool| {
            let mut cli = args(REGTEST_ADDRESS);
            cli.node.rpc_url = Some(url.into());
            cli.node.rpc_allow_remote = allow;
            resolve(cli, FileConfig::default())
        };
        for local in [
            "http://127.0.0.1:39332/",
            "http://localhost:39332",
            "HTTP://LocalHost:1/x",
            "http://[::1]:39332/",
            "http://127.8.9.10/",
            "http://user:pw@127.0.0.1:39332/",
        ] {
            assert!(!with(local, false).map(|s| node(&s).1).unwrap(), "{local}");
        }
        for remote in [
            "http://10.0.0.5:39332/",
            "http://node.example:39332/",
            "http://[2001:db8::1]:39332/",
            "http://127.0.0.1@evil.example/",
            "http://localhost.evil.example/",
        ] {
            let error = with(remote, false).unwrap_err().0;
            assert!(error.contains("--rpc-allow-remote"), "{remote}: {error}");
            assert!(with(remote, true).map(|s| node(&s).1).unwrap(), "{remote}");
        }
        // The config file can allow it too.
        let file: FileConfig =
            toml::from_str("rpc_url = \"http://10.0.0.5:1/\"\nrpc_allow_remote = true").unwrap();
        assert!(resolve(args(REGTEST_ADDRESS), file)
            .map(|s| node(&s).1)
            .unwrap());
        // No TLS in the client: https and other schemes are refused plainly.
        for unusable in ["https://127.0.0.1:39332/", "127.0.0.1:39332", "http:///x"] {
            assert!(with(unusable, true).is_err(), "{unusable}");
        }
    }

    /// Pentest F-36: a control token needs some variety, not just length.
    #[test]
    fn a_control_token_of_one_repeated_letter_is_refused() {
        let with = |token: &str| {
            let mut cli = args(REGTEST_ADDRESS);
            cli.miner.api = Some("127.0.0.1:4068".into());
            cli.miner.api_token = Some(token.into());
            resolve(cli, FileConfig::default())
        };
        assert!(with("aaaaaaaaaaaaaaaa")
            .unwrap_err()
            .0
            .contains("different characters"));
        assert!(with("abababababababab").is_err());
        assert!(with("0123456789abcdef").is_ok());
        assert!(with("k3P9-xQ7m!Lw2Zr8").is_ok());
    }

    #[test]
    fn rates_are_readable() {
        assert_eq!(rate_text(999), "999 H/s");
        assert_eq!(rate_text(1_500), "1.50 kH/s");
        assert_eq!(rate_text(12_400_000), "12.40 MH/s");
        assert_eq!(rate_text(3_000_000_000), "3.00 GH/s");
    }

    fn pool_args(address: &str, network: &str) -> PoolArgs {
        PoolArgs {
            miner: MinerArgs {
                address: Some(address.into()),
                network: Some(network.into()),
                ..MinerArgs::default()
            },
            worker: None,
        }
    }

    const TESTNET_ADDRESS: &str =
        "tkstd1qpv2pyn88j68pdfgdxyrwdyp0nh8lv3d0ra0tpekm8gz99t4w866yjj37yl";

    /// Item 4: pool mode reaches only the official pool, over TLS pinned
    /// to this release's certificate; there is no plain or other pool.
    #[test]
    fn pool_mode_is_the_official_pool_over_tls_only() {
        let settings =
            resolve_pool(pool_args(TESTNET_ADDRESS, "testnet"), FileConfig::default()).unwrap();
        let official = keystead_miner::official_pool::TESTNET;
        match &settings.source {
            Source::Pool { addr, pin, worker } => {
                assert_eq!(addr, &official.tls_addr());
                assert_eq!(Some(*pin), official.pin());
                assert_eq!(worker, DEFAULT_WORKER);
            }
            Source::Node { .. } => panic!("pool resolved to a node"),
        }
        assert_eq!(settings.address, TESTNET_ADDRESS);
        // A node's settings in the shared config file don't matter to it.
        let file: FileConfig =
            toml::from_str("rpc_url = \"http://10.0.0.5:1/\"\nworker = \"rig-7\"").unwrap();
        let settings = resolve_pool(pool_args(TESTNET_ADDRESS, "testnet"), file).unwrap();
        assert!(matches!(&settings.source, Source::Pool { worker, .. } if worker == "rig-7"));

        // Mainnet's official pool from genesis (DECISION #89, ADR 0105's
        // addendum), over TLS pinned to its own certificate.
        let settings =
            resolve_pool(pool_args(MAINNET_ADDRESS, "mainnet"), FileConfig::default()).unwrap();
        let official = keystead_miner::official_pool::MAINNET;
        match &settings.source {
            Source::Pool { addr, pin, .. } => {
                assert_eq!(addr, &official.tls_addr());
                assert_eq!(Some(*pin), official.pin());
            }
            Source::Node { .. } => panic!("pool resolved to a node"),
        }
        // None on regtest.
        let error = resolve_pool(pool_args(REGTEST_ADDRESS, "regtest"), FileConfig::default())
            .unwrap_err()
            .0;
        assert!(error.contains("no official pool"), "regtest: {error}");
        // The payout address is checked as for solo.
        assert!(
            resolve_pool(pool_args(REGTEST_ADDRESS, "testnet"), FileConfig::default())
                .unwrap_err()
                .0
                .contains("different network")
        );
    }

    #[test]
    fn worker_names_are_short_and_plain() {
        let with = |worker: &str| {
            let mut cli = pool_args(TESTNET_ADDRESS, "testnet");
            cli.worker = Some(worker.into());
            resolve_pool(cli, FileConfig::default())
        };
        for good in ["rig-1", "garage_box.2", "A", &"x".repeat(MAX_WORKER_CHARS)] {
            assert!(with(good).is_ok(), "{good}");
        }
        // Blank means the default.
        assert!(matches!(
            with("  ").unwrap().source,
            Source::Pool { worker, .. } if worker == DEFAULT_WORKER
        ));
        for bad_name in [
            "has space",
            "semi;colon",
            "\u{1b}[31mred",
            "\u{202e}flip",
            &"x".repeat(MAX_WORKER_CHARS + 1),
        ] {
            let error = with(bad_name).unwrap_err().0;
            assert!(error.contains("worker name"), "{bad_name:?}: {error}");
            assert!(!error.contains('\u{1b}') && !error.contains('\u{202e}'));
        }
    }

    #[test]
    fn pool_is_a_subcommand_without_node_flags() {
        let Command::Pool(cli) = Cli::try_parse_from([
            "kstd-miner",
            "pool",
            "--address",
            TESTNET_ADDRESS,
            "--network",
            "testnet",
            "--worker",
            "rig-2",
            "--gpu",
            "0",
        ])
        .unwrap()
        .command
        else {
            panic!("not pool");
        };
        assert_eq!(cli.worker.as_deref(), Some("rig-2"));
        assert_eq!(cli.miner.gpu, Some(0));
        // A node's flags belong to solo only.
        assert!(
            Cli::try_parse_from(["kstd-miner", "pool", "--rpc-url", "http://127.0.0.1:1/"])
                .is_err()
        );
    }
}
