//! `kstd-node`: the Keystead full node.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{ArgAction, Parser};
use keystead_consensus::Network;
use keystead_miner::node_dir::{default_node_dir, legacy_node_dir};
use keystead_node::node::{lock, Node};
use keystead_node::private_file::{prepare_dir, DirState};
use keystead_node::{portmap, rpc, COOKIE_FILE};
use keystead_relay::{Relay, RelayConfig};

#[derive(Parser)]
#[command(name = "kstd-node", about = "Keystead full node")]
struct Args {
    /// mainnet, testnet, or regtest
    #[arg(long, default_value = "regtest")]
    network: String,
    /// Regtest only, for testing an upgrade against older releases: the
    /// height from which blocks are header format 5 (ADR 0114), instead of
    /// regtest's 1. Refused on any other network.
    #[arg(long, hide = true)]
    regtest_id_switch_height: Option<u64>,
    /// Where chain data lives. Defaults to this account's application data
    /// folder: %APPDATA%\Keystead\node\<network> on Windows,
    /// ~/Library/Application Support/Keystead/node/<network> on macOS,
    /// $XDG_DATA_HOME/keystead/node/<network> (or ~/.local/share/...)
    /// elsewhere. A new folder is made readable by this account only.
    #[arg(long)]
    datadir: Option<PathBuf>,
    /// P2P listen address. Defaults to 127.0.0.1 on regtest, 0.0.0.0 otherwise.
    #[arg(long)]
    listen: Option<SocketAddr>,
    /// Do not accept inbound peers.
    #[arg(long)]
    no_listen: bool,
    /// RPC port on 127.0.0.1. Defaults to the network's standard port.
    #[arg(long)]
    rpc_port: Option<u16>,
    /// Also serve the RPC on this private address (10.0.0.0/8,
    /// 172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10 or fc00::/7), on the
    /// same port, for pool software on another machine of a private
    /// network. Off by default: the RPC is on 127.0.0.1 only. Never a public
    /// address or 0.0.0.0. Needs --rpc-allow and --rpc-password-file. The
    /// RPC is plain HTTP: the password crosses the network unencrypted, so
    /// use it only on a network you control, or over a VPN.
    #[arg(long, value_name = "IP", requires_all = ["rpc_allow", "rpc_password_file"])]
    rpc_bind: Option<IpAddr>,
    /// A network allowed to connect to --rpc-bind's address, as 10.1.2.0/24
    /// or one address; may be given more than once. Must lie inside the
    /// private ranges. Connections from anywhere else are closed unread.
    #[arg(long, value_name = "NETWORK", requires = "rpc_bind")]
    rpc_allow: Vec<rpc::AllowNet>,
    /// Peer to keep connected to: dialled at startup and again whenever the
    /// connection is lost, with a growing wait while it can't be reached.
    /// May be given more than once.
    #[arg(long)]
    connect: Vec<SocketAddr>,
    /// Do not look up the network's built-in seed nodes.
    #[arg(long)]
    no_seeds: bool,
    /// Don't count this node in the network page's stats. Without this,
    /// once a day the node connects to one of the network's seed servers
    /// to say it is online, with a random ID for that day and its release;
    /// the seed sees this computer's address for that moment, records only
    /// its country and keeps no address (docs/design/network-stats.md).
    /// With it, there is no daily visit and nothing is sent.
    #[arg(long)]
    no_stats: bool,
    /// On a seed server: count the notes other nodes send into this folder
    /// (one file of HyperLogLog sketches per UTC day; no addresses, no IDs;
    /// today's and yesterday's only), for the network page.
    #[arg(long, value_name = "DIR", requires = "country_file")]
    stats_dir: Option<PathBuf>,
    /// With `--stats-dir`: the offline country database (DB-IP Lite's
    /// `dbip-country-lite-*.mmdb`) to place each sender in. No lookup
    /// service is ever asked.
    #[arg(long, value_name = "FILE", requires = "stats_dir")]
    country_file: Option<PathBuf>,
    /// With `--stats-dir`: a file of the project's own servers' public IP
    /// addresses, one a line. Their notes are counted apart as founder-run,
    /// and never placed on the map.
    #[arg(long, value_name = "FILE", requires = "stats_dir")]
    founder_addrs: Option<PathBuf>,
    /// Keep peers' addresses out of this node's log (a banned peer is
    /// logged without its address). For the seed servers
    /// (docs/design/network-stats.md §6).
    #[arg(long)]
    no_address_logs: bool,
    /// Accept connections without telling other nodes this node's address
    /// (ADR 0084). By default a node listening beyond this machine says
    /// so, so others can find it.
    #[arg(long)]
    no_advertise: bool,
    /// Do not ask the home router to forward a port to this node (UPnP,
    /// PCP or NAT-PMP; ADR 0113). Only tried when the node advertises and its address is a
    /// private one; a node with a public address never tries.
    #[arg(long)]
    no_upnp: bool,
    /// Do not look for peers beyond `--connect` (scripted tests).
    #[arg(long)]
    no_discovery: bool,
    /// Hold encrypted chat messages for wallets that are offline (ADR 0038).
    /// The relay can't read them. Stored in <datadir>/relay.db.
    #[arg(long)]
    relay: bool,
    /// Proof-of-work bits asked of each chat message posted (at most 24).
    #[arg(long, default_value_t = RelayConfig::default().stamp_bits)]
    relay_stamp_bits: u32,
    /// Most chat-message storage the relay uses, in MiB.
    #[arg(long, default_value_t = 1024)]
    relay_max_mib: u64,
    /// Days an unread chat message is kept.
    #[arg(long, default_value_t = 30)]
    relay_days: u64,
    /// Serve P2Pool's merge-mining calls at this address, for merged mining
    /// with Monero (multi-algo §8.3). It takes no token (P2Pool can't send
    /// one), so anyone who can reach it can fetch templates and submit
    /// solutions. Off unless given. Only a loopback address (127.0.0.1,
    /// ::1) is accepted: any other, 0.0.0.0 included, is refused unless
    /// --merge-mining-insecure is also given.
    #[arg(long, value_name = "ADDR:PORT")]
    merge_mining_rpc: Option<SocketAddr>,
    /// Allow --merge-mining-rpc on an address other machines can reach
    /// (P2Pool on another machine): the listener is then unauthenticated
    /// and routable, and a warning says so at every start. Prefer a
    /// loopback address with an SSH tunnel or a firewall that admits only
    /// P2Pool's machine.
    #[arg(long, requires = "merge_mining_rpc")]
    merge_mining_insecure: bool,
    /// Treat merge-mining callers on 127.0.0.1 and ::1 as the local P2Pool,
    /// outside the limits shared by all other callers (on by default). Turn
    /// it off (--mm-local-exempt=false or --no-mm-local-exempt) if a
    /// reverse proxy on this host forwards the listener: every caller would
    /// then arrive from 127.0.0.1 and share the exemption.
    #[arg(
        long,
        value_name = "BOOL",
        action = ArgAction::Set,
        num_args = 0..=1,
        require_equals = true,
        default_value_t = true,
        default_missing_value = "true"
    )]
    mm_local_exempt: bool,
    /// The same as --mm-local-exempt=false.
    #[arg(long, conflicts_with = "mm_local_exempt")]
    no_mm_local_exempt: bool,
    /// Run as a helper node (ADR 0105): sign the block votes of this node's
    /// self-stake and of every stake delegated to it, with the node key in
    /// this file (kept on this machine; never a recovery phrase). It can
    /// sign only votes and node records, never a payment. An encrypted file
    /// (`kstd-keytool new-node-key` or `encrypt-node-key`) takes its
    /// password from KSTD_SERVICE_KEY_PASSWORD, removed from the
    /// environment once read, or asks for it at start; mainnet takes only
    /// an encrypted file, and starts no helper until its delegation height
    /// is set (ADR 0105 addendum). Test networks also take a plain one
    /// (`kstd-keytool new-key`; ADR 0109 #75).
    #[arg(long, value_name = "KEY_FILE")]
    service_node: Option<PathBuf>,
    /// Sign finality votes with the key from this seed file (test networks
    /// only; made by `kstd-keytool stake --new-finality-seed`), for stakes
    /// made without the wallet app. Give it once per key. Each key keeps
    /// its signing record in the data folder (finality-signer-<key>.json):
    /// never two contradicting votes, a floor at every start, and a watch
    /// of 2 to 4 epochs before the first vote. Run each key on one node
    /// only: if it is seen signing elsewhere, it stops for good.
    #[arg(long = "finality-seed", value_name = "SEED_FILE")]
    finality_seeds: Vec<PathBuf>,
    /// Say that every --finality-seed was made fresh by kstd-keytool
    /// (`new-finality-seed` or `stake --new-finality-seed`) and has never
    /// signed anywhere, so a key with no record here starts its watch
    /// without first waiting for peers in several network groups to confirm
    /// the chain (ADR 0079 #3; for servers that can't dial that many). It
    /// holds once per seed: the first watch writes `<seed>.used` beside the
    /// seed file, and a seed with that file waits as usual, so a wiped data
    /// folder (which loses the signing record) is safe with the flag left
    /// on. A seed moved to another machine takes its `.used` file with it.
    /// Never for a seed that has signed before, and each seed on one node
    /// only.
    #[arg(long, requires = "finality_seeds")]
    finality_seed_never_signed: bool,
    /// A fixed RPC password, read from this file (at least 32 characters),
    /// accepted next to the per-start cookie token: as a Bearer token, or as
    /// the password of HTTP Basic auth with any user name, which is what
    /// merged-mining pool software sends. The RPC still listens on
    /// 127.0.0.1 only.
    #[arg(long, value_name = "FILE")]
    rpc_password_file: Option<PathBuf>,
    /// The algorithm merged-mining calls use when the caller doesn't name
    /// one: Dogecoin's `createauxblock <address>` and Namecoin's
    /// `getauxblock`. Set "scrypt" for a Scrypt (Litecoin-parent) pool.
    #[arg(long, value_name = "ALGO", default_value = "sha256d", value_parser = ["sha256d", "scrypt"])]
    auxpow_algo: String,
    /// The KSTD address `getauxblock` (no parameters) pays. The node holds
    /// no key for it; without it, pools use `createauxblock <address>`.
    #[arg(long, value_name = "ADDRESS")]
    aux_address: Option<String>,
}

/// The fixed RPC password in `path`: one line of at least 32 printable
/// characters, no spaces (a trailing line break is allowed).
fn read_rpc_password(path: &std::path::Path) -> anyhow::Result<String> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("reading the RPC password file {}", path.display()))?;
    let password = text.strip_suffix('\n').unwrap_or(&text);
    let password = password.strip_suffix('\r').unwrap_or(password);
    if password.chars().count() < 32 {
        anyhow::bail!(
            "the RPC password in {} is shorter than 32 characters",
            path.display()
        );
    }
    if !password.chars().all(|c| c.is_ascii_graphic()) {
        anyhow::bail!(
            "the RPC password in {} must be one line of printable characters without spaces",
            path.display()
        );
    }
    Ok(password.to_string())
}

impl Args {
    fn mm_local_exempt(&self) -> bool {
        self.mm_local_exempt && !self.no_mm_local_exempt
    }
}

/// Only this machine can reach `ip` (an IPv4 address mapped into IPv6
/// counts as itself).
fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Checks the merge-mining listener's address before anything starts
/// (KSTD-01): the listener has no token, so an address other machines can
/// reach is refused unless `insecure` is given. With it, the warning to
/// print at every start; `None` for a loopback address.
fn merge_mining_bind(addr: SocketAddr, insecure: bool) -> Result<Option<String>> {
    if is_loopback(addr.ip()) {
        return Ok(None);
    }
    if !insecure {
        anyhow::bail!(
            "--merge-mining-rpc {addr} would serve merge mining to other machines without any \
             token: anyone who can reach it could fetch templates and submit solutions. Use a \
             loopback address such as 127.0.0.1:{port} (with an SSH tunnel or a firewall rule if \
             P2Pool runs elsewhere), or add --merge-mining-insecure to accept that.",
            port = addr.port()
        );
    }
    Ok(Some(format!(
        "WARNING: the merge-mining listener on {addr} is reachable from other machines and \
         takes no token (--merge-mining-insecure). Anyone who can reach it can fetch block \
         templates and submit solutions. Limit it to P2Pool's machine with a firewall."
    )))
}

/// The data folder to use: `--datadir`, or the per-user default (ADR 0086
/// item 10). With the default, a folder left at the old default under the
/// working directory is pointed out once, when the new one is first made,
/// and never moved.
fn choose_datadir(given: Option<PathBuf>, network: &str) -> Result<PathBuf> {
    if let Some(dir) = given {
        return Ok(dir);
    }
    let dir = default_node_dir(network).with_context(|| {
        "no home or application data folder for this account; give one with --datadir"
    })?;
    let legacy = legacy_node_dir(network);
    if !dir.exists() && legacy.is_dir() {
        eprintln!(
            "Node data now lives in {} (ADR 0086). The folder used before, {}, is left as \
             it is and no longer read; to keep using it, start with --datadir {}",
            dir.display(),
            legacy.display(),
            legacy.display()
        );
    }
    Ok(dir)
}

/// The network's params, with `--regtest-id-switch-height` applied:
/// regtest only, and never at genesis, which stays format 4 everywhere.
fn switch_params(
    network: Network,
    switch: Option<u64>,
) -> Result<&'static keystead_consensus::Params> {
    let Some(height) = switch else {
        return Ok(network.params());
    };
    anyhow::ensure!(
        network == Network::Regtest,
        "--regtest-id-switch-height is for regtest only"
    );
    anyhow::ensure!(
        height >= 1,
        "--regtest-id-switch-height: genesis stays format 4"
    );
    eprintln!("regtest: header format 5 from height {height}");
    // Once, for the life of the process: the node keeps its params.
    Ok(&*Box::leak(Box::new(keystead_consensus::Params {
        proof_bound_id_height: height,
        ..network.params().clone()
    })))
}

fn main() -> Result<()> {
    let args = Args::parse();
    let network = Network::from_name(&args.network)
        .with_context(|| format!("unknown network `{}`", args.network))?;
    let params = switch_params(network, args.regtest_id_switch_height)?;
    never_signed_allowed(network, args.finality_seed_never_signed)?;
    if network == Network::Mainnet {
        eprintln!(
            "WARNING: Keystead is in development. Mainnet parameters are not final and \
             this chain has no value. Do not send or accept real funds."
        );
    }

    // The helper's key, before anything starts: a bad file or password
    // stops the node at once, and the password's environment variable is
    // removed while this is still the only thread (ADR 0109 #75).
    let service_key = match &args.service_node {
        Some(path) => {
            use keystead_wallet_core::service_key::{
                helper_start_allowed, password_from_env_or_terminal, ServiceKey, PASSWORD_ENV,
            };
            // Not on mainnet before its delegation height is set (ADR
            // 0105 addendum): refused before the file is read or a password asked.
            helper_start_allowed(params)?;
            let key = ServiceKey::load_with_password(path, params.network, || {
                password_from_env_or_terminal("Password for the helper node's key file: ")
            })
            .with_context(|| format!("loading the node key from {}", path.display()));
            // Set for a plain file too: not left for anything started later.
            std::env::remove_var(PASSWORD_ENV);
            Some(key?)
        }
        None => None,
    };

    let mm_local_exempt = args.mm_local_exempt();
    // Refused before anything is opened or started.
    let mm_warning = args
        .merge_mining_rpc
        .map(|addr| merge_mining_bind(addr, args.merge_mining_insecure))
        .transpose()?
        .flatten();
    let datadir = choose_datadir(args.datadir, network.name())?;
    match prepare_dir(&datadir)
        .with_context(|| format!("creating data directory {}", datadir.display()))?
    {
        DirState::Created | DirState::Private => {}
        // Others may read the chain, not the cookie or the key: both are
        // private files of their own.
        DirState::ReadableByOthers(e) => eprintln!("WARNING: {e}"),
        // Others could plant a node key or cookie of their own here
        // (review of ADR 0086 item 10): refused, never just warned about.
        DirState::WritableByOthers(e) => anyhow::bail!("{e}"),
    }
    // A store from before ADR 0114 is rebuilt from its own blocks, the old
    // one kept beside it.
    let (chain, kept) = keystead_node::chain::open_rebuilding(
        &datadir.join("chain"),
        params,
        &mut |done, total| println!("rebuilding the chain from its own blocks: {done} of {total}"),
    )?;
    if let Some(kept) = kept {
        println!(
            "rebuilt the chain from the older store, kept at {}",
            kept.display()
        );
    }
    println!(
        "Keystead {} node, height {}, tip {}",
        network.name(),
        chain.height(),
        chain.tip_hash()
    );
    // Its identity on encrypted connections (ADR 0040), kept across starts.
    let key = keystead_node::key::load_or_create(&datadir)
        .with_context(|| format!("reading the node key in {}", datadir.display()))?;
    // The public half, for the operator to read out to those who pin this
    // node (also `getnodekey`). The private half is never printed.
    println!(
        "node key {}",
        keystead_transport::fingerprint(&key.public())
    );
    let node = Node::with_key(chain, key)?;
    if args.relay {
        let config = RelayConfig {
            stamp_bits: args.relay_stamp_bits,
            max_bytes: args.relay_max_mib.saturating_mul(1024 * 1024),
            retention_secs: args.relay_days.saturating_mul(24 * 60 * 60),
            // The official chat rooms of this node's network (WIRING.md,
            // "Chat: official channels"): public, signed, oldest dropped.
            rooms: Some(network),
            ..RelayConfig::default()
        };
        let path = datadir.join("relay.db");
        let relay = Relay::open(&path, config, keystead_node::node::unix_now())
            .with_context(|| format!("opening chat relay store {}", path.display()))?;
        node.enable_relay(relay);
        println!("chat relay on (store {})", path.display());
    }

    // Fresh random RPC token each start. Only its location is printed.
    let mut token = [0u8; 32];
    getrandom::getrandom(&mut token).context("generating RPC token")?;
    let token = hex::encode(token);
    let cookie = datadir.join(COOKIE_FILE);
    keystead_node::private_file::replace(&cookie, token.as_bytes())
        .with_context(|| format!("writing {}", cookie.display()))?;

    let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let rpc_addr = SocketAddr::new(localhost, args.rpc_port.unwrap_or(params.default_rpc_port));
    let aux_address = args
        .aux_address
        .as_deref()
        .map(|a| {
            keystead_common::address::decode(params.hrp, a)
                .map(keystead_consensus::LockHash)
                .map_err(|e| anyhow::anyhow!("--aux-address: {e}"))
        })
        .transpose()?;
    node.set_aux_defaults(keystead_node::work::AuxDefaults {
        algo: if args.auxpow_algo == "scrypt" {
            keystead_consensus::multi::SCRYPT
        } else {
            keystead_consensus::multi::SHA256D
        },
        address: aux_address,
    });
    let password = args
        .rpc_password_file
        .as_deref()
        .map(read_rpc_password)
        .transpose()?;
    let fixed_password = password.is_some();
    // Checked before anything listens.
    if let Some(bind) = args.rpc_bind {
        rpc::check_private_rpc(bind, &args.rpc_allow).map_err(|e| anyhow::anyhow!(e))?;
    }
    let rpc_addr =
        rpc::serve_with_password(node.clone(), rpc_addr, token.clone(), password.clone())
            .context("starting RPC server")?;
    // On the port 127.0.0.1 got (the same one, also with --rpc-port 0).
    let private = match args.rpc_bind {
        Some(bind) => {
            let addr = SocketAddr::new(bind, rpc_addr.port());
            let served =
                rpc::serve_private(node.clone(), addr, token, password, args.rpc_allow.clone())
                    .with_context(|| format!("starting the RPC on --rpc-bind {addr}"))?;
            Some(served)
        }
        None => None,
    };
    println!("RPC on {rpc_addr} (token in {})", cookie.display());
    if fixed_password {
        println!("RPC also takes the password in --rpc-password-file");
    }
    if let Some(addr) = private {
        let nets: Vec<String> = args.rpc_allow.iter().map(ToString::to_string).collect();
        eprintln!(
            "warning: RPC also on {addr}, for {} only. It is plain HTTP: the password \
             crosses that network unencrypted, and whoever has it controls this node. \
             Keep it to a private network you control, or a VPN.",
            nets.join(", ")
        );
        for warning in rpc::allow_warnings(&args.rpc_allow) {
            eprintln!("{warning}");
        }
    }
    if let Some(addr) = args.merge_mining_rpc {
        let addr = rpc::serve_merge_mining_with(node.clone(), addr, mm_local_exempt)
            .context("starting the merge-mining server")?;
        println!("Merge mining for P2Pool on {addr} (no token)");
        if let Some(warning) = &mm_warning {
            eprintln!("{warning}");
        }
        if !mm_local_exempt {
            println!("Merge mining: loopback callers share the limits of all callers");
        }
    }

    let mut port_map = None;
    if !args.no_listen {
        let default_ip = if network == Network::Regtest {
            localhost
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        let addr = args
            .listen
            .unwrap_or_else(|| SocketAddr::new(default_ip, params.default_p2p_port));
        let addr = node.listen(addr).context("starting P2P listener")?;
        println!("P2P on {addr}");
        // Every IPv4 address: every IPv6 one too, on the same port (ADR
        // 0121). Without IPv6 here, IPv4 carries on alone.
        if addr.ip() == IpAddr::V4(Ipv4Addr::UNSPECIFIED) {
            let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), addr.port());
            match node.listen_v6(v6) {
                Ok(bound) => println!("P2P on {bound}"),
                Err(e) => println!("P2P not over IPv6: {e}"),
            }
        }
        if !args.no_advertise && !addr.ip().is_loopback() {
            node.set_advertise(Some(addr.port()));
        }
        // Behind a home router: ask it for a port, on a thread of its own
        // (ADR 0113). Seeds and servers have public addresses and skip it.
        let lan = if addr.ip().is_unspecified() {
            portmap::lan_ip()
        } else {
            None
        };
        if let Some(internal) =
            portmap::mapping_target(addr, network, !args.no_advertise, !args.no_upnp, lan)
        {
            port_map = Some(portmap::start(Arc::clone(&node), internal));
        }
    }
    node.start_keepalive();
    node.start_launch_beacon();
    node.start_relay_maintenance();
    if let Some(key) = service_key {
        println!("helper node: key {}", hex::encode(key.public_key()));
        node.start_service(key);
    }
    // Kept for the node's lifetime (its thread holds it too).
    let _finality_signer = if args.finality_seeds.is_empty() {
        None
    } else {
        use keystead_wallet_core::ffg_signer::{read_seed, FileSigner};
        let mut signers = Vec::new();
        let mut keys = std::collections::BTreeSet::new();
        for seed in &args.finality_seeds {
            let public = read_seed(seed, params.network)
                .with_context(|| format!("loading the finality seed {}", seed.display()))?
                .public_key();
            if !keys.insert(public) {
                anyhow::bail!(
                    "--finality-seed {} gives a key given already",
                    seed.display()
                );
            }
            let record = datadir.join(format!(
                "finality-signer-{}.json",
                &hex::encode(public)[..16]
            ));
            let fresh = fresh_marker(seed, args.finality_seed_never_signed);
            if args.finality_seed_never_signed && fresh.is_none() {
                println!(
                    "finality signer: {} has been used by a node before ({}): it isn't taken as never signed",
                    seed.display(),
                    keystead_node::ffg_signer::used_marker(seed).display()
                );
            }
            signers.push((
                FileSigner::open(seed, &record, params.network).with_context(|| {
                    format!("starting the finality signer ({})", record.display())
                })?,
                fresh,
            ));
            println!(
                "finality signer: key {} (record {})",
                hex::encode(public),
                record.display()
            );
        }
        if signers.iter().any(|(_, fresh)| fresh.is_some()) {
            println!(
                "finality signer: seeds given as never signed: a new record's first watch starts without waiting for the chain to be confirmed"
            );
        }
        Some(keystead_node::ffg_signer::FinalitySigner::start(
            &node, signers,
        ))
    };
    // The network page's count (docs/design/network-stats.md).
    node.set_stats_enabled(!args.no_stats);
    node.set_address_logs(!args.no_address_logs);
    if let (Some(dir), Some(file)) = (&args.stats_dir, &args.country_file) {
        let country = keystead_node::netstats::country_file(file).map_err(anyhow::Error::msg)?;
        let mut counter = keystead_node::netstats::SeedCounter::new(
            dir.clone(),
            country,
            keystead_node::node::unix_now(),
        )?;
        if let Some(file) = &args.founder_addrs {
            let text = std::fs::read_to_string(file)
                .with_context(|| format!("reading {}", file.display()))?;
            let addrs = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(|l| l.parse::<std::net::IpAddr>())
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("an address in {} doesn't read", file.display()))?;
            counter = counter.with_founder(addrs);
        }
        node.count_stats(counter);
        eprintln!("counting node notes into {}", dir.display());
    }
    // Dialled now, and again whenever lost (kept peers, `keystead_node::kept`).
    node.keep_connected(&args.connect);
    // Peers found and kept from the address book, saved in the data
    // folder; the seed nodes (ADR 0083) when there is no one else to try
    // (ADR 0084).
    if !args.no_discovery {
        node.start_discovery(Some(datadir.join("peers.dat")), !args.no_seeds);
    }

    while !node.is_shutting_down() {
        thread::sleep(Duration::from_millis(200));
    }
    node.save_stats();
    // Give the RPC thread a moment to send its reply to `stop`.
    thread::sleep(Duration::from_millis(300));
    if let Some(map) = &port_map {
        map.release();
    }
    let _ = fs::remove_file(&cookie);
    println!("stopped at height {}", lock(&node.chain).height());
    Ok(())
}

/// `--finality-seed-never-signed` is refused outright on mainnet, before
/// any seed is read, not left to the signer's own refusal of mainnet.
fn never_signed_allowed(network: Network, never_signed: bool) -> anyhow::Result<()> {
    if never_signed && network == Network::Mainnet {
        anyhow::bail!("--finality-seed-never-signed is for test networks only, never mainnet");
    }
    Ok(())
}

/// Where to mark `seed` as used, when the operator's never-signed word
/// applies to it: given, and no marker from an earlier node beside it.
fn fresh_marker(seed: &std::path::Path, never_signed: bool) -> Option<PathBuf> {
    let marker = keystead_node::ffg_signer::used_marker(seed);
    (never_signed && !marker.exists()).then_some(marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("kstd-node").chain(args.iter().copied()))
    }

    /// The never-signed word applies to finality seeds, so it needs one.
    #[test]
    fn never_signed_needs_a_finality_seed() {
        assert!(parse(&["--finality-seed-never-signed"]).is_err());
        let args = parse(&["--finality-seed", "f1.seed", "--finality-seed-never-signed"]).unwrap();
        assert!(args.finality_seed_never_signed);
        assert!(
            !parse(&["--finality-seed", "f1.seed"])
                .unwrap()
                .finality_seed_never_signed
        );
    }

    /// `--rpc-bind` is an explicit opt-in that needs an allow-list and a
    /// fixed password; `--rpc-allow` means nothing without it.
    #[test]
    fn rpc_bind_needs_an_allow_list_and_a_password() {
        assert!(parse(&["--rpc-bind", "10.0.0.5"]).is_err());
        assert!(parse(&["--rpc-bind", "10.0.0.5", "--rpc-allow", "10.0.0.0/24"]).is_err());
        assert!(parse(&["--rpc-bind", "10.0.0.5", "--rpc-password-file", "pw"]).is_err());
        assert!(parse(&["--rpc-allow", "10.0.0.0/24"]).is_err());
        assert!(parse(&[
            "--rpc-bind",
            "10.0.0.5",
            "--rpc-allow",
            "not-a-net",
            "--rpc-password-file",
            "pw"
        ])
        .is_err());
        let args = parse(&[
            "--rpc-bind",
            "10.0.0.5",
            "--rpc-allow",
            "10.0.0.0/24",
            "--rpc-allow",
            "10.0.1.7",
            "--rpc-password-file",
            "pw",
        ])
        .unwrap();
        assert_eq!(args.rpc_allow.len(), 2);
        assert!(rpc::check_private_rpc(args.rpc_bind.unwrap(), &args.rpc_allow).is_ok());
        // Off by default.
        let args = parse(&[]).unwrap();
        assert!(args.rpc_bind.is_none() && args.rpc_allow.is_empty());
    }

    /// Never on mainnet; allowed on the test networks.
    #[test]
    fn never_signed_is_refused_on_mainnet() {
        assert!(never_signed_allowed(Network::Mainnet, true).is_err());
        assert!(never_signed_allowed(Network::Mainnet, false).is_ok());
        assert!(never_signed_allowed(Network::Testnet, true).is_ok());
        assert!(never_signed_allowed(Network::Regtest, true).is_ok());
    }

    /// The word holds once per seed: not for one a node has used.
    #[test]
    fn never_signed_holds_until_the_seed_is_marked() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("f1.seed");
        let marker = dir.path().join("f1.seed.used");
        assert_eq!(fresh_marker(&seed, true), Some(marker.clone()));
        assert_eq!(fresh_marker(&seed, false), None);
        std::fs::write(&marker, "used").unwrap();
        assert_eq!(fresh_marker(&seed, true), None);
    }

    /// The upgrade-testing switch height: regtest only, never genesis.
    #[test]
    fn the_switch_height_is_for_regtest_only() {
        assert!(std::ptr::eq(
            switch_params(Network::Testnet, None).unwrap(),
            Network::Testnet.params()
        ));
        assert_eq!(
            switch_params(Network::Regtest, Some(30))
                .unwrap()
                .proof_bound_id_height,
            30
        );
        assert!(switch_params(Network::Regtest, Some(0)).is_err());
        assert!(switch_params(Network::Testnet, Some(30)).is_err());
        assert!(switch_params(Network::Mainnet, Some(30)).is_err());
        assert_eq!(
            parse(&["--regtest-id-switch-height", "30"])
                .unwrap()
                .regtest_id_switch_height,
            Some(30)
        );
    }

    /// ADR 0105 addendum: the params `--service-node` is checked against are
    /// the network's own, so mainnet refuses a helper while its delegation
    /// height is unset, and the test networks start one.
    #[test]
    fn a_helper_is_checked_against_the_networks_params() {
        use keystead_wallet_core::service_key::helper_start_allowed;
        let mainnet = switch_params(Network::Mainnet, None).unwrap();
        assert_eq!(
            helper_start_allowed(mainnet).is_err(),
            mainnet.delegation_height == u64::MAX
        );
        for network in [Network::Testnet, Network::Regtest] {
            assert!(helper_start_allowed(switch_params(network, None).unwrap()).is_ok());
        }
        assert!(helper_start_allowed(switch_params(Network::Regtest, Some(30)).unwrap()).is_ok());
    }

    /// ADR 0086 item 15: the loopback exemption is on unless switched off,
    /// in either spelling.
    #[test]
    fn the_local_exemption_is_on_unless_switched_off() {
        assert!(parse(&[]).unwrap().mm_local_exempt());
        assert!(parse(&["--mm-local-exempt"]).unwrap().mm_local_exempt());
        assert!(parse(&["--mm-local-exempt=true"])
            .unwrap()
            .mm_local_exempt());
        assert!(!parse(&["--mm-local-exempt=false"])
            .unwrap()
            .mm_local_exempt());
        assert!(!parse(&["--no-mm-local-exempt"]).unwrap().mm_local_exempt());
        assert!(parse(&["--mm-local-exempt=maybe"]).is_err());
        assert!(parse(&["--mm-local-exempt=true", "--no-mm-local-exempt"]).is_err());
    }

    /// KSTD-01: the token-less merge-mining listener stays on loopback
    /// unless the operator accepts a routable one, and is warned then.
    #[test]
    fn a_routable_merge_mining_listener_is_refused_without_the_override() {
        let addr = |s: &str| s.parse::<SocketAddr>().unwrap();
        for local in [
            "127.0.0.1:37890",
            "127.8.9.10:37890",
            "[::1]:37890",
            "[::ffff:127.0.0.1]:37890",
        ] {
            assert_eq!(
                merge_mining_bind(addr(local), false).unwrap(),
                None,
                "{local}"
            );
            assert_eq!(
                merge_mining_bind(addr(local), true).unwrap(),
                None,
                "{local}"
            );
        }
        for routable in [
            "0.0.0.0:37890",
            "[::]:37890",
            "192.168.1.5:37890",
            "203.0.113.7:37890",
            "[2001:db8::1]:37890",
            "[::ffff:192.168.1.5]:37890",
        ] {
            let refused = merge_mining_bind(addr(routable), false)
                .unwrap_err()
                .to_string();
            assert!(refused.contains("--merge-mining-insecure"), "{refused}");
            assert!(refused.contains("127.0.0.1:37890"), "{refused}");
            let warning = merge_mining_bind(addr(routable), true).unwrap().unwrap();
            assert!(warning.starts_with("WARNING:"), "{warning}");
            assert!(warning.contains(routable), "{warning}");
        }
    }

    #[test]
    fn the_override_needs_a_merge_mining_listener() {
        assert!(parse(&["--merge-mining-insecure"]).is_err());
        let args = parse(&[
            "--merge-mining-rpc",
            "0.0.0.0:37890",
            "--merge-mining-insecure",
        ])
        .unwrap();
        assert!(args.merge_mining_insecure);
        assert!(
            !parse(&["--merge-mining-rpc", "127.0.0.1:37890"])
                .unwrap()
                .merge_mining_insecure
        );
    }

    /// ADR 0086 item 10: `--datadir` is used as given; without it, the
    /// per-user folder for the network.
    #[test]
    fn the_data_folder_is_the_given_one_or_the_per_user_default() {
        let given = PathBuf::from("somewhere");
        assert_eq!(
            choose_datadir(Some(given.clone()), "regtest").unwrap(),
            given
        );
        if let Some(default) = default_node_dir("regtest") {
            assert_eq!(choose_datadir(None, "regtest").unwrap(), default);
        }
    }
}
