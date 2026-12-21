//! The pool's view of the KSTD chain: block templates paying the pool, the
//! tip, submitting blocks, and which block a height holds (for maturity and
//! orphans). [`RpcChain`] asks a `kstd-node` over its JSON-RPC, as the
//! miner does; tests use fakes. Every reply is the node's word and is
//! checked: a template must decode as a block, a hash be 64 hex characters.

use std::time::Duration;

use keystead_common::{Decode, Encode, Hash256};
use keystead_consensus::auxpow::{AuxPow, AUXPOW_CHAIN_ID};
use keystead_consensus::{multi, Block};
use serde_json::{json, Value};

use crate::ledger::ChainView;

/// Templates, the tip and submitting blocks, as the server needs them.
pub trait PoolChain: Send + Sync {
    /// The best block's hash and height.
    fn tip(&self) -> Result<(Hash256, u64), String>;
    /// A block of algorithm `algo` paying `address`, and its height.
    fn template(&self, address: &str, algo: u8) -> Result<(Block, u64), String>;
    fn submit(&self, block: &Block) -> Result<(), String>;
    /// The hash of the block at `height` on the best chain, if any.
    fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String>;
    /// Whether the stakers cancelled the block's transactions (ADR 0008).
    fn voided(&self, hash: &Hash256) -> Result<bool, String>;
    /// A merged-mining block of algorithm `algo` (SHA-256d or Scrypt)
    /// paying `address`, kept by the node until its proof comes back (the
    /// node's `createauxblock`; docs/plans/asic-lanes.md).
    fn aux_template(&self, address: &str, algo: u8) -> Result<AuxTemplate, String> {
        let _ = (address, algo);
        Err("this chain offers no merged mining".into())
    }
    /// Hands the node the proof for the merged-mining block `leaf`
    /// (`submitauxblock`).
    fn aux_submit(&self, leaf: &Hash256, proof: &AuxPow) -> Result<(), String> {
        let _ = (leaf, proof);
        Err("this chain offers no merged mining".into())
    }
}

/// A merged-mining block on offer: its hash (the chain tree's leaf, as
/// SHA256d produces it), the block it builds on, its height and target,
/// and what it pays the pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuxTemplate {
    pub leaf: Hash256,
    pub prev: Hash256,
    pub height: u64,
    pub bits: u32,
    pub reward: u64,
}

/// A hash in Namecoin's display order (byte-reversed), as `createauxblock`
/// sends it, back to the bytes as SHA256d produced them.
fn reversed_hash(v: &Value) -> Result<Hash256, String> {
    let mut bytes: [u8; 32] = v
        .as_str()
        .filter(|s| s.len() == 64)
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or("the node sent a malformed merged-mining hash")?;
    bytes.reverse();
    Ok(Hash256(bytes))
}

/// Any pool chain is a ledger's view of the chain.
pub struct View<'a>(pub &'a dyn PoolChain);

impl ChainView for View<'_> {
    fn height(&self) -> Result<u64, String> {
        Ok(self.0.tip()?.1)
    }
    fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String> {
        self.0.hash_at(height)
    }
    fn voided(&self, hash: &Hash256) -> Result<bool, String> {
        self.0.voided(hash)
    }
}

/// The longest node reply read: a template is far smaller.
const MAX_REPLY: u64 = 8 * 1024 * 1024;

/// A `kstd-node` reached over its JSON-RPC.
pub struct RpcChain {
    url: String,
    token: String,
    agent: ureq::Agent,
}

impl RpcChain {
    pub fn new(url: String, token: String) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        RpcChain { url, token, agent }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({"method": method, "params": params}).to_string();
        let response = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_string(&body);
        let reader = match response {
            Ok(r) => r.into_reader(),
            Err(ureq::Error::Status(_, r)) => r.into_reader(),
            Err(e) => return Err(format!("could not reach the node: {e}")),
        };
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::Read::take(reader, MAX_REPLY), &mut text)
            .map_err(|_| "could not read the node's reply".to_string())?;
        let reply: Value = serde_json::from_str(&text)
            .map_err(|_| "the node sent a malformed reply".to_string())?;
        if let Some(message) = reply["error"]["message"].as_str() {
            let message = crate::protocol::clean_text(message, 200);
            return Err(format!("the node said: {message}"));
        }
        Ok(reply["result"].clone())
    }

    /// The node's network name (`regtest`, `testnet`, `mainnet`).
    pub fn network(&self) -> Result<String, String> {
        self.call("getblockchaininfo", json!([]))?["network"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "the node didn't say its network".to_string())
    }

    /// The coins of `address` (`listunspent`), as payouts spend them: only
    /// plain payments that have matured count as spendable. Hostile input:
    /// every field is checked, and anything malformed refuses the lot.
    pub fn unspent(&self, address: &str) -> Result<Vec<crate::payout::Coin>, String> {
        let reply = self.call("listunspent", json!([address]))?;
        let list = reply
            .as_array()
            .ok_or("the node's coin list isn't a list")?;
        list.iter()
            .map(|c| {
                let bad = || "the node sent a malformed coin".to_string();
                Ok(crate::payout::Coin {
                    outpoint: keystead_consensus::OutPoint {
                        txid: hash_of(&c["txid"])?,
                        vout: c["vout"]
                            .as_u64()
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(bad)?,
                    },
                    amount: c["amount_units"].as_u64().ok_or_else(bad)?,
                    spendable: c["spendable"].as_bool().ok_or_else(bad)?
                        && c["kind"].as_str() == Some("pay"),
                })
            })
            .collect()
    }

    /// Whether `txid` waits in the node's mempool (`getmempoolentry`).
    pub fn in_mempool(&self, txid: &Hash256) -> Result<bool, String> {
        Ok(!self
            .call("getmempoolentry", json!([txid.to_string()]))?
            .is_null())
    }

    /// Whether `outpoint` is unspent on the node's chain (`gettxout`).
    pub fn unspent_coin(&self, outpoint: &keystead_consensus::OutPoint) -> Result<bool, String> {
        Ok(!self
            .call(
                "gettxout",
                json!([outpoint.txid.to_string(), outpoint.vout]),
            )?
            .is_null())
    }

    /// Hands a signed transaction to the node (`sendrawtransaction`).
    pub fn send(&self, tx: &keystead_consensus::Tx) -> Result<Hash256, String> {
        hash_of(&self.call("sendrawtransaction", json!([hex::encode(tx.to_bytes())]))?)
    }
}

fn hash_of(v: &Value) -> Result<Hash256, String> {
    v.as_str()
        .and_then(|s| s.parse::<Hash256>().ok())
        .ok_or_else(|| "the node sent a malformed hash".to_string())
}

impl PoolChain for RpcChain {
    fn tip(&self) -> Result<(Hash256, u64), String> {
        let hash = hash_of(&self.call("getbestblockhash", json!([]))?)?;
        let height = self
            .call("getblockcount", json!([]))?
            .as_u64()
            .ok_or("the node sent a malformed height")?;
        Ok((hash, height))
    }

    fn template(&self, address: &str, algo: u8) -> Result<(Block, u64), String> {
        let name = multi::algo_name(algo).ok_or("unknown algorithm")?;
        let reply = self.call("getblocktemplate", json!([address, name]))?;
        let bytes = reply["hex"]
            .as_str()
            .and_then(|h| hex::decode(h).ok())
            .ok_or("the node sent a malformed template")?;
        let block = Block::from_bytes(&bytes).map_err(|_| "the node sent a malformed template")?;
        if block.header.algo != algo {
            return Err("the node sent a template of another algorithm".into());
        }
        let height = reply["height"]
            .as_u64()
            .ok_or("the node sent a template without its height")?;
        Ok((block, height))
    }

    fn submit(&self, block: &Block) -> Result<(), String> {
        self.call("submitblock", json!([hex::encode(block.to_bytes())]))
            .map(|_| ())
    }

    fn hash_at(&self, height: u64) -> Result<Option<Hash256>, String> {
        match self.call("getblockhash", json!([height])) {
            Ok(v) => hash_of(&v).map(Some),
            // Past the tip: the node refuses the height.
            Err(e) if e.contains("beyond the chain tip") => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn voided(&self, hash: &Hash256) -> Result<bool, String> {
        self.call("getblock", json!([hash.to_string()]))?["transactions_cancelled"]
            .as_bool()
            .ok_or_else(|| "the node didn't say whether the block was cancelled".into())
    }

    fn aux_template(&self, address: &str, algo: u8) -> Result<AuxTemplate, String> {
        let name = match algo {
            multi::SHA256D => "sha256d",
            multi::SCRYPT => "scrypt",
            _ => return Err("merged mining is for SHA-256d and Scrypt only".into()),
        };
        let reply = self.call("createauxblock", json!([address, name]))?;
        let bad = |what: &str| format!("the node sent a merged-mining block without {what}");
        if reply["algo"].as_str() != Some(name) {
            return Err("the node sent a merged-mining block of another algorithm".into());
        }
        if reply["chainid"].as_u64() != Some(u64::from(AUXPOW_CHAIN_ID)) {
            return Err("the node sent a merged-mining block of another chain".into());
        }
        let bits = reply["bits"]
            .as_str()
            .filter(|s| s.len() == 8)
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .ok_or_else(|| bad("its bits"))?;
        Ok(AuxTemplate {
            leaf: reversed_hash(&reply["hash"])?,
            prev: reversed_hash(&reply["previousblockhash"])?,
            height: reply["height"].as_u64().ok_or_else(|| bad("its height"))?,
            bits,
            reward: reply["coinbasevalue"]
                .as_u64()
                .ok_or_else(|| bad("its value"))?,
        })
    }

    fn aux_submit(&self, leaf: &Hash256, proof: &AuxPow) -> Result<(), String> {
        let mut shown = leaf.0;
        shown.reverse();
        let reply = self.call(
            "submitauxblock",
            json!([hex::encode(shown), hex::encode(proof.to_namecoin())]),
        )?;
        if reply == json!(true) {
            Ok(())
        } else {
            Err("the node didn't take the merged-mining block".into())
        }
    }
}
