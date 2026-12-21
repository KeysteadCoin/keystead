//! `kstd-public-api`: the read-only HTTP API keysteadcoin.com reads
//! (`docs/design/public-api.md`), next to a `kstd-node` on the same server.
//!
//! ```text
//! kstd-public-api --network testnet --datadir /var/lib/keystead/testnet \
//!     --pools /etc/keystead/pools.json --behind-cloudflare
//! ```
//!
//! It reads the node over the node's local RPC on 127.0.0.1, with the token
//! from the node's cookie file (as `kstd-cli` does), and listens on
//! 127.0.0.1 by default: in production Cloudflare Tunnel (`cloudflared` on
//! the same server) forwards `api.keysteadcoin.com` to it, so it needs no
//! public port.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Parser;
use keystead_consensus::Network;
use keystead_explorer::api::Api;
use keystead_explorer::backend::NodeRpc;
use keystead_explorer::http::{Config, Server};
use keystead_explorer::index::Index;
use keystead_explorer::pools;

/// The node's cookie file in its data directory (`keystead_node::COOKIE_FILE`;
/// not imported, so this crate never depends on the node).
const COOKIE_FILE: &str = ".cookie";

#[derive(Parser)]
#[command(
    name = "kstd-public-api",
    about = "Read-only public HTTP API for a Keystead node"
)]
struct Args {
    #[arg(long, default_value = "testnet")]
    network: String,
    /// The node's data directory, where its RPC cookie is. Required: the
    /// server's node always runs with one given.
    #[arg(long)]
    datadir: PathBuf,
    /// The node's RPC port (default: the network's).
    #[arg(long)]
    rpc_port: Option<u16>,
    /// Where to listen.
    #[arg(long, default_value = "127.0.0.1:3390")]
    listen: SocketAddr,
    /// The only origin browsers may read answers from.
    #[arg(long, default_value = "https://keysteadcoin.com")]
    allow_origin: String,
    /// How long an answer is reused (and the max-age sent), in seconds.
    #[arg(long, default_value_t = 5)]
    cache_secs: u64,
    /// The same for the listing-site figures: /stats, /supply and its
    /// plain numbers, and the compatibility aliases.
    #[arg(long, default_value_t = 30)]
    stats_cache_secs: u64,
    /// Also answer mainnet's paths (/mainnet/v1/..., /mainnet/api/...)
    /// "not launched yet", without a node. For a testnet server before
    /// mainnet's genesis; refused on a mainnet server.
    #[arg(long)]
    mainnet_not_launched: bool,
    /// Requests one client may make a minute.
    #[arg(long, default_value_t = 60)]
    rate_per_minute: u64,
    /// Connections served at once; more are closed at once.
    #[arg(long, default_value_t = 64)]
    max_connections: usize,
    /// Behind Cloudflare Tunnel: a loopback peer (the local cloudflared) is
    /// taken at its CF-Connecting-IP header's word for rate limits.
    #[arg(long)]
    behind_cloudflare: bool,
    /// The reviewed list of pools /pools shows (JSON; see
    /// crates/explorer/pools.example.json). Without it, /pools lists none.
    #[arg(long)]
    pools: Option<PathBuf>,
    /// The transaction and address index's file (SQLite; made if missing,
    /// rebuilt from the chain if lost). Without it, mined transactions and
    /// addresses are "not found" (ADR 0110).
    #[arg(long)]
    index: Option<PathBuf>,
    /// Where the seed servers' daily node-count files are copied, one
    /// folder per seed (docs/design/network-stats.md). Without it,
    /// `/network` is "not found".
    #[arg(long, value_name = "DIR")]
    stats_from: Option<PathBuf>,
}

/// Blocks indexed per round, so a long catch-up still lets each round's
/// lock go between rounds.
const BLOCKS_PER_ROUND: u64 = 500;
/// The wait between rounds once caught up (a block is about a minute).
const ROUND_WAIT: Duration = Duration::from_secs(5);

/// Keeps `index` following the node, for as long as the API runs. A round
/// that fails (the node down, say) is tried again after the wait.
fn follow(index: Arc<Index>, node: Arc<NodeRpc>) {
    let mut said = false;
    loop {
        match index.sync(&*node, BLOCKS_PER_ROUND) {
            Ok(n) if n == BLOCKS_PER_ROUND => continue,
            Ok(_) => said = false,
            Err(e) => {
                if !said {
                    eprintln!("kstd-public-api: index: {e}; trying again");
                    said = true;
                }
            }
        }
        std::thread::sleep(ROUND_WAIT);
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let network = Network::from_name(&args.network)
        .with_context(|| format!("unknown network `{}`", args.network))?;
    let params = network.params();
    if args.rate_per_minute == 0 || args.max_connections == 0 {
        bail!("--rate-per-minute and --max-connections must be at least 1");
    }
    if args.allow_origin.is_empty() || args.allow_origin.chars().any(|c| c.is_control()) {
        bail!("--allow-origin must be one origin, such as https://keysteadcoin.com");
    }
    let pools = match &args.pools {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            pools::parse(&text).with_context(|| format!("in {}", path.display()))?
        }
        None => Vec::new(),
    };
    let cookie = args.datadir.join(COOKIE_FILE);
    if !cookie.is_file() {
        // Said once at start; the API still runs, answering 503 until the
        // node is up (the cookie is read again for every call).
        eprintln!(
            "kstd-public-api: no {} yet (is the node running with this data directory?)",
            cookie.display()
        );
    }
    let port = args.rpc_port.unwrap_or(params.default_rpc_port);
    let backend = Arc::new(NodeRpc::new(cookie, port));
    let mut api = Api::new(backend.clone(), params, pools);
    if let Some(dir) = &args.stats_from {
        api = api.with_stats(dir.clone());
    }
    if let Some(path) = &args.index {
        let index = Arc::new(
            Index::open(path).with_context(|| format!("opening the index {}", path.display()))?,
        );
        api = api.with_index(index.clone());
        std::thread::spawn(move || follow(index, backend));
    }
    let prefix = format!("/{}/v1", network.name());
    let not_launched = if args.mainnet_not_launched {
        if network == Network::Mainnet {
            bail!("--mainnet-not-launched is for a server of another network");
        }
        Some(("/mainnet/v1".to_string(), Network::Mainnet.params().hrp))
    } else {
        None
    };
    let cfg = Config {
        prefix: prefix.clone(),
        hrp: params.hrp,
        allow_origin: args.allow_origin,
        cache_secs: args.cache_secs,
        stats_cache_secs: args.stats_cache_secs,
        not_launched,
        rate_per_minute: args.rate_per_minute,
        max_connections: args.max_connections,
        behind_cloudflare: args.behind_cloudflare,
    };
    let listener =
        TcpListener::bind(args.listen).with_context(|| format!("listening on {}", args.listen))?;
    println!(
        "kstd-public-api on http://{}{prefix}/ (node RPC on 127.0.0.1:{port})",
        listener.local_addr()?
    );
    if !args.listen.ip().is_loopback() {
        eprintln!(
            "kstd-public-api: WARNING: listening beyond this computer; put it behind a proxy"
        );
    }
    Server::new(api, cfg).serve(listener);
    Ok(())
}
