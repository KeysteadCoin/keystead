//! `kstd-exchange`: the exchange's KSTD hot wallet (see the library docs and
//! `docs/exchange/kstd-exchange.md`): `init` or `import` a seed once, then
//! `run` the JSON-RPC server beside a kstd-node. `call`, `scan` and the
//! address commands do the same work once, from the command line.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use keystead_consensus::Network;
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::HdRoot;
use kstd_exchange::methods::{self, Ctx};
use kstd_exchange::node::{NodeApi, NodeAuth, RpcNode};
use kstd_exchange::status::Policy;
use kstd_exchange::withdraw::Limits;
use kstd_exchange::{addresses::Chain, password, scanner, seed, state::State};
use serde_json::Value;
use zeroize::Zeroizing;

#[derive(Parser)]
#[command(
    name = "kstd-exchange",
    version,
    about = "An exchange's KSTD hot wallet, beside a kstd-node"
)]
struct Cli {
    /// mainnet, testnet or regtest.
    #[arg(long, global = true, default_value = "mainnet")]
    network: String,
    /// The adapter's data folder (only this account may open it). Each
    /// network's files are named for it inside.
    #[arg(long, global = true)]
    datadir: Option<PathBuf>,
    /// Read the keystore password from this file (only this account may
    /// read it), for unattended restarts. Without it, it is asked for.
    #[arg(long, global = true)]
    password_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

/// Where the node is, and how to prove ourselves to it.
#[derive(Args, Clone)]
struct NodeArgs {
    /// The node's RPC (on this machine). Defaults to the network's port on
    /// 127.0.0.1.
    #[arg(long)]
    node_rpc: Option<String>,
    /// The node's `.cookie` (in its data folder).
    #[arg(long)]
    node_cookie: Option<PathBuf>,
    /// Or a file holding the node's fixed RPC password.
    #[arg(long, conflicts_with = "node_cookie")]
    node_password_file: Option<PathBuf>,
}

#[derive(Args, Clone)]
struct PolicyArgs {
    /// Blocks finality may trail the tip before deposits are held as
    /// stalled.
    #[arg(long, default_value_t = kstd_exchange::status::DEFAULT_STALL_BLOCKS)]
    finality_stall_blocks: u64,
    /// While finality stalls, mark deposits this deep for manual review
    /// (never credited by themselves). Off unless given.
    #[arg(long)]
    fallback_depth: Option<u64>,
    /// The most one withdrawal may send, in KSTD.
    #[arg(long, default_value_t = kstd_exchange::withdraw::DEFAULT_MAX_WITHDRAWAL_KSTD)]
    max_withdrawal: u64,
    /// The most all withdrawals may send in any 24 hours, in KSTD.
    #[arg(long, default_value_t = kstd_exchange::withdraw::DEFAULT_MAX_DAILY_KSTD)]
    max_daily: u64,
    /// Fee rate for withdrawals, base units per byte (`settxfee` changes it
    /// until the next start).
    #[arg(long, default_value_t = keystead_wallet_core::wallet::FEE_PER_BYTE)]
    fee_rate: u64,
    /// The most `settxfee` may set, base units per byte.
    #[arg(long, default_value_t = kstd_exchange::withdraw::DEFAULT_MAX_FEE_RATE)]
    max_fee_rate: u64,
    /// Accept withdrawals without an idempotency key (they are refused on
    /// mainnet otherwise: a call whose answer is lost can't be retried
    /// safely without one).
    #[arg(long)]
    allow_no_idempotency_key: bool,
}

impl PolicyArgs {
    fn policy(&self, network: Network) -> Policy {
        Policy {
            stall_blocks: self.finality_stall_blocks,
            fallback_depth: self.fallback_depth,
            ..Policy::for_network(network)
        }
    }

    fn limits(&self, network: Network) -> Result<Limits> {
        let units = |kstd: u64, flag: &str| {
            kstd.checked_mul(100_000_000)
                .with_context(|| format!("--{flag} is too large"))
        };
        if self.fee_rate > self.max_fee_rate {
            bail!("--fee-rate is above --max-fee-rate");
        }
        Ok(Limits {
            max_withdrawal_units: units(self.max_withdrawal, "max-withdrawal")?,
            max_daily_units: units(self.max_daily, "max-daily")?,
            fee_rate: self.fee_rate,
            max_fee_rate: self.max_fee_rate,
            require_idempotency_key: network == Network::Mainnet && !self.allow_no_idempotency_key,
        })
    }
}

#[derive(Subcommand)]
enum Command {
    /// Make a new seed, store it encrypted, and show its 12 words once.
    Init,
    /// Store an existing recovery phrase (asked for, not echoed).
    Import,
    /// The next deposit address (bitcoind's getnewaddress).
    NewAddress {
        /// The account or user it is for.
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Check an address (bitcoind's validateaddress).
    ValidateAddress { address: String },
    /// Every deposit address given out, with its label.
    ListAddresses,
    /// Read new blocks from the node once (the server does this by itself).
    Scan {
        #[command(flatten)]
        node: NodeArgs,
        /// Read again from this height (after importing an older seed).
        #[arg(long)]
        rescan_from: Option<u64>,
        /// Deposit addresses derived ahead of the last one used.
        #[arg(long, default_value_t = kstd_exchange::state::DEFAULT_DEPOSIT_LOOKAHEAD)]
        deposit_lookahead: u32,
    },
    /// Serve the JSON-RPC on 127.0.0.1 and keep reading the node.
    Run {
        #[command(flatten)]
        node: NodeArgs,
        #[command(flatten)]
        policy: PolicyArgs,
        /// The RPC's port (default: the network's, 19340 on mainnet).
        #[arg(long)]
        rpc_port: Option<u16>,
        /// A fixed RPC password (at least 16 characters) in this file, beside
        /// the per-start cookie token; only this account may read the file.
        #[arg(long)]
        rpc_password_file: Option<PathBuf>,
        /// Run on a deposit seen, a deposit credited and a withdrawal sent
        /// (`%s` is the txid), as bitcoind's -walletnotify.
        #[arg(long)]
        walletnotify: Option<String>,
        /// Run when the tip changes (`%s` is its hash).
        #[arg(long)]
        blocknotify: Option<String>,
        /// Seconds between reads of the node once caught up.
        #[arg(long, default_value_t = 5)]
        scan_interval: u64,
        /// Deposit addresses derived ahead of the last one used: a coin paid
        /// to one is found (after a restore, say).
        #[arg(long, default_value_t = kstd_exchange::state::DEFAULT_DEPOSIT_LOOKAHEAD)]
        deposit_lookahead: u32,
    },
    /// Run one method as the RPC would: `call getbalance`,
    /// `call listtransactions '"*"' 20`, `call sendtoaddress <addr> 1.5`.
    /// Parameters are JSON, or plain text. Methods that need the seed
    /// (getnewaddress, the sends) ask for its password.
    Call {
        method: String,
        params: Vec<String>,
        #[command(flatten)]
        node: NodeArgs,
        #[command(flatten)]
        policy: PolicyArgs,
    },
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn ask_password(cli: &Cli, confirm: bool) -> Result<Zeroizing<String>> {
    if let Some(path) = &cli.password_file {
        return password::from_file(path);
    }
    let first = password::prompt("Keystore password")?;
    if confirm && *password::prompt("The same password again")? != *first {
        bail!("the two passwords differ");
    }
    Ok(first)
}

fn node_client(args: &NodeArgs, network: Network) -> Result<RpcNode> {
    let endpoint = args
        .node_rpc
        .clone()
        .unwrap_or_else(|| format!("127.0.0.1:{}", network.params().default_rpc_port));
    let auth = match (&args.node_cookie, &args.node_password_file) {
        (Some(cookie), None) => NodeAuth::Cookie(cookie.clone()),
        (None, Some(file)) => NodeAuth::Password(password::from_file(file)?),
        _ => bail!("give the node's --node-cookie (in its data folder) or --node-password-file"),
    };
    RpcNode::new(&endpoint, auth)
}

fn context<'a>(
    state: &'a State,
    root: Option<&'a HdRoot>,
    network: Network,
    policy: Policy,
    node: Option<&'a dyn NodeApi>,
) -> Ctx<'a> {
    Ctx {
        state,
        root,
        network,
        policy,
        limits: Limits::default(),
        node,
        now: now(),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let network = Network::from_name(&cli.network)
        .with_context(|| format!("unknown network `{}`", cli.network))?;
    let datadir = cli
        .datadir
        .clone()
        .context("--datadir is required: the folder this exchange's keystore and index live in")?;
    let dir = seed::data_folder(&datadir, network)?;
    match &cli.command {
        Command::Run {
            node,
            policy,
            rpc_port,
            rpc_password_file,
            walletnotify,
            blocknotify,
            scan_interval,
            deposit_lookahead,
        } => run(
            &cli,
            &dir,
            network,
            node,
            policy,
            *rpc_port,
            rpc_password_file.as_deref(),
            kstd_exchange::server::Notify {
                walletnotify: walletnotify.clone(),
                blocknotify: blocknotify.clone(),
            },
            *scan_interval,
            *deposit_lookahead,
        ),
        Command::Init => {
            let pass = ask_password(&cli, true)?;
            let phrase = seed::init(&dir, network, &pass, KdfParams::default())?;
            eprintln!(
                "\nThe seed is stored encrypted in {}.\n\nIts recovery phrase, shown only now. Write it down \
                 and keep it offline: it is the only way to recover these coins if this machine is lost, \
                 and anyone who has it can take them.\n",
                seed::keystore_path(&dir, network).display()
            );
            println!("{}", phrase.words().join(" "));
            Ok(())
        }
        Command::Import => {
            let words = password::prompt("Recovery phrase (words separated by spaces)")?;
            let pass = ask_password(&cli, true)?;
            seed::import(&dir, network, &words, &pass, KdfParams::default())?;
            eprintln!(
                "Stored, encrypted, in {}. If it received coins before, read the chain again from \
                 then: `scan --rescan-from <height>`.",
                seed::keystore_path(&dir, network).display()
            );
            Ok(())
        }
        Command::NewAddress { label } => {
            let (state, root) = open(&cli, &dir, network)?;
            let ctx = context(
                &state,
                Some(&root),
                network,
                Policy::for_network(network),
                None,
            );
            let address =
                methods::getnewaddress(&ctx, label).map_err(|e| anyhow::anyhow!(e.message))?;
            println!("{}", address.as_str().unwrap_or_default());
            Ok(())
        }
        Command::ValidateAddress { address } => {
            // Needs no password: an address check reads only the index.
            let state = State::open_index(&dir, network, false)?;
            let ctx = context(&state, None, network, Policy::for_network(network), None);
            let answer =
                methods::validateaddress(&ctx, address).map_err(|e| anyhow::anyhow!(e.message))?;
            println!("{}", serde_json::to_string_pretty(&answer)?);
            Ok(())
        }
        Command::ListAddresses => {
            let state = State::open_index(&dir, network, false)?;
            for row in state.addresses(Chain::Deposit)? {
                println!("{}\t{}\t{}", row.index, row.address, row.label);
            }
            Ok(())
        }
        Command::Scan {
            node,
            rescan_from,
            deposit_lookahead,
        } => {
            // The seed, to derive addresses ahead (a restore finds its coins).
            let (state, root) = open(&cli, &dir, network)?;
            let client = node_client(node, network)?;
            if let Some(h) = rescan_from {
                scanner::rescan_from(&state, *h)?;
            }
            let look = scanner::Lookahead {
                root: &root,
                deposit: *deposit_lookahead,
                change: kstd_exchange::state::DEFAULT_CHANGE_LOOKAHEAD,
            };
            loop {
                let report = scanner::scan(&state, &client, network.name(), now(), Some(&look))?;
                eprintln!(
                    "tip {}, final {}, {} new deposit transaction(s){}",
                    report.tip,
                    report.final_height.map_or("none".into(), |f| f.to_string()),
                    report.new_txids.len(),
                    report
                        .rolled_back
                        .map_or(String::new(), |(a, b)| format!(", rolled back {a}..={b}"))
                );
                if report.caught_up {
                    break;
                }
            }
            Ok(())
        }
        Command::Call {
            method,
            params,
            node,
            policy,
        } => {
            let needs_seed = matches!(
                method.as_str(),
                "getnewaddress" | "sendtoaddress" | "sendmany"
            );
            let needs_node = needs_seed && method != "getnewaddress"
                || matches!(method.as_str(), "getblockchaininfo" | "abandontransaction");
            let (state, root) = if needs_seed {
                let (state, root) = open(&cli, &dir, network)?;
                (state, Some(root))
            } else {
                (
                    State::open_index(
                        &dir,
                        network,
                        matches!(method.as_str(), "settxfee" | "abandontransaction"),
                    )?,
                    None,
                )
            };
            let client = if needs_node {
                Some(node_client(node, network)?)
            } else {
                None
            };
            let params = Value::Array(
                params
                    .iter()
                    .map(|p| serde_json::from_str(p).unwrap_or_else(|_| Value::String(p.clone())))
                    .collect(),
            );
            let mut ctx = context(
                &state,
                root.as_ref(),
                network,
                policy.policy(network),
                client.as_ref().map(|c| c as &dyn NodeApi),
            );
            ctx.limits = policy.limits(network)?;
            match methods::dispatch(&ctx, method, &params) {
                Ok(v) => println!("{}", serde_json::to_string_pretty(&v)?),
                Err(e) => bail!("error {}: {}", e.code, e.message),
            }
            Ok(())
        }
    }
}

/// The adapter's RPC port: the node's plus 8 (19332 → 19340).
fn default_rpc_port(network: Network) -> u16 {
    network.params().default_rpc_port + 8
}

#[allow(clippy::too_many_arguments)]
fn run(
    cli: &Cli,
    dir: &Path,
    network: Network,
    node: &NodeArgs,
    policy: &PolicyArgs,
    rpc_port: Option<u16>,
    rpc_password_file: Option<&Path>,
    notify: kstd_exchange::server::Notify,
    scan_interval: u64,
    deposit_lookahead: u32,
) -> Result<()> {
    let limits = policy.limits(network)?;
    let (state, root) = open(cli, dir, network)?;
    let client = node_client(node, network)?;
    let info = client.info().context("asking the node for its chain")?;
    if info.network != network.name() {
        bail!("the node is on {}, not {}", info.network, network.name());
    }
    let mut secrets = vec![kstd_exchange::server::write_cookie(dir, network)?];
    if let Some(file) = rpc_password_file {
        let password = password::from_file(file)?;
        if password.chars().count() < 16 {
            bail!("the RPC password must be at least 16 characters");
        }
        secrets.push(password);
    }
    let service = kstd_exchange::server::Service::new(
        state,
        root,
        client,
        policy.policy(network),
        limits,
        secrets,
        notify,
        scanner::Gaps {
            deposit: deposit_lookahead,
            ..scanner::Gaps::default()
        },
    )?;
    let port = rpc_port.unwrap_or_else(|| default_rpc_port(network));
    let bound = service.serve(std::net::SocketAddr::from(([127, 0, 0, 1], port)))?;
    println!(
        "kstd-exchange on {} at {bound}; its token is in {} (send it as Bearer, or as Basic auth's password)",
        network.name(),
        kstd_exchange::server::cookie_path(dir, network).display()
    );
    println!(
        "caps: {} KSTD a withdrawal, {} KSTD a day",
        policy.max_withdrawal, policy.max_daily
    );
    std::sync::Arc::clone(&service).run_loop(std::time::Duration::from_secs(scan_interval.max(1)));
    loop {
        std::thread::park();
    }
}

fn open(cli: &Cli, dir: &Path, network: Network) -> Result<(State, HdRoot)> {
    let pass = ask_password(cli, false)?;
    let root = seed::unlock(dir, network, &pass)?;
    let state = State::open(dir, &root)?;
    Ok((state, root))
}
