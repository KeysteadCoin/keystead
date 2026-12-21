//! `kstd-payout`: a KSTD payout service for stock pool software (payout
//! plan `docs/plans/kstd-payout-service.md` §2). It answers a
//! Bitcoin-compatible subset of the wallet RPC (`sendmany`,
//! `sendtoaddress`, `getbalance`, `validateaddress`, `gettransaction`) over
//! the operator's own `kstd-node`, signing with the pool's one hot payout
//! key. The key never leaves this process and is never logged.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use keystead_common::rpc_server::{self, AllowNet, Auth, Secret, ServerConfig};
use keystead_consensus::Network;
use keystead_pool::payout::PayoutKey;
use keystead_pool::payout_service::amount;
use keystead_pool::payout_service::journal::Journal;
use keystead_pool::payout_service::node::NodeClient;
use keystead_pool::payout_service::rpc::{self as service_rpc, Service, Settings};
use keystead_wallet_core::payout_key;
use zeroize::Zeroizing;

const USAGE: &str = "\
kstd-payout: pays KSTD for stock pool software (a Bitcoin-compatible wallet RPC subset)

  kstd-payout init   --network <n> --key <file>                 a new encrypted payout key
  kstd-payout import --network <n> --plain <file> --key <file>  encrypt an existing plain key
  kstd-payout serve  --network <n> --key <file> --data <folder> [options]
  kstd-payout status --network <n> --data <folder> [--rpc-port <port>]
  kstd-payout resume --network <n> --data <folder>              after a halt, once checked
  kstd-payout consolidate --network <n> --key <file> --data <folder> [--coins <n>]
                     merges the smallest coins into one (stop serve first; default 200)

serve options:
  --node-rpc <url>             the node's RPC (default http://127.0.0.1:<node RPC port>)
  --node-cookie <file>         the node's .cookie   | --node-password-file <file>
  --rpc-port <port>            default 19340 / 29340 / 39340 (mainnet / testnet / regtest)
  --rpc-password-file <file>   a fixed password (at least 32 printable characters)
  --rpc-user <name>            pin the Basic-auth user name
  --rpc-bind <private IP> --rpc-allow <net> ...   also listen on a private address
  --fee-rate <units/byte>      default 1
  --max-fee <KSTD>             default 0.1
  --daily-limit <KSTD>         default 2500
  --repeat-window <seconds>    default 3600; 0 turns repeat detection off

The key's password comes from KSTD_PAYOUT_KEY_PASSWORD (read once, then removed) or a
prompt. Keep only a hot balance on the payout address.";

fn network(name: &str) -> Result<Network, String> {
    Network::from_name(name).ok_or_else(|| format!("unknown network {name}"))
}

/// The service's default RPC port (Q13).
fn default_port(network: Network) -> u16 {
    match network {
        Network::Mainnet => 19340,
        Network::Testnet => 29340,
        Network::Regtest => 39340,
    }
}

/// Reads a secret file: trimmed, at most 4 KiB, never echoed.
fn read_secret(path: &Path, what: &str) -> Result<Zeroizing<String>, String> {
    use std::io::Read;
    let mut text = Zeroizing::new(String::new());
    std::fs::File::open(path)
        .and_then(|f| f.take(4_096).read_to_string(&mut text))
        .map_err(|e| format!("couldn't read {what} {}: {e}", path.display()))?;
    Ok(Zeroizing::new(text.trim().to_string()))
}

fn kstd(units_text: &str, what: &str) -> Result<u64, String> {
    amount::parse_decimal(units_text).map_err(|e| format!("--{what}: {e}"))
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    let mut opts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    while let Some(flag) = args.next() {
        let Some(name) = flag.strip_prefix("--") else {
            return Err(format!("unexpected argument\n{USAGE}"));
        };
        let value = args
            .next()
            .ok_or_else(|| format!("--{name} needs a value"))?;
        opts.entry(name.to_string()).or_default().push(value);
    }
    // Unknown flags are refused, so a typo can't fall back to a default
    // silently (review L4).
    let known: &[&str] = match command.as_str() {
        "init" => &["network", "key"],
        "import" => &["network", "plain", "key"],
        "status" => &["network", "data", "rpc-port"],
        "resume" => &["network", "data"],
        "consolidate" => &[
            "network",
            "key",
            "data",
            "coins",
            "node-rpc",
            "node-cookie",
            "node-password-file",
            "fee-rate",
        ],
        "serve" => &[
            "network",
            "key",
            "data",
            "node-rpc",
            "node-cookie",
            "node-password-file",
            "rpc-port",
            "rpc-password-file",
            "rpc-user",
            "rpc-bind",
            "rpc-allow",
            "fee-rate",
            "max-fee",
            "daily-limit",
            "repeat-window",
        ],
        _ => return Err(USAGE.to_string()),
    };
    if let Some(bad) = opts.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!("--{bad} isn't a {command} option\n{USAGE}"));
    }
    let one = |name: &str| opts.get(name).and_then(|v| v.last()).cloned();
    let net = network(&one("network").ok_or("--network is needed")?)?;
    match command.as_str() {
        "init" => {
            let path = PathBuf::from(one("key").ok_or("--key is needed")?);
            let password =
                payout_key::new_password_from_env_or_terminal().map_err(|e| e.to_string())?;
            let key =
                PayoutKey::create_encrypted(&path, net, &password).map_err(|e| e.to_string())?;
            println!("a new payout key is in {}", path.display());
            println!(
                "its address (pay your pool's blocks here): {}",
                key.address()
            );
            Ok(())
        }
        "import" => {
            let plain = PathBuf::from(one("plain").ok_or("--plain is needed")?);
            let path = PathBuf::from(one("key").ok_or("--key is needed")?);
            let password =
                payout_key::new_password_from_env_or_terminal().map_err(|e| e.to_string())?;
            let key = PayoutKey::encrypt_plain_file(&plain, &path, net, &password)
                .map_err(|e| e.to_string())?;
            println!(
                "encrypted into {}; address {}",
                path.display(),
                key.address()
            );
            println!(
                "the plain file {} is untouched: remove it yourself once the new one works",
                plain.display()
            );
            Ok(())
        }
        "consolidate" => consolidate(net, &one),
        "serve" => serve(
            net,
            &one,
            opts.get("rpc-allow").cloned().unwrap_or_default(),
        ),
        "status" => {
            let data = PathBuf::from(one("data").ok_or("--data is needed")?);
            let port: u16 = match one("rpc-port") {
                Some(p) => p.parse().map_err(|_| "--rpc-port must be a port number")?,
                None => default_port(net),
            };
            let cookie = read_secret(&data.join(".cookie"), "the service's cookie")?;
            // The file holds Core's `__cookie__:<token>`; the token is the
            // secret (review L1).
            let token = cookie.strip_prefix("__cookie__:").unwrap_or(&cookie);
            let client = NodeClient::new(
                format!("http://127.0.0.1:{port}"),
                Zeroizing::new(token.to_string()),
            );
            let status = client
                .call("kstd_status", serde_json::json!([]))
                .map_err(|e| e.0)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&status).unwrap_or_default()
            );
            Ok(())
        }
        "resume" => {
            let data = PathBuf::from(one("data").ok_or("--data is needed")?);
            let journal = Journal::open_existing(&data.join("journal.sqlite"), net.name())
                .map_err(|e| e.to_string())?;
            match journal.halted().map_err(|e| e.to_string())? {
                None => println!("payouts weren't halted"),
                Some(reason) => {
                    journal.set_halted(None).map_err(|e| e.to_string())?;
                    println!("resumed (it was halted: {reason})");
                }
            }
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

/// The operator's own node, checked to be on `net`.
fn connect_node(net: Network, one: &dyn Fn(&str) -> Option<String>) -> Result<NodeClient, String> {
    let node_secret = match (one("node-cookie"), one("node-password-file")) {
        (Some(p), None) => read_secret(Path::new(&p), "the node's cookie")?,
        (None, Some(p)) => read_secret(Path::new(&p), "the node's password file")?,
        _ => return Err("give one of --node-cookie or --node-password-file".into()),
    };
    let node_url = one("node-rpc")
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", net.params().default_rpc_port));
    let node = NodeClient::new(node_url, node_secret);
    let theirs = node.network().map_err(|e| e.0)?;
    if theirs != net.name() {
        return Err(format!("the node is on {theirs}, not {}", net.name()));
    }
    Ok(node)
}

/// Takes the data folder's lock: one kstd-payout at a time on it.
fn lock_data(data: &Path) -> Result<std::fs::File, String> {
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data.join("kstd-payout.lock"))
        .map_err(|e| format!("couldn't open the data folder's lock: {e}"))?;
    lock_file.try_lock().map_err(|_| {
        "another kstd-payout is using this data folder (stop serve first)".to_string()
    })?;
    Ok(lock_file)
}

/// `kstd-payout consolidate` (§2.7): the smallest spendable coins merged
/// into one, paid back to the payout address and journaled like any
/// payout, so the follower knows the coins it spends. Run by the operator
/// with `serve` stopped; never automatic.
fn consolidate(net: Network, one: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    use keystead_common::Encode;
    use keystead_pool::payout_service::build::{
        build_payout, PayoutRequest, SpendableCoin, MAX_INPUTS,
    };
    use keystead_pool::payout_service::journal::{Payout, PayoutState};
    let params = net.params();
    let key_path = PathBuf::from(one("key").ok_or("--key is needed")?);
    let key = PayoutKey::load_with_password(&key_path, net, || {
        payout_key::password_from_env_or_terminal("Password for the payout key file: ")
    })
    .map_err(|e| e.to_string())?;
    payout_key::forget_password_env();
    let data = PathBuf::from(one("data").ok_or("--data is needed")?);
    let _lock = lock_data(&data)?;
    let count: usize = match one("coins") {
        Some(c) => c.parse().map_err(|_| "--coins must be a number")?,
        None => 200,
    };
    if !(2..=MAX_INPUTS).contains(&count) {
        return Err(format!("--coins must be 2 to {MAX_INPUTS}"));
    }
    let node = connect_node(net, one)?;
    let mut journal = Journal::open(&data.join("journal.sqlite"), net.name(), &key.address())
        .map_err(|e| e.to_string())?;
    if let Some(reason) = journal.halted().map_err(|e| e.to_string())? {
        return Err(format!("payouts are halted: {reason}"));
    }
    let tip = node.block_count().map_err(|e| e.0)?;
    let locked = journal.locked_inputs().map_err(|e| e.to_string())?;
    let mut coins: Vec<SpendableCoin> = node
        .unspent(&key.address())
        .map_err(|e| e.0)?
        .into_iter()
        .filter(|c| {
            c.kind == "pay"
                && c.spendable
                && tip.saturating_sub(c.height).saturating_add(1) >= service_rpc::CONFIRMATION_FLOOR
                && !locked.contains(&c.outpoint)
        })
        .map(|c| SpendableCoin {
            outpoint: c.outpoint,
            amount: c.amount,
        })
        .collect();
    coins.sort_by(|a, b| a.amount.cmp(&b.amount).then(a.outpoint.cmp(&b.outpoint)));
    coins.truncate(count);
    if coins.len() < 2 {
        return Err("fewer than two spendable coins: nothing to merge".into());
    }
    let total = coins.iter().fold(0u64, |s, c| s.saturating_add(c.amount));
    let request = PayoutRequest {
        outputs: vec![(key.lock(), total)],
        subtract_from: vec![0],
        fee_rate: match one("fee-rate") {
            Some(v) => v.parse().map_err(|_| "--fee-rate must be a whole number")?,
            None => 1,
        },
        max_fee: total / 100,
    };
    let built = build_payout(&request, &coins, &key, params).map_err(|e| e.to_string())?;
    let txid = built.tx.txid();
    journal
        .record_payout(&Payout {
            txid,
            raw: built.tx.to_bytes(),
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            state: PayoutState::Pending,
            block: None,
            fee: built.fee,
            // Paid to the address itself: nothing to others, nothing
            // against the daily cap.
            total: 0,
            change: built.paid[0],
            comment: Some("consolidate".into()),
            request_key: format!("consolidate {txid}"),
            outputs: Vec::new(),
            inputs: built.inputs.iter().map(|c| c.outpoint).collect(),
        })
        .map_err(|e| e.to_string())?;
    match node.send(&built.tx) {
        Ok(_) => println!(
            "merged {} coins into one of {} KSTD (fee {}): {txid}",
            built.inputs.len(),
            amount::format(built.paid[0]),
            amount::format(built.fee)
        ),
        Err(e) => println!("journaled {txid}; {}; serve will retry it", e.0),
    }
    Ok(())
}

fn serve(
    net: Network,
    one: &dyn Fn(&str) -> Option<String>,
    allow: Vec<String>,
) -> Result<(), String> {
    let params = net.params();
    // The password is read first, before any thread starts (it removes an
    // environment variable); and the variable is removed even when the key
    // file turns out to be plain (review L3).
    let key_path = PathBuf::from(one("key").ok_or("--key is needed")?);
    let key = PayoutKey::load_with_password(&key_path, net, || {
        payout_key::password_from_env_or_terminal("Password for the payout key file: ")
    })
    .map_err(|e| e.to_string())?;
    payout_key::forget_password_env();
    let data = PathBuf::from(one("data").ok_or("--data is needed")?);
    make_private_dir(&data)?;
    // One service per data folder.
    let _lock = lock_data(&data)?;
    let node = connect_node(net, one)?;

    let settings = Settings {
        fee_rate: match one("fee-rate") {
            Some(v) => v.parse().map_err(|_| "--fee-rate must be a whole number")?,
            None => 1,
        },
        max_fee: kstd(&one("max-fee").unwrap_or_else(|| "0.1".into()), "max-fee")?,
        daily_limit: kstd(
            &one("daily-limit").unwrap_or_else(|| "2500".into()),
            "daily-limit",
        )?,
        repeat_window: match one("repeat-window") {
            Some(v) => v.parse().map_err(|_| "--repeat-window must be seconds")?,
            None => 3_600,
        },
    };
    if settings.fee_rate > keystead_pool::payout_service::build::MAX_FEE_RATE {
        return Err("--fee-rate is over 1000 base units per byte".into());
    }

    let journal = Journal::open(&data.join("journal.sqlite"), net.name(), &key.address())
        .map_err(|e| e.to_string())?;
    let address = key.address();
    let service = Arc::new(Service {
        key,
        params,
        settings,
        node,
        journal: Mutex::new(journal),
        sending: Mutex::new(()),
        stopping: AtomicBool::new(false),
        alerts: Mutex::new(Vec::new()),
        followed_at: Mutex::new(None),
    });

    // Catch up and re-check every pending payout before listening (§2.10).
    for _ in 0..1_000 {
        service.follow_once()?;
        let followed = service
            .journal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tip()
            .map_err(|e| e.to_string())?
            .map(|(h, _)| h);
        let tip = service.node.block_count().map_err(|e| e.0)?;
        if followed.is_some_and(|h| h >= tip) {
            break;
        }
    }

    // The RPC's secrets: a cookie written at each start (Core's format, so
    // software that reads Core's cookie works), and an optional fixed
    // password.
    let mut token_bytes = [0u8; 32];
    getrandom::getrandom(&mut token_bytes).map_err(|_| "no randomness for the cookie")?;
    let token = Zeroizing::new(hex::encode(token_bytes));
    let cookie_path = data.join(".cookie");
    let _ = std::fs::remove_file(&cookie_path);
    {
        use std::io::Write;
        let mut f = keystead_wallet_core::private_file::create_new_private(&cookie_path)
            .map_err(|e| format!("couldn't write the cookie: {e}"))?;
        let line = Zeroizing::new(format!("__cookie__:{}", token.as_str()));
        f.write_all(line.as_bytes())
            .map_err(|e| format!("couldn't write the cookie: {e}"))?;
    }
    // The cookie works with any user name (Core's is `__cookie__`); only
    // the fixed password is tied to `--rpc-user` (review L2).
    let mut secrets = vec![Secret {
        value: token.clone(),
        user: None,
    }];
    if let Some(p) = one("rpc-password-file") {
        let password = read_secret(Path::new(&p), "the RPC password file")?;
        if password.chars().count() < 32 || password.chars().any(|c| c.is_control()) {
            return Err("the RPC password must be at least 32 printable characters".into());
        }
        secrets.push(Secret {
            value: password,
            user: one("rpc-user"),
        });
    }
    let config = |allow: Option<Vec<AllowNet>>| ServerConfig {
        auth: Auth::Secrets(secrets.clone()),
        // A 500-output sendmany is about 40 KiB (§2.4).
        max_body: 256 * 1024,
        body_deadline: Duration::from_secs(30),
        max_connections: 4,
        max_pending: 16,
        reserved_pending: 4,
        allow,
        auth_failure_delay: Some(Duration::from_millis(250)),
        stopping_message: "kstd-payout is stopping",
        thread_name: "payout-rpc",
    };
    let port: u16 = match one("rpc-port") {
        Some(p) => p.parse().map_err(|_| "--rpc-port must be a port number")?,
        None => default_port(net),
    };
    let local = rpc_server::serve(
        Arc::clone(&service),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
        config(None),
    )
    .map_err(|e| format!("couldn't listen on 127.0.0.1:{port}: {e}"))?;
    // And on ::1, where the machine has IPv6 (review L10).
    if rpc_server::serve(
        Arc::clone(&service),
        SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), port),
        config(None),
    )
    .is_err()
    {
        service_rpc::log("no IPv6 loopback: listening on 127.0.0.1 only");
    }
    if let Some(bind) = one("rpc-bind") {
        let bind: IpAddr = bind
            .parse()
            .map_err(|_| "--rpc-bind must be an IP address")?;
        let nets: Vec<AllowNet> = allow.iter().map(|n| n.parse()).collect::<Result<_, _>>()?;
        rpc_server::check_private_rpc(bind, &nets)?;
        for w in rpc_server::allow_warnings(&nets) {
            eprintln!("kstd-payout: {w}");
        }
        rpc_server::serve(
            Arc::clone(&service),
            SocketAddr::new(bind, port),
            config(Some(nets)),
        )
        .map_err(|e| format!("couldn't listen on {bind}:{port}: {e}"))?;
        eprintln!(
            "kstd-payout: also on {bind}:{port}, plain HTTP: a private network or a VPN only"
        );
    }
    let tip = service.node.block_count().unwrap_or(0);
    service_rpc::log(&format!(
        "{} address {address}, node height {tip}, RPC on {local}",
        net.name()
    ));

    // Follow the chain every 5 seconds until stopped.
    loop {
        std::thread::sleep(Duration::from_secs(5));
        if service.stopping.load(Ordering::SeqCst) {
            break;
        }
        if let Err(e) = service.follow_once() {
            service_rpc::log(&format!("following the chain: {e}"));
        }
    }
    Ok(())
}

/// The data folder, made owner-only on Unix (0700), so the journal's
/// SQLite side files, the lock and the cookie sit in a private folder
/// (review L9). On Windows the folder keeps its parent's access list: put
/// it under a folder only the service's account can read.
fn make_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("couldn't make {} private: {e}", dir.display()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kstd-payout: {e}");
            ExitCode::FAILURE
        }
    }
}
