//! `kstd-cli`: sends one RPC call to a local `kstd-node` and prints the reply.
//!
//! ```text
//! kstd-cli getblockchaininfo
//! kstd-cli generatetoaddress 10 rkstd1...
//! kstd-cli --snippet getreleasecheckpoint 20160
//! ```

use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::Parser;
use keystead_consensus::Network;
use keystead_miner::node_dir::{default_node_dir, legacy_node_dir};
use keystead_node::COOKIE_FILE;
use serde_json::{json, Value};

#[derive(Parser)]
#[command(name = "kstd-cli", about = "Keystead node RPC client")]
struct Args {
    #[arg(long, default_value = "regtest")]
    network: String,
    /// Data directory of the node to talk to. Defaults to the node's own
    /// default: this account's application data folder (see kstd-node --help).
    #[arg(long)]
    datadir: Option<PathBuf>,
    #[arg(long)]
    rpc_port: Option<u16>,
    /// With getreleasecheckpoint: print only its params.rs snippet, as
    /// plain text ready to paste.
    #[arg(long)]
    snippet: bool,
    method: String,
    /// Numbers, true/false and JSON are passed as such; anything else as text.
    params: Vec<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let network = Network::from_name(&args.network)
        .with_context(|| format!("unknown network `{}`", args.network))?;
    let defaulted = args.datadir.is_none();
    let datadir = match args.datadir {
        Some(dir) => dir,
        None => default_node_dir(network.name()).context(
            "no home or application data folder for this account; give the node's with --datadir",
        )?,
    };
    let cookie = datadir.join(COOKIE_FILE);
    let token = fs::read_to_string(&cookie).with_context(|| {
        // A node still run on the folder used before ADR 0086.
        let legacy = legacy_node_dir(network.name());
        let hint = if defaulted && legacy.join(COOKIE_FILE).is_file() {
            format!(
                "; a node is using {}: add --datadir {}",
                legacy.display(),
                legacy.display()
            )
        } else {
            String::new()
        };
        format!(
            "reading {} (is the node running with this data directory?){hint}",
            cookie.display()
        )
    })?;
    let port = args.rpc_port.unwrap_or(network.params().default_rpc_port);

    let params: Vec<Value> = args
        .params
        .iter()
        .map(|p| serde_json::from_str(p).unwrap_or_else(|_| Value::String(p.clone())))
        .collect();
    let body = json!({"method": args.method, "params": params}).to_string();

    let response = ureq::post(&format!("http://127.0.0.1:{port}/"))
        .set("Authorization", &format!("Bearer {}", token.trim()))
        .send_string(&body);
    let text = match response {
        Ok(r) => r.into_string()?,
        // The node answers errors with a JSON body too.
        Err(ureq::Error::Status(_, r)) => r.into_string()?,
        Err(e) => bail!("could not reach the node on port {port}: {e}"),
    };
    let reply: Value = serde_json::from_str(&text).context("node sent a malformed reply")?;
    if !reply["error"].is_null() {
        bail!(
            "{}",
            reply["error"]["message"]
                .as_str()
                .unwrap_or("unknown error")
        );
    }
    if args.snippet {
        let Some(snippet) = reply["result"]["rust_snippet"].as_str() else {
            bail!("--snippet works only with getreleasecheckpoint");
        };
        print!("{snippet}");
        return Ok(());
    }
    println!("{}", serde_json::to_string_pretty(&reply["result"])?);
    Ok(())
}
