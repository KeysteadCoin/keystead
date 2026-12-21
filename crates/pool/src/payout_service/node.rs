//! `kstd-payout`'s view of the operator's own `kstd-node` (payout plan
//! §2.2, option A): the node methods it relies on, each reply bounded and
//! checked field by field, as `chain::RpcChain` does. The node is trusted
//! as a pool trusts its own daemon, but a malformed reply refuses the call
//! rather than being guessed at.

use std::time::Duration;

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::{Block, OutPoint, Tx};
use serde_json::{json, Value};
use zeroize::Zeroizing;

/// The largest node reply read: a whole block in hex (`getblock`, up to
/// 2 MB), or the coin list of a busy pool's address (about 200 bytes a
/// coin: some 160,000 coins; review M5).
const MAX_REPLY: u64 = 32 * 1024 * 1024;

/// A call to the node failed: unreachable, refused, or a malformed reply.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NodeError(pub String);

fn bad(what: &str) -> NodeError {
    NodeError(format!("the node sent a malformed {what}"))
}

/// One coin of the service's address, as `listunspent` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeCoin {
    pub outpoint: OutPoint,
    pub amount: u64,
    /// The height of the block that made it.
    pub height: u64,
    pub coinbase: bool,
    /// `pay`, `stake`, `unbonding`, `data`, `extension`: only `pay` coins
    /// are ever spent (plan §2.7).
    pub kind: String,
    /// Matured (a coinbase) and spendable now, per the node.
    pub spendable: bool,
}

/// A block as the follower needs it.
#[derive(Clone, Debug)]
pub struct NodeBlock {
    pub hash: Hash256,
    pub height: u64,
    pub time: u64,
    /// The next block's votes cancelled this block's transactions.
    pub cancelled: bool,
    pub block: Block,
}

/// The node's JSON-RPC, reached with its cookie token or fixed password.
pub struct NodeClient {
    url: String,
    secret: Zeroizing<String>,
    agent: ureq::Agent,
}

impl NodeClient {
    pub fn new(url: String, secret: Zeroizing<String>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        NodeClient { url, secret, agent }
    }

    /// One call; `Ok(result)` or the node's error message.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, NodeError> {
        let body = json!({"method": method, "params": params, "id": 1}).to_string();
        let response = self
            .agent
            .post(&self.url)
            .set(
                "Authorization",
                &Zeroizing::new(format!("Bearer {}", self.secret.as_str())),
            )
            .set("Content-Type", "application/json")
            .send_string(&body);
        let reader = match response {
            Ok(r) => r.into_reader(),
            Err(ureq::Error::Status(_, r)) => r.into_reader(),
            Err(e) => return Err(NodeError(format!("could not reach the node: {e}"))),
        };
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::Read::take(reader, MAX_REPLY), &mut text)
            .map_err(|_| NodeError("could not read the node's reply".into()))?;
        let reply: Value = serde_json::from_str(&text).map_err(|_| bad("reply"))?;
        if let Some(message) = reply["error"]["message"].as_str() {
            let message = crate::protocol::clean_text(message, 200);
            return Err(NodeError(format!("the node said: {message}")));
        }
        Ok(reply["result"].clone())
    }

    /// The node's network name (`regtest`, `testnet`, `mainnet`).
    pub fn network(&self) -> Result<String, NodeError> {
        self.call("getblockchaininfo", json!([]))?["network"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| bad("network name"))
    }

    /// The highest block a finality checkpoint covers, if finality is on.
    pub fn final_height(&self) -> Result<Option<u64>, NodeError> {
        Ok(self.call("getblockchaininfo", json!([]))?["final_height"].as_u64())
    }

    pub fn block_count(&self) -> Result<u64, NodeError> {
        self.call("getblockcount", json!([]))?
            .as_u64()
            .ok_or_else(|| bad("height"))
    }

    /// The active chain's block at `height`, or `None` past the tip.
    pub fn block_hash(&self, height: u64) -> Result<Option<Hash256>, NodeError> {
        match self.call("getblockhash", json!([height])) {
            Ok(v) => hash_of(&v).map(Some),
            Err(e) if e.0.contains("beyond the chain tip") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The block `hash`, decoded, with its height, time and whether its
    /// transactions were cancelled. Refused unless the decoded block hashes
    /// to `hash` and sits on the active chain.
    pub fn block(&self, hash: &Hash256) -> Result<NodeBlock, NodeError> {
        let v = self.call("getblock", json!([hash.to_string()]))?;
        let bytes = hex::decode(v["hex"].as_str().ok_or_else(|| bad("block"))?)
            .map_err(|_| bad("block"))?;
        let block = Block::from_bytes(&bytes).map_err(|_| bad("block"))?;
        if block.id() != *hash || hash_of(&v["hash"])? != *hash {
            return Err(bad("block (its hash doesn't match)"));
        }
        Ok(NodeBlock {
            hash: *hash,
            height: v["height"].as_u64().ok_or_else(|| bad("block height"))?,
            time: block.header.time,
            cancelled: v["transactions_cancelled"]
                .as_bool()
                .ok_or_else(|| bad("block"))?,
            block,
        })
    }

    /// The coins of `address`.
    pub fn unspent(&self, address: &str) -> Result<Vec<NodeCoin>, NodeError> {
        let reply = self.call("listunspent", json!([address]))?;
        let list = reply.as_array().ok_or_else(|| bad("coin list"))?;
        list.iter()
            .map(|c| {
                Ok(NodeCoin {
                    outpoint: OutPoint {
                        txid: hash_of(&c["txid"])?,
                        vout: c["vout"]
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(|| bad("coin"))?,
                    },
                    amount: c["amount_units"].as_u64().ok_or_else(|| bad("coin"))?,
                    height: c["height"].as_u64().ok_or_else(|| bad("coin"))?,
                    coinbase: c["coinbase"].as_bool().ok_or_else(|| bad("coin"))?,
                    kind: c["kind"].as_str().ok_or_else(|| bad("coin"))?.to_string(),
                    spendable: c["spendable"].as_bool().ok_or_else(|| bad("coin"))?,
                })
            })
            .collect()
    }

    /// Whether `outpoint` is unspent on the node's chain.
    pub fn is_unspent(&self, outpoint: &OutPoint) -> Result<bool, NodeError> {
        Ok(!self
            .call(
                "gettxout",
                json!([outpoint.txid.to_string(), outpoint.vout]),
            )?
            .is_null())
    }

    /// Whether `txid` waits in the node's mempool.
    pub fn in_mempool(&self, txid: &Hash256) -> Result<bool, NodeError> {
        Ok(!self
            .call("getmempoolentry", json!([txid.to_string()]))?
            .is_null())
    }

    /// Hands a signed transaction to the node; its txid.
    pub fn send(&self, tx: &Tx) -> Result<Hash256, NodeError> {
        hash_of(&self.call("sendrawtransaction", json!([hex::encode(tx.to_bytes())]))?)
    }
}

fn hash_of(v: &Value) -> Result<Hash256, NodeError> {
    v.as_str()
        .and_then(|s| s.parse::<Hash256>().ok())
        .ok_or_else(|| bad("hash"))
}
