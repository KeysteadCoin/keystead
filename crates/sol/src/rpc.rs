//! SOL balances from several independent JSON-RPC providers (ADR 0091 #3;
//! phase 8, step S2).
//!
//! Solana has no practical light client, so the wallet asks servers, and
//! trusts none of them alone: a balance is shown only when at least two
//! providers run by different operators give the same number, and a
//! provider that disagrees is reported plainly ("servers disagree"), never
//! silently outvoted. Each provider is first checked to be on the expected
//! cluster (its genesis hash). The user's own RPC node (Advanced mode) is
//! trusted alone.
//!
//! Privacy: each address goes to at least two providers, as the rule needs
//! (ADR 0060 accepts the same for ETH).
//!
//! Every answer is hostile input (engineering-rules.md): responses are
//! capped in size, parsed as JSON, and amounts read as exact unsigned
//! integers.

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use keystead_common::quorum::{quorum, Quorum};

use crate::address::SolAddress;
use crate::history;
use crate::network::Cluster;

/// Devnet's genesis hash, which every devnet provider must report.
pub const DEVNET_GENESIS: &str = "EtWTRABZaYq6iMfeYKouRu166VU2xqa1wcaWoxPkrZBG";
/// Lamports per SOL.
pub const LAMPORTS_PER_SOL: u64 = 1_000_000_000;
/// The largest answer read from a provider.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// How many providers must give the same answer.
pub const AGREEING: usize = 2;

/// One JSON-RPC endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provider {
    pub name: String,
    pub url: String,
    /// Who runs it. Answers from one operator count once, however many of
    /// its URLs answer (review of S2, H1).
    pub operator: String,
    /// The least time between the starts of two requests to it. A
    /// provider that refuses quicker requests ("429 Too Many Requests") is
    /// waited for instead, so its vote isn't lost.
    pub gap: Duration,
}

impl Provider {
    fn new(name: &str, url: &str, operator: &str) -> Provider {
        Provider {
            name: name.into(),
            url: url.into(),
            operator: operator.into(),
            gap: Duration::ZERO,
        }
    }

    fn spaced(mut self, gap: Duration) -> Provider {
        self.gap = gap;
        self
    }
}

/// OnFinality's public devnet endpoint refused 3 of 5 requests 0.2 s apart
/// and none 1 s apart, with each answer taking about 0.3 s (2026-10-30), so
/// 1.5 s from start to start. Without it, an older payment Sonic no longer
/// keeps had no second operator to confirm it, and was shown as disputed.
const ONFINALITY_GAP: Duration = Duration::from_millis(1_500);

/// The keyless public providers asked by default (checked 2026-10-28: each
/// answered with devnet's genesis hash and served `getBalance` without a
/// key). **Three operators:** Solana's own public endpoint and rpcpool.com
/// are the same servers (Triton runs both; one IP address), so they count
/// as one, the second a fallback for the first. Sonic and OnFinality are
/// separate companies; whether Sonic's servers draw on Triton's is
/// unverified (as ADR 0060 found for some ETH providers). OnFinality limits
/// requests hard, so it is asked last. No other keyless devnet provider
/// answered (dRPC, PublicNode, Ankr, Helius, Alchemy, Chainstack, Tatum,
/// Validation Cloud: a key needed, or no devnet). Mainnet has none until
/// SOL's review (ADR 0091 #7); a local validator is named by the user.
pub fn default_providers(cluster: Cluster) -> Vec<Provider> {
    match cluster {
        Cluster::Devnet => vec![
            Provider::new("Solana (public)", "https://api.devnet.solana.com", "Triton"),
            Provider::new("Triton", "https://devnet.rpcpool.com", "Triton"),
            Provider::new("Sonic", "https://api.devnet.sonic.game", "Sonic"),
            Provider::new(
                "OnFinality",
                "https://solana-devnet.api.onfinality.io/public",
                "OnFinality",
            )
            .spaced(ONFINALITY_GAP),
        ],
        Cluster::Localnet => Vec::new(),
    }
}

/// Solana mainnet-beta's genesis hash: refused everywhere until SOL's review.
pub const MAINNET_GENESIS: &str = "5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d";
/// Solana testnet's genesis hash (not devnet): refused too.
pub const TESTNET_GENESIS: &str = "4uhcVJyU9pJkvQyS88uRDiswHXSCkY3zQawwpjk2NsNY";

/// Which networks a provider may be on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GenesisRule {
    /// Exactly this cluster (devnet).
    Exactly(String),
    /// A local validator: any genesis but Solana's public networks', so a
    /// node named for regtest can never be a real network (review of S2,
    /// M1).
    NotPublic,
}

impl GenesisRule {
    fn for_cluster(cluster: Cluster) -> GenesisRule {
        match cluster {
            Cluster::Devnet => GenesisRule::Exactly(DEVNET_GENESIS.into()),
            Cluster::Localnet => GenesisRule::NotPublic,
        }
    }

    fn allows(&self, genesis: &str) -> bool {
        match self {
            GenesisRule::Exactly(want) => genesis == want,
            GenesisRule::NotPublic => {
                ![MAINNET_GENESIS, TESTNET_GENESIS, DEVNET_GENESIS].contains(&genesis)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RpcError {
    #[error("the server could not be reached")]
    Unreachable,
    #[error("the server's answer was too long")]
    TooBig,
    #[error("the server's answer could not be read")]
    Malformed,
    #[error("the server refused the request ({0})")]
    Refused(i64),
    #[error("the server is on another Solana network")]
    WrongNetwork,
}

/// How requests reach a provider: HTTPS in the app, a fake in tests.
pub trait Transport: Send + Sync {
    /// POSTs `body` (JSON) to `url` and returns the response body.
    fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError>;
}

impl Transport for Box<dyn Transport> {
    fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError> {
        (**self).post(url, body)
    }
}

/// HTTPS with a timeout, no redirects, and a cap on what is read.
pub struct Https {
    agent: ureq::Agent,
}

impl Default for Https {
    fn default() -> Self {
        Https {
            agent: ureq::AgentBuilder::new()
                .timeout(TIMEOUT)
                .redirects(0)
                .build(),
        }
    }
}

impl Transport for Https {
    fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError> {
        let response = self
            .agent
            .post(url)
            .set("Content-Type", "application/json")
            .send_bytes(body)
            .map_err(|_| RpcError::Unreachable)?;
        let mut out = Vec::new();
        response
            .into_reader()
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|_| RpcError::Unreachable)?;
        if out.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(RpcError::TooBig);
        }
        Ok(out)
    }
}

/// A balance, and how far the providers agreed on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceReading {
    /// Everything the account holds, in lamports.
    pub lamports: u64,
    /// The rent-exempt minimum of a plain wallet account, as the providers
    /// agreed it. Not a constant: Solana lowered it in 2026 (890,880
    /// lamports before; devnet charged 650,240 on 2026-10-28).
    pub rent_min: u64,
    /// How many providers gave the balance.
    pub agreeing: usize,
    /// Some provider gave another balance or rent: the app says so.
    pub disagreement: bool,
}

impl BalanceReading {
    /// What can be sent now: the balance less the rent-exempt minimum,
    /// which stays with the account (ADR 0091 #6).
    pub fn spendable(&self) -> u64 {
        self.lamports.saturating_sub(self.rent_min)
    }

    /// Owned but kept back as rent (shown under "Not spendable yet").
    pub fn kept_for_rent(&self) -> u64 {
        self.lamports.min(self.rent_min)
    }
}

/// Why a balance couldn't be shown.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BalanceError {
    /// Fewer providers than needed answered at all.
    #[error("not enough Solana servers answered ({answered} of {needed} needed)")]
    TooFewAnswers { answered: usize, needed: usize },
    /// Enough answered, but not enough gave the same number.
    #[error("Solana servers disagree about this balance, so it isn't shown")]
    Disagree,
}

/// Several providers, checked against each other.
pub struct SolRpc<T: Transport> {
    providers: Vec<Provider>,
    transport: T,
    /// Which network every provider must be on, checked by its genesis
    /// hash: the user's own node too (review of S2, M1).
    genesis: GenesisRule,
    /// One trusted node of the user's, alone.
    own: bool,
    need: usize,
    /// Providers already found on the right network.
    checked: Mutex<Vec<String>>,
    /// The rent minimum once agreed (it changes only by a network-wide
    /// vote, so once a run is enough).
    rent: Mutex<Option<u64>>,
    /// When each spaced provider's latest request starts (or started), by
    /// URL. Held only to take a turn, never while waiting or asking, so a
    /// payment never waits behind a slow request (review, M2).
    last: Mutex<Vec<(String, Instant)>>,
}

impl<T: Transport> SolRpc<T> {
    /// The default providers for `cluster`, two of which must agree.
    pub fn public(cluster: Cluster, transport: T) -> SolRpc<T> {
        SolRpc {
            providers: default_providers(cluster),
            transport,
            genesis: GenesisRule::for_cluster(cluster),
            own: false,
            need: AGREEING,
            checked: Mutex::new(Vec::new()),
            rent: Mutex::new(None),
            last: Mutex::new(Vec::new()),
        }
    }

    /// The user's own node, trusted alone (Advanced mode, or a local
    /// validator on regtest), but still checked to be on `cluster`: on
    /// devnet, devnet's genesis; locally, none of Solana's public networks.
    pub fn own_node(url: &str, cluster: Cluster, transport: T) -> SolRpc<T> {
        SolRpc {
            providers: vec![Provider::new("your own node", url, "you")],
            transport,
            genesis: GenesisRule::for_cluster(cluster),
            own: true,
            need: 1,
            checked: Mutex::new(Vec::new()),
            rent: Mutex::new(None),
            last: Mutex::new(Vec::new()),
        }
    }

    pub fn providers(&self) -> &[Provider] {
        &self.providers
    }

    /// Whether this is the user's own node, trusted alone.
    pub fn is_own_node(&self) -> bool {
        self.own
    }

    fn call(
        &self,
        provider: &Provider,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let body = serde_json::to_vec(&body).map_err(|_| RpcError::Malformed)?;
        let answer = self.post_spaced(provider, &body)?;
        if answer.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(RpcError::TooBig);
        }
        let mut value: serde_json::Value =
            serde_json::from_slice(&answer).map_err(|_| RpcError::Malformed)?;
        if let Some(error) = value.get("error") {
            let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
            return Err(RpcError::Refused(code));
        }
        value
            .get_mut("result")
            .map(serde_json::Value::take)
            .ok_or(RpcError::Malformed)
    }

    /// Posts to `provider` no sooner than its [`Provider::gap`] after the
    /// start of the request before. The turn is taken under the lock and
    /// waited for outside it: a caller waits a gap for each one queued
    /// ahead, never for an answer.
    fn post_spaced(&self, provider: &Provider, body: &[u8]) -> Result<Vec<u8>, RpcError> {
        if provider.gap.is_zero() {
            return self.transport.post(&provider.url, body);
        }
        let start = {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let start = last
                .iter()
                .find(|(url, _)| *url == provider.url)
                .map_or(now, |(_, before)| (*before + provider.gap).max(now));
            last.retain(|(url, _)| *url != provider.url);
            last.push((provider.url.clone(), start));
            start
        };
        let wait = start.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        self.transport.post(&provider.url, body)
    }

    /// A recent blockhash, for a payment about to be signed. One provider's
    /// word is enough: a false one only makes the payment fail (it can't
    /// redirect it), and the first that answers on the right network is
    /// used.
    pub fn latest_blockhash(&self) -> Result<[u8; 32], RpcError> {
        let params = serde_json::json!([{ "commitment": "finalized" }]);
        let mut last = RpcError::Unreachable;
        for provider in &self.providers {
            let answer = self
                .on_network(provider)
                .and_then(|()| self.call(provider, "getLatestBlockhash", params.clone()))
                .and_then(|r| {
                    let text = r
                        .get("value")
                        .and_then(|v| v.get("blockhash"))
                        .and_then(serde_json::Value::as_str)
                        .ok_or(RpcError::Malformed)?;
                    let bytes = bs58::decode(text)
                        .into_vec()
                        .map_err(|_| RpcError::Malformed)?;
                    <[u8; 32]>::try_from(bytes).map_err(|_| RpcError::Malformed)
                });
            match answer {
                Ok(hash) => return Ok(hash),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Hands a signed payment to one provider of each operator. Taken when
    /// at least one answers with the payment's own id; a provider's error
    /// (the network refusing it: no funds, an expired blockhash) is the
    /// answer when none takes it.
    pub fn send(&self, tx: &crate::transfer::SignedTransfer) -> Result<(), RpcError> {
        let params = serde_json::json!([
            base64(&tx.bytes),
            { "encoding": "base64", "preflightCommitment": "finalized" }
        ]);
        let id = tx.id();
        let mut tried: Vec<&str> = Vec::new();
        let mut last = RpcError::Unreachable;
        let mut taken = false;
        for provider in &self.providers {
            if tried.contains(&provider.operator.as_str()) {
                continue;
            }
            let answer = self
                .on_network(provider)
                .and_then(|()| self.call(provider, "sendTransaction", params.clone()));
            match answer {
                Ok(r) if r.as_str() == Some(id.as_str()) => {
                    tried.push(&provider.operator);
                    taken = true;
                }
                // An id that isn't ours: not taken, and not trusted.
                Ok(_) => last = keep_telling(last, RpcError::Malformed),
                Err(e) => {
                    // Reached and refused: this operator has had its say.
                    if matches!(e, RpcError::Refused(_)) {
                        tried.push(&provider.operator);
                    }
                    last = keep_telling(last, e);
                }
            }
        }
        if taken {
            Ok(())
        } else {
            Err(last)
        }
    }

    /// Whether `provider` is on the expected cluster (asked once, then
    /// remembered; a wrong answer is asked again next time).
    fn on_network(&self, provider: &Provider) -> Result<(), RpcError> {
        if let Ok(checked) = self.checked.lock() {
            if checked.contains(&provider.url) {
                return Ok(());
            }
        }
        let genesis = self.call(provider, "getGenesisHash", serde_json::json!([]))?;
        if !genesis.as_str().is_some_and(|g| self.genesis.allows(g)) {
            return Err(RpcError::WrongNetwork);
        }
        if let Ok(mut checked) = self.checked.lock() {
            checked.push(provider.url.clone());
        }
        Ok(())
    }

    /// The finalized balance of `address` and the rent minimum, from
    /// providers asked in order until enough agree on each. Every answer is
    /// kept: one that differs is reported, even when the rest agree.
    pub fn balance(&self, address: &SolAddress) -> Result<BalanceReading, BalanceError> {
        let text = bs58::encode(address.as_bytes()).into_string();
        let params = serde_json::json!([text, { "commitment": "finalized" }]);
        let (lamports, agreeing, balance_dissent) = self.agreed("getBalance", &params, lamports)?;
        let (rent_min, rent_dissent) = self.rent_min()?;
        Ok(BalanceReading {
            lamports,
            rent_min,
            agreeing,
            disagreement: balance_dissent || rent_dissent,
        })
    }

    /// The rent-exempt minimum of an account with no data, agreed once.
    fn rent_min(&self) -> Result<(u64, bool), BalanceError> {
        if let Some(rent) = self.rent.lock().ok().and_then(|r| *r) {
            return Ok((rent, false));
        }
        let params = serde_json::json!([0]);
        let (rent, _, dissent) =
            self.agreed("getMinimumBalanceForRentExemption", &params, plain_u64)?;
        if !dissent {
            if let Ok(mut kept) = self.rent.lock() {
                *kept = Some(rent);
            }
        }
        Ok((rent, dissent))
    }

    /// The newest finalized transactions touching `address`, at most
    /// `limit` (capped at [`history::MAX_PAGE`]), older than `before` if
    /// given: a whole page that two operators agree on, and whether any
    /// gave another.
    pub fn signatures(
        &self,
        address: &SolAddress,
        before: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<history::Signature>, bool), BalanceError> {
        let mut options = serde_json::json!({
            "commitment": "finalized",
            "limit": limit.clamp(1, history::MAX_PAGE),
        });
        if let Some(before) = before {
            options["before"] = serde_json::Value::from(before);
        }
        let params = serde_json::json!([bs58::encode(address.as_bytes()).into_string(), options]);
        let (agreeing, dissent) = self.agreed_all("getSignaturesForAddress", &params, |r| {
            let page = history::read_signatures(r).map_err(|_| RpcError::Malformed)?;
            let compared = page
                .iter()
                .map(|s| history::Signature {
                    time: None,
                    ..s.clone()
                })
                .collect();
            Ok(Untimed(compared, page))
        })?;
        let mut page = agreeing[0].1.clone();
        for (i, sig) in page.iter_mut().enumerate() {
            sig.time = common_time(agreeing.iter().map(|a| a.1[i].time));
        }
        Ok((page, dissent))
    }

    /// What finalized transaction `signature` did to `ours`, two operators
    /// agreeing on the whole effect, and whether any gave another. `None`:
    /// enough agree they no longer keep it (public servers prune old
    /// history), so it can be passed over rather than block the rest.
    pub fn transaction_effect(
        &self,
        signature: &str,
        ours: &SolAddress,
    ) -> Result<(Option<history::Effect>, bool), BalanceError> {
        let params = serde_json::json!([
            signature,
            { "commitment": "finalized", "encoding": "json", "maxSupportedTransactionVersion": 0 }
        ]);
        let (agreeing, dissent) = self.agreed_all("getTransaction", &params, |r| {
            if r.is_null() {
                return Ok(Untimed(None, None));
            }
            let effect = history::read_transaction(r, ours).map_err(|_| RpcError::Malformed)?;
            let compared = history::Effect {
                time: None,
                ..effect.clone()
            };
            Ok(Untimed(Some(compared), Some(effect)))
        })?;
        let mut effect = agreeing[0].1.clone();
        if let Some(effect) = effect.as_mut() {
            effect.time = common_time(agreeing.iter().map(|a| a.1.as_ref().and_then(|e| e.time)));
        }
        Ok((effect, dissent))
    }

    /// Like [`Self::agreed`], with every agreeing answer (at least one),
    /// for the parts left out of the comparison.
    fn agreed_all<A: Eq + Clone>(
        &self,
        method: &str,
        params: &serde_json::Value,
        read: impl Fn(&serde_json::Value) -> Result<A, RpcError>,
    ) -> Result<(Vec<A>, bool), BalanceError> {
        let (value, _, dissent, answers) = self.agreed_answers(method, params, read)?;
        Ok((
            answers.into_iter().filter(|a| *a == value).collect(),
            dissent,
        ))
    }

    /// `method`'s answer, read by `read`, from providers asked in order
    /// until enough agree: the value, its votes, and whether any differed.
    fn agreed<A: Eq + Clone>(
        &self,
        method: &str,
        params: &serde_json::Value,
        read: impl Fn(&serde_json::Value) -> Result<A, RpcError>,
    ) -> Result<(A, usize, bool), BalanceError> {
        self.agreed_answers(method, params, read)
            .map(|(value, votes, dissent, _)| (value, votes, dissent))
    }

    /// [`Self::agreed`], with every answer read.
    #[allow(clippy::type_complexity)]
    fn agreed_answers<A: Eq + Clone>(
        &self,
        method: &str,
        params: &serde_json::Value,
        read: impl Fn(&serde_json::Value) -> Result<A, RpcError>,
    ) -> Result<(A, usize, bool, Vec<A>), BalanceError> {
        // One answer per operator: a second URL of one that answered is
        // never a second vote (review of S2, H1).
        let mut answered: Vec<&str> = Vec::new();
        let mut answers: Vec<A> = Vec::new();
        for provider in &self.providers {
            // Enough agree: the rest are asked only on a split.
            if matches!(quorum(&answers, self.need), Quorum::Agreed { .. }) {
                break;
            }
            if answered.contains(&provider.operator.as_str()) {
                continue;
            }
            let answer = self
                .on_network(provider)
                .and_then(|()| self.call(provider, method, params.clone()))
                .and_then(|r| read(&r));
            if let Ok(value) = answer {
                answered.push(&provider.operator);
                answers.push(value);
            }
        }
        match quorum(&answers, self.need) {
            Quorum::Agreed {
                value,
                votes,
                dissent,
            } => Ok((value, votes, dissent, answers)),
            Quorum::NoQuorum { answers, .. } if answers < self.need => {
                Err(BalanceError::TooFewAnswers {
                    answered: answers,
                    needed: self.need,
                })
            }
            Quorum::NoQuorum { .. } => Err(BalanceError::Disagree),
        }
    }
}

/// An answer compared without its block times (the first part): honest
/// servers differ on whether they know a block's time yet, and a time is
/// no amount (review of the SOL history, M5). The second part is the
/// answer as given, times and all.
#[derive(Clone)]
struct Untimed<A>(A, A);

impl<A: PartialEq> PartialEq for Untimed<A> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<A: Eq> Eq for Untimed<A> {}

/// A block time every agreeing server gave alike; otherwise none, so no
/// one server picks the date History and the tax file show (second
/// review, M4).
fn common_time(mut times: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    let first = times.next()??;
    times.all(|t| t == Some(first)).then_some(first)
}

/// A signature as a payment's id (base58), as explorers show it.
pub fn base58_id(signature: &[u8]) -> String {
    bs58::encode(signature).into_string()
}

/// The more telling of two errors: an answer (a refusal, a wrong one)
/// over a server that couldn't be reached.
fn keep_telling(kept: RpcError, new: RpcError) -> RpcError {
    if kept == RpcError::Unreachable {
        new
    } else {
        kept
    }
}

/// Standard base64 (RFC 4648, with padding), for `sendTransaction`.
/// Small enough to keep here rather than add a dependency.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A plain number result, as an exact u64.
fn plain_u64(result: &serde_json::Value) -> Result<u64, RpcError> {
    result.as_u64().ok_or(RpcError::Malformed)
}

/// `getBalance`'s `{"context": {...}, "value": n}`: `n` as an exact u64
/// (never a float, a negative or a string).
fn lamports(result: &serde_json::Value) -> Result<u64, RpcError> {
    result
        .get("value")
        .and_then(serde_json::Value::as_u64)
        .ok_or(RpcError::Malformed)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// Each provider URL answers each method as told, or not at all.
    #[derive(Default)]
    struct Fake {
        answers: HashMap<(String, String), String>,
        asked: Mutex<Vec<(String, String)>>,
        /// When each request came, by URL.
        times: Mutex<Vec<(String, Instant)>>,
        /// URLs that take this long to answer.
        slow: HashMap<String, Duration>,
    }

    impl Fake {
        fn answer(mut self, url: &str, method: &str, body: &str) -> Self {
            self.answers
                .insert((url.into(), method.into()), body.into());
            self
        }
        fn balance(self, url: &str, lamports: &str) -> Self {
            self.answer(url, "getGenesisHash", &format!(r#"{{"jsonrpc":"2.0","result":"{DEVNET_GENESIS}","id":1}}"#))
                .answer(
                    url,
                    "getMinimumBalanceForRentExemption",
                    &format!(r#"{{"jsonrpc":"2.0","result":{RENT},"id":1}}"#),
                )
                .answer(
                    url,
                    "getBalance",
                    &format!(r#"{{"jsonrpc":"2.0","result":{{"context":{{"slot":5}},"value":{lamports}}},"id":1}}"#),
                )
        }
        fn asked(&self, method: &str) -> Vec<String> {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, m)| m == method)
                .map(|(u, _)| u.clone())
                .collect()
        }
    }

    impl Transport for Fake {
        fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError> {
            let v: serde_json::Value = serde_json::from_slice(body).unwrap();
            let method = v["method"].as_str().unwrap().to_string();
            self.asked
                .lock()
                .unwrap()
                .push((url.into(), method.clone()));
            self.times
                .lock()
                .unwrap()
                .push((url.into(), Instant::now()));
            if let Some(d) = self.slow.get(url) {
                std::thread::sleep(*d);
            }
            self.answers
                .get(&(url.into(), method))
                .map(|s| s.as_bytes().to_vec())
                .ok_or(RpcError::Unreachable)
        }
    }

    const RENT: u64 = 650_240;

    fn urls() -> Vec<String> {
        default_providers(Cluster::Devnet)
            .into_iter()
            .map(|p| p.url)
            .collect()
    }

    fn someone() -> SolAddress {
        SolAddress::from_bytes([7; 32])
    }

    /// OnFinality refuses requests closer than about a second: it is
    /// waited for, so a split between the others is still settled.
    #[test]
    fn a_spaced_provider_is_waited_for() {
        let u = urls();
        let onfinality = default_providers(Cluster::Devnet)
            .into_iter()
            .find(|p| p.operator == "OnFinality")
            .unwrap();
        assert!(onfinality.gap >= Duration::from_secs(1));
        // Sonic says something else: OnFinality is asked every time.
        let fake = Fake::default()
            .balance(&u[0], "2000000000")
            .balance(&u[2], "1")
            .balance(&u[3], "2000000000");
        let mut rpc = SolRpc::public(Cluster::Devnet, fake);
        let gap = Duration::from_millis(150);
        rpc.providers[3].gap = gap;
        for _ in 0..3 {
            let reading = rpc.balance(&someone()).unwrap();
            assert_eq!(reading.lamports, 2 * LAMPORTS_PER_SOL);
            assert!(reading.disagreement);
        }
        let times = rpc.transport.times.lock().unwrap();
        let at = |url: &str| -> Vec<Instant> {
            times
                .iter()
                .filter(|(u, _)| u == url)
                .map(|(_, t)| *t)
                .collect()
        };
        let spaced = at(&u[3]);
        assert!(spaced.len() >= 4, "genesis, rent and three balances");
        // Measured where the fake sees them, a moment after each turn.
        let slack = Duration::from_millis(10);
        for pair in spaced.windows(2) {
            assert!(pair[1] - pair[0] + slack >= gap, "{:?}", pair[1] - pair[0]);
        }
    }

    /// A request waits its turn, never for the answer to the one before
    /// (review, M2): a payment isn't held behind a slow history question.
    #[test]
    fn a_spaced_turn_is_not_held_by_a_slow_answer() {
        let u = urls();
        let mut fake = Fake::default().balance(&u[3], "1");
        let slow = Duration::from_millis(1_500);
        fake.slow.insert(u[3].clone(), slow);
        let mut rpc = SolRpc::public(Cluster::Devnet, fake);
        let gap = Duration::from_millis(100);
        rpc.providers[3].gap = gap;
        let provider = rpc.providers[3].clone();
        let begun = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| rpc.post_spaced(&provider, b"{\"method\":\"getBalance\"}"));
            std::thread::sleep(Duration::from_millis(20));
            rpc.post_spaced(&provider, b"{\"method\":\"getBalance\"}")
                .unwrap();
        });
        let times = rpc.transport.times.lock().unwrap();
        assert_eq!(times.len(), 2);
        let second = times[1].1 - begun;
        assert!(second + Duration::from_millis(10) >= gap, "{second:?}");
        assert!(
            second < slow,
            "started while the first was unanswered: {second:?}"
        );
    }

    #[test]
    fn two_agreeing_providers_give_the_balance_and_the_rest_are_not_asked() {
        let u = urls();
        // Triton's two URLs are one operator: Sonic must agree.
        let fake = Fake::default()
            .balance(&u[0], "2000000000")
            .balance(&u[1], "2000000000")
            .balance(&u[2], "2000000000")
            .balance(&u[3], "1");
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        let reading = rpc.balance(&someone()).unwrap();
        assert_eq!(
            reading,
            BalanceReading {
                lamports: 2 * LAMPORTS_PER_SOL,
                rent_min: RENT,
                agreeing: 2,
                disagreement: false
            }
        );
        assert_eq!(reading.spendable(), 2 * LAMPORTS_PER_SOL - RENT);
        assert_eq!(reading.kept_for_rent(), RENT);
        assert_eq!(
            rpc.transport.asked("getBalance"),
            vec![u[0].clone(), u[2].clone()]
        );
        // The genesis is checked once per provider, the rent once a run.
        rpc.balance(&someone()).unwrap();
        assert_eq!(rpc.transport.asked("getGenesisHash").len(), 2);
        assert_eq!(
            rpc.transport
                .asked("getMinimumBalanceForRentExemption")
                .len(),
            2
        );
    }

    #[test]
    fn a_provider_that_differs_is_reported_and_outvoted_only_by_two() {
        let u = urls();
        // The first operator lies: the other two agree; flagged.
        let fake = Fake::default()
            .balance(&u[0], "0")
            .balance(&u[1], "0")
            .balance(&u[2], "5000000")
            .balance(&u[3], "5000000");
        let reading = SolRpc::public(Cluster::Devnet, fake)
            .balance(&someone())
            .unwrap();
        assert_eq!(reading.lamports, 5_000_000);
        assert!(reading.disagreement);
        // All differ: nothing is shown.
        let fake = Fake::default()
            .balance(&u[0], "1")
            .balance(&u[1], "2")
            .balance(&u[2], "3")
            .balance(&u[3], "4");
        assert_eq!(
            SolRpc::public(Cluster::Devnet, fake).balance(&someone()),
            Err(BalanceError::Disagree)
        );
        // One answers: too few.
        let fake = Fake::default().balance(&u[2], "9");
        assert_eq!(
            SolRpc::public(Cluster::Devnet, fake).balance(&someone()),
            Err(BalanceError::TooFewAnswers {
                answered: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn a_provider_on_another_network_or_answering_nonsense_doesnt_count() {
        let u = urls();
        let wrong_genesis =
            r#"{"jsonrpc":"2.0","result":"5eykt4UsFv8P8NJdTREpY1vzqKqZKvdpKuc147dw2N9d","id":1}"#;
        let bad = |v: &str| {
            format!(r#"{{"jsonrpc":"2.0","result":{{"context":{{"slot":5}},"value":{v}}},"id":1}}"#)
        };
        for value in ["-1", "1.5", "\"7\"", "18446744073709551616", "null"] {
            let fake = Fake::default()
                // Mainnet's genesis: refused before its balance is read.
                .answer(&u[0], "getGenesisHash", wrong_genesis)
                .answer(&u[0], "getBalance", &bad("7"))
                .balance(&u[1], "7")
                .answer(
                    &u[2],
                    "getGenesisHash",
                    &format!(r#"{{"jsonrpc":"2.0","result":"{DEVNET_GENESIS}","id":1}}"#),
                )
                .answer(&u[2], "getBalance", &bad(value))
                .answer(&u[3], "getBalance", "not json");
            let rpc = SolRpc::public(Cluster::Devnet, fake);
            assert_eq!(
                rpc.balance(&someone()),
                Err(BalanceError::TooFewAnswers {
                    answered: 1,
                    needed: 2
                }),
                "{value}"
            );
            assert!(!rpc.transport.asked("getBalance").contains(&u[0]));
        }
        // A server's own error is a refusal, not an answer.
        let fake = Fake::default().balance(&u[0], "7").answer(
            &u[1],
            "getGenesisHash",
            r#"{"jsonrpc":"2.0","error":{"code":-32005,"message":"busy"},"id":1}"#,
        );
        assert!(SolRpc::public(Cluster::Devnet, fake)
            .balance(&someone())
            .is_err());
    }

    #[test]
    fn the_users_own_node_is_trusted_alone_and_mainnet_has_no_providers() {
        let fake = Fake::default()
            .answer(
                "http://127.0.0.1:8899",
                "getGenesisHash",
                r#"{"jsonrpc":"2.0","result":"4kzF1oqnTNTA6qFpRsYuzNNfTjMKSsEUFaaRphUSV3m5","id":1}"#,
            )
            .answer(
                "http://127.0.0.1:8899",
                "getBalance",
                r#"{"jsonrpc":"2.0","result":{"context":{"slot":1},"value":42},"id":1}"#,
            )
            .answer(
                "http://127.0.0.1:8899",
                "getMinimumBalanceForRentExemption",
                r#"{"jsonrpc":"2.0","result":890880,"id":1}"#,
            );
        let rpc = SolRpc::own_node("http://127.0.0.1:8899", Cluster::Localnet, fake);
        assert_eq!(rpc.balance(&someone()).unwrap().lamports, 42);
        assert!(default_providers(Cluster::Localnet).is_empty());
        let mut operators: Vec<String> = default_providers(Cluster::Devnet)
            .into_iter()
            .map(|p| p.operator)
            .collect();
        operators.dedup();
        assert_eq!(operators, ["Triton", "Sonic", "OnFinality"]);
    }

    /// Review of S2, H1: two URLs of one operator are one vote. Triton's
    /// two agreeing, Sonic saying otherwise, OnFinality silent: no balance.
    /// Triton's second URL stands in when its first fails.
    #[test]
    fn one_operators_two_urls_are_one_vote() {
        let u = urls();
        let fake = Fake::default()
            .balance(&u[0], "7")
            .balance(&u[1], "7")
            .balance(&u[2], "9");
        assert_eq!(
            SolRpc::public(Cluster::Devnet, fake).balance(&someone()),
            Err(BalanceError::Disagree)
        );
        let fake = Fake::default().balance(&u[1], "7").balance(&u[2], "7");
        let reading = SolRpc::public(Cluster::Devnet, fake)
            .balance(&someone())
            .unwrap();
        assert_eq!((reading.lamports, reading.agreeing), (7, 2));
    }

    /// Review of S2, M1: the user's own node is still checked: on devnet it
    /// must be devnet; locally, never Solana's mainnet or testnet.
    #[test]
    fn the_users_own_node_must_be_on_the_right_network() {
        let url = "http://127.0.0.1:8899";
        let node = |genesis: &str| {
            Fake::default()
                .answer(
                    url,
                    "getGenesisHash",
                    &format!(r#"{{"jsonrpc":"2.0","result":"{genesis}","id":1}}"#),
                )
                .answer(
                    url,
                    "getBalance",
                    r#"{"jsonrpc":"2.0","result":{"context":{"slot":1},"value":42},"id":1}"#,
                )
                .answer(
                    url,
                    "getMinimumBalanceForRentExemption",
                    r#"{"jsonrpc":"2.0","result":650240,"id":1}"#,
                )
        };
        let local = "4kzF1oqnTNTA6qFpRsYuzNNfTjMKSsEUFaaRphUSV3m5";
        for (cluster, genesis, ok) in [
            (Cluster::Devnet, DEVNET_GENESIS, true),
            (Cluster::Devnet, MAINNET_GENESIS, false),
            (Cluster::Devnet, local, false),
            (Cluster::Localnet, local, true),
            (Cluster::Localnet, MAINNET_GENESIS, false),
            (Cluster::Localnet, TESTNET_GENESIS, false),
            (Cluster::Localnet, DEVNET_GENESIS, false),
        ] {
            let rpc = SolRpc::own_node(url, cluster, node(genesis));
            assert!(rpc.is_own_node());
            assert_eq!(rpc.balance(&someone()).is_ok(), ok, "{cluster:?} {genesis}");
        }
    }

    /// A rent the providers split on is used (two agreed) and flagged, but
    /// not kept: it is asked again next time.
    #[test]
    fn a_disputed_rent_is_not_kept() {
        let u = urls();
        let rent = |v: u64| format!(r#"{{"jsonrpc":"2.0","result":{v},"id":1}}"#);
        let fake = Fake::default()
            .balance(&u[0], "5")
            .balance(&u[2], "5")
            .balance(&u[3], "5")
            .answer(&u[0], "getMinimumBalanceForRentExemption", &rent(RENT))
            .answer(&u[2], "getMinimumBalanceForRentExemption", &rent(1))
            .answer(&u[3], "getMinimumBalanceForRentExemption", &rent(RENT));
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        let reading = rpc.balance(&someone()).unwrap();
        assert_eq!(reading.rent_min, RENT);
        assert!(reading.disagreement);
        rpc.balance(&someone()).unwrap();
        assert_eq!(
            rpc.transport
                .asked("getMinimumBalanceForRentExemption")
                .len(),
            6
        );
    }

    /// A signature page and a transaction, as a server gives them.
    fn page(slots: &[u64]) -> String {
        let entries: Vec<String> = slots
            .iter()
            .map(|s| {
                let sig = bs58::encode([*s as u8; 64]).into_string();
                format!(r#"{{"signature":"{sig}","slot":{s},"blockTime":1793319657,"err":null}}"#)
            })
            .collect();
        format!(
            r#"{{"jsonrpc":"2.0","result":[{}],"id":1}}"#,
            entries.join(",")
        )
    }

    fn incoming(lamports: u64) -> String {
        let key = |b: u8| bs58::encode([b; 32]).into_string();
        let mut data = 2u32.to_le_bytes().to_vec();
        data.extend_from_slice(&lamports.to_le_bytes());
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"slot":9,"blockTime":1793319657,
            "meta":{{"err":null,"fee":5000,"preBalances":[9000000000,0,1],"postBalances":[{},{lamports},1]}},
            "transaction":{{"message":{{"accountKeys":["{}","{}","11111111111111111111111111111111"],
            "instructions":[{{"programIdIndex":2,"accounts":[0,1],"data":"{}"}}]}}}}}}}}"#,
            9_000_000_000 - lamports - 5_000,
            key(9),
            key(7),
            bs58::encode(data).into_string()
        )
    }

    fn genesis(fake: Fake, url: &str) -> Fake {
        fake.answer(
            url,
            "getGenesisHash",
            &format!(r#"{{"jsonrpc":"2.0","result":"{DEVNET_GENESIS}","id":1}}"#),
        )
    }

    #[test]
    fn history_needs_two_operators_agreeing_on_the_whole_answer() {
        let u = urls();
        // Triton (two URLs) and Sonic agree.
        let mut fake = Fake::default();
        for url in [&u[0], &u[2]] {
            fake = genesis(fake, url)
                .answer(url, "getSignaturesForAddress", &page(&[9, 8]))
                .answer(url, "getTransaction", &incoming(500_000_000));
        }
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        let (sigs, dissent) = rpc.signatures(&someone(), None, 100).unwrap();
        assert_eq!((sigs.len(), dissent), (2, false));
        let (effect, dissent) = rpc.transaction_effect(&sigs[0].id, &someone()).unwrap();
        let effect = effect.unwrap();
        assert_eq!(
            (effect.received, effect.plain_transfer, dissent),
            (500_000_000, true, false)
        );

        // A block time one knows and another doesn't yet is no disagreement.
        let untimed = |s: String| s.replace("1793319657", "null");
        let mut fake = genesis(genesis(Fake::default(), &u[0]), &u[2]);
        fake = fake
            .answer(&u[0], "getSignaturesForAddress", &page(&[9, 8]))
            .answer(&u[2], "getSignaturesForAddress", &untimed(page(&[9, 8])))
            .answer(&u[0], "getTransaction", &untimed(incoming(500_000_000)))
            .answer(&u[2], "getTransaction", &incoming(500_000_000));
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        let (sigs, dissent) = rpc.signatures(&someone(), None, 25).unwrap();
        assert_eq!((sigs.len(), dissent), (2, false));
        let (effect, dissent) = rpc.transaction_effect(&sigs[0].id, &someone()).unwrap();
        let effect = effect.unwrap();
        assert_eq!((effect.received, dissent), (500_000_000, false));
        // But a time is kept only when every agreeing server gave it alike:
        // no one server picks the date.
        assert_eq!((sigs[0].time, effect.time), (None, None));
        let later = |s: String| s.replace("1793319657", "1793319999");
        let mut fake = genesis(genesis(Fake::default(), &u[0]), &u[2]);
        fake = fake
            .answer(&u[0], "getSignaturesForAddress", &page(&[9, 8]))
            .answer(&u[2], "getSignaturesForAddress", &later(page(&[9, 8])))
            .answer(&u[0], "getTransaction", &incoming(500_000_000))
            .answer(&u[2], "getTransaction", &incoming(500_000_000));
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        let (sigs, _) = rpc.signatures(&someone(), None, 25).unwrap();
        assert_eq!(sigs[0].time, None);
        let (effect, _) = rpc.transaction_effect(&sigs[0].id, &someone()).unwrap();
        assert_eq!(
            effect.unwrap().time,
            Some(1_793_319_657),
            "both gave this one"
        );

        // Two operators agreeing they no longer keep it: not available.
        let gone = r#"{"jsonrpc":"2.0","result":null,"id":1}"#;
        let mut fake = genesis(genesis(Fake::default(), &u[0]), &u[2]);
        fake = fake
            .answer(&u[0], "getTransaction", gone)
            .answer(&u[2], "getTransaction", gone);
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        assert_eq!(
            rpc.transaction_effect(&sigs[0].id, &someone()),
            Ok((None, false))
        );
        // One saying so is not enough.
        let fake = genesis(Fake::default(), &u[0]).answer(&u[0], "getTransaction", gone);
        assert!(SolRpc::public(Cluster::Devnet, fake)
            .transaction_effect(&sigs[0].id, &someone())
            .is_err());

        // One operator answering is not enough: the balance's own answer.
        let fake =
            genesis(Fake::default(), &u[0]).answer(&u[0], "getSignaturesForAddress", &page(&[9]));
        assert_eq!(
            SolRpc::public(Cluster::Devnet, fake).signatures(&someone(), None, 25),
            Err(BalanceError::TooFewAnswers {
                answered: 1,
                needed: 2
            })
        );

        // Pages that differ, or effects that differ: nothing taken.
        let mut fake = genesis(genesis(Fake::default(), &u[0]), &u[2]);
        fake = fake
            .answer(&u[0], "getSignaturesForAddress", &page(&[9, 8]))
            .answer(&u[2], "getSignaturesForAddress", &page(&[9]))
            .answer(&u[0], "getTransaction", &incoming(500_000_000))
            .answer(&u[2], "getTransaction", &incoming(400_000_000));
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        assert_eq!(
            rpc.signatures(&someone(), None, 25),
            Err(BalanceError::Disagree)
        );
        assert_eq!(
            rpc.transaction_effect(&bs58::encode([9u8; 64]).into_string(), &someone()),
            Err(BalanceError::Disagree)
        );

        // A server's unreadable answer is no vote.
        let mut fake = genesis(genesis(Fake::default(), &u[0]), &u[2]);
        fake = fake
            .answer(&u[0], "getSignaturesForAddress", &page(&[9]))
            .answer(
                &u[2],
                "getSignaturesForAddress",
                r#"{"jsonrpc":"2.0","result":[{"signature":"x","slot":1}],"id":1}"#,
            );
        assert_eq!(
            SolRpc::public(Cluster::Devnet, fake).signatures(&someone(), None, 25),
            Err(BalanceError::TooFewAnswers {
                answered: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn base64_follows_rfc_4648() {
        for (plain, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(plain.as_bytes()), want);
        }
        assert_eq!(base64(&[0xff, 0xfe, 0xfd]), "//79");
    }

    fn signed() -> crate::transfer::SignedTransfer {
        crate::transfer::SignedTransfer {
            signature: [3; 64],
            bytes: vec![1, 2, 3],
        }
    }

    /// Sent once per operator; taken only when a provider answers with the
    /// payment's own id; a refusal is the answer when none takes it.
    #[test]
    fn a_payment_is_sent_once_per_operator_and_must_come_back_by_its_id() {
        let u = urls();
        let ok = |id: &str| format!(r#"{{"jsonrpc":"2.0","result":"{id}","id":1}}"#);
        let genesis = format!(r#"{{"jsonrpc":"2.0","result":"{DEVNET_GENESIS}","id":1}}"#);
        let tx = signed();
        let fake = |f: Fake| {
            u.iter()
                .fold(f, |f, url| f.answer(url, "getGenesisHash", &genesis))
        };
        let rpc = SolRpc::public(
            Cluster::Devnet,
            fake(Fake::default())
                .answer(&u[0], "sendTransaction", &ok(&tx.id()))
                .answer(&u[2], "sendTransaction", &ok(&tx.id())),
        );
        assert_eq!(rpc.send(&tx), Ok(()));
        // Triton's second URL isn't asked once its first took it.
        assert!(!rpc.transport.asked("sendTransaction").contains(&u[1]));
        // Another id back: not taken.
        let rpc = SolRpc::public(
            Cluster::Devnet,
            fake(Fake::default()).answer(&u[0], "sendTransaction", &ok("someoneelse")),
        );
        assert_eq!(rpc.send(&tx), Err(RpcError::Malformed));
        // Refused by the network (no funds): said.
        let refused = r#"{"jsonrpc":"2.0","error":{"code":-32002,"message":"no funds"},"id":1}"#;
        let rpc = SolRpc::public(
            Cluster::Devnet,
            fake(Fake::default()).answer(&u[0], "sendTransaction", refused),
        );
        assert_eq!(rpc.send(&tx), Err(RpcError::Refused(-32002)));
    }

    #[test]
    fn a_blockhash_must_be_32_bytes_from_a_provider_on_the_network() {
        let u = urls();
        let genesis = format!(r#"{{"jsonrpc":"2.0","result":"{DEVNET_GENESIS}","id":1}}"#);
        let hash = |h: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","result":{{"context":{{"slot":1}},"value":{{"blockhash":"{h}","lastValidBlockHeight":9}}}},"id":1}}"#
            )
        };
        let good = bs58::encode([9u8; 32]).into_string();
        let fake = Fake::default()
            .answer(&u[0], "getGenesisHash", &genesis)
            .answer(&u[0], "getLatestBlockhash", &hash("tooshort"))
            .answer(&u[2], "getGenesisHash", &genesis)
            .answer(&u[2], "getLatestBlockhash", &hash(&good));
        let rpc = SolRpc::public(Cluster::Devnet, fake);
        assert_eq!(rpc.latest_blockhash(), Ok([9; 32]));
    }

    #[test]
    fn a_small_balance_is_all_kept_for_rent() {
        let r = BalanceReading {
            lamports: 1_000,
            rent_min: RENT,
            agreeing: 2,
            disagreement: false,
        };
        assert_eq!(r.spendable(), 0);
        assert_eq!(r.kept_for_rent(), 1_000);
    }

    /// Against the real devnet providers: each is on devnet, the rent
    /// minimum is what they charge, and a balance comes back agreed. Needs
    /// the internet: `cargo test -p keystead-sol -- --ignored live_`.
    #[test]
    #[ignore = "needs the internet"]
    fn live_devnet_providers() {
        let rpc = SolRpc::public(Cluster::Devnet, Https::default());
        let reading = rpc
            .balance(&crate::parse_address("HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk").unwrap())
            .unwrap();
        eprintln!("{reading:?}");
        assert!(reading.agreeing >= 2);
        assert!(reading.rent_min > 0 && reading.rent_min < LAMPORTS_PER_SOL / 100);

        // A transfer signed here, checked by devnet's own validator: the
        // test phrase's account holds nothing, so the only complaint may
        // be the missing funds, never the format or the signature.
        let blockhash = rpc.latest_blockhash().unwrap();
        let seed = bip39::Mnemonic::parse(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap()
        .to_seed("");
        let key = crate::SolKeypair::from_seed(&seed);
        let to = SolAddress::from_bytes([7; 32]);
        let tx = crate::Transfer::new(key.address(), to, 1_000_000)
            .unwrap()
            .sign(&key, &blockhash)
            .unwrap();
        let sim = rpc
            .call(
                &rpc.providers()[0],
                "simulateTransaction",
                serde_json::json!([base64(&tx.bytes), { "encoding": "base64", "sigVerify": true }]),
            )
            .unwrap();
        let err = sim["value"]["err"].to_string();
        eprintln!("simulated: {err}");
        assert!(err.contains("AccountNotFound"), "{sim}");
        let fee = rpc
            .call(
                &rpc.providers()[0],
                "getFeeForMessage",
                serde_json::json!([
                    base64(&crate::Transfer::new(key.address(), to, 1).unwrap().message(&blockhash)),
                    { "commitment": "finalized" }
                ]),
            )
            .unwrap();
        assert_eq!(fee["value"].as_u64(), Some(crate::FEE_PER_SIGNATURE));
    }
}
