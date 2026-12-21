//! Monero nodes the wallet reads the chain from (ADR 0098 #15): public
//! nodes of several operators, or the user's own `monerod` (Advanced mode;
//! an option in the still-open mainnet transport decision), through
//! monero-oxide's daemon client over [`UreqTransport`].
//!
//! Nothing a public node says is taken alone (the review of monero-oxide
//! for stage 2): the scan checks each batch links to the chain it already
//! has, that a second operator has the same block, and the output indexes
//! (`scan`). The user's own node is the one exception, chosen by the user
//! and marked [`Trust::Own`]: then it is the only source, and its word is
//! taken alone ([`trust_of`]). This module only fetches; [`ChainSource`]
//! lets tests stand in for a node.

use std::ops::RangeInclusive;

#[cfg(feature = "net")]
use monero_daemon_rpc::MoneroDaemon;
use monero_ed25519::Point;
use monero_interface::{EvaluateUnlocked, ScannableBlock};
#[cfg(feature = "net")]
use monero_interface::{
    FeePriority, ProvidesBlockchain, ProvidesBlockchainMeta, ProvidesScannableBlocks,
    ProvidesUnvalidatedDecoys, ProvidesUnvalidatedFeeRates, PublishTransaction,
    PublishTransactionError,
};
use monero_wallet::transaction::Transaction;

use crate::network::MoneroNetwork;
#[cfg(feature = "net")]
use crate::transport::UreqTransport;

/// The most blocks fetched in one request: small, so one answer stays far
/// under the transport's cap however heavy the blocks (review, M4).
pub const BATCH: u64 = 20;

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum NodeError {
    #[error("the Monero node couldn't be reached or answered badly ({0})")]
    Node(String),
    /// The node refused a payment: its own word, never taken as final.
    #[error("the Monero node refused the payment ({0})")]
    Refused(String),
}

/// How soon a payment should be mined: the fee priority every node is
/// asked at. Advanced mode chooses it; Simple mode always sends
/// [`Priority::Normal`]. monerod's top level ("priority", 4,000,000 per
/// weight on mainnet on 2026-12-06) is left out: it is over
/// [`crate::send::MAX_PER_WEIGHT`], so it would be capped anyway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// monerod's priority 1 ("unimportant"): 20,000 per weight on mainnet
    /// on 2026-12-06.
    Low,
    /// monerod's priority 2: 80,000 per weight on mainnet on 2026-12-06.
    #[default]
    Normal,
    /// monerod's priority 3: 320,000 per weight on mainnet on 2026-12-06.
    Elevated,
}

#[cfg(feature = "net")]
impl Priority {
    fn asked(self) -> FeePriority {
        match self {
            Priority::Low => FeePriority::Unimportant,
            Priority::Normal => FeePriority::Normal,
            Priority::Elevated => FeePriority::Elevated,
        }
    }
}

/// How far a set of sources is believed (mainnet transport still an open
/// decision).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Public nodes: two operators must agree on everything.
    Operators,
    /// The user's own `monerod`, chosen in Advanced mode: the only source,
    /// believed alone. Never mixed with public nodes.
    Own,
}

impl Trust {
    /// How many operators must agree.
    pub fn agreeing(self) -> usize {
        match self {
            Trust::Operators => 2,
            Trust::Own => 1,
        }
    }
}

/// The trust of `sources`: [`Trust::Own`] only for a list that is exactly
/// one source marked as the user's own node. A list mixing it with others
/// is refused, so a public node can never ride on the own node's trust.
pub fn trust_of(sources: &[&dyn ChainSource]) -> Result<Trust, NodeError> {
    let own = sources.iter().filter(|s| s.trust() == Trust::Own).count();
    match (own, sources.len()) {
        (0, _) => Ok(Trust::Operators),
        (1, 1) => Ok(Trust::Own),
        _ => Err(NodeError::Node(
            "your own Monero node is used alone, never beside public nodes".into(),
        )),
    }
}

/// One Monero node, as the scan and sending use it.
pub trait ChainSource: Sync {
    /// Who runs it: answers from one operator count once.
    fn operator(&self) -> &str;

    /// [`Trust::Own`] only for the user's own node (see [`trust_of`]).
    fn trust(&self) -> Trust {
        Trust::Operators
    }
    /// The number of its newest block.
    fn tip(&self) -> Result<u64, NodeError>;
    /// The hash of block `number`, as this node says.
    fn block_hash(&self, number: u64) -> Result<[u8; 32], NodeError>;
    /// Blocks `range`, with their transactions, checked by the library to
    /// link to one another and to hold the transactions they list.
    fn blocks(&self, range: RangeInclusive<u64>) -> Result<Vec<ScannableBlock>, NodeError>;

    /// Its suggested fee per unit of weight at `priority`. A hostile
    /// node's answer: bounded by the caller (review of stage 3, H1).
    fn fee_per_weight(&self, _priority: Priority) -> Result<u64, NodeError> {
        Err(NodeError::Node("no fee estimate here".into()))
    }

    /// The cumulative count of RingCT outputs per block, up to block `to`,
    /// for choosing decoys.
    fn output_distribution(&self, _to: u64) -> Result<Vec<u64>, NodeError> {
        Err(NodeError::Node("no output distribution here".into()))
    }

    /// The RingCT outputs at `indexes`, each its key and commitment if
    /// unlocked, for choosing decoys.
    fn unlocked_outputs(
        &self,
        _indexes: &[u64],
        _evaluate: EvaluateUnlocked,
    ) -> Result<Vec<Option<[Point; 2]>>, NodeError> {
        Err(NodeError::Node("no outputs here".into()))
    }

    /// Hands a signed transaction to the node. Its "accepted" means only
    /// that it took it (review of stage 3, M1).
    fn publish(&self, _tx: &Transaction) -> Result<(), NodeError> {
        Err(NodeError::Node("no sending here".into()))
    }

    /// Whether the node has the transaction `hash`, waiting or in a block.
    /// Its word only: a payment is given up on only when two operators say
    /// no (XMR stage 4).
    fn knows_tx(&self, _hash: &[u8; 32]) -> Result<bool, NodeError> {
        Err(NodeError::Node("no transactions here".into()))
    }

    /// Whether the node says it has caught up with the network (monerod's
    /// `get_info` `synchronized`). A node still syncing can't know a
    /// payment mined above its height, so its "missing" isn't believed
    /// (XMR review #6). No answer is "not known to be".
    fn synchronized(&self) -> Result<bool, NodeError> {
        Err(NodeError::Node("no sync status here".into()))
    }
}

#[cfg(feature = "net")]
/// The most read of an answer about one transaction (it may carry the
/// transaction itself, at most about 150 kB in Monero's rules).
const KNOWS_TX_BYTES: usize = 1024 * 1024;

#[cfg(feature = "net")]
/// The most read of monerod's `get_info` answer (about 2 kB).
const INFO_BYTES: usize = 64 * 1024;

#[cfg(feature = "net")]
/// Reads monerod's `get_info` answer: its `synchronized`, only from an
/// answer that is OK and not a bootstrap daemon's passed on.
fn read_synchronized(answer: &[u8]) -> Result<bool, NodeError> {
    #[derive(serde::Deserialize)]
    struct Answer {
        status: String,
        synchronized: bool,
        #[serde(default)]
        untrusted: bool,
        #[serde(default)]
        busy_syncing: bool,
    }
    let bad = || NodeError::Node("a bad answer about the node's sync".into());
    let a: Answer = serde_json::from_slice(answer).map_err(|_| bad())?;
    if a.status != "OK" || a.untrusted {
        return Err(bad());
    }
    Ok(a.synchronized && !a.busy_syncing)
}

#[cfg(feature = "net")]
/// Reads monerod's `get_transactions` answer for one hash: listed as
/// missed, or returned with that hash. Anything else is a bad answer.
fn read_knows_tx(answer: &[u8], hash: &[u8; 32]) -> Result<bool, NodeError> {
    #[derive(serde::Deserialize)]
    struct Found {
        tx_hash: String,
    }
    #[derive(serde::Deserialize)]
    struct Answer {
        status: String,
        #[serde(default)]
        missed_tx: Vec<String>,
        #[serde(default)]
        txs: Vec<Found>,
        /// A bootstrap daemon's answer, passed on from a node it doesn't
        /// know: not this operator's word.
        #[serde(default)]
        untrusted: bool,
    }
    let bad = || NodeError::Node("a bad answer about a transaction".into());
    let a: Answer = serde_json::from_slice(answer).map_err(|_| bad())?;
    if a.status != "OK" || a.untrusted {
        return Err(bad());
    }
    let want = hex::encode(hash);
    let missed = a.missed_tx.iter().any(|h| h.eq_ignore_ascii_case(&want));
    let found = a.txs.iter().any(|t| t.tx_hash.eq_ignore_ascii_case(&want));
    match (missed, found) {
        (true, false) => Ok(false),
        (false, true) => Ok(true),
        _ => Err(bad()),
    }
}

/// What a pinned node's certificate may pass instead of its pin (`tls`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// Nothing: the key must be one of the pins.
    None,
    /// A chain to one of Let's Encrypt's own roots for the node's host name:
    /// a renewal with a new key keeps the node (owner, 2026-12-18).
    LetsEncrypt,
}

/// A public Monero node, by its operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeInfo {
    pub operator: &'static str,
    pub url: &'static str,
    /// SHA-256 of the server's SubjectPublicKeyInfo: on mainnet, at least
    /// one, and the server's key must be one of them (`tls`). None on
    /// stagenet.
    pub pins: &'static [[u8; 32]],
    /// What its certificate may pass instead of a pin (mainnet only).
    pub fallback: Fallback,
}

/// A pin from its 64 hex digits, checked when the program is built.
const fn pin(hex: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("a pin is lower-case hex"),
        }
    }
    let b = hex.as_bytes();
    assert!(b.len() == 64, "a pin is 64 hex digits");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = digit(b[2 * i]) << 4 | digit(b[2 * i + 1]);
        i += 1;
    }
    out
}

// PENDING #87, answered (owner, 2026-12-18): option (d), with these three
// operators; Tor later. They answered consistently on 2026-12-06. Their
// pins were read on 2026-12-06, twice each, with `openssl s_client
// -connect host:port -servername host | openssl x509 -pubkey -noout |
// openssl pkey -pubin -outform der | openssl dgst -sha256`; each chain
// verified to Let's Encrypt (YR1/YR2), certificates valid to Jan/Feb 2027.
// A renewal with a new key keeps the node through the Let's Encrypt
// fallback (`tls`; owner, 2026-12-18), and the release re-reads the pins;
// a second pin can be added ahead of a key change the operator announces.
const MAINNET_NODES: &[NodeInfo] = &[
    NodeInfo {
        operator: "Cake Wallet",
        url: "https://xmr-node.cakewallet.com:18081",
        pins: &[pin(
            "8ebe818239b023858962889c0f54ed8a7a40266db158e837c18cf34280422e02",
        )],
        fallback: Fallback::LetsEncrypt,
    },
    NodeInfo {
        operator: "Seth For Privacy",
        url: "https://node.sethforprivacy.com:443",
        pins: &[pin(
            "67e08459bcf6f1a0f036a08905ecce7bca1aadd33bf3edabca816040b68704a5",
        )],
        fallback: Fallback::LetsEncrypt,
    },
    NodeInfo {
        operator: "Stack Wallet",
        url: "https://monero.stackwallet.com:18081",
        pins: &[pin(
            "ae2031c67f401c15601989ac637cc75d6ffca198f424ebf7516cc5be945a3b93",
        )],
        fallback: Fallback::LetsEncrypt,
    },
];

/// The public nodes for a network. Stagenet: the nodes chosen in ADR 0098
/// #15 (checked 2026-10-30: each synced, on stagenet, restricted, serving
/// what scanning needs, and agreeing on block 2,240,000's hash), over plain
/// HTTP (ADR 0098): scanning downloads whole blocks, so a node
/// learns nothing of which outputs are the wallet's. Mainnet: pinned HTTPS
/// only (PENDING #87), never plain HTTP ([`Node::public`] refuses it).
pub fn default_nodes(network: MoneroNetwork) -> Vec<NodeInfo> {
    match network {
        MoneroNetwork::Mainnet => MAINNET_NODES.to_vec(),
        MoneroNetwork::Stagenet => vec![
            NodeInfo {
                operator: "monerodevs",
                url: "http://node.monerodevs.org:38089",
                pins: &[],
                fallback: Fallback::None,
            },
            NodeInfo {
                operator: "Seth For Privacy",
                url: "http://node.sethforprivacy.com:38089",
                pins: &[],
                fallback: Fallback::None,
            },
            NodeInfo {
                operator: "boldsuck",
                url: "http://xmr-lux.boldsuck.org:38081",
                pins: &[],
                fallback: Fallback::None,
            },
            NodeInfo {
                operator: "xmr-tw",
                url: "http://stagenet.xmr-tw.org:38081",
                pins: &[],
                fallback: Fallback::None,
            },
        ],
        MoneroNetwork::Testnet => Vec::new(),
    }
}

/// The longest own-node URL taken.
pub const MAX_NODE_URL: usize = 200;
/// What the user's own node is called where operators are named.
pub const OWN_NODE: &str = "your own node";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NodeUrlError {
    #[error("the node address is empty")]
    Empty,
    #[error("the node address is too long (at most {MAX_NODE_URL} characters)")]
    TooLong,
    #[error("the node address must start with http:// or https://")]
    Scheme,
    #[error("the node address must not hold a user name or password")]
    Credentials,
    #[error("plain http:// is only for a node on this computer; use https:// for one elsewhere")]
    PlainHttpRemote,
    #[error("the node address isn't valid ({0})")]
    Invalid(&'static str),
}

/// Checks the address of the user's own `monerod` (Advanced mode) and
/// gives it back tidied (trimmed, no trailing `/`): `http://` or
/// `https://` only, a host, an optional port, an optional path; no user
/// name or password, query, fragment, spaces or control characters. Plain
/// `http://` only to this computer (`localhost` or a loopback address):
/// elsewhere, the local network included, anyone on the path would see the
/// decoys asked for and this wallet's own payments, and could answer as the
/// node, which is believed alone. A café's Wi-Fi can hand out the home
/// network's addresses, and a `.local` name can be answered by any resolver
/// (XMR review #2).
pub fn check_own_node_url(url: &str) -> Result<String, NodeUrlError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(NodeUrlError::Empty);
    }
    if url.len() > MAX_NODE_URL {
        return Err(NodeUrlError::TooLong);
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(NodeUrlError::Invalid("spaces or control characters"));
    }
    if !url.is_ascii() {
        return Err(NodeUrlError::Invalid("characters other than plain ASCII"));
    }
    let lower = url.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") || lower.starts_with("http://") {
        let at = url.find("://").map_or(0, |i| i + 3);
        &url[at..]
    } else {
        return Err(NodeUrlError::Scheme);
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if authority.contains('@') {
        return Err(NodeUrlError::Credentials);
    }
    if path.contains(['?', '#']) || authority.contains(['?', '#']) {
        return Err(NodeUrlError::Invalid("a query or fragment"));
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let end = v6.find(']').ok_or(NodeUrlError::Invalid("the host"))?;
        let after = &v6[end + 1..];
        let port = match after {
            "" => None,
            p => Some(
                p.strip_prefix(':')
                    .ok_or(NodeUrlError::Invalid("the port"))?,
            ),
        };
        (&v6[..end], port)
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
    {
        return Err(NodeUrlError::Invalid("the host"));
    }
    if let Some(port) = port {
        let ok = !port.is_empty()
            && port.len() <= 5
            && port.chars().all(|c| c.is_ascii_digit())
            && port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p));
        if !ok {
            return Err(NodeUrlError::Invalid("the port"));
        }
    }
    if lower.starts_with("http://") && !is_this_computer(host) {
        return Err(NodeUrlError::PlainHttpRemote);
    }
    Ok(url.trim_end_matches('/').to_string())
}

/// Whether `host` names this computer: `localhost`, 127.0.0.0/8 or `::1`.
/// Nothing on the local network, whose addresses another device can take.
fn is_this_computer(host: &str) -> bool {
    use std::net::IpAddr;
    let host = host.to_ascii_lowercase();
    if host == "localhost" {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

#[cfg(feature = "net")]
/// A node reached over HTTP(S). The daemon client is made on first use (it
/// asks the node a question when made).
pub struct Node {
    operator: String,
    trust: Trust,
    transport: UreqTransport,
    daemon: std::sync::Mutex<Option<MoneroDaemon<UreqTransport>>>,
}

#[cfg(feature = "net")]
impl Node {
    /// A public node of the list for `network`. On mainnet only over
    /// HTTPS with its pins: a plain-HTTP or unpinned entry is refused.
    pub fn public(info: &NodeInfo, network: MoneroNetwork) -> Result<Node, NodeError> {
        let transport = match network {
            MoneroNetwork::Mainnet => UreqTransport::pinned(info.url, info.pins, info.fallback)
                .map_err(|e| NodeError::Node(e.to_string()))?,
            MoneroNetwork::Stagenet | MoneroNetwork::Testnet => UreqTransport::new(info.url),
        };
        Ok(Node {
            operator: info.operator.to_string(),
            trust: Trust::Operators,
            transport,
            daemon: std::sync::Mutex::new(None),
        })
    }

    /// The user's own `monerod` (Advanced mode):
    /// `url` as [`check_own_node_url`] takes it. Over HTTPS with the usual
    /// certificate checks and no pin; over HTTP as the user chose. Believed
    /// alone ([`Trust::Own`]).
    pub fn own(url: &str) -> Result<Node, NodeError> {
        let url = check_own_node_url(url).map_err(|e| NodeError::Node(e.to_string()))?;
        Ok(Node {
            operator: OWN_NODE.to_string(),
            trust: Trust::Own,
            transport: UreqTransport::new(&url),
            daemon: std::sync::Mutex::new(None),
        })
    }

    fn with_daemon<T>(
        &self,
        f: impl FnOnce(&MoneroDaemon<UreqTransport>) -> Result<T, NodeError>,
    ) -> Result<T, NodeError> {
        let mut held = self.daemon.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_none() {
            let daemon = futures_executor::block_on(MoneroDaemon::new(self.transport.clone()))
                .map_err(|e| NodeError::Node(e.to_string()))?;
            *held = Some(daemon);
        }
        // Set just above when it was none.
        match held.as_ref() {
            Some(daemon) => f(daemon),
            None => Err(NodeError::Node("not connected".into())),
        }
    }
}

#[cfg(feature = "net")]
fn usize_of(n: u64) -> Result<usize, NodeError> {
    usize::try_from(n).map_err(|_| NodeError::Node("a block number out of range".into()))
}

#[cfg(feature = "net")]
impl ChainSource for Node {
    fn operator(&self) -> &str {
        &self.operator
    }

    fn trust(&self) -> Trust {
        self.trust
    }

    fn tip(&self) -> Result<u64, NodeError> {
        self.with_daemon(|d| {
            let n = futures_executor::block_on(d.latest_block_number())
                .map_err(|e| NodeError::Node(e.to_string()))?;
            u64::try_from(n).map_err(|_| NodeError::Node("a height out of range".into()))
        })
    }

    fn block_hash(&self, number: u64) -> Result<[u8; 32], NodeError> {
        let number = usize_of(number)?;
        self.with_daemon(|d| {
            futures_executor::block_on(ProvidesBlockchain::block_hash(d, number))
                .map_err(|e| NodeError::Node(e.to_string()))
        })
    }

    fn blocks(&self, range: RangeInclusive<u64>) -> Result<Vec<ScannableBlock>, NodeError> {
        let range = usize_of(*range.start())?..=usize_of(*range.end())?;
        self.with_daemon(|d| {
            futures_executor::block_on(d.contiguous_scannable_blocks(range))
                .map_err(|e| NodeError::Node(e.to_string()))
        })
    }

    fn fee_per_weight(&self, priority: Priority) -> Result<u64, NodeError> {
        self.with_daemon(|d| {
            futures_executor::block_on(ProvidesUnvalidatedFeeRates::fee_rate(d, priority.asked()))
                .map(|rate| rate.per_weight())
                .map_err(|e| NodeError::Node(e.to_string()))
        })
    }

    fn output_distribution(&self, to: u64) -> Result<Vec<u64>, NodeError> {
        let to = usize_of(to)?;
        self.with_daemon(|d| {
            futures_executor::block_on(ProvidesUnvalidatedDecoys::ringct_output_distribution(
                d,
                ..=to,
            ))
            .map_err(|e| NodeError::Node(e.to_string()))
        })
    }

    fn unlocked_outputs(
        &self,
        indexes: &[u64],
        evaluate: EvaluateUnlocked,
    ) -> Result<Vec<Option<[Point; 2]>>, NodeError> {
        self.with_daemon(|d| {
            futures_executor::block_on(ProvidesUnvalidatedDecoys::unlocked_ringct_outputs(
                d, indexes, evaluate,
            ))
            .map_err(|e| NodeError::Node(e.to_string()))
        })
    }

    fn knows_tx(&self, hash: &[u8; 32]) -> Result<bool, NodeError> {
        // Asked here, not through monero-oxide: its reader of this answer
        // wants a `txs` list, which monerod leaves out when it has none
        // (monero-daemon-rpc 0.2.0), so "not found" read as a bad node.
        let body = format!(r#"{{"txs_hashes":["{}"]}}"#, hex::encode(hash));
        let answer = self
            .transport
            .post_blocking("get_transactions", body.as_bytes(), Some(KNOWS_TX_BYTES))
            .map_err(|e| NodeError::Node(e.to_string()))?;
        read_knows_tx(&answer, hash)
    }

    fn synchronized(&self) -> Result<bool, NodeError> {
        let answer = self
            .transport
            .post_blocking("get_info", b"{}", Some(INFO_BYTES))
            .map_err(|e| NodeError::Node(e.to_string()))?;
        read_synchronized(&answer)
    }

    fn publish(&self, tx: &Transaction) -> Result<(), NodeError> {
        self.with_daemon(|d| {
            futures_executor::block_on(d.publish_transaction(tx)).map_err(|e| match e {
                PublishTransactionError::TransactionRejected(why) => NodeError::Refused(why),
                other => NodeError::Node(other.to_string()),
            })
        })
    }
}

#[cfg(all(test, feature = "net"))]
mod tests {
    use super::*;

    /// monerod's answers, as a stagenet node gave them (2026-10-30).
    #[test]
    fn a_transaction_is_known_missed_or_the_answer_is_bad() {
        let h = [0x5a; 32];
        let hex = hex::encode(h);
        let missed = format!(
            r#"{{"credits":0,"missed_tx":["{hex}"],"status":"OK","top_hash":"","untrusted":false}}"#
        );
        assert_eq!(read_knows_tx(missed.as_bytes(), &h), Ok(false));
        let found = format!(
            r#"{{"status":"OK","txs":[{{"tx_hash":"{hex}","in_pool":true,"as_hex":""}}]}}"#
        );
        assert_eq!(read_knows_tx(found.as_bytes(), &h), Ok(true));
        // Another hash, both, neither, not OK, not JSON: none is believed.
        let other = format!(
            r#"{{"status":"OK","txs":[{{"tx_hash":"{}"}}]}}"#,
            hex::encode([1; 32])
        );
        let both =
            format!(r#"{{"status":"OK","missed_tx":["{hex}"],"txs":[{{"tx_hash":"{hex}"}}]}}"#);
        let busy = format!(r#"{{"status":"BUSY","missed_tx":["{hex}"]}}"#);
        let untrusted = format!(r#"{{"status":"OK","untrusted":true,"missed_tx":["{hex}"]}}"#);
        for body in [
            other.as_str(),
            both.as_str(),
            r#"{"status":"OK"}"#,
            busy.as_str(),
            untrusted.as_str(),
            "nope",
        ] {
            assert!(read_knows_tx(body.as_bytes(), &h).is_err(), "{body}");
        }
    }

    #[test]
    fn a_node_s_sync_status_is_read_from_get_info() {
        let ok = br#"{"status":"OK","synchronized":true,"busy_syncing":false,"height":3}"#;
        assert_eq!(read_synchronized(ok), Ok(true));
        let syncing = br#"{"status":"OK","synchronized":false,"height":3}"#;
        assert_eq!(read_synchronized(syncing), Ok(false));
        let busy = br#"{"status":"OK","synchronized":true,"busy_syncing":true}"#;
        assert_eq!(read_synchronized(busy), Ok(false));
        for bad in [
            &br#"{"status":"BUSY","synchronized":true}"#[..],
            br#"{"status":"OK","synchronized":true,"untrusted":true}"#,
            br#"{"status":"OK"}"#,
            b"nope",
        ] {
            assert!(read_synchronized(bad).is_err());
        }
    }

    /// A local stand-in for monerod: answers `get_fee_estimate` with
    /// mainnet's fees of 2026-12-06 and anything else with an empty batch.
    fn fake_monerod() -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let mut reader = BufReader::new(stream);
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let answer = if String::from_utf8_lossy(&body).contains("get_fee_estimate") {
                    r#"{"jsonrpc":"2.0","id":0,"result":{"status":"OK","fee":20000,"fees":[20000,80000,320000,4000000],"quantization_mask":10000}}"#
                } else {
                    "[]"
                };
                let mut stream = reader.into_inner();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        url
    }

    /// The priority chosen is the one asked of monerod: its fees by
    /// priority are mainnet's of 2026-12-06.
    #[test]
    fn the_priority_chosen_is_the_one_asked_of_the_node() {
        let node = Node::own(&fake_monerod()).unwrap();
        assert_eq!(node.fee_per_weight(Priority::Low), Ok(20_000));
        assert_eq!(node.fee_per_weight(Priority::Normal), Ok(80_000));
        assert_eq!(node.fee_per_weight(Priority::Elevated), Ok(320_000));
        assert_eq!(Priority::default(), Priority::Normal);
    }

    #[test]
    fn priorities_are_monerods_first_three() {
        assert_eq!(Priority::Low.asked().to_u32(), 1);
        assert_eq!(Priority::Normal.asked().to_u32(), 2);
        assert_eq!(Priority::Elevated.asked().to_u32(), 3);
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;

    #[test]
    fn mainnet_nodes_are_https_and_pinned_only() {
        let nodes = default_nodes(MoneroNetwork::Mainnet);
        assert!(nodes.len() >= 3, "two operators must agree, with one spare");
        let mut operators: Vec<&str> = nodes.iter().map(|n| n.operator).collect();
        operators.sort_unstable();
        operators.dedup();
        assert_eq!(operators.len(), nodes.len(), "one node per operator");
        for n in &nodes {
            assert!(n.url.starts_with("https://"), "{}", n.url);
            assert!(!n.pins.is_empty(), "{}", n.url);
            assert!(check_own_node_url(n.url).is_ok(), "{}", n.url);
        }
        // Stagenet keeps its plain-HTTP nodes, unpinned.
        assert!(default_nodes(MoneroNetwork::Stagenet)
            .iter()
            .all(|n| n.url.starts_with("http://") && n.pins.is_empty()));
    }

    #[test]
    fn a_pin_reads_its_hex() {
        let p = pin("00ff10000000000000000000000000000000000000000000000000000000000a");
        assert_eq!(p[..3], [0x00, 0xff, 0x10]);
        assert_eq!(p[31], 0x0a);
    }

    #[test]
    fn the_own_node_url_is_checked() {
        for (given, kept) in [
            ("http://127.0.0.1:18081", "http://127.0.0.1:18081"),
            ("http://127.8.9.10:18081", "http://127.8.9.10:18081"),
            ("http://localhost:18081", "http://localhost:18081"),
            ("http://LocalHost:18081", "http://LocalHost:18081"),
            ("https://192.168.1.20:18081", "https://192.168.1.20:18081"),
            ("  https://node.example.org/ ", "https://node.example.org"),
            ("HTTPS://Node.Example:443", "HTTPS://Node.Example:443"),
            ("http://[::1]:18081", "http://[::1]:18081"),
            (
                "https://my-node.local:18089/monerod",
                "https://my-node.local:18089/monerod",
            ),
        ] {
            assert_eq!(check_own_node_url(given).as_deref(), Ok(kept), "{given}");
        }
        let long = format!("http://{}.example", "a".repeat(MAX_NODE_URL));
        for (given, why) in [
            ("", NodeUrlError::Empty),
            ("   ", NodeUrlError::Empty),
            (long.as_str(), NodeUrlError::TooLong),
            ("ftp://node.example", NodeUrlError::Scheme),
            ("node.example:18081", NodeUrlError::Scheme),
            ("socks5://127.0.0.1:9050", NodeUrlError::Scheme),
            ("http://user:pass@node.example", NodeUrlError::Credentials),
            ("http://user@node.example", NodeUrlError::Credentials),
            // Plain http to anywhere but this computer or the local network.
            ("http://node.example:18081", NodeUrlError::PlainHttpRemote),
            ("http://8.8.8.8:18081", NodeUrlError::PlainHttpRemote),
            ("http://[2001:db8::1]:18081", NodeUrlError::PlainHttpRemote),
            ("http://172.32.0.1", NodeUrlError::PlainHttpRemote),
            // The local network too: another device there can take the
            // address (XMR review #2).
            ("http://192.168.1.20:18081", NodeUrlError::PlainHttpRemote),
            ("http://10.0.0.5", NodeUrlError::PlainHttpRemote),
            ("http://172.16.0.1", NodeUrlError::PlainHttpRemote),
            ("http://169.254.1.1", NodeUrlError::PlainHttpRemote),
            ("http://[fd00::5]:18081", NodeUrlError::PlainHttpRemote),
            ("http://[fe80::1]:18081", NodeUrlError::PlainHttpRemote),
            ("http://my-node.local:18089", NodeUrlError::PlainHttpRemote),
            ("http://node.localhost:18081", NodeUrlError::PlainHttpRemote),
            ("http://localhost.:18081", NodeUrlError::PlainHttpRemote),
            (
                "http://[::ffff:127.0.0.1]:18081",
                NodeUrlError::PlainHttpRemote,
            ),
        ] {
            assert_eq!(check_own_node_url(given), Err(why), "{given}");
        }
        for bad in [
            "http://",
            "http://:18081",
            "http://node.example:0",
            "http://node.example:65536",
            "http://node.example:port",
            "http://node.example:",
            "http://node.example/?x=1",
            "http://node.example#top",
            "http://node example",
            "http://node.example/\u{202e}",
            "http://nöde.example",
            "http://[::1",
            "http://[::1]x",
        ] {
            assert!(
                matches!(check_own_node_url(bad), Err(NodeUrlError::Invalid(_))),
                "{bad}"
            );
        }
    }

    struct Named(&'static str, Trust);

    impl ChainSource for Named {
        fn operator(&self) -> &str {
            self.0
        }
        fn trust(&self) -> Trust {
            self.1
        }
        fn tip(&self) -> Result<u64, NodeError> {
            Ok(0)
        }
        fn block_hash(&self, _: u64) -> Result<[u8; 32], NodeError> {
            Ok([0; 32])
        }
        fn blocks(&self, _: RangeInclusive<u64>) -> Result<Vec<ScannableBlock>, NodeError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn the_own_node_is_trusted_only_alone() {
        let own = Named(OWN_NODE, Trust::Own);
        let a = Named("a", Trust::Operators);
        let b = Named("b", Trust::Operators);
        assert_eq!(trust_of(&[&own]), Ok(Trust::Own));
        assert_eq!(trust_of(&[&a, &b]), Ok(Trust::Operators));
        assert_eq!(trust_of(&[]), Ok(Trust::Operators));
        assert!(trust_of(&[&own, &a]).is_err());
        assert!(trust_of(&[&a, &own]).is_err());
        assert!(trust_of(&[&own, &own]).is_err());
        assert_eq!(Trust::Own.agreeing(), 1);
        assert_eq!(Trust::Operators.agreeing(), 2);
    }

    #[cfg(feature = "net")]
    #[test]
    fn plain_http_is_never_used_on_mainnet() {
        let plain = NodeInfo {
            operator: "x",
            url: "http://node.example:18081",
            pins: &[[7; 32]],
            fallback: Fallback::LetsEncrypt,
        };
        assert!(Node::public(&plain, MoneroNetwork::Mainnet).is_err());
        let unpinned = NodeInfo {
            operator: "x",
            url: "https://node.example:18081",
            pins: &[],
            fallback: Fallback::LetsEncrypt,
        };
        assert!(Node::public(&unpinned, MoneroNetwork::Mainnet).is_err());
        let good = NodeInfo {
            pins: &[[7; 32]],
            ..unpinned
        };
        assert!(Node::public(&good, MoneroNetwork::Mainnet).is_ok());
        for n in default_nodes(MoneroNetwork::Mainnet) {
            assert!(Node::public(&n, MoneroNetwork::Mainnet).is_ok());
        }
        // The own node: its address checked, and marked as believed alone.
        let own = Node::own("http://127.0.0.1:18081").unwrap();
        assert_eq!(own.trust(), Trust::Own);
        assert_eq!(own.operator(), OWN_NODE);
        assert!(Node::own("http://u:p@127.0.0.1:18081").is_err());
    }
}
