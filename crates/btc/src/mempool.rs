//! Watching our own swap locks in other nodes' mempools (HTLC pinning,
//! `docs/design/htlc-pinning.md`, ADR 0117 mempool watch).
//!
//! **Why.** The light client ([`crate::watch`]) sees a transaction only
//! once it is mined. A taker who gave BTC or LTC learns the swap secret
//! from the maker's claim of its lock. A maker can broadcast that claim at
//! a low fee rate and hang a large low-fee child on it, so the taker's own
//! refund can't replace it (BIP125 rule 3), keep it unmined until its own
//! KSTD lock times out, refund the KSTD, and only then let the claim
//! confirm. The claim, and so the secret, sits in mempools all that time:
//! to block our refund it has to be relayed widely, before our refund
//! height. This module finds it there.
//!
//! **Trust.** Every source is hostile input. A reported spend is used only
//! if it spends exactly our lock's outpoint through the claim path and
//! carries a 32-byte preimage of our hash ([`revealed_secret`]). A lying
//! source can therefore only stay silent, never make us act wrongly; so a
//! spend from any single source is enough, and silence is reported as the
//! source's health ([`MempoolReport`]), never as "not spent".
//!
//! **Privacy.** Asking a public service about an outpoint tells it which
//! contract we watch, and our IP address. Only open swaps' own lock
//! outpoints are asked about, never the wallet's addresses; once one
//! source has shown the secret, no other source is asked about that lock.
//!
//! **Parsers.** [`parse_esplora_outspend`], [`parse_tx_hex`],
//! [`parse_rpc_spending_txid`], [`parse_rpc_tx_hex`] and
//! [`parse_rpc_mempool`] read untrusted bytes: bounded, never panicking,
//! fuzzed (`fuzz/fuzz_targets/btc_mempool.rs`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use bitcoin::consensus::deserialize;
use bitcoin::{OutPoint, Transaction, Txid};

use crate::htlc::{Htlc, HtlcSecret};

/// The largest transaction read from a source, in bytes: a standard
/// transaction's weight limit (400,000 weight units) can't exceed this.
pub const MAX_TX_BYTES: usize = 400_000;

/// The largest response body a source may send (transport limit): a
/// transaction in hex, or a node's mempool listing, with room for JSON.
pub const MAX_RESPONSE_BYTES: usize = 2 * MAX_TX_BYTES + 64 * 1024;

/// The most mempool transactions read from a node that can't answer
/// "what spends this outpoint" itself (Litecoin Core): it is asked for
/// each in turn, so this bounds one check's work.
pub const MAX_MEMPOOL_SCAN: usize = 5_000;

/// The longest one mempool read of a node may take (review F-4): past it
/// the node counts as not answering this time.
pub const MAX_SCAN_TIME: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MempoolError {
    #[error("the service couldn't be reached")]
    Unreachable,
    #[error("the service answered {0}")]
    Status(u16),
    #[error("the service's answer was too large")]
    TooBig,
    #[error("the service's answer couldn't be read")]
    Malformed,
    #[error("the node doesn't support that request")]
    Unsupported,
}

/// How requests reach a source: HTTPS (or plain HTTP to the user's own
/// node) in the app, a fake in tests. An implementation must time out,
/// follow no redirects, and refuse a body over [`MAX_RESPONSE_BYTES`].
pub trait MempoolTransport: Send + Sync {
    fn get(&self, url: &str) -> Result<Vec<u8>, MempoolError>;
    /// A JSON-RPC POST. `basic_auth` is `user:password`, sent as HTTP basic
    /// authentication and never logged.
    fn post_json(
        &self,
        url: &str,
        body: &[u8],
        basic_auth: Option<&str>,
    ) -> Result<Vec<u8>, MempoolError>;
}

/// One place to ask whether an outpoint is spent in a mempool.
pub trait MempoolSource: Send + Sync {
    /// What the user is told is asked (a host name, or "your own node").
    fn label(&self) -> String;
    /// A cheap request showing the source answers at all.
    fn alive(&self) -> Result<(), MempoolError>;
    /// The transaction spending `outpoint`, in the mempool or a block, if
    /// the source knows one. Unchecked: see [`revealed_secret`].
    fn spender(&self, outpoint: OutPoint) -> Result<Option<Transaction>, MempoolError>;
}

/// The secret, if `tx` spends exactly `outpoint` through `htlc`'s claim
/// path: the input's witness ends with the contract's script and holds a
/// 32-byte preimage of its hash. Anything else is `None`, whoever sent it.
pub fn revealed_secret(htlc: &Htlc, outpoint: OutPoint, tx: &Transaction) -> Option<HtlcSecret> {
    let script = htlc.witness_script().ok()?;
    let hash = htlc.params().hash;
    tx.input
        .iter()
        .filter(|input| input.previous_output == outpoint)
        .filter(|input| input.witness.last() == Some(script.as_bytes()))
        .flat_map(|input| input.witness.iter())
        .filter(|item| item.len() == 32)
        .filter_map(|item| HtlcSecret::from_slice(item).ok())
        .find(|secret| secret.hash() == hash)
}

fn json(body: &[u8]) -> Result<serde_json::Value, MempoolError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(MempoolError::TooBig);
    }
    serde_json::from_slice(body).map_err(|_| MempoolError::Malformed)
}

fn txid_of(value: &serde_json::Value) -> Result<Txid, MempoolError> {
    value
        .as_str()
        .filter(|s| s.len() == 64)
        .and_then(|s| s.parse::<Txid>().ok())
        .ok_or(MempoolError::Malformed)
}

/// Esplora's `GET /tx/:txid/outspend/:vout`: `{"spent":false}`, or
/// `{"spent":true,"txid":"…",…}`. The spender's ID, if spent.
pub fn parse_esplora_outspend(body: &[u8]) -> Result<Option<Txid>, MempoolError> {
    let v = json(body)?;
    match v.get("spent").and_then(|s| s.as_bool()) {
        Some(false) => Ok(None),
        Some(true) => v.get("txid").map(txid_of).transpose()?.map_or(
            // "Spent" with no spender named: unusable, so not an answer.
            Err(MempoolError::Malformed),
            |t| Ok(Some(t)),
        ),
        None => Err(MempoolError::Malformed),
    }
}

fn tx_from_hex(text: &str) -> Result<Transaction, MempoolError> {
    let text = text.trim();
    if text.len() > 2 * MAX_TX_BYTES {
        return Err(MempoolError::TooBig);
    }
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MempoolError::Malformed);
    }
    let bytes: Vec<u8> = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| MempoolError::Malformed)?;
    deserialize(&bytes).map_err(|_| MempoolError::Malformed)
}

/// Esplora's `GET /tx/:txid/hex`: the raw transaction as hex text.
pub fn parse_tx_hex(body: &[u8]) -> Result<Transaction, MempoolError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(MempoolError::TooBig);
    }
    let text = std::str::from_utf8(body).map_err(|_| MempoolError::Malformed)?;
    tx_from_hex(text)
}

/// A JSON-RPC reply's `result`, or the node's error. Error code -32601
/// (method not found) is [`MempoolError::Unsupported`].
fn rpc_result(body: &[u8]) -> Result<serde_json::Value, MempoolError> {
    let mut v = json(body)?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        return Err(match err.get("code").and_then(|c| c.as_i64()) {
            Some(-32601) => MempoolError::Unsupported,
            _ => MempoolError::Malformed,
        });
    }
    v.get_mut("result")
        .map(serde_json::Value::take)
        .ok_or(MempoolError::Malformed)
}

/// Bitcoin Core's `gettxspendingprevout` for one outpoint:
/// `[{"txid":…,"vout":…,"spendingtxid":…}]`, the last field only when a
/// mempool transaction spends it.
pub fn parse_rpc_spending_txid(body: &[u8]) -> Result<Option<Txid>, MempoolError> {
    let result = rpc_result(body)?;
    let first = result
        .as_array()
        .filter(|a| a.len() == 1)
        .map(|a| &a[0])
        .ok_or(MempoolError::Malformed)?;
    first.get("spendingtxid").map(txid_of).transpose()
}

/// `getrawtransaction <txid>`: the raw transaction as a hex string.
pub fn parse_rpc_tx_hex(body: &[u8]) -> Result<Transaction, MempoolError> {
    let result = rpc_result(body)?;
    tx_from_hex(result.as_str().ok_or(MempoolError::Malformed)?)
}

/// `getrawmempool`: the mempool's transaction IDs, at most
/// [`MAX_MEMPOOL_SCAN`] of them.
pub fn parse_rpc_mempool(body: &[u8]) -> Result<Vec<Txid>, MempoolError> {
    let result = rpc_result(body)?;
    let ids = result.as_array().ok_or(MempoolError::Malformed)?;
    ids.iter()
        .take(MAX_MEMPOOL_SCAN)
        .map(txid_of)
        .collect::<Result<_, _>>()
}

/// An Esplora-style HTTP API (mempool.space, blockstream.info,
/// litecoinspace.org, or the user's own electrs/esplora).
pub struct Esplora<T> {
    /// The API root without a trailing slash, e.g.
    /// `https://mempool.space/signet/api`.
    base: String,
    transport: T,
}

impl<T: MempoolTransport> Esplora<T> {
    pub fn new(base: &str, transport: T) -> Self {
        Esplora {
            base: base.trim_end_matches('/').to_string(),
            transport,
        }
    }
}

/// The host part of a URL, for telling the user what is asked.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    // Never show credentials a URL might carry.
    host.rsplit_once('@').map_or(host, |(_, h)| h).to_string()
}

impl<T: MempoolTransport> MempoolSource for Esplora<T> {
    fn label(&self) -> String {
        host_of(&self.base)
    }

    fn alive(&self) -> Result<(), MempoolError> {
        let body = self
            .transport
            .get(&format!("{}/blocks/tip/height", self.base))?;
        let text = std::str::from_utf8(&body).map_err(|_| MempoolError::Malformed)?;
        text.trim()
            .parse::<u32>()
            .map(|_| ())
            .map_err(|_| MempoolError::Malformed)
    }

    fn spender(&self, outpoint: OutPoint) -> Result<Option<Transaction>, MempoolError> {
        let body = self.transport.get(&format!(
            "{}/tx/{}/outspend/{}",
            self.base, outpoint.txid, outpoint.vout
        ))?;
        let Some(txid) = parse_esplora_outspend(&body)? else {
            return Ok(None);
        };
        let body = self
            .transport
            .get(&format!("{}/tx/{}/hex", self.base, txid))?;
        parse_tx_hex(&body).map(Some)
    }
}

/// The user's own Bitcoin or Litecoin node over JSON-RPC (Advanced mode,
/// and regtest). Bitcoin Core 24+ answers `gettxspendingprevout`; a node
/// that doesn't (Litecoin Core) has its mempool read, bounded by
/// [`MAX_MEMPOOL_SCAN`].
pub struct CoreRpc<T> {
    url: String,
    /// `user:password`, never logged or shown.
    auth: Option<String>,
    transport: T,
}

impl<T> std::fmt::Debug for CoreRpc<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreRpc")
            .field("url", &host_of(&self.url))
            .finish_non_exhaustive()
    }
}

impl<T: MempoolTransport> CoreRpc<T> {
    pub fn new(url: &str, auth: Option<String>, transport: T) -> Self {
        CoreRpc {
            url: url.to_string(),
            auth,
            transport,
        }
    }

    fn call(&self, method: &str, params: serde_json::Value) -> Result<Vec<u8>, MempoolError> {
        let body = serde_json::json!({
            "jsonrpc": "1.0",
            "id": "keystead",
            "method": method,
            "params": params,
        });
        // Serialising a `Value` built here can't fail.
        let bytes = serde_json::to_vec(&body).map_err(|_| MempoolError::Malformed)?;
        self.transport
            .post_json(&self.url, &bytes, self.auth.as_deref())
    }

    fn raw(&self, txid: Txid) -> Result<Transaction, MempoolError> {
        parse_rpc_tx_hex(&self.call("getrawtransaction", serde_json::json!([txid.to_string()]))?)
    }
}

impl<T: MempoolTransport> MempoolSource for CoreRpc<T> {
    fn label(&self) -> String {
        format!("your own node ({})", host_of(&self.url))
    }

    fn alive(&self) -> Result<(), MempoolError> {
        rpc_result(&self.call("getblockcount", serde_json::json!([]))?).map(|_| ())
    }

    fn spender(&self, outpoint: OutPoint) -> Result<Option<Transaction>, MempoolError> {
        let asked = self.call(
            "gettxspendingprevout",
            serde_json::json!([[{"txid": outpoint.txid.to_string(), "vout": outpoint.vout}]]),
        )?;
        match parse_rpc_spending_txid(&asked) {
            Ok(Some(txid)) => return self.raw(txid).map(Some),
            Ok(None) => return Ok(None),
            Err(MempoolError::Unsupported) => {}
            Err(e) => return Err(e),
        }
        // No `gettxspendingprevout`: read the mempool itself.
        let ids = parse_rpc_mempool(&self.call("getrawmempool", serde_json::json!([]))?)?;
        let began = Instant::now();
        for txid in ids {
            if began.elapsed() > MAX_SCAN_TIME {
                return Err(MempoolError::Unreachable);
            }
            // A transaction can leave the mempool between the two calls.
            let Ok(tx) = self.raw(txid) else { continue };
            if tx.input.iter().any(|i| i.previous_output == outpoint) {
                return Ok(Some(tx));
            }
        }
        Ok(None)
    }
}

/// One lock to look for: our contract and the outpoint that funds it.
#[derive(Clone, Debug)]
pub struct MempoolTarget {
    pub htlc: Htlc,
    pub outpoint: OutPoint,
}

/// What one check found.
#[derive(Debug, Default)]
pub struct MempoolReport {
    /// Each target (by index) whose secret a source showed, checked.
    pub secrets: Vec<(usize, HtlcSecret)>,
    /// Sources asked.
    pub asked: usize,
    /// Sources that answered every question put to them.
    pub answered: usize,
}

/// The sources a swap's coin is watched with. Cheap to clone, so a check
/// can run without holding the wallet's locks.
#[derive(Default, Clone)]
pub struct MempoolWatch {
    sources: Vec<Arc<dyn MempoolSource>>,
}

impl MempoolWatch {
    pub fn new(sources: Vec<Box<dyn MempoolSource>>) -> Self {
        MempoolWatch {
            sources: sources.into_iter().map(Arc::from).collect(),
        }
    }

    /// A watch with no source (regtest without a node named).
    pub const fn empty() -> Self {
        MempoolWatch {
            sources: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.sources.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    /// What is asked, in plain words for Settings.
    pub fn labels(&self) -> Vec<String> {
        self.sources.iter().map(|s| s.label()).collect()
    }

    /// How many sources answer right now.
    pub fn alive(&self) -> usize {
        self.sources.iter().filter(|s| s.alive().is_ok()).count()
    }

    /// Asks every source about every target still without a secret. A
    /// secret counts only once [`revealed_secret`] has checked it, so one
    /// honest source is enough; a source that errs on any question isn't
    /// counted as answering.
    pub fn check(&self, targets: &[MempoolTarget]) -> MempoolReport {
        let mut report = MempoolReport {
            asked: self.sources.len(),
            ..Default::default()
        };
        for source in &self.sources {
            let mut ok = true;
            for (i, target) in targets.iter().enumerate() {
                if report.secrets.iter().any(|(j, _)| *j == i) {
                    continue;
                }
                match source.spender(target.outpoint) {
                    Ok(Some(tx)) => {
                        if let Some(secret) = revealed_secret(&target.htlc, target.outpoint, &tx) {
                            report.secrets.push((i, secret));
                        }
                    }
                    Ok(None) => {}
                    // Unreachable: not asked again this check (review F-4),
                    // or every target would wait on it. Any other error is
                    // about this target alone, so the rest are still asked
                    // (re-review R-1: one bad lock must not hide the others).
                    Err(MempoolError::Unreachable) => {
                        ok = false;
                        break;
                    }
                    Err(_) => ok = false,
                }
            }
            if ok {
                report.answered += 1;
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::tests::{claim_of, funding_tx, htlc, SECRET, VALUE};
    use bitcoin::consensus::serialize;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// An Esplora server in memory: outpoint -> spender.
    #[derive(Default)]
    struct FakeEsplora {
        spends: BTreeMap<String, Transaction>,
        down: bool,
        asked: Mutex<Vec<String>>,
        /// Outpoints whose outspend answers 404.
        not_found: Vec<String>,
    }

    impl MempoolTransport for Arc<FakeEsplora> {
        fn get(&self, url: &str) -> Result<Vec<u8>, MempoolError> {
            self.asked.lock().unwrap().push(url.to_string());
            if self.down {
                return Err(MempoolError::Unreachable);
            }
            let path = url.strip_prefix("https://e.test/api").unwrap();
            if path == "/blocks/tip/height" {
                return Ok(b"812345".to_vec());
            }
            if let Some(rest) = path.strip_prefix("/tx/") {
                if let Some((txid, vout)) = rest.split_once("/outspend/") {
                    let key = format!("{txid}:{vout}");
                    if self.not_found.contains(&key) {
                        return Err(MempoolError::Status(404));
                    }
                    return Ok(match self.spends.get(&key) {
                        Some(tx) => format!(
                            r#"{{"spent":true,"txid":"{}","vin":0,"status":{{"confirmed":false}}}}"#,
                            tx.compute_txid()
                        )
                        .into_bytes(),
                        None => br#"{"spent":false}"#.to_vec(),
                    });
                }
                if let Some(txid) = rest.strip_suffix("/hex") {
                    let tx = self
                        .spends
                        .values()
                        .find(|t| t.compute_txid().to_string() == txid)
                        .ok_or(MempoolError::Status(404))?;
                    return Ok(hex(&serialize(tx)).into_bytes());
                }
            }
            Err(MempoolError::Status(404))
        }

        fn post_json(&self, _: &str, _: &[u8], _: Option<&str>) -> Result<Vec<u8>, MempoolError> {
            Err(MempoolError::Unsupported)
        }
    }

    fn lock_and_claim() -> (Htlc, OutPoint, Transaction) {
        let h = htlc(200);
        let funding = h.funding_in(&funding_tx(&h, VALUE, 7), VALUE).unwrap();
        let claim = claim_of(&h, &funding);
        (h, funding.outpoint(), claim)
    }

    #[test]
    fn a_claim_in_the_mempool_shows_the_secret() {
        let (h, outpoint, claim) = lock_and_claim();
        let mut server = FakeEsplora::default();
        server.spends.insert(outpoint.to_string(), claim);
        let server = Arc::new(server);
        let watch = MempoolWatch::new(vec![Box::new(Esplora::new(
            "https://e.test/api/",
            Arc::clone(&server),
        ))]);
        assert_eq!(watch.labels(), vec!["e.test".to_string()]);
        assert_eq!(watch.alive(), 1);
        let report = watch.check(&[MempoolTarget { htlc: h, outpoint }]);
        assert_eq!((report.asked, report.answered), (1, 1));
        assert_eq!(report.secrets.len(), 1);
        assert_eq!(report.secrets[0].1.expose(), &SECRET);
        // Only the lock's own outpoint and the spender were asked about.
        let asked = server.asked.lock().unwrap().clone();
        assert!(asked[1].ends_with(&format!("/tx/{}/outspend/{}", outpoint.txid, outpoint.vout)));
        assert!(asked[2].ends_with("/hex"));
    }

    #[test]
    fn a_lying_source_can_only_stay_silent() {
        let (h, outpoint, claim) = lock_and_claim();
        // A claim of another output of the same contract: real secret,
        // wrong outpoint. Not taken.
        let other = OutPoint::new(outpoint.txid, outpoint.vout + 1);
        assert!(revealed_secret(&h, other, &claim).is_none());
        // A spend of our outpoint whose 32-byte item isn't the preimage.
        let mut forged = claim.clone();
        let mut items: Vec<Vec<u8>> = forged.input[0].witness.iter().map(|i| i.to_vec()).collect();
        for item in items.iter_mut().filter(|i| i.len() == 32) {
            item[0] ^= 1;
        }
        forged.input[0].witness = items.into();
        assert!(revealed_secret(&h, outpoint, &forged).is_none());
        // A spend with the secret but not through this contract's script.
        let mut wrong_script = claim.clone();
        let mut items: Vec<Vec<u8>> = wrong_script.input[0]
            .witness
            .iter()
            .map(|i| i.to_vec())
            .collect();
        items.last_mut().unwrap().push(0x51);
        wrong_script.input[0].witness = items.into();
        assert!(revealed_secret(&h, outpoint, &wrong_script).is_none());
        // Served by a source: nothing found, and the source still counts
        // as answering (it said something; it just wasn't useful).
        let mut server = FakeEsplora::default();
        server.spends.insert(outpoint.to_string(), forged);
        let watch = MempoolWatch::new(vec![Box::new(Esplora::new(
            "https://e.test/api",
            Arc::new(server),
        ))]);
        let report = watch.check(&[MempoolTarget { htlc: h, outpoint }]);
        assert!(report.secrets.is_empty());
        assert_eq!(report.answered, 1);
    }

    #[test]
    fn one_honest_source_is_enough_and_a_down_one_is_counted() {
        let (h, outpoint, claim) = lock_and_claim();
        let silent = Arc::new(FakeEsplora::default());
        let down = Arc::new(FakeEsplora {
            down: true,
            ..Default::default()
        });
        let mut honest = FakeEsplora::default();
        honest.spends.insert(outpoint.to_string(), claim);
        let honest = Arc::new(honest);
        let source = |s: &Arc<FakeEsplora>| -> Box<dyn MempoolSource> {
            Box::new(Esplora::new("https://e.test/api", Arc::clone(s)))
        };
        let watch = MempoolWatch::new(vec![source(&silent), source(&down), source(&honest)]);
        assert_eq!(watch.alive(), 2);
        let target = MempoolTarget {
            htlc: h.clone(),
            outpoint,
        };
        let report = watch.check(&[target.clone(), target]);
        assert_eq!((report.asked, report.answered), (3, 2));
        assert_eq!(report.secrets.len(), 2);
        // A source that showed the secret: no later source is asked again
        // about that lock (fewer services learn which contract we watch).
        let honest_first = MempoolWatch::new(vec![source(&honest), source(&silent)]);
        let before = silent.asked.lock().unwrap().len();
        let _ = honest_first.check(&[MempoolTarget { htlc: h, outpoint }]);
        assert_eq!(silent.asked.lock().unwrap().len(), before);
    }

    /// Re-review R-1: a source that errs on one lock (an unknown txid's
    /// 404) is still asked about the next.
    #[test]
    fn an_error_on_one_lock_does_not_hide_the_next() {
        let (h, outpoint, claim) = lock_and_claim();
        let missing = OutPoint::new(outpoint.txid, outpoint.vout + 7);
        let mut server = FakeEsplora::default();
        server.spends.insert(outpoint.to_string(), claim);
        server.not_found.push(missing.to_string());
        let watch = MempoolWatch::new(vec![Box::new(Esplora::new(
            "https://e.test/api",
            Arc::new(server),
        ))]);
        let report = watch.check(&[
            MempoolTarget {
                htlc: h.clone(),
                outpoint: missing,
            },
            MempoolTarget { htlc: h, outpoint },
        ]);
        assert_eq!(report.secrets.len(), 1, "the second lock was still asked");
        assert_eq!(report.secrets[0].0, 1);
    }

    #[test]
    fn esplora_answers_are_read_strictly() {
        assert_eq!(parse_esplora_outspend(br#"{"spent":false}"#), Ok(None));
        let id = "aa".repeat(32);
        assert_eq!(
            parse_esplora_outspend(format!(r#"{{"spent":true,"txid":"{id}"}}"#).as_bytes()),
            Ok(Some(id.parse().unwrap()))
        );
        for bad in [
            &br#"{"spent":true}"#[..],
            br#"{"spent":"yes"}"#,
            br#"{"txid":"00"}"#,
            br#"{"spent":true,"txid":"zz"}"#,
            b"",
            b"[]",
            b"\xff",
        ] {
            assert_eq!(parse_esplora_outspend(bad), Err(MempoolError::Malformed));
        }
        assert_eq!(parse_tx_hex(b"0"), Err(MempoolError::Malformed));
        assert_eq!(parse_tx_hex(b"zz"), Err(MempoolError::Malformed));
        assert_eq!(parse_tx_hex(b"00"), Err(MempoolError::Malformed));
        let huge = vec![b'0'; 2 * MAX_TX_BYTES + 2];
        assert_eq!(parse_tx_hex(&huge), Err(MempoolError::TooBig));
        let (_, _, claim) = lock_and_claim();
        let text = format!("{}\n", hex(&serialize(&claim)));
        assert_eq!(parse_tx_hex(text.as_bytes()), Ok(claim));
    }

    #[test]
    fn node_answers_are_read_strictly() {
        let id = "bb".repeat(32);
        let spent = format!(
            r#"{{"result":[{{"txid":"{id}","vout":0,"spendingtxid":"{id}"}}],"error":null,"id":"k"}}"#
        );
        assert_eq!(
            parse_rpc_spending_txid(spent.as_bytes()),
            Ok(Some(id.parse().unwrap()))
        );
        let unspent = format!(r#"{{"result":[{{"txid":"{id}","vout":0}}],"error":null}}"#);
        assert_eq!(parse_rpc_spending_txid(unspent.as_bytes()), Ok(None));
        let missing = br#"{"result":null,"error":{"code":-32601,"message":"Method not found"}}"#;
        assert_eq!(
            parse_rpc_spending_txid(missing),
            Err(MempoolError::Unsupported)
        );
        assert_eq!(
            parse_rpc_spending_txid(br#"{"result":[],"error":null}"#),
            Err(MempoolError::Malformed)
        );
        let pool = format!(r#"{{"result":["{id}","{id}"],"error":null}}"#);
        assert_eq!(parse_rpc_mempool(pool.as_bytes()).unwrap().len(), 2);
        assert_eq!(
            parse_rpc_mempool(br#"{"result":[1],"error":null}"#),
            Err(MempoolError::Malformed)
        );
        let long = format!(
            r#"{{"result":[{}],"error":null}}"#,
            vec![format!("\"{id}\""); MAX_MEMPOOL_SCAN + 3].join(",")
        );
        assert_eq!(
            parse_rpc_mempool(long.as_bytes()).unwrap().len(),
            MAX_MEMPOOL_SCAN
        );
    }

    #[test]
    fn labels_never_show_credentials() {
        assert_eq!(
            host_of("http://user:pw@127.0.0.1:18443/"),
            "127.0.0.1:18443"
        );
        assert_eq!(host_of("https://mempool.space/signet/api"), "mempool.space");
        let rpc = CoreRpc::new(
            "http://127.0.0.1:18443",
            Some("user:secret".into()),
            Arc::new(FakeEsplora::default()),
        );
        assert!(!format!("{rpc:?}").contains("secret"));
        assert_eq!(rpc.label(), "your own node (127.0.0.1:18443)");
    }
}
