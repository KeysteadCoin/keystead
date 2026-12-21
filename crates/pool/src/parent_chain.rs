//! Real parents for the ASIC lanes (docs/plans/asic-lanes.md, part B):
//! SHA-256d merge-mined under **BTC testnet4**, Scrypt under **LTC testnet**.
//! The pool asks the parent's own node (`bitcoind -testnet4`, `litecoind
//! -testnet`, on this machine) for a block template, builds the parent
//! coinbase around KSTD's commitment ([`crate::parent`]), and when a share
//! meets the parent's target, hands the whole parent block back. A share
//! can make a KSTD block, a parent block, both or neither; each goes to its
//! own chain, and a parent block is never withheld (merged-mining-pool.md §2.4).
//!
//! Consensus is not changed: KSTD's `auxpow.rs` sees only the parent
//! coinbase (without witness), its branch and the 80-byte header, the same
//! as with a standalone parent. The parent chain's own rules are its node's
//! to check; a mistake here loses a parent block, never a KSTD one.
//!
//! Litecoin's MWEB (read from Litecoin Core's source, plan notes):
//! `getblocktemplate` needs the `mweb` rule; the HogEx transaction comes in
//! `transactions` (last); a block with it ends with `0x01` and the
//! template's `mweb` bytes.
//!
//! The parent node is another program's answer, and is checked as hostile
//! input: replies are bounded, every field is typed and range-checked, and
//! a template the pool can't use is refused (the lane then falls back to a
//! standalone parent; KSTD is never dropped, merged-mining-pool.md §4).

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use keystead_common::Hash256;
use primitive_types::U256;
use serde_json::{json, Value};

use crate::parent::{
    coinbase_branch, script_head, split_coinbase, ChainTree, Output, ParentWork, POOL_TAG,
};

/// Whether a scanned coin is a coinbase. The scan's own `coinbase` field
/// when it has one (Bitcoin Core); without it (Litecoin Core 0.21), a coin
/// old enough to be mature either way needs no answer, and a younger one
/// is asked of `lookup`. A coin `lookup` can't answer for (spent since
/// the scan) is taken as a coinbase: unspendable until mature, never spent
/// too early. Treating a missing field as "not a coinbase" let the pool
/// count, and pick, block rewards that can't be spent yet.
pub fn coinbase_flag(
    field: &Value,
    height: u64,
    tip: u64,
    lookup: impl FnOnce() -> Result<Option<bool>, String>,
) -> Result<bool, String> {
    if let Some(flag) = field.as_bool() {
        return Ok(flag);
    }
    if (tip + 1).saturating_sub(height) >= crate::parent_ledger::PARENT_COINBASE_MATURITY {
        return Ok(false);
    }
    Ok(lookup()?.unwrap_or(true))
}

/// Largest reply read from a parent node: a full template is a few MB of
/// hex for a 4 MB block, with room.
const MAX_REPLY: u64 = 32 * 1024 * 1024;
/// Most transactions a template may carry (a 4 MB block of the smallest
/// transactions is about 40,000).
pub const MAX_TEMPLATE_TXS: usize = 50_000;
/// Most bytes of transactions (and MWEB data) a template may carry.
pub const MAX_TEMPLATE_BYTES: usize = 8 * 1024 * 1024;
/// A coinbase output script's longest (a witness commitment is 38 bytes;
/// any standard payout script is under 40).
const MAX_SCRIPT: usize = 80;

/// Which parent coin.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ParentCoin {
    /// Bitcoin testnet4 (and regtest in tests): the SHA-256d lane.
    Btc,
    /// Litecoin testnet (and regtest in tests): the Scrypt lane.
    Ltc,
}

impl ParentCoin {
    pub fn ticker(self) -> &'static str {
        match self {
            ParentCoin::Btc => "BTC",
            ParentCoin::Ltc => "LTC",
        }
    }

    /// The chain name the coin's node reports in `getblockchaininfo` on
    /// the parent network a Keystead network merge-mines with: BTC testnet4
    /// and LTC testnet for KSTD's testnet, each one's regtest for regtest.
    pub fn chain_for(self, network: keystead_consensus::Network) -> Option<&'static str> {
        use keystead_consensus::Network;
        match (self, network) {
            (_, Network::Regtest) => Some("regtest"),
            (ParentCoin::Btc, Network::Testnet) => Some("testnet4"),
            (ParentCoin::Ltc, Network::Testnet) => Some("test"),
            // No merged mining on mainnet until its review.
            (_, Network::Mainnet) => None,
        }
    }

    /// The output script `address` pays on this coin's parent network for
    /// a Keystead `network`: checked with its checksum and network, and a
    /// Keystead or another chain's address refused.
    pub fn payout_script(
        self,
        network: keystead_consensus::Network,
        address: &str,
    ) -> Result<Vec<u8>, String> {
        use keystead_btc::bitcoin::Network as BitcoinNetwork;
        use keystead_consensus::Network;
        match self {
            ParentCoin::Btc => {
                // testnet4 shares testnet's address prefixes.
                let net = match network {
                    Network::Regtest => BitcoinNetwork::Regtest,
                    Network::Testnet => BitcoinNetwork::Testnet,
                    Network::Mainnet => return Err("no merged mining on mainnet yet".into()),
                };
                keystead_btc::parse_address(address, net)
                    .map(|a| a.script_pubkey().to_bytes())
                    .map_err(|e| e.to_string())
            }
            ParentCoin::Ltc => {
                if network == Network::Mainnet {
                    return Err("no merged mining on mainnet yet".into());
                }
                keystead_btc::parse_ltc_address(
                    address,
                    keystead_btc::LitecoinNetwork::for_keystead(network),
                )
                .map(|s| s.to_bytes())
                .map_err(|e| e.to_string())
            }
        }
    }

    /// The coin for a lane's algorithm: SHA-256d under BTC, Scrypt under LTC.
    pub fn for_algo(algo: u8) -> Option<ParentCoin> {
        match algo {
            keystead_consensus::multi::SHA256D => Some(ParentCoin::Btc),
            keystead_consensus::multi::SCRYPT => Some(ParentCoin::Ltc),
            _ => None,
        }
    }

    /// `getblocktemplate`'s rules: Litecoin refuses a call without `mweb`.
    fn rules(self) -> Value {
        match self {
            ParentCoin::Btc => json!(["segwit"]),
            ParentCoin::Ltc => json!(["segwit", "mweb"]),
        }
    }
}

/// How the pool logs in to a parent node: its cookie file (read again for
/// each call, since the node writes a new one each start), or a fixed user
/// and password.
#[derive(Clone, Debug)]
pub enum ParentAuth {
    Cookie(PathBuf),
    UserPass(String, String),
}

/// A parent node's JSON-RPC on this machine.
pub struct ParentRpc {
    pub coin: ParentCoin,
    url: String,
    auth: ParentAuth,
    agent: ureq::Agent,
}

/// A parent block template, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentTemplate {
    pub coin: ParentCoin,
    pub height: u64,
    pub version: u32,
    /// The previous block's hash as it sits in the header.
    pub prev_hash: [u8; 32],
    pub bits: u32,
    pub target: U256,
    pub curtime: u32,
    pub mintime: u32,
    /// What the coinbase may pay: subsidy plus fees, in the coin's base
    /// units.
    pub coinbase_value: u64,
    /// The template's transactions in order: their bytes (with witness) and
    /// txids (as the Merkle tree takes them).
    pub txs: Vec<(Vec<u8>, Hash256)>,
    /// The witness commitment output's script, when the block has one.
    pub witness_commitment: Option<Vec<u8>>,
    /// Litecoin's MWEB block, when the template has one.
    pub mweb: Option<Vec<u8>>,
}

fn hex_bytes(v: &Value, what: &str, max: usize) -> Result<Vec<u8>, String> {
    let s = v
        .as_str()
        .ok_or_else(|| format!("the template's {what} is missing"))?;
    if s.len() > max * 2 {
        return Err(format!("the template's {what} is too long"));
    }
    hex::decode(s).map_err(|_| format!("the template's {what} isn't hex"))
}

/// A hash as RPC shows it (byte-reversed), as the header and Merkle tree
/// hold it.
fn rpc_hash(v: &Value, what: &str) -> Result<[u8; 32], String> {
    let mut b: [u8; 32] = hex_bytes(v, what, 32)?
        .try_into()
        .map_err(|_| format!("the template's {what} isn't 32 bytes"))?;
    b.reverse();
    Ok(b)
}

fn u32_field(v: &Value, what: &str) -> Result<u32, String> {
    v.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| format!("the template's {what} is missing or out of range"))
}

impl ParentTemplate {
    /// Reads `getblocktemplate`'s result for `coin`.
    pub fn from_json(coin: ParentCoin, v: &Value) -> Result<ParentTemplate, String> {
        let bits_text = v["bits"]
            .as_str()
            .filter(|s| s.len() == 8)
            .ok_or("the template's bits are missing")?;
        let bits =
            u32::from_str_radix(bits_text, 16).map_err(|_| "the template's bits aren't hex")?;
        let target_bytes = hex_bytes(&v["target"], "target", 32)?;
        if target_bytes.len() != 32 {
            return Err("the template's target isn't 32 bytes".into());
        }
        let target = U256::from_big_endian(&target_bytes);
        if target.is_zero() {
            return Err("the template's target is zero".into());
        }
        let list = v["transactions"]
            .as_array()
            .ok_or("the template has no transaction list")?;
        if list.len() > MAX_TEMPLATE_TXS {
            return Err("the template has too many transactions".into());
        }
        let mut txs = Vec::with_capacity(list.len());
        let mut total = 0usize;
        for t in list {
            let data = hex_bytes(&t["data"], "transaction", MAX_TEMPLATE_BYTES)?;
            total = total.saturating_add(data.len());
            if total > MAX_TEMPLATE_BYTES {
                return Err("the template's transactions are too large".into());
            }
            txs.push((data, Hash256(rpc_hash(&t["txid"], "txid")?)));
        }
        let witness_commitment = match &v["default_witness_commitment"] {
            Value::Null => None,
            c => {
                let script = hex_bytes(c, "witness commitment", MAX_SCRIPT)?;
                // OP_RETURN, a 36-byte push, then aa21a9ed (BIP141).
                if script.len() < 38 || script[..6] != [0x6a, 0x24, 0xaa, 0x21, 0xa9, 0xed] {
                    return Err("the template's witness commitment isn't BIP141's".into());
                }
                Some(script)
            }
        };
        let mweb = match &v["mweb"] {
            Value::Null => None,
            m if coin == ParentCoin::Ltc => {
                let bytes = hex_bytes(m, "MWEB block", MAX_TEMPLATE_BYTES)?;
                if total.saturating_add(bytes.len()) > MAX_TEMPLATE_BYTES {
                    return Err("the template's MWEB block is too large".into());
                }
                Some(bytes)
            }
            _ => return Err("a Bitcoin template with MWEB data".into()),
        };
        let version = v["version"]
            .as_i64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("the template's version is missing or out of range")?;
        let curtime = u32_field(&v["curtime"], "time")?;
        Ok(ParentTemplate {
            coin,
            height: v["height"]
                .as_u64()
                .filter(|h| *h > 0)
                .ok_or("the template's height is missing")?,
            version,
            prev_hash: rpc_hash(&v["previousblockhash"], "previous block")?,
            bits,
            target,
            curtime,
            mintime: v["mintime"]
                .as_u64()
                .map_or(Ok(curtime), |_| u32_field(&v["mintime"], "mintime"))?,
            coinbase_value: v["coinbasevalue"]
                .as_u64()
                .ok_or("the template's coinbase value is missing")?,
            txs,
            witness_commitment,
            mweb,
        })
    }

    /// The work for this template: a coinbase paying `payout` (the pool's
    /// address on this chain) all of `coinbasevalue`, with the witness
    /// commitment if the block needs one, and KSTD's commitment in its
    /// script after the BIP34 height.
    pub fn work(&self, tree: &ChainTree, payout: &[u8]) -> Result<ParentWork, String> {
        if payout.is_empty() || payout.len() > MAX_SCRIPT {
            return Err("the pool's payout script on the parent chain is malformed".into());
        }
        let mut outputs = vec![Output {
            value: self.coinbase_value,
            script: payout.to_vec(),
        }];
        if let Some(c) = &self.witness_commitment {
            outputs.push(Output {
                value: 0,
                script: c.clone(),
            });
        }
        let (coinb1, coinb2) =
            split_coinbase(1, &script_head(self.height, tree), POOL_TAG, &outputs, 0)?;
        // The coinbase's own place is first; its hash doesn't matter for
        // its branch.
        let mut ids = Vec::with_capacity(self.txs.len() + 1);
        ids.push(Hash256::ZERO);
        ids.extend(self.txs.iter().map(|(_, id)| *id));
        Ok(ParentWork {
            version: self.version,
            prev_hash: self.prev_hash,
            bits: self.bits,
            time: self.curtime.max(self.mintime),
            coinb1,
            coinb2,
            merkle_branch: coinbase_branch(&ids),
            parent_target: Some(self.target),
        })
    }

    /// The whole parent block for a share's header and coinbase (the
    /// coinbase as the share built it, without witness), as `submitblock`
    /// takes it: the coinbase gets segwit's reserved value as its witness
    /// when the block commits to witnesses, and Litecoin's MWEB block
    /// follows the transactions when the template has one.
    pub fn block(&self, header: &[u8; 80], coinbase: &[u8]) -> Result<Vec<u8>, String> {
        if coinbase.len() < 10 {
            return Err("the coinbase is too short".into());
        }
        let mut out = header.to_vec();
        crate::parent::write_compact(&mut out, (self.txs.len() + 1) as u64);
        if self.witness_commitment.is_some() {
            let (version, rest) = coinbase.split_at(4);
            let (body, lock_time) = rest.split_at(rest.len() - 4);
            out.extend_from_slice(version);
            out.extend_from_slice(&[0x00, 0x01]); // segwit marker and flag
            out.extend_from_slice(body);
            out.extend_from_slice(&[0x01, 0x20]); // one witness item, 32 bytes
            out.extend_from_slice(&[0u8; 32]); // the witness reserved value
            out.extend_from_slice(lock_time);
        } else {
            out.extend_from_slice(coinbase);
        }
        for (data, _) in &self.txs {
            out.extend_from_slice(data);
        }
        if let Some(mweb) = &self.mweb {
            out.push(0x01);
            out.extend_from_slice(mweb);
        }
        Ok(out)
    }
}

/// A coin amount as Bitcoin Core's RPC writes it (a decimal number of
/// coins with 8 places) in base units. Every amount a coin can have is far
/// inside a double's exact range, so rounding to the nearest unit is exact;
/// the result is checked to read back as the number given.
pub fn base_units(v: &Value) -> Option<u64> {
    let coins = v.as_f64()?;
    if !coins.is_finite() || !(0.0..=21_000_000_000.0).contains(&coins) {
        return None;
    }
    let units = (coins * 100_000_000.0).round();
    ((units / 100_000_000.0 - coins).abs() < 1e-9).then_some(units as u64)
}

impl ParentRpc {
    pub fn new(coin: ParentCoin, url: String, auth: ParentAuth) -> ParentRpc {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .redirects(0)
            .build();
        ParentRpc {
            coin,
            url,
            auth,
            agent,
        }
    }

    fn credentials(&self) -> Result<String, String> {
        use base64::Engine as _;
        let pair = match &self.auth {
            ParentAuth::Cookie(path) => std::fs::read_to_string(path)
                .map_err(|e| {
                    format!(
                        "couldn't read the {} node's cookie: {e}",
                        self.coin.ticker()
                    )
                })?
                .trim()
                .to_string(),
            ParentAuth::UserPass(u, p) => format!("{u}:{p}"),
        };
        Ok(base64::engine::general_purpose::STANDARD.encode(pair))
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let body = json!({"jsonrpc": "1.0", "id": "kstd-pool", "method": method, "params": params})
            .to_string();
        let response = self
            .agent
            .post(&self.url)
            .set("Authorization", &format!("Basic {}", self.credentials()?))
            .set("Content-Type", "application/json")
            .send_string(&body);
        let reader = match response {
            Ok(r) => r.into_reader(),
            // Bitcoin Core answers RPC errors with 500 and a JSON body.
            Err(ureq::Error::Status(_, r)) => r.into_reader(),
            Err(e) => {
                return Err(format!(
                    "could not reach the {} node: {e}",
                    self.coin.ticker()
                ))
            }
        };
        let mut text = String::new();
        reader
            .take(MAX_REPLY + 1)
            .read_to_string(&mut text)
            .map_err(|_| format!("could not read the {} node's reply", self.coin.ticker()))?;
        if text.len() as u64 > MAX_REPLY {
            return Err(format!(
                "the {} node's reply is too large",
                self.coin.ticker()
            ));
        }
        let reply: Value = serde_json::from_str(&text)
            .map_err(|_| format!("the {} node sent a malformed reply", self.coin.ticker()))?;
        if let Some(message) = reply["error"]["message"].as_str() {
            let message = crate::protocol::clean_text(message, 200);
            return Err(format!("the {} node said: {message}", self.coin.ticker()));
        }
        Ok(reply["result"].clone())
    }

    /// The node's chain name (`test`, `testnet4`, `regtest`, `main`) and
    /// whether it is still catching up.
    pub fn chain(&self) -> Result<(String, bool), String> {
        let info = self.call("getblockchaininfo", json!([]))?;
        let chain = info["chain"]
            .as_str()
            .ok_or("the node didn't say its chain")?
            .to_string();
        Ok((
            chain,
            info["initialblockdownload"].as_bool().unwrap_or(true),
        ))
    }

    /// The best block's hash, as RPC shows it.
    pub fn best_hash(&self) -> Result<String, String> {
        self.call("getbestblockhash", json!([]))?
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string)
            .ok_or_else(|| "the node sent a malformed hash".to_string())
    }

    pub fn template(&self) -> Result<ParentTemplate, String> {
        let v = self.call("getblocktemplate", json!([{"rules": self.coin.rules()}]))?;
        ParentTemplate::from_json(self.coin, &v)
    }

    /// Hands the node a whole block. `submitblock` answers null when it took
    /// it, or a reason.
    pub fn submit(&self, block: &[u8]) -> Result<(), String> {
        match self.call("submitblock", json!([hex::encode(block)]))? {
            Value::Null => Ok(()),
            Value::String(s) if s == "duplicate" => Ok(()),
            other => Err(format!(
                "the {} node refused the block: {}",
                self.coin.ticker(),
                crate::protocol::clean_text(&other.to_string(), 120)
            )),
        }
    }

    /// The hash of the block at `height` on the node's best chain, as RPC
    /// shows it, if any.
    pub fn hash_at(&self, height: u64) -> Result<Option<String>, String> {
        let tip = self
            .call("getblockcount", json!([]))?
            .as_u64()
            .ok_or("no height")?;
        if height > tip {
            return Ok(None);
        }
        Ok(self
            .call("getblockhash", json!([height]))?
            .as_str()
            .map(str::to_string))
    }

    /// The unspent coins paying `address` (`scantxoutset`: no wallet on the
    /// node needed), and the height they were read at.
    pub fn unspent(
        &self,
        address: &str,
    ) -> Result<(Vec<crate::parent_payout::ParentUtxo>, u64), String> {
        let reply = self.call(
            "scantxoutset",
            json!(["start", [{"desc": format!("addr({address})")}]]),
        )?;
        if reply["success"].as_bool() != Some(true) {
            return Err("the node's coin scan didn't finish".into());
        }
        let reply_tip = reply["height"]
            .as_u64()
            .ok_or("the node's coin scan has no height")?;
        let list = reply["unspents"]
            .as_array()
            .ok_or("the node's coin scan has no coin list")?;
        if list.len() > 100_000 {
            return Err("the node listed too many coins".into());
        }
        let mut coins = Vec::with_capacity(list.len());
        for u in list {
            let bad = || "the node sent a malformed coin".to_string();
            let height = u["height"].as_u64().ok_or_else(bad)?;
            // `rpc_hash` turns RPC's byte-reversed display into the bytes as
            // hashed, which is what a Txid holds.
            let txid = rpc_hash(&u["txid"], "coin's txid")?;
            let script = hex_bytes(&u["scriptPubKey"], "coin's script", MAX_SCRIPT)?;
            coins.push(crate::parent_payout::ParentUtxo {
                txid: {
                    use keystead_btc::bitcoin::hashes::Hash as _;
                    keystead_btc::bitcoin::Txid::from_byte_array(txid)
                },
                vout: u["vout"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(bad)?,
                amount: base_units(&u["amount"]).ok_or_else(bad)?,
                height,
                coinbase: coinbase_flag(&u["coinbase"], height, reply_tip, || {
                    // Litecoin Core 0.21's scan has no `coinbase` field:
                    // its `gettxout` does (confirmed coins only, as the
                    // scan lists).
                    let out = self.call("gettxout", json!([u["txid"], u["vout"], false]))?;
                    Ok(out["coinbase"].as_bool())
                })?,
                script: script.into(),
            });
        }
        Ok((coins, reply_tip))
    }

    /// Hands a signed transaction to the node; its txid as RPC shows it.
    pub fn send(&self, hex: &str) -> Result<String, String> {
        self.call("sendrawtransaction", json!([hex]))?
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string)
            .ok_or_else(|| "the node sent a malformed txid".to_string())
    }

    /// Whether `txid` (as RPC shows it) waits in the node's mempool.
    pub fn waiting(&self, txid: &str) -> Result<bool, String> {
        match self.call("getmempoolentry", json!([txid])) {
            Ok(_) => Ok(true),
            Err(e) if e.contains("not in mempool") => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Whether the coin `txid:vout` is unspent on the node's best chain
    /// (or in its mempool's view).
    pub fn coin_unspent(&self, txid: &str, vout: u32) -> Result<bool, String> {
        Ok(!self.call("gettxout", json!([txid, vout, true]))?.is_null())
    }

    /// The first of `txids` (as RPC shows them) in the last `back` blocks
    /// of the node's best chain, and its confirmations: found by reading
    /// the blocks' txid lists, so the node needs no transaction index.
    pub fn mined_in(&self, txids: &[&str], back: u64) -> Result<Option<(String, u64)>, String> {
        let tip = self.height()?;
        for depth in 1..=back.min(tip.saturating_add(1)) {
            let hash = self.call("getblockhash", json!([tip + 1 - depth]))?;
            let block = self.call("getblock", json!([hash, 1]))?;
            let list = block["tx"]
                .as_array()
                .ok_or("the node sent a block without its txids")?;
            if let Some(found) = txids
                .iter()
                .find(|t| list.iter().any(|x| x.as_str() == Some(**t)))
            {
                return Ok(Some((found.to_string(), depth)));
            }
        }
        Ok(None)
    }

    /// The node's height.
    pub fn height(&self) -> Result<u64, String> {
        self.call("getblockcount", json!([]))?
            .as_u64()
            .ok_or_else(|| "the node sent a malformed height".to_string())
    }
}

impl crate::parent_payout::PaidChain for ParentRpc {
    fn waiting(&self, txid: &str) -> Result<bool, String> {
        ParentRpc::waiting(self, txid)
    }
    fn coin_unspent(&self, txid: &str, vout: u32) -> Result<bool, String> {
        ParentRpc::coin_unspent(self, txid, vout)
    }
    fn mined(&self, txids: &[&str], back: u64) -> Result<Option<(String, u64)>, String> {
        self.mined_in(txids, back)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parent::{marker_once, pow_hash, rolled_version, VERSION_ROLLING_MASK};
    use keystead_btc::bitcoin::{self, consensus::deserialize};
    use keystead_consensus::auxpow::AUXPOW_CHAIN_ID;
    use keystead_consensus::multi::{meets_target, ByteOrder, SCRYPT, SHA256D};

    /// A plain transaction (one input, one output), its bytes and txid.
    #[test]
    fn a_coinbase_is_known_even_when_the_scan_doesnt_say() {
        let never = || -> Result<Option<bool>, String> { panic!("not asked") };
        // The scan's own field wins.
        assert!(coinbase_flag(&json!(true), 990, 1000, never).unwrap());
        assert!(!coinbase_flag(&json!(false), 990, 1000, never).unwrap());
        // No field (Litecoin Core 0.21): a coin 100 deep is mature either
        // way, so nothing is asked.
        assert!(!coinbase_flag(&Value::Null, 901, 1000, never).unwrap());
        // A younger one is asked: a block reward 11 deep is a coinbase.
        assert!(coinbase_flag(&Value::Null, 990, 1000, || Ok(Some(true))).unwrap());
        assert!(!coinbase_flag(&Value::Null, 990, 1000, || Ok(Some(false))).unwrap());
        // Gone since the scan: taken as a coinbase, so never spent early.
        assert!(coinbase_flag(&Value::Null, 990, 1000, || Ok(None)).unwrap());
        assert!(coinbase_flag(&Value::Null, 990, 1000, || Err("down".into())).is_err());
    }

    fn a_tx(n: u8) -> (Vec<u8>, Hash256) {
        let mut tx = 2u32.to_le_bytes().to_vec();
        tx.push(1);
        tx.extend_from_slice(&[n; 32]);
        tx.extend_from_slice(&0u32.to_le_bytes());
        tx.push(0);
        tx.extend_from_slice(&u32::MAX.to_le_bytes());
        tx.push(1);
        tx.extend_from_slice(&1000u64.to_le_bytes());
        tx.push(1);
        tx.push(0x51);
        tx.extend_from_slice(&0u32.to_le_bytes());
        let id = Hash256::sha256d(&tx);
        (tx, id)
    }

    /// A template as `getblocktemplate` sends it (hashes byte-reversed).
    fn gbt(
        coin: ParentCoin,
        txs: &[(Vec<u8>, Hash256)],
        witness: bool,
        mweb: Option<&str>,
    ) -> Value {
        let shown = |h: &Hash256| {
            let mut b = h.0;
            b.reverse();
            hex::encode(b)
        };
        let mut v = json!({
            "version": 0x2000_0000,
            "previousblockhash": "00000000000000000000000000000000000000000000000000000000000000aa",
            "transactions": txs.iter().map(|(d, id)| json!({"data": hex::encode(d), "txid": shown(id), "hash": shown(id)})).collect::<Vec<_>>(),
            "coinbasevalue": 5_000_000_000u64,
            "target": "7fffff0000000000000000000000000000000000000000000000000000000000",
            "mintime": 1_700_000_000u64,
            "curtime": 1_700_000_100u64,
            "bits": "207fffff",
            "height": 840_001u64,
        });
        if witness {
            // The commitment for a block whose witnesses are all empty does
            // not matter here: the parsing test checks only its shape, and
            // the block test checks the coinbase witness is there.
            v["default_witness_commitment"] = json!(
                "6a24aa21a9ede2f61c3f71d1defd3fa999dfa36953755c690689799962b48bebd836974e8cf9"
            );
        }
        if let Some(m) = mweb {
            v["mweb"] = json!(m);
        }
        let _ = coin;
        v
    }

    fn payout() -> Vec<u8> {
        // A P2WPKH script.
        let mut s = vec![0x00, 0x14];
        s.extend_from_slice(&[7; 20]);
        s
    }

    #[test]
    fn rpc_amounts_become_exact_base_units() {
        assert_eq!(base_units(&json!(50.0)), Some(5_000_000_000));
        assert_eq!(base_units(&json!(0.00000001)), Some(1));
        assert_eq!(base_units(&json!(12.34567891)), Some(1_234_567_891));
        assert_eq!(
            base_units(&json!(20_999_999.99999999)),
            Some(2_099_999_999_999_999)
        );
        assert_eq!(base_units(&json!(-1.0)), None);
        assert_eq!(base_units(&json!("1.0")), None);
    }

    #[test]
    fn a_template_reads_back_and_refuses_what_it_cant_use() {
        let txs = [a_tx(1), a_tx(2)];
        let t = ParentTemplate::from_json(ParentCoin::Btc, &gbt(ParentCoin::Btc, &txs, true, None))
            .unwrap();
        assert_eq!(t.height, 840_001);
        assert_eq!(t.bits, 0x207f_ffff);
        assert_eq!(t.prev_hash[0], 0xaa);
        assert_eq!(t.txs.len(), 2);
        assert_eq!(t.txs[0].1, txs[0].1, "txids back in Merkle order");
        assert!(t.witness_commitment.is_some());
        for (field, bad) in [
            ("bits", json!("2070")),
            ("target", json!("00")),
            ("previousblockhash", json!("zz")),
            ("default_witness_commitment", json!("6a0400000000")),
            ("height", json!(0)),
            ("coinbasevalue", Value::Null),
            ("transactions", json!("x")),
        ] {
            let mut v = gbt(ParentCoin::Btc, &txs, true, None);
            v[field] = bad;
            assert!(
                ParentTemplate::from_json(ParentCoin::Btc, &v).is_err(),
                "{field}"
            );
        }
        // MWEB data is Litecoin's only.
        assert!(ParentTemplate::from_json(
            ParentCoin::Btc,
            &gbt(ParentCoin::Btc, &txs, true, Some("00"))
        )
        .is_err());
        assert!(ParentTemplate::from_json(
            ParentCoin::Ltc,
            &gbt(ParentCoin::Ltc, &txs, true, Some("0011"))
        )
        .is_ok());
    }

    /// The parent block a share makes is a valid Bitcoin block by
    /// rust-bitcoin's own checks (Merkle root, coinbase witness), and the
    /// same share's AuxPoW is valid by consensus's.
    #[test]
    fn a_share_makes_a_bitcoin_block_and_a_kstd_proof_at_once() {
        let txs = [a_tx(1), a_tx(2), a_tx(3)];
        let t = ParentTemplate::from_json(ParentCoin::Btc, &gbt(ParentCoin::Btc, &txs, true, None))
            .unwrap();
        let leaf = Hash256::sha256d(b"a KSTD block");
        let tree = ChainTree::kstd_only(leaf);
        let work = t.work(&tree, &payout()).unwrap();
        assert_eq!(work.merkle_branch.len(), 2, "four transactions: two levels");
        let version = rolled_version(work.version, 0x0000_4000, VERSION_ROLLING_MASK).unwrap();
        let coinbase = work.coinbase(&[1, 2, 3, 4], &[0, 0, 0, 1], &[0; 4]);
        assert!(marker_once(&coinbase));
        // Regtest's easy target: a few tries.
        let header = (0u32..)
            .map(|n| work.header(&coinbase, work.time, n, version))
            .find(|h| meets_target(&pow_hash(SHA256D, h).unwrap(), ByteOrder::Little, t.target))
            .unwrap();
        let raw = t.block(&header, &coinbase).unwrap();
        let block: bitcoin::Block = deserialize(&raw).expect("a Bitcoin block");
        assert_eq!(block.txdata.len(), 4);
        assert!(
            block.check_merkle_root(),
            "the header commits to these transactions"
        );
        assert!(block.txdata[0].is_coinbase());
        assert_eq!(
            block.txdata[0].input[0].witness.len(),
            1,
            "segwit's reserved value"
        );
        assert_eq!(block.txdata[0].output[0].value.to_sat(), 5_000_000_000);
        assert_eq!(
            block.txdata[0].output[0].script_pubkey.as_bytes(),
            &payout()[..]
        );
        assert_eq!(
            block.txdata[0].output[1].value.to_sat(),
            0,
            "the witness commitment"
        );
        // The coinbase's txid is what the share hashed.
        use keystead_btc::bitcoin::hashes::Hash as _;
        assert_eq!(
            block.txdata[0].compute_txid().to_byte_array(),
            Hash256::sha256d(&coinbase).0
        );
        // And the same share is a KSTD proof, when it meets KSTD's target.
        let proof = work.auxpow(coinbase, header, &tree);
        proof
            .check(&leaf, AUXPOW_CHAIN_ID, SHA256D, t.target)
            .unwrap();
    }

    #[test]
    fn a_litecoin_block_carries_its_mweb_data_after_the_transactions() {
        let txs = [a_tx(1)];
        let t = ParentTemplate::from_json(
            ParentCoin::Ltc,
            &gbt(ParentCoin::Ltc, &txs, true, Some("c0ffee")),
        )
        .unwrap();
        let tree = ChainTree::kstd_only(Hash256::ZERO);
        let work = t.work(&tree, &payout()).unwrap();
        let coinbase = work.coinbase(&[0; 4], &[0; 4], &[0; 4]);
        let header = work.header(&coinbase, work.time, 0, work.version);
        let raw = t.block(&header, &coinbase).unwrap();
        assert!(raw.ends_with(&[0x01, 0xc0, 0xff, 0xee]));
        // Without the MWEB tail it is an ordinary block with the same root.
        let block: bitcoin::Block = deserialize(&raw[..raw.len() - 4]).unwrap();
        assert!(block.check_merkle_root());
        let _ = SCRYPT;
    }

    #[test]
    fn a_block_without_witnesses_keeps_its_coinbase_as_the_share_built_it() {
        let t = ParentTemplate::from_json(ParentCoin::Btc, &gbt(ParentCoin::Btc, &[], false, None))
            .unwrap();
        let tree = ChainTree::kstd_only(Hash256::ZERO);
        let work = t.work(&tree, &payout()).unwrap();
        assert!(work.merkle_branch.is_empty());
        let coinbase = work.coinbase(&[0; 4], &[0; 4], &[0; 4]);
        let header = work.header(&coinbase, work.time, 0, work.version);
        let raw = t.block(&header, &coinbase).unwrap();
        assert_eq!(&raw[81..], &coinbase[..]);
        let block: bitcoin::Block = deserialize(&raw).unwrap();
        assert!(block.check_merkle_root());
        assert!(block.txdata[0].input[0].witness.is_empty());
    }
}
