//! `kstd-pool`: a Keystead mining pool's server (roadmap phase 6): the
//! official pool's, or anyone's in independent mode (`--mode independent`,
//! payout plan §4: the operator's own `--fee-bp` to its `--fee-address`,
//! nothing to the funds, whose 0.5% / 0.5% every block's coinbase already
//! pays). Test networks default to the official mode; mainnet needs
//! `--mode` on every command. Holds no key: templates pay `--address`, and
//! `kstd-pool plan` prints the unsigned payout plan for the operator.
//!
//! A plan is reserved when it is made (what it pays leaves the balances
//! under its number), so making another doesn't pay it again; once its
//! payment is in a block, `kstd-pool paid --plan N` records it, once only,
//! and `kstd-pool release --plan N` returns one never sent. These change
//! the ledger file, so they refuse while the pool runs on it.
//!
//! ```text
//! kstd-pool serve --network testnet --address tkstd1… --lane randomx:1000 \
//!     --lane kawpow:1000 [--asic-lane sha256d:3334:65536 --asic-lane scrypt:3335:65536] \
//!     [--asic-host 0.0.0.0] [--btc-rpc URL --btc-cookie PATH --btc-address ADDR] \
//!     [--ltc-rpc URL --ltc-cookie PATH --ltc-address ADDR] \
//!     [--listen 0.0.0.0:3333] [--stats 0.0.0.0:3380] [--rpc-url URL] \
//!     [--tls-listen 0.0.0.0:3443 --tls-cert PATH --tls-key PATH] \
//!     [--cookie PATH | --rpc-token TOKEN] [--ledger pool-ledger.json] [--window-factor 2] \
//!     [--threshold 1000000000]
//! kstd-pool plan    --network testnet --ledger pool-ledger.json [--threshold 1000000000] [--fee 2000]
//! kstd-pool paid    --network testnet --ledger pool-ledger.json --plan 0
//! kstd-pool release --network testnet --ledger pool-ledger.json --plan 0
//! kstd-pool pay       --network testnet --ledger pool-ledger.json --plan 0 --key payout.secret
//!                       [--rpc-url URL] [--cookie PATH | --rpc-token TOKEN] [--fee-rate 1]
//!                       [--daily-limit 5500] [--send-log <key>.sends.json]
//! kstd-pool unsend    --network testnet --ledger pool-ledger.json --plan 0 [node RPC]
//! kstd-pool reconcile --network testnet --ledger pool-ledger.json --key payout.secret [node RPC]
//! ```
//!
//! `pay` (ADR 0105) signs a reserved plan with the operator's hot payout
//! key (`kstd-keytool new-key --network testnet --out payout.secret` on a
//! test network, or an encrypted file from `kstd-payout init`, the only
//! kind mainnet takes; made on the pool machine; `--address` for `serve` is
//! that key's address), after checking the pool address holds what the
//! ledger owes, and hands it to the node. Run `paid` once it is in a block.

use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use keystead_common::address;
use keystead_consensus::{multi, Network};
use keystead_pool::asic_protocol::Difficulty;
use keystead_pool::chain::RpcChain;
use keystead_pool::fee::{PoolMode, MAX_INDEPENDENT_FEE_BP};
use keystead_pool::ledger::{self, Funds, Ledger, PayoutPlan};
use keystead_pool::parent_chain::{ParentAuth, ParentCoin, ParentRpc};
use keystead_pool::payout::{self, PayoutKey};
use keystead_pool::send_log::{self, SendLog};
use keystead_pool::server::{
    self, AsicLane, Config, Independent, ParentSource, Pool, Terms, DEFAULT_MAX_CONNECTIONS,
    DEFAULT_WINDOW_FACTOR,
};

/// `--daily-limit` in whole KSTD, or the default.
fn daily_limit(given: Option<String>) -> Result<u64, String> {
    match given {
        None => Ok(send_log::DAILY_LIMIT),
        Some(v) => v
            .parse::<u64>()
            .ok()
            .and_then(|k| k.checked_mul(keystead_common::COIN))
            .filter(|l| *l > 0)
            .ok_or_else(|| "--daily-limit must be a whole number of KSTD above 0".to_string()),
    }
}

fn unix_now() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| "the system clock is before 1970".to_string())
}

const USAGE: &str = "usage:
Every command takes [--mode official|independent]: official on regtest and
testnet unless given; required on mainnet. A ledger made in one mode is
refused in the other.
  kstd-pool serve --network regtest|testnet|mainnet --address <pool KSTD address>
                  [--name <pool name>]
                  [independent: --fee-address <KSTD address> [--fee-bp <0..=1000>]
                   [--btc-fee-address A] [--ltc-fee-address A]]
                  [--lane <algo>:<share difficulty> ...]
                  [--asic-lane sha256d|scrypt:<port>:<start difficulty> ...] [--asic-host 0.0.0.0]
                  [--btc-rpc URL (--btc-cookie PATH | --btc-user U --btc-password P) --btc-address ADDR]
                  [--ltc-rpc URL (--ltc-cookie PATH | --ltc-user U --ltc-password P) --ltc-address ADDR]
                  [--listen 0.0.0.0:3333] [--stats 0.0.0.0:3380] [--rpc-url URL]
                  [--tls-listen 0.0.0.0:3443 --tls-cert <PEM> --tls-key <PEM>]
                  [--cookie PATH | --rpc-token TOKEN] [--ledger pool-ledger.json]
                  [--window-factor 2] [--threshold <base units>]
  kstd-pool plan    --network regtest|testnet --ledger pool-ledger.json
                    [--threshold <base units>] [--fee <base units>]
                    [independent: --fee-address <KSTD address> --address <pool KSTD address>]
  kstd-pool paid    --network regtest|testnet --ledger pool-ledger.json --plan <number>
  kstd-pool release --network regtest|testnet --ledger pool-ledger.json --plan <number>
  kstd-pool pay     --network regtest|testnet --ledger pool-ledger.json --plan <number>
                    --key <payout key file> [--rpc-url URL] [--cookie PATH | --rpc-token TOKEN]
                    [--fee-rate <base units per byte>] [--daily-limit <KSTD, default 5500>]
                    [--send-log <file, default: beside the key, <key>.sends.json>]
                    (refused if it would send more than the limit in 24 hours; an
                    alert is printed at 80% of it)
  kstd-pool unsend  --network regtest|testnet --ledger pool-ledger.json --plan <number> [node RPC]
  kstd-pool reconcile --network regtest|testnet --ledger pool-ledger.json --key <payout key file>
                    [node RPC]
  kstd-pool consolidate --network regtest|testnet --ledger pool-ledger.json --key <payout key file>
                    [node RPC] [--coins <at most 500>] [--fee-rate <base units per byte>]
                    (merges the smallest coins into one, when a plan needs more than 500;
                    its fee is charged to the miners, as a batch's is)
  kstd-pool charge  --network regtest|testnet --ledger pool-ledger.json --amount <base units>
                    --txid <txid>   (a fee paid outside a batch, charged to the miners once)
The threshold defaults to 10 KSTD (ADR 0099).

Parent coins (BTC testnet4, LTC testnet; docs/design/merged-mining-pool.md 3):
  kstd-pool parent key       --coin btc|ltc --network testnet --out <key file>
  kstd-pool parent plan      --coin btc|ltc --network testnet --ledger pool-ledger.json
                             [--threshold <base units>] [--dev-address A] [--lp-address A]
                             (independent: --btc-fee-address A or --ltc-fee-address A
                             in place of the fund addresses)
  kstd-pool parent pay       --coin btc|ltc --network testnet --ledger pool-ledger.json --plan <n>
                             --key <key file> --parent-rpc URL
                             (--parent-cookie PATH | --parent-user U --parent-password P)
                             [--fee-rate <base units per vbyte>]
  kstd-pool parent paid|unsend --coin ... --ledger ... --plan <n> --parent-rpc ... (login)
  kstd-pool parent release   --coin ... --ledger ... --plan <n>
  kstd-pool parent merge     --coin ... --ledger ... --key <key file> --parent-rpc ... (login)
                             [--fee-rate <base units per vbyte>] [--coins <n>]
                             (when pay says \"at most 500 coins\": merges the smallest
                             into one, its fee charged to the miners' balances)
  kstd-pool parent reconcile --coin ... --ledger ... --key <key file> --parent-rpc ... (login)
The parent thresholds default to 0.001 BTC and 0.01 LTC. Parent-coin
payouts are refused on mainnet for now (their keys are plain files).";

fn network(name: &str) -> Result<Network, String> {
    match name {
        "regtest" => Ok(Network::Regtest),
        "testnet" => Ok(Network::Testnet),
        "mainnet" => Ok(Network::Mainnet),
        _ => Err("the network is regtest, testnet or mainnet".into()),
    }
}

/// The pool's mode from `--mode`: the official pool's on a test network
/// unless given; on mainnet it must be given (payout plan §4.1).
fn mode(one: &dyn Fn(&str) -> Option<String>, network: Network) -> Result<PoolMode, String> {
    match one("mode") {
        Some(m) => m.parse(),
        None if network == Network::Mainnet => Err(
            "on mainnet, --mode official or --mode independent is needed (an independent pool \
             also needs --fee-address)"
                .into(),
        ),
        None => Ok(PoolMode::Official),
    }
}

/// The flags only an independent pool takes: refused in the official mode,
/// so a typo never runs the official pool with someone's fee address.
const INDEPENDENT_FLAGS: [&str; 4] = [
    "fee-bp",
    "fee-address",
    "btc-fee-address",
    "ltc-fee-address",
];

/// An independent pool's terms from its flags (payout plan §4.1): its
/// `--fee-address` (required, even at fee 0: it takes the rounding dust),
/// checked for `network` and against `pool_address` (required in this
/// mode, so the check is never skipped: review of 445b87e, L4), and
/// `--fee-bp` (default 0, at most 1,000). `None` in the official mode.
fn independent_terms(
    one: &dyn Fn(&str) -> Option<String>,
    network: Network,
    mode: PoolMode,
    pool_address: Option<&str>,
) -> Result<Option<Independent>, String> {
    if mode == PoolMode::Official {
        if let Some(flag) = INDEPENDENT_FLAGS.iter().find(|f| one(f).is_some()) {
            return Err(format!("--{flag} is for --mode independent only"));
        }
        return Ok(None);
    }
    for flag in ["dev-address", "lp-address"] {
        if one(flag).is_some() {
            return Err(format!(
                "--{flag} is the official pool's: an independent pool pays no fund (every block's \
                 coinbase already does)"
            ));
        }
    }
    let fee_address = one("fee-address").ok_or(
        "an independent pool needs --fee-address (its fee and the rounding dust are paid there, \
         even at fee 0)",
    )?;
    let pool_address = pool_address.ok_or(
        "an independent pool needs --address (the pool's own KSTD address): the fee address must \
         not be it",
    )?;
    server::fee_lock(network, &fee_address, Some(pool_address))?;
    let fee_bp = match one("fee-bp") {
        Some(v) => v
            .parse::<u64>()
            .ok()
            .filter(|bp| *bp <= MAX_INDEPENDENT_FEE_BP)
            .ok_or(format!(
                "--fee-bp is a whole number of basis points from 0 to {MAX_INDEPENDENT_FEE_BP} (10%)"
            ))?,
        None => 0,
    };
    Ok(Some(Independent {
        fee_bp,
        fee_address,
    }))
}

/// The parent coins' fee addresses (`--btc-fee-address`,
/// `--ltc-fee-address`): each an address of its chain, and never the
/// pool's own address there, compared as the scripts they pay, so the
/// same address written another way (capitals, spaces) is caught too
/// (review of 445b87e, L4).
/// Every option that brings in a real parent chain (BTC or LTC).
const PARENT_OPTIONS: [&str; 12] = [
    "btc-rpc",
    "btc-cookie",
    "btc-user",
    "btc-password",
    "btc-address",
    "btc-fee-address",
    "ltc-rpc",
    "ltc-cookie",
    "ltc-user",
    "ltc-password",
    "ltc-address",
    "ltc-fee-address",
];

/// On mainnet the ASIC lanes run on a standalone parent and pay KSTD only
/// (owner, 2026-12-20): no BTC or LTC node, parent key or parent payout at
/// launch. Refused here, before anything is read, in words that say so,
/// rather than by the parent code's own checks deeper in.
fn standalone_parents_only(
    one: &dyn Fn(&str) -> Option<String>,
    network: Network,
) -> Result<(), String> {
    if network != Network::Mainnet {
        return Ok(());
    }
    match PARENT_OPTIONS.iter().find(|o| one(o).is_some()) {
        Some(o) => Err(format!(
            "--{o}: on mainnet the ASIC lanes use a standalone parent and pay KSTD only; \
             BTC and LTC merged mining isn't open on mainnet yet. Leave out every --btc-* \
             and --ltc-* option."
        )),
        None => Ok(()),
    }
}

fn check_parent_fee_addresses(
    one: &dyn Fn(&str) -> Option<String>,
    network: Network,
) -> Result<(), String> {
    for (coin, name) in [(ParentCoin::Btc, "btc"), (ParentCoin::Ltc, "ltc")] {
        let Some(a) = one(&format!("{name}-fee-address")) else {
            continue;
        };
        let fee = coin
            .payout_script(network, &a)
            .map_err(|e| format!("--{name}-fee-address: {e}"))?;
        if let Some(own) = one(&format!("{name}-address")) {
            let own = coin
                .payout_script(network, &own)
                .map_err(|e| format!("--{name}-address: {e}"))?;
            if own == fee {
                return Err(format!(
                    "--{name}-fee-address must not be the pool's own --{name}-address"
                ));
            }
        }
    }
    Ok(())
}

/// The node's JSON-RPC from `--rpc-url` and `--cookie` or `--rpc-token`,
/// checked to be on `network`.
fn node_rpc(one: &dyn Fn(&str) -> Option<String>, network: Network) -> Result<RpcChain, String> {
    let token = match (one("rpc-token"), one("cookie")) {
        (Some(t), _) => t,
        (None, Some(path)) => std::fs::read_to_string(&path)
            .map_err(|e| format!("couldn't read the node's cookie {path}: {e}"))?
            .trim()
            .to_string(),
        (None, None) => return Err("--cookie or --rpc-token is needed".into()),
    };
    let url = one("rpc-url")
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", network.params().default_rpc_port));
    let chain = RpcChain::new(url, token);
    let theirs = chain.network()?;
    if theirs != network.name() {
        return Err(format!("the node is on {theirs}, not {}", network.name()));
    }
    Ok(chain)
}

/// Settles a recorded merge before the pool address's coins are spent
/// again: still waiting is an error (try later); in a block it is
/// forgotten; never went through (all its coins unspent, not waiting) gives
/// the miners back what they were charged. Whether one was settled.
fn settle_merge(
    book: &mut Ledger,
    chain: &RpcChain,
    path: &std::path::Path,
) -> Result<bool, String> {
    let Some(merge) = book.merge.clone() else {
        return Ok(false);
    };
    let txid = merge.sent.txid;
    if chain.in_mempool(&txid)? {
        return Err(format!(
            "the merge {txid} is still waiting to be mined: pay or merge once it is in a block"
        ));
    }
    let mut unspent = 0;
    for input in &merge.sent.inputs {
        if chain.unspent_coin(input)? {
            unspent += 1;
        }
    }
    if unspent == 0 {
        book.end_merge(true);
        println!("the merge {txid} is in a block");
    } else if unspent == merge.sent.inputs.len() {
        let back = book.end_merge(false);
        println!("the merge {txid} never went through: {back} base units given back to the miners");
    } else {
        return Err(format!(
            "some of the coins the merge {txid} spends are spent and some aren't: check by hand"
        ));
    }
    book.save(path)
        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
    Ok(true)
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    // `parent` takes a subcommand before its flags.
    let sub = if command == "parent" {
        args.next().ok_or(USAGE)?
    } else {
        String::new()
    };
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
    let one = |name: &str| opts.get(name).and_then(|v| v.last()).cloned();
    let network = network(&one("network").ok_or("--network is needed")?)?;
    let mode = mode(&one, network)?;
    let params = network.params();
    match command.as_str() {
        "plan" | "paid" | "release" | "pay" | "unsend" | "reconcile" | "consolidate" | "charge" => {
            let path = PathBuf::from(one("ledger").ok_or("--ledger is needed")?);
            // Held until this command ends: refused while the pool runs.
            let _lock = ledger::lock_file(&path)?;
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
            let mut book = Ledger::from_json_as(&text, mode)?;
            let addr = |lock: &keystead_consensus::LockHash| {
                address::encode(params.hrp, &lock.0).unwrap_or_default()
            };
            let show = |plan: &PayoutPlan, fee: Option<u64>| {
                let outputs: Vec<_> = plan
                    .miners
                    .iter()
                    .map(|o| serde_json::json!({"address": addr(&o.to), "amount": o.amount}))
                    .collect();
                let shown = match &plan.operator {
                    None => serde_json::json!({
                        "unsigned": true,
                        "plan": plan.id,
                        "miners": outputs,
                        "dev_fund": {"address": addr(&plan.dev_fund.to), "amount": plan.dev_fund.amount},
                        "lp_fund": {"address": addr(&plan.lp_fund.to), "amount": plan.lp_fund.amount},
                        "fee": fee,
                        "total": plan.total,
                    }),
                    Some(o) => serde_json::json!({
                        "unsigned": true,
                        "plan": plan.id,
                        "miners": outputs,
                        "operator_fee": {"address": addr(&o.to), "amount": o.amount},
                        "fee": fee,
                        "total": plan.total,
                    }),
                };
                serde_json::to_string_pretty(&shown).unwrap_or_default()
            };
            let number = || -> Result<u64, String> {
                one("plan")
                    .ok_or("--plan is needed")?
                    .parse()
                    .map_err(|_| "--plan must be a plan's number".to_string())
            };
            match command.as_str() {
                "plan" => {
                    let threshold = match one("threshold") {
                        Some(v) => v
                            .parse()
                            .map_err(|_| "--threshold must be a whole number of base units")?,
                        None => ledger::DEFAULT_THRESHOLD,
                    };
                    let fee: Option<u64> = one("fee")
                        .map(|v| {
                            v.parse()
                                .map_err(|_| "--fee must be a whole number of base units")
                        })
                        .transpose()?;
                    // The official pool pays the consensus fund locks; an
                    // independent one its operator's fee address.
                    let funds =
                        match independent_terms(&one, network, mode, one("address").as_deref())? {
                            None => Funds::official(params),
                            Some(i) => Funds::Independent {
                                operator: server::fee_lock(network, &i.fee_address, None)?,
                            },
                        };
                    // The fee is checked before anything is reserved.
                    let preview = book.payout_plan(threshold, funds);
                    if let Some(fee) = fee {
                        preview.with_fee(fee).map_err(|e| e.to_string())?;
                    }
                    let plan = book.reserve(threshold, funds).map_err(|e| e.to_string())?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    let (shown, fee) = match fee {
                        Some(fee) => {
                            let (with, taken) = plan.with_fee(fee).map_err(|e| e.to_string())?;
                            (with, Some(taken))
                        }
                        None => (plan, None),
                    };
                    println!("{}", show(&shown, fee));
                }
                "pay" => {
                    let id = number()?;
                    let plan = book
                        .reserved
                        .get(&id)
                        .cloned()
                        .ok_or(ledger::LedgerError::NoSuchPlan(id))
                        .map_err(|e| e.to_string())?;
                    // Never twice (review C1): a sent plan is only paid, or
                    // unsent once the node shows it never went through.
                    if let Some(sent) = book.sent.get(&id) {
                        return Err(format!(
                            "plan {id} was already sent as {}: once it is in a block, `kstd-pool \
                             paid --plan {id}`; if it never went through, `kstd-pool unsend \
                             --plan {id}` first",
                            sent.txid
                        ));
                    }
                    // While another sent plan isn't recorded, its coins have
                    // left the address but the ledger still owes them: the
                    // reconciliation below can't be trusted.
                    if let Some(other) = book.sent.keys().next() {
                        return Err(format!(
                            "plan {other} was sent and isn't recorded as paid yet: `kstd-pool \
                             paid --plan {other}` once it is in a block"
                        ));
                    }
                    // The daily limit (owner 2026-12-20), before the key is
                    // even opened. Its record sits beside the key, where the
                    // pool server's account can't reach (review of the cap,
                    // M1): a broken or rewritten ledger can't empty the hot
                    // address faster than this.
                    let key_path = PathBuf::from(one("key").ok_or("--key is needed")?);
                    let limit = daily_limit(one("daily-limit"))?;
                    let log_path = match one("send-log") {
                        Some(p) => PathBuf::from(p),
                        None => SendLog::path_for_key(&key_path),
                    };
                    let _sending = SendLog::lock(&log_path)?;
                    let mut log = SendLog::load(&log_path)?;
                    let now = unix_now()?;
                    log.check(now, plan.total, limit)
                        .map_err(|r| format!("plan {id}: {r}"))?;
                    let key = load_payout_key(&key_path, network)?;
                    let rate: u64 = match one("fee-rate") {
                        Some(v) => v
                            .parse()
                            .map_err(|_| "--fee-rate must be a whole number of base units")?,
                        None => 1,
                    };
                    let chain = node_rpc(&one, network)?;
                    // A merge waiting would clash with this batch's coins.
                    settle_merge(&mut book, &chain, &path)?;
                    let coins = chain.unspent(&addr(&key.lock()))?;
                    // Reconciliation first (ADR 0105 #6): the address must
                    // hold what the ledger owes, or nothing is paid.
                    payout::check_reserves(&coins, book.owed()).map_err(|e| e.to_string())?;
                    let signed = payout::build_payout(&plan, &coins, &key, params, rate)
                        .map_err(|e| e.to_string())?;
                    // Recorded and saved before it is sent: if the reply is
                    // lost, the plan can't be released and paid again.
                    let txid = signed.tx.txid();
                    book.mark_sent(
                        id,
                        ledger::Sent {
                            txid,
                            inputs: signed.tx.inputs.iter().map(|i| i.prevout).collect(),
                        },
                    )
                    .map_err(|e| e.to_string())?;
                    // Counted before the ledger is saved and the batch sent:
                    // a crash or a lost reply still counts it.
                    log.record(id, now, plan.total);
                    log.save(&log_path)
                        .map_err(|e| format!("couldn't save {}: {e}", log_path.display()))?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    if log.alert_due(now, limit) {
                        eprintln!(
                            "ALERT: kstd-pool has sent {} of its {} daily limit in the last 24 \
                             hours ({}% or more)",
                            send_log::kstd(log.sent_in_last_day(now)),
                            send_log::kstd(limit),
                            send_log::ALERT_PERCENT
                        );
                    }
                    let sent = chain.send(&signed.tx)?;
                    if sent != txid {
                        return Err(format!("the node named another transaction: {sent}"));
                    }
                    println!(
                        "plan {id} sent: transaction {txid}, fee {} base units (from the miners' \
                         outputs), change {}. Once it is in a block: kstd-pool paid --plan {id}",
                        signed.fee, signed.change
                    );
                }
                "consolidate" => {
                    // Coins a sent batch spends may still be listed: merging
                    // them would clash with it.
                    if let Some(other) = book.sent.keys().next() {
                        return Err(format!(
                            "plan {other} was sent and isn't recorded as paid yet: `kstd-pool \
                             paid --plan {other}` once it is in a block"
                        ));
                    }
                    let key_path = PathBuf::from(one("key").ok_or("--key is needed")?);
                    let key = load_payout_key(&key_path, network)?;
                    let rate: u64 = match one("fee-rate") {
                        Some(v) => v
                            .parse()
                            .map_err(|_| "--fee-rate must be a whole number of base units")?,
                        None => 1,
                    };
                    let max: usize = match one("coins") {
                        Some(v) => v.parse().map_err(|_| "--coins must be a whole number")?,
                        None => payout::MAX_INPUTS,
                    };
                    let chain = node_rpc(&one, network)?;
                    if settle_merge(&mut book, &chain, &path)? {
                        // Settled one: the payout may need no merge now.
                        return Ok(());
                    }
                    let coins = chain.unspent(&addr(&key.lock()))?;
                    let merged = payout::build_consolidation(
                        &coins,
                        book.owed(),
                        book.miners_owed(),
                        &key,
                        params,
                        rate,
                        max,
                    )
                    .map_err(|e| e.to_string())?;
                    // The fee is the miners' (ADR 0099 #3), charged and the
                    // merge recorded before sending: if the reply is lost
                    // the address is never left short of what the ledger
                    // owes, a retry can't charge again, and if it never went
                    // through the next payout or merge gives the charges back.
                    let txid = merged.tx.txid();
                    let charged = book
                        .begin_merge(
                            ledger::Sent {
                                txid,
                                inputs: merged.tx.inputs.iter().map(|i| i.prevout).collect(),
                            },
                            merged.fee,
                        )
                        .map_err(|e| e.to_string())?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    let sent = chain.send(&merged.tx)?;
                    if sent != txid {
                        return Err(format!("the node named another transaction: {sent}"));
                    }
                    println!(
                        "merged {} coins into one: transaction {txid}, fee {} base units \
                         (charged to the miners' balances: {charged}). Pay once it is in a block.",
                        merged.inputs, merged.fee
                    );
                }
                "charge" => {
                    // A network fee the pool address paid outside a batch and
                    // the ledger never charged (a merge by a kstd-pool before
                    // merges were charged): charged to the miners as merges
                    // are now, once per transaction.
                    let amount: u64 = one("amount")
                        .ok_or("--amount is needed")?
                        .parse()
                        .map_err(|_| "--amount must be a whole number of base units")?;
                    let txid: keystead_common::Hash256 = one("txid")
                        .ok_or("--txid is needed")?
                        .parse()
                        .map_err(|_| "--txid must be a transaction id (64 hex digits)")?;
                    let charged = book
                        .charge_fee_of(txid, amount)
                        .map_err(|e| e.to_string())?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    println!("charged {charged} base units to the miners' balances for {txid}");
                }
                "unsend" => {
                    let id = number()?;
                    let sent = book
                        .sent
                        .get(&id)
                        .cloned()
                        .ok_or_else(|| format!("plan {id} isn't recorded as sent"))?;
                    let chain = node_rpc(&one, network)?;
                    if chain.in_mempool(&sent.txid)? {
                        return Err(format!("{} is still waiting to be mined", sent.txid));
                    }
                    for input in &sent.inputs {
                        if !chain.unspent_coin(input)? {
                            return Err(format!(
                                "a coin it spends ({}:{}) is spent: it went through (run \
                                 `paid`), or the pool's key spent it elsewhere; check by hand",
                                input.txid, input.vout
                            ));
                        }
                    }
                    book.unsend(id);
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    println!("plan {id} never went through: it can be sent again or released");
                }
                "reconcile" => {
                    let key_path = PathBuf::from(one("key").ok_or("--key is needed")?);
                    let key = load_payout_key(&key_path, network)?;
                    let chain = node_rpc(&one, network)?;
                    let coins = chain.unspent(&addr(&key.lock()))?;
                    let held: u64 = coins
                        .iter()
                        .filter(|c| c.spendable)
                        .fold(0, |s, c| s.saturating_add(c.amount));
                    let immature: u64 = coins
                        .iter()
                        .filter(|c| !c.spendable)
                        .fold(0, |s, c| s.saturating_add(c.amount));
                    let owed = book.owed();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "spendable": held,
                            "immature": immature,
                            "owed": owed,
                            "surplus": held.saturating_sub(owed),
                            "sent_not_recorded": book.sent.keys().collect::<Vec<_>>(),
                        }))
                        .unwrap_or_default()
                    );
                    payout::check_reserves(&coins, owed).map_err(|e| e.to_string())?;
                }
                "paid" => {
                    let id = number()?;
                    // A batch sent by `pay`: only once the node shows it went
                    // through (its coins spent, not waiting).
                    if let Some(sent) = book.sent.get(&id).cloned() {
                        let chain = node_rpc(&one, network)?;
                        if chain.in_mempool(&sent.txid)? {
                            return Err(format!("{} is still waiting to be mined", sent.txid));
                        }
                        for input in &sent.inputs {
                            if chain.unspent_coin(input)? {
                                return Err(format!(
                                    "{} isn't in a block: a coin it spends is unspent",
                                    sent.txid
                                ));
                            }
                        }
                    }
                    let plan = book.paid(id).map_err(|e| e.to_string())?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    println!(
                        "plan {} recorded as paid ({} base units)",
                        plan.id, plan.total
                    );
                }
                _ => {
                    let plan = book.release(number()?).map_err(|e| e.to_string())?;
                    book.save(&path)
                        .map_err(|e| format!("couldn't save the ledger: {e}"))?;
                    println!("plan {} released: its amounts are owed again", plan.id);
                }
            }
            Ok(())
        }
        "parent" => parent(&sub, &one, network, mode),
        "serve" => {
            let mut lanes = BTreeMap::new();
            for lane in opts.get("lane").cloned().unwrap_or_default() {
                let (name, diff) = lane
                    .split_once(':')
                    .ok_or("--lane is <algo>:<share difficulty>")?;
                let algo = multi::algo_by_name(name).ok_or("unknown algorithm in --lane")?;
                let diff: u64 = diff.parse().map_err(|_| "bad share difficulty in --lane")?;
                lanes.insert(algo, diff);
            }
            // ASIC lanes: <algo>:<port>:<start difficulty>, the difficulty
            // in the lane's own units (Litecoin's for Scrypt).
            let mut asic_lanes = BTreeMap::new();
            let mut asic_ports = BTreeMap::new();
            for lane in opts.get("asic-lane").cloned().unwrap_or_default() {
                let bad = "--asic-lane is sha256d|scrypt:<port>:<start difficulty>";
                let mut parts = lane.split(':');
                let (Some(name), Some(port), Some(start), None) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return Err(bad.into());
                };
                let algo = match name {
                    "sha256d" => multi::SHA256D,
                    "scrypt" => multi::SCRYPT,
                    _ => return Err(bad.into()),
                };
                let port: u16 = port.parse().map_err(|_| bad)?;
                let start: f64 = start.parse().map_err(|_| bad)?;
                let start = Difficulty::from_json(&serde_json::json!(start), algo == multi::SCRYPT)
                    .ok_or(bad)?;
                asic_lanes.insert(algo, AsicLane::starting_at(start));
                asic_ports.insert(algo, port);
            }
            standalone_parents_only(&one, network)?;
            // Real parents (docs/plans/asic-lanes.md, B): BTC testnet4 under
            // the SHA-256d lane, LTC testnet under Scrypt. Each needs its
            // node's RPC, how to log in, and the pool's address there.
            for (coin, name, algo) in [
                (ParentCoin::Btc, "btc", multi::SHA256D),
                (ParentCoin::Ltc, "ltc", multi::SCRYPT),
            ] {
                let Some(url) = one(&format!("{name}-rpc")) else {
                    continue;
                };
                let lane = asic_lanes.get_mut(&algo).ok_or_else(|| {
                    format!(
                        "--{name}-rpc needs its ASIC lane (--asic-lane {})",
                        multi::algo_name(algo).unwrap_or("?")
                    )
                })?;
                let auth = match (
                    one(&format!("{name}-cookie")),
                    one(&format!("{name}-user")),
                    one(&format!("{name}-password")),
                ) {
                    (Some(path), None, None) => ParentAuth::Cookie(PathBuf::from(path)),
                    (None, Some(u), Some(p)) => ParentAuth::UserPass(u, p),
                    _ => {
                        return Err(format!(
                            "--{name}-rpc needs --{name}-cookie, or --{name}-user and --{name}-password"
                        ))
                    }
                };
                let address = one(&format!("{name}-address")).ok_or_else(|| {
                    format!(
                        "--{name}-rpc needs --{name}-address (the pool's {} address)",
                        coin.ticker()
                    )
                })?;
                let payout_script = coin
                    .payout_script(network, &address)
                    .map_err(|e| format!("--{name}-address: {e}"))?;
                let chain = coin
                    .chain_for(network)
                    .ok_or("no merged mining with real parents on this network")?;
                let rpc = ParentRpc::new(coin, url, auth);
                // Checked at start: the right chain (a node still catching
                // up is waited for, the lane mining KSTD alone meanwhile).
                match rpc.chain() {
                    Ok((c, _)) if c != chain => {
                        return Err(format!("the {} node is on {c}, not {chain}", coin.ticker()))
                    }
                    Ok((_, true)) => {
                        println!("kstd-pool: the {} node is still catching up", coin.ticker())
                    }
                    Ok(_) => {}
                    Err(e) => {
                        println!("kstd-pool: {e}; the lane mines KSTD alone until it answers")
                    }
                }
                println!(
                    "kstd-pool: {} lane merge-mines {} ({chain}), paying {address}",
                    multi::algo_name(algo).unwrap_or("?"),
                    coin.ticker()
                );
                lane.parent = Some(Arc::new(ParentSource {
                    rpc,
                    payout_script,
                    payout_address: address,
                    chain,
                }));
            }
            for (algo, lane) in &asic_lanes {
                if lane.parent.is_none() {
                    println!(
                        "kstd-pool: {} ASIC lane on port {}: standalone parent, pays KSTD only",
                        multi::algo_name(*algo).unwrap_or("?"),
                        asic_ports.get(algo).copied().unwrap_or(0)
                    );
                }
            }
            let chain = Arc::new(node_rpc(&one, network)?);
            let window_factor = match one("window-factor") {
                Some(v) => v
                    .parse()
                    .map_err(|_| "--window-factor must be a whole number")?,
                None => DEFAULT_WINDOW_FACTOR,
            };
            let pool_address = one("address").ok_or("--address is needed")?;
            let independent = independent_terms(&one, network, mode, Some(&pool_address))?;
            // The parent coins' fee addresses, checked now so a mistake shows
            // at start, not at the first payout.
            check_parent_fee_addresses(&one, network)?;
            let cfg = Config {
                network,
                pool_address,
                lanes,
                asic_lanes,
                window_factor,
                max_connections: DEFAULT_MAX_CONNECTIONS,
                ledger_path: one("ledger").map(PathBuf::from),
                name: one("name"),
                independent,
            };
            let threshold = match one("threshold") {
                Some(v) => v
                    .parse()
                    .map_err(|_| "--threshold must be a whole number of base units")?,
                None => ledger::DEFAULT_THRESHOLD,
            };
            let pool = Pool::new(cfg, chain)?;
            // At every start (payout plan §4.3): what this pool is.
            if let Some(notice) = pool.notice() {
                eprintln!("kstd-pool: {notice}");
            }
            println!("kstd-pool mode: {}", mode.name());
            let listen = one("listen").unwrap_or_else(|| "0.0.0.0:3333".into());
            let listener = TcpListener::bind(&listen)
                .map_err(|e| format!("couldn't listen on {listen}: {e}"))?;
            println!("kstd-pool on {} listening on {listen}", network.name());
            // Stratum over TLS for the CPU and GPU lanes (ADR 0118), beside
            // the plain port: the same lanes and limits.
            let tls_listener = match one("tls-listen") {
                None => None,
                Some(at) => {
                    let cert = one("tls-cert").ok_or("--tls-listen needs --tls-cert")?;
                    let key = one("tls-key").ok_or("--tls-listen needs --tls-key")?;
                    let (config, fingerprint) =
                        keystead_pool::tls::load(Path::new(&cert), Path::new(&key))?;
                    let l = TcpListener::bind(&at)
                        .map_err(|e| format!("couldn't listen on {at}: {e}"))?;
                    println!("kstd-pool TLS listening on {at}, certificate SHA-256 {fingerprint}");
                    Some((l, config))
                }
            };
            let asic_host = one("asic-host").unwrap_or_else(|| "0.0.0.0".into());
            let mut asic_listeners = Vec::new();
            for (algo, port) in &asic_ports {
                let at = format!("{asic_host}:{port}");
                let l =
                    TcpListener::bind(&at).map_err(|e| format!("couldn't listen on {at}: {e}"))?;
                println!(
                    "kstd-pool ASIC lane {} listening on {at}",
                    multi::algo_name(*algo).unwrap_or("?")
                );
                asic_listeners.push((*algo, l));
            }
            if let Some(stats) = one("stats") {
                let stats_listener = TcpListener::bind(&stats)
                    .map_err(|e| format!("couldn't listen on {stats}: {e}"))?;
                let terms = Terms {
                    threshold,
                    stratum_port: listener.local_addr().map(|a| a.port()).unwrap_or(0),
                    sha256d_port: asic_ports.get(&multi::SHA256D).copied(),
                    scrypt_port: asic_ports.get(&multi::SCRYPT).copied(),
                };
                println!("kstd-pool stats on {stats}");
                let pool = Arc::clone(&pool);
                std::thread::spawn(move || pool.serve_stats(stats_listener, terms));
            }
            let jobs = Arc::clone(&pool);
            std::thread::spawn(move || jobs.run_jobs());
            for (algo, l) in asic_listeners {
                let pool = Arc::clone(&pool);
                std::thread::spawn(move || pool.serve_asic(algo, l));
            }
            if let Some((l, config)) = tls_listener {
                let pool = Arc::clone(&pool);
                std::thread::spawn(move || pool.serve_tls(l, config));
            }
            pool.serve(listener);
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

/// The parent coin a command is for.
fn parent_coin(one: &dyn Fn(&str) -> Option<String>) -> Result<ParentCoin, String> {
    match one("coin").as_deref() {
        Some("btc") => Ok(ParentCoin::Btc),
        Some("ltc") => Ok(ParentCoin::Ltc),
        _ => Err("--coin btc or --coin ltc is needed".into()),
    }
}

/// The parent node's RPC, checked to be on `coin`'s chain for `network`.
fn parent_rpc(
    one: &dyn Fn(&str) -> Option<String>,
    coin: ParentCoin,
    network: Network,
) -> Result<ParentRpc, String> {
    let url = one("parent-rpc").ok_or("--parent-rpc is needed")?;
    let auth = match (
        one("parent-cookie"),
        one("parent-user"),
        one("parent-password"),
    ) {
        (Some(path), None, None) => ParentAuth::Cookie(PathBuf::from(path)),
        (None, Some(u), Some(p)) => ParentAuth::UserPass(u, p),
        _ => {
            return Err("--parent-cookie, or --parent-user and --parent-password, is needed".into())
        }
    };
    let rpc = ParentRpc::new(coin, url, auth);
    let want = coin
        .chain_for(network)
        .ok_or("no parent payouts on this network")?;
    let (chain, syncing) = rpc.chain()?;
    if chain != want {
        return Err(format!(
            "the {} node is on {chain}, not {want}",
            coin.ticker()
        ));
    }
    if syncing {
        return Err(format!("the {} node is still catching up", coin.ticker()));
    }
    Ok(rpc)
}

/// Settles `coin`'s waiting merge, if any: still in the mempool is an
/// error (pay or merge after it is mined); every coin it spends gone is
/// mined; none gone, and not waiting, it never went through and the
/// miners get their charges back. Returns whether one was settled.
fn settle_parent_merge(
    book: &mut keystead_pool::parent_ledger::ParentLedger,
    coin: ParentCoin,
    rpc: &ParentRpc,
    save: &dyn Fn(&keystead_pool::parent_ledger::ParentLedger) -> Result<(), String>,
) -> Result<bool, String> {
    let Some(merge) = book.merges.get(&coin).cloned() else {
        return Ok(false);
    };
    if rpc.waiting(&merge.txid)? {
        return Err(format!(
            "the {} merge {} is still waiting to be mined: pay or merge once it is in a block",
            coin.ticker(),
            merge.txid
        ));
    }
    let mut unspent = 0;
    for (txid, vout) in &merge.inputs {
        if rpc.coin_unspent(txid, *vout)? {
            unspent += 1;
        }
    }
    if unspent == 0 {
        // Spent: by this merge only if a block has it. A replacement (a fee
        // bumped by hand) spends the same coins under another txid, and its
        // extra fee was never charged.
        if rpc
            .mined_in(
                &[merge.txid.as_str()],
                keystead_pool::parent_payout::PAID_SEARCH_BLOCKS,
            )?
            .is_none()
        {
            return Err(format!(
                "the coins the {} merge {} spends are spent, but no block has it: check by hand",
                coin.ticker(),
                merge.txid
            ));
        }
        book.end_merge(coin, true);
        println!("the {} merge {} is in a block", coin.ticker(), merge.txid);
    } else if unspent == merge.inputs.len() {
        // Not in this node's mempool, but peers may still have it and mine
        // it: sent again rather than refunded (a refund then would leave the
        // address short by its fee). If the node won't take it, a person
        // decides.
        if merge.hex.is_empty() {
            return Err(format!(
                "the {} merge {} isn't waiting and its coins are unspent: check by hand",
                coin.ticker(),
                merge.txid
            ));
        }
        return match rpc.send(&merge.hex) {
            Ok(_) => Err(format!(
                "the {} merge {} had left the node's mempool and was sent again: it is still waiting to be mined",
                coin.ticker(),
                merge.txid
            )),
            Err(e) => Err(format!(
                "the {} merge {} isn't waiting, its coins are unspent, and the node won't take it again ({e}): check by hand",
                coin.ticker(),
                merge.txid
            )),
        };
    } else {
        return Err(format!(
            "some of the coins the {} merge {} spends are spent and some aren't: check by hand",
            coin.ticker(),
            merge.txid
        ));
    }
    save(book)?;
    Ok(true)
}

/// `kstd-pool parent ...`: the parent coins' keys and payouts.
fn parent(
    sub: &str,
    one: &dyn Fn(&str) -> Option<String>,
    network: Network,
    mode: PoolMode,
) -> Result<(), String> {
    use keystead_pool::parent_ledger::{self, ParentLedger, SentPlan};
    use keystead_pool::parent_payout::{self, ParentKey, ParentPayoutError};
    // Their keys are plain files, and mainnet payouts need an encrypted key
    // (a follow-up; payout plan §4.2).
    if network == Network::Mainnet {
        return Err(ParentPayoutError::Mainnet.to_string());
    }
    let coin = parent_coin(one)?;
    if sub == "key" {
        let out = PathBuf::from(one("out").ok_or("--out is needed")?);
        let key = ParentKey::generate().map_err(|e| e.to_string())?;
        let address = key.address(coin, network).map_err(|e| e.to_string())?;
        // Never over an existing file: it may hold the pool's only key. Only
        // this account may open it, from the moment it exists (0600 on
        // unix, an owner-only ACL on Windows), as wallet-core's own key
        // files are.
        let mut f = keystead_wallet_core::private_file::create_new_private(&out).map_err(|e| {
            format!(
                "couldn't create {} (it must not exist yet): {e}",
                out.display()
            )
        })?;
        // Straight from the zeroizing hex, never through a plain String.
        let hex = key.to_hex();
        std::io::Write::write_all(&mut f, hex.as_bytes())
            .and_then(|_| std::io::Write::write_all(&mut f, b"\n"))
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("couldn't write {}: {e}", out.display()))?;
        println!(
            "{} payout key written to {} (keep it on this machine only). Its address, for --{}-address:\n{address}",
            coin.ticker(),
            out.display(),
            coin.ticker().to_lowercase()
        );
        return Ok(());
    }
    let path = PathBuf::from(one("ledger").ok_or("--ledger is needed")?);
    // Held until this command ends: refused while the pool runs.
    let _lock = ledger::lock_file(&path)?;
    let parents = parent_ledger::path_beside(&path);
    let mut book = if parents.exists() {
        let text = std::fs::read_to_string(&parents)
            .map_err(|e| format!("couldn't read {}: {e}", parents.display()))?;
        ParentLedger::from_json_as(&text, mode)?
    } else {
        ParentLedger::new(mode)
    };
    let save = |book: &ParentLedger| {
        book.save(&parents)
            .map_err(|e| format!("couldn't save {}: {e}", parents.display()))
    };
    let number = || -> Result<u64, String> {
        one("plan")
            .ok_or("--plan is needed")?
            .parse()
            .map_err(|_| "--plan must be a number".to_string())
    };
    match sub {
        "plan" => {
            let threshold = match one("threshold") {
                Some(v) => v
                    .parse()
                    .map_err(|_| "--threshold must be a whole number of base units")?,
                None => match coin {
                    ParentCoin::Btc => 100_000,
                    ParentCoin::Ltc => 1_000_000,
                },
            };
            let fund = |name: &str| -> Result<Option<String>, String> {
                one(name)
                    .map(|a| {
                        coin.payout_script(network, &a)
                            .map(|_| a)
                            .map_err(|e| format!("--{name}: {e}"))
                    })
                    .transpose()
            };
            let fee_flag = format!("{}-fee-address", coin.ticker().to_lowercase());
            let plan = match mode {
                PoolMode::Official => {
                    if let Some(flag) = INDEPENDENT_FLAGS.iter().find(|f| one(f).is_some()) {
                        return Err(format!("--{flag} is for --mode independent only"));
                    }
                    book.plan(
                        coin,
                        threshold,
                        fund("dev-address")?.as_deref(),
                        fund("lp-address")?.as_deref(),
                    )
                }
                PoolMode::Independent => {
                    for flag in ["dev-address", "lp-address"] {
                        if one(flag).is_some() {
                            return Err(format!(
                                "--{flag} is the official pool's: an independent pool pays its \
                                 fee to --{fee_flag}"
                            ));
                        }
                    }
                    let operator = fund(&fee_flag)?.ok_or(format!(
                        "an independent pool's {} plan needs --{fee_flag} (its fee is paid there)",
                        coin.ticker()
                    ))?;
                    book.plan_independent(coin, threshold, &operator)
                }
            }
            .map_err(|e| e.to_string())?;
            save(&book)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_default()
            );
            Ok(())
        }
        "release" => {
            let plan = book.release(number()?).map_err(|e| e.to_string())?;
            save(&book)?;
            println!(
                "{} plan {} released: its amounts are owed again",
                coin.ticker(),
                plan.id
            );
            Ok(())
        }
        "reconcile" => {
            let key = ParentKey::load(
                &PathBuf::from(one("key").ok_or("--key is needed")?),
                network,
            )
            .map_err(|e| e.to_string())?;
            let rpc = parent_rpc(one, coin, network)?;
            let address = key.address(coin, network).map_err(|e| e.to_string())?;
            let (utxos, tip) = rpc.unspent(&address)?;
            // A sent plan already mined, though not yet recorded `paid`,
            // has taken its coins: not counted as still to be held.
            let owed = parent_payout::owed_on_chain(book.owed(coin), book.sent_plans(coin), &utxos)
                .saturating_add(parent_payout::merge_on_chain(
                    book.merges.get(&coin),
                    &utxos,
                ));
            let held = parent_payout::check_reserves(coin, &utxos, &key, tip, owed)
                .map_err(|e| e.to_string())?;
            let surplus = held - owed;
            if surplus == 0 {
                println!(
                    "{}: {address} holds {held} spendable, exactly what the ledger owes",
                    coin.ticker()
                );
            } else {
                // Both ways (review of part B, finding 7): coins nobody is
                // owed are reported for the operator to explain.
                println!(
                    "{}: {address} holds {held} spendable; the ledger owes {owed}: {surplus} more than owed. Find where it came from before paying it to anyone.",
                    coin.ticker()
                );
            }
            Ok(())
        }
        "pay" => {
            let id = number()?;
            let plan = book
                .plans
                .get(&id)
                .cloned()
                .ok_or(format!("there is no {} plan {id} waiting", coin.ticker()))?;
            if plan.sent.is_some() {
                return Err(format!("plan {id} was already sent: `paid` or `unsend` it"));
            }
            let key = ParentKey::load(
                &PathBuf::from(one("key").ok_or("--key is needed")?),
                network,
            )
            .map_err(|e| e.to_string())?;
            let rpc = parent_rpc(one, coin, network)?;
            // A merge's coins must be settled before a batch could pick them.
            settle_parent_merge(&mut book, coin, &rpc, &save)?;
            let address = key.address(coin, network).map_err(|e| e.to_string())?;
            let (utxos, tip) = rpc.unspent(&address)?;
            let owed = parent_payout::owed_on_chain(book.owed(coin), book.sent_plans(coin), &utxos)
                .saturating_add(parent_payout::merge_on_chain(
                    book.merges.get(&coin),
                    &utxos,
                ));
            parent_payout::check_reserves(coin, &utxos, &key, tip, owed)
                .map_err(|e| e.to_string())?;
            let fee_rate = match one("fee-rate") {
                Some(v) => v.parse().map_err(|_| "--fee-rate must be a whole number")?,
                None => 2,
            };
            // Dust change may go to the fee only as far as the LP fund's
            // unpaid part covers it, which bears it (ADR 0111); an
            // independent pool's operator's part bears it instead.
            let lp_owed = book.dust_payer_owed(coin);
            let signed =
                parent_payout::build(&plan, coin, network, &utxos, &key, tip, fee_rate, lp_owed)
                    .map_err(|e| e.to_string())?;
            let txid = signed.tx.compute_txid().to_string();
            // Recorded as sent, and saved, before the node sees it: a crash
            // in between can't lead to paying the plan again.
            book.mark_sent(
                id,
                SentPlan {
                    txid: txid.clone(),
                    inputs: signed
                        .tx
                        .input
                        .iter()
                        .map(|i| (i.previous_output.txid.to_string(), i.previous_output.vout))
                        .collect(),
                    fee: signed.fee,
                    burned: signed.burned,
                },
            )
            .map_err(|e| e.to_string())?;
            save(&book)?;
            let sent = rpc.send(&signed.hex)?;
            println!(
                "{} plan {id} sent: {sent} (fee {}, change {}). Run `parent paid` once it is in a block.",
                coin.ticker(),
                signed.fee,
                signed.change
            );
            Ok(())
        }
        "merge" => {
            let key = ParentKey::load(
                &PathBuf::from(one("key").ok_or("--key is needed")?),
                network,
            )
            .map_err(|e| e.to_string())?;
            let rpc = parent_rpc(one, coin, network)?;
            if settle_parent_merge(&mut book, coin, &rpc, &save)? {
                // Settled one: the payout may need no merge now.
                return Ok(());
            }
            let fee_rate = match one("fee-rate") {
                Some(v) => v.parse().map_err(|_| "--fee-rate must be a whole number")?,
                None => 2,
            };
            let max: usize = match one("coins") {
                Some(v) => v.parse().map_err(|_| "--coins must be a whole number")?,
                None => parent_payout::MAX_INPUTS,
            };
            let address = key.address(coin, network).map_err(|e| e.to_string())?;
            let (utxos, tip) = rpc.unspent(&address)?;
            let owed = parent_payout::owed_on_chain(book.owed(coin), book.sent_plans(coin), &utxos);
            parent_payout::check_reserves(coin, &utxos, &key, tip, owed)
                .map_err(|e| e.to_string())?;
            let merged = parent_payout::build_merge(
                network,
                &utxos,
                &key,
                tip,
                fee_rate,
                max,
                book.miners_owed(coin),
            )
            .map_err(|e| e.to_string())?;
            let txid = merged.tx.compute_txid().to_string();
            // The fee is the miners' (ADR 0099 #3), charged and the merge
            // recorded before sending: a lost reply never leaves the
            // address short of what the ledger owes, a retry can't charge
            // again, and a merge that never went through is given back.
            book.begin_merge(
                coin,
                txid.clone(),
                merged.inputs.clone(),
                merged.fee,
                merged.hex.clone(),
            )
            .map_err(|e| e.to_string())?;
            save(&book)?;
            let sent = rpc.send(&merged.hex)?;
            if sent != txid {
                return Err(format!("the node named another transaction: {sent}"));
            }
            println!(
                "{} merged {} coins into one: transaction {txid}, fee {} (charged to the miners' balances). Pay once it is in a block.",
                coin.ticker(),
                merged.inputs.len(),
                merged.fee
            );
            Ok(())
        }
        "paid" => {
            // `paid_ready` decides (re-review of part B, M1; second
            // re-review, findings 3, 5 and 6).
            let id = number()?;
            let plan = book
                .plans
                .get(&id)
                .cloned()
                .ok_or(format!("there is no {} plan {id} waiting", coin.ticker()))?;
            let rpc = parent_rpc(one, coin, network)?;
            parent_payout::paid_ready(&plan, &rpc)
                .map_err(|e| format!("{} plan {id}: {e}", coin.ticker()))?;
            let plan = book.paid(id).map_err(|e| e.to_string())?;
            save(&book)?;
            println!(
                "{} plan {} recorded as paid ({} base units{})",
                coin.ticker(),
                plan.id,
                plan.total,
                if plan.burned > 0 {
                    format!(
                        "; {} of dust change went to the fee, from the LP fund's part",
                        plan.burned
                    )
                } else {
                    String::new()
                }
            );
            Ok(())
        }
        "unsend" => {
            let id = number()?;
            let sent = book
                .plans
                .get(&id)
                .and_then(|p| p.sent.clone())
                .ok_or(format!("{} plan {id} hasn't been sent", coin.ticker()))?;
            let rpc = parent_rpc(one, coin, network)?;
            let waiting = rpc.waiting(&sent.txid)?;
            let mut unspent = 0;
            for (txid, vout) in &sent.inputs {
                if rpc.coin_unspent(txid, *vout)? {
                    unspent += 1;
                }
            }
            {
                if waiting || unspent != sent.inputs.len() {
                    return Err(format!(
                        "{} may still go through: it is {} and {} of its {} coins are spent",
                        sent.txid,
                        if waiting { "waiting" } else { "not waiting" },
                        sent.inputs.len() - unspent,
                        sent.inputs.len()
                    ));
                }
                book.unsend(id).map_err(|e| e.to_string())?;
                save(&book)?;
                println!(
                    "{} plan {id} unsent: pay it again (it spends the same coins, so only one of the two can be mined)",
                    coin.ticker()
                );
            }
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

/// The pool's payout key file: plain (test networks) or encrypted, whose
/// password comes from `KSTD_PAYOUT_KEY_PASSWORD` (read once, then removed)
/// or a prompt (payout plan §2.6).
fn load_payout_key(path: &Path, network: Network) -> Result<PayoutKey, String> {
    let key = PayoutKey::load_with_password(path, network, || {
        keystead_wallet_core::payout_key::password_from_env_or_terminal(
            "Password for the payout key file: ",
        )
    })
    .map_err(|e| e.to_string());
    keystead_wallet_core::payout_key::forget_password_env();
    key
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .rev()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        }
    }

    fn kstd(network: Network, n: u8) -> String {
        address::encode(network.params().hrp, &[n; 32]).unwrap()
    }

    /// Mainnet's ASIC lanes are standalone, KSTD only (owner, 2026-12-20):
    /// every BTC and LTC option is refused there, naming the option; test
    /// networks keep their real parents.
    #[test]
    fn mainnet_takes_no_real_parent_option() {
        assert_eq!(
            standalone_parents_only(&flags(&[]), Network::Mainnet),
            Ok(())
        );
        for o in PARENT_OPTIONS {
            let pairs = [(o, "x")];
            let given = flags(&pairs);
            let refused = standalone_parents_only(&given, Network::Mainnet).unwrap_err();
            assert!(refused.starts_with(&format!("--{o}:")), "{refused}");
            assert!(refused.contains("pay KSTD only"), "{refused}");
            for net in [Network::Testnet, Network::Regtest] {
                assert_eq!(
                    standalone_parents_only(&given, net),
                    Ok(()),
                    "{o} on {net:?}"
                );
            }
        }
        // The ASIC lanes themselves are taken on mainnet.
        let lanes = [("asic-lane", "sha256d:3334:65536")];
        assert_eq!(
            standalone_parents_only(&flags(&lanes), Network::Mainnet),
            Ok(())
        );
    }

    /// Payout plan §4.4: mainnet is taken, but only with `--mode` given; a
    /// test network defaults to the official pool.
    #[test]
    fn mainnet_needs_the_mode_given() {
        assert_eq!(network("mainnet"), Ok(Network::Mainnet));
        assert!(network("signet").is_err());
        assert!(mode(&flags(&[]), Network::Mainnet).is_err());
        assert_eq!(mode(&flags(&[]), Network::Testnet), Ok(PoolMode::Official));
        for (given, want) in [
            ("official", PoolMode::Official),
            ("independent", PoolMode::Independent),
        ] {
            assert_eq!(mode(&flags(&[("mode", given)]), Network::Mainnet), Ok(want));
        }
        assert!(mode(&flags(&[("mode", "solo")]), Network::Regtest).is_err());
    }

    /// Payout plan §4.4: `--fee-address` required (even at fee 0), refused
    /// when it is the pool's own `--address`, checked for the network; the
    /// fee at most 10%; the independent flags refused in the official mode.
    #[test]
    fn an_independent_pools_flags_are_checked() {
        let net = Network::Mainnet;
        let (pool, fee) = (kstd(net, 1), kstd(net, 2));
        let ind = PoolMode::Independent;
        let terms =
            |pairs: &[(&str, &str)]| independent_terms(&flags(pairs), net, ind, Some(&pool));
        assert!(terms(&[]).unwrap_err().contains("--fee-address"));
        assert_eq!(
            terms(&[("fee-address", &fee)]).unwrap(),
            Some(Independent {
                fee_bp: 0,
                fee_address: fee.clone()
            })
        );
        assert_eq!(
            terms(&[("fee-address", &fee), ("fee-bp", "1000")])
                .unwrap()
                .unwrap()
                .fee_bp,
            1_000
        );
        assert!(terms(&[("fee-address", &fee), ("fee-bp", "1001")]).is_err());
        assert!(terms(&[("fee-address", &fee), ("fee-bp", "-1")]).is_err());
        assert!(terms(&[("fee-address", &pool)])
            .unwrap_err()
            .contains("must not be the pool's own"));
        let testnet_fee = kstd(Network::Testnet, 2);
        assert!(terms(&[("fee-address", &testnet_fee)]).is_err());
        assert!(terms(&[("fee-address", &fee), ("dev-address", "x")]).is_err());
        // Review of 445b87e, L4: `plan` passes the pool's `--address`, and
        // without one an independent pool's terms are refused rather than
        // left unchecked against it.
        let without = independent_terms(&flags(&[("fee-address", &fee)]), net, ind, None);
        assert!(without.unwrap_err().contains("--address"));
        // The official pool takes none of them.
        let off = |pairs: &[(&str, &str)]| {
            independent_terms(&flags(pairs), net, PoolMode::Official, Some(&pool))
        };
        assert_eq!(off(&[]), Ok(None));
        for flag in INDEPENDENT_FLAGS {
            assert!(off(&[(flag, "x")]).is_err(), "{flag}");
        }
    }

    /// Review of 445b87e, L4: a parent fee address is compared with the
    /// pool's own as the script it pays, so the same address in capitals
    /// or with spaces around it is still refused.
    #[test]
    fn a_parent_fee_address_is_never_the_pools_own_however_written() {
        let net = Network::Testnet;
        let own = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
        let other = "tb1qrp33g0q5c5txsp9arysrx4k6zdkfs4nce4xj0gdcccefvpysxf3q0sl5k7";
        let check = |pairs: &[(&str, &str)]| check_parent_fee_addresses(&flags(pairs), net);
        assert_eq!(check(&[]), Ok(()));
        assert_eq!(
            check(&[("btc-address", own), ("btc-fee-address", other)]),
            Ok(())
        );
        let upper = own.to_uppercase();
        let spaced = format!(" {own} ");
        for same in [own, upper.as_str(), spaced.as_str()] {
            let refused = check(&[("btc-address", own), ("btc-fee-address", same)]).unwrap_err();
            assert!(
                refused.contains("must not be the pool's own"),
                "{same}: {refused}"
            );
        }
        assert!(check(&[("btc-fee-address", "not an address")]).is_err());
        assert!(check(&[("btc-address", "nope"), ("btc-fee-address", other)]).is_err());
    }
}
