//! The node, over its existing RPC: what the scanner reads (M2) and, from
//! M3, where withdrawals are sent. The node holds no keys; this only reads
//! chain data from it and hands it signed transactions.
//!
//! Behind [`NodeApi`] so the crediting rules can be tested against a
//! scripted node as well as a real one.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use keystead_common::{Decode, Hash256};
use keystead_consensus::{Block, LockHash, OutPoint, Tx};
use serde_json::{json, Value};
use zeroize::Zeroizing;

/// The node answered, and refused (as opposed to not being reached, or
/// answering garbage): what a withdrawal's fate turns on, so it is a type,
/// not a wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRefused {
    pub method: String,
    pub message: String,
}

impl std::fmt::Display for NodeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the node refused {}: {}", self.method, self.message)
    }
}

impl std::error::Error for NodeRefused {}

/// What `getblockchaininfo` says, as the scanner uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainInfo {
    pub network: String,
    pub height: u64,
    pub best_block_hash: Hash256,
    /// The node's final checkpoint's height; `None` when it can't say.
    pub final_height: Option<u64>,
    /// Whether the node has the work the release expects (still syncing
    /// when false).
    pub synced: bool,
    pub warnings: Vec<String>,
    /// The node's whole answer, passed on by `getblockchaininfo`.
    pub raw: Value,
}

/// One block, as the scanner reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockData {
    pub hash: Hash256,
    /// The block before it (the header's `prev_hash`): the scanner checks
    /// each block follows the last one it read.
    pub prev: Hash256,
    pub height: u64,
    /// The header's time (Unix seconds).
    pub time: u64,
    pub txs: Vec<Tx>,
    /// The next block's stake votes cancelled this block's transactions
    /// (they didn't happen). Known only once that block exists, and can
    /// change with it until this one is final.
    pub cancelled: bool,
}

pub trait NodeApi {
    fn info(&self) -> Result<ChainInfo>;
    /// The active chain's block at `height`, if the chain is that long.
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>>;
    fn block(&self, hash: &Hash256) -> Result<BlockData>;
    /// Hands a signed transaction to the node (M3); its id.
    fn send_raw(&self, tx: &Tx) -> Result<Hash256>;
    /// An unspent coin as the node sees it: its amount and lock; `None` if
    /// spent or unknown.
    fn txout(&self, outpoint: &OutPoint) -> Result<Option<(u64, LockHash)>>;
    /// Whether a transaction is waiting in the node's mempool.
    fn in_mempool(&self, txid: &Hash256) -> Result<bool>;
}

/// How the adapter proves itself to the node.
pub enum NodeAuth {
    /// The node's `.cookie`, read again for each call: it changes whenever
    /// the node restarts.
    Cookie(PathBuf),
    /// A fixed password (`kstd-node --rpc-password-file`).
    Password(Zeroizing<String>),
}

/// The node's RPC on 127.0.0.1.
pub struct RpcNode {
    url: String,
    auth: NodeAuth,
    agent: ureq::Agent,
}

/// A block's hex at most (the consensus block limit is far below this):
/// a reply larger than this is refused unread.
const MAX_REPLY: u64 = 64 * 1024 * 1024;

impl RpcNode {
    /// `endpoint` is `host:port`; only a loopback address is accepted, as
    /// the node only listens there and the token mustn't cross a network.
    pub fn new(endpoint: &str, auth: NodeAuth) -> Result<Self> {
        let addr: std::net::SocketAddr = endpoint.parse().with_context(|| {
            format!("--node-rpc `{endpoint}` isn't an address like 127.0.0.1:19332")
        })?;
        if !addr.ip().is_loopback() {
            bail!("--node-rpc must be on this machine (127.0.0.1 or ::1): the node's RPC token mustn't cross a network");
        }
        let agent = ureq::AgentBuilder::new()
            // Never follow a redirect: the token would go with it.
            .redirects(0)
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build();
        Ok(RpcNode {
            url: format!("http://{addr}/"),
            auth,
            agent,
        })
    }

    fn token(&self) -> Result<Zeroizing<String>> {
        match &self.auth {
            NodeAuth::Cookie(path) => Ok(Zeroizing::new(
                std::fs::read_to_string(path)
                    .context(
                        "could not read the node's cookie (--node-cookie): is the node running?",
                    )?
                    .trim()
                    .to_string(),
            )),
            NodeAuth::Password(p) => Ok(p.clone()),
        }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"method": method, "params": params}).to_string();
        let token = self.token()?;
        let response = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Bearer {}", token.as_str()))
            .send_string(&body);
        let reply = match response {
            Ok(r) => r,
            // The node answers errors with a JSON body too.
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => bail!("could not reach the node at {}: {e}", self.url),
        };
        let mut text = String::new();
        reply
            .into_reader()
            .take(MAX_REPLY + 1)
            .read_to_string(&mut text)?;
        if text.len() as u64 > MAX_REPLY {
            bail!("the node's reply to {method} is too large");
        }
        let reply: Value =
            serde_json::from_str(&text).context("the node sent a malformed reply")?;
        if !reply["error"].is_null() {
            return Err(NodeRefused {
                method: method.to_string(),
                message: reply["error"]["message"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .chars()
                    .take(500)
                    .collect(),
            }
            .into());
        }
        Ok(reply["result"].clone())
    }
}

fn hash_of(v: &Value, what: &str) -> Result<Hash256> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("the node's {what} isn't a hash"))
}

impl NodeApi for RpcNode {
    fn info(&self) -> Result<ChainInfo> {
        let v = self.call("getblockchaininfo", json!([]))?;
        Ok(ChainInfo {
            network: v["network"].as_str().unwrap_or_default().to_string(),
            height: v["height"]
                .as_u64()
                .context("getblockchaininfo has no height")?,
            best_block_hash: hash_of(&v["best_block_hash"], "best block hash")?,
            final_height: v["final_height"].as_u64(),
            synced: v["minimum_chain_work_reached"].as_bool().unwrap_or(false),
            warnings: v["warnings"]
                .as_array()
                .map(|w| {
                    w.iter()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            raw: v,
        })
    }

    fn block_hash(&self, height: u64) -> Result<Option<Hash256>> {
        match self.call("getblockhash", json!([height])) {
            Ok(v) if v.is_null() => Ok(None),
            Ok(v) => Ok(Some(hash_of(&v, "block hash")?)),
            // Past the tip, the node refuses rather than answering null.
            Err(e)
                if e.downcast_ref::<NodeRefused>()
                    .is_some_and(|r| r.message.contains("beyond the chain tip")) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn block(&self, hash: &Hash256) -> Result<BlockData> {
        let v = self.call("getblock", json!([hash.to_string()]))?;
        let bytes = hex::decode(v["hex"].as_str().context("getblock has no hex")?)
            .context("getblock's hex isn't hex")?;
        let block = Block::from_bytes(&bytes)
            .map_err(|e| anyhow::anyhow!("a block the node sent doesn't decode: {e}"))?;
        // The block must be the one asked for: its own id (ADR 0114), not
        // the node's word for it.
        if block.id() != *hash {
            bail!("the node sent a different block than {hash}");
        }
        Ok(BlockData {
            hash: *hash,
            prev: block.header.prev_hash,
            height: v["height"].as_u64().context("getblock has no height")?,
            time: block.header.time,
            txs: block.txs,
            cancelled: v["transactions_cancelled"].as_bool().unwrap_or(false),
        })
    }

    fn txout(&self, outpoint: &OutPoint) -> Result<Option<(u64, LockHash)>> {
        let v = self.call(
            "gettxout",
            json!([outpoint.txid.to_string(), outpoint.vout]),
        )?;
        if v.is_null() {
            return Ok(None);
        }
        let units = v["amount_units"]
            .as_u64()
            .context("gettxout has no amount")?;
        let address = v["address"].as_str().context("gettxout has no address")?;
        let lock = crate::addresses::parse_any(address)
            .map_err(|_| anyhow::anyhow!("gettxout's address doesn't parse"))?
            .lock;
        Ok(Some((units, lock)))
    }

    fn in_mempool(&self, txid: &Hash256) -> Result<bool> {
        Ok(!self
            .call("getmempoolentry", json!([txid.to_string()]))?
            .is_null())
    }

    fn send_raw(&self, tx: &Tx) -> Result<Hash256> {
        let v = self.call(
            "sendrawtransaction",
            json!([hex::encode(keystead_common::Encode::to_bytes(tx))]),
        )?;
        hash_of(&v, "txid")
    }
}
