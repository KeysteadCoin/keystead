//! ETH and USDC balances from several independent JSON-RPC providers
//! (ADR 0060; ADR 0098 #4; phase 8, stage 2).
//!
//! The wallet trusts no one server:
//! - every provider is first checked to be on the expected chain (its
//!   chain id);
//! - the **finalized** block is the one at least two operators agree on.
//!   Finalized blocks only move forward and providers lag by an epoch or
//!   so, so when their newest finalized blocks differ, the newest block at
//!   least two of them have reached is used, and they must agree on its
//!   hash;
//! - balances are read **at that block's hash**, and at least two must give
//!   the same number. One that differs is reported plainly, never silently
//!   outvoted.
//!
//! Anything newer than the finalized block can still be undone, so it is
//! never spendable (ADR 0098 #4). Each provider's newest ("latest") balance
//! is read too, and only the lowest is used: a payment on its way is shown
//! as confirming, a payment going out lowers what can be spent at once, and
//! a lying server can only make either smaller.
//!
//! The user's own node (Advanced mode) is trusted alone, but still checked
//! to be on the chain. Every answer is hostile input (engineering-rules.md,
//! Security): capped in size, parsed as JSON, and every number read as
//! exact hex, never a float.

use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

use keystead_common::quorum::{quorum, Quorum};

use crate::address::EthAddress;
use crate::amount::{UsdcUnits, Wei};
use crate::network::EthChain;
use crate::transfer::FeeQuote;
use crate::tx::SignedTx;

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
    /// Who runs it. Answers from one operator count once.
    pub operator: String,
}

impl Provider {
    fn new(name: &str, url: &str, operator: &str) -> Provider {
        Provider {
            name: name.into(),
            url: url.into(),
            operator: operator.into(),
        }
    }
}

/// The keyless public providers asked by default (ADR 0098, "Checked
/// before code", 2026-10-30: each answered with Sepolia's chain id, a
/// finalized block, and balances at a block hash, without a key). 1RPC's
/// finalized block ran an epoch behind the others; that is handled by
/// agreeing on the newest block two have reached. Mainnet has none until
/// ETH's review (ADR 0098 #3); ADR 0060's mainnet set is checked again then.
pub fn default_providers(chain: EthChain) -> Vec<Provider> {
    match chain {
        EthChain::Sepolia => vec![
            Provider::new(
                "PublicNode",
                "https://ethereum-sepolia-rpc.publicnode.com",
                "Allnodes",
            ),
            Provider::new(
                "Tenderly",
                "https://sepolia.gateway.tenderly.co",
                "Tenderly",
            ),
            Provider::new("1RPC", "https://1rpc.io/sepolia", "Automata"),
        ],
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
    #[error("the server is on another Ethereum network")]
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

/// A block, by number and hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub number: u64,
    pub hash: [u8; 32],
}

/// The account's ETH and USDC, and how far the providers agreed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Balances {
    /// The finalized block the balances were read at.
    pub block: Block,
    /// ETH at that block, as at least two providers gave it.
    pub eth: Wei,
    /// USDC at that block, as at least two gave it; on its own, so a USDC
    /// read that fails never hides the ETH balance.
    pub usdc: Result<UsdcUnits, BalanceError>,
    /// The newest balances: the [`AGREEING`]-th lowest of the providers'
    /// answers at their own head, counting only heads at or past the
    /// finalized block. One server alone can't move it either way; with
    /// fewer answers than that, none.
    pub eth_now: Option<Wei>,
    pub usdc_now: Option<UsdcUnits>,
    /// A payment from this account is newer than the finalized block (its
    /// newest nonce is higher). Then money coming in and going out can't be
    /// told apart from the balances alone, so nothing is shown as
    /// confirming. What the wallet itself sent and isn't final yet must
    /// still be taken off the spendable amount by the caller (the send
    /// record, stage 3).
    pub sent_since_final: bool,
    /// How many payments the account had made by the finalized block (its
    /// nonce there), as two agreed; and at the newest heads, the lowest any
    /// server gave (never below the finalized one).
    pub nonce: u64,
    pub nonce_now: Option<u64>,
    /// The highest newest-head nonce any server gave: for deciding a
    /// payment's nonce is still unused, where a lagging server mustn't
    /// count (review of stage 4, L-c).
    pub nonce_high: Option<u64>,
    /// How many providers gave the ETH balance.
    pub agreeing: usize,
    /// Some provider gave another block hash or balance: the app says so.
    pub disagreement: bool,
}

impl Balances {
    /// ETH that can be sent now, before the caller takes off its own sends
    /// that aren't final: finalized, and no more than the newest balance.
    pub fn spendable_eth(&self) -> Wei {
        Wei(self.eth.0.min(self.eth_now.map_or(self.eth.0, |w| w.0)))
    }

    /// ETH received but not finalized yet (shown under "Not spendable
    /// yet", about 13 minutes). None is claimed while a payment out is
    /// pending too: the difference may not be money coming in.
    pub fn confirming_eth(&self) -> Wei {
        if self.sent_since_final {
            return Wei(0);
        }
        Wei(self.eth_now.map_or(0, |w| w.0.saturating_sub(self.eth.0)))
    }

    pub fn spendable_usdc(&self) -> Option<UsdcUnits> {
        let usdc = self.usdc.clone().ok()?;
        Some(UsdcUnits(usdc.0.min(self.usdc_now.map_or(usdc.0, |u| u.0))))
    }

    pub fn confirming_usdc(&self) -> Option<UsdcUnits> {
        let usdc = self.usdc.clone().ok()?;
        if self.sent_since_final {
            return Some(UsdcUnits(0));
        }
        Some(UsdcUnits(
            self.usdc_now.map_or(0, |u| u.0.saturating_sub(usdc.0)),
        ))
    }
}

/// What code an address holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// None: an ordinary account, which only its key controls.
    None,
    /// An ordinary account whose key has handed control to the contract at
    /// this address (EIP-7702). That contract can move the account's money;
    /// for the wallet's own account, the app warns plainly.
    Delegated(EthAddress),
    /// A contract.
    Contract,
}

/// Why balances couldn't be shown.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BalanceError {
    /// Fewer providers than needed answered at all.
    #[error("not enough Ethereum servers answered ({answered} of {needed} needed)")]
    TooFewAnswers { answered: usize, needed: usize },
    /// Enough answered, but not enough gave the same answer.
    #[error("Ethereum servers disagree about this balance, so it isn't shown")]
    Disagree,
}

/// Several providers, checked against each other.
pub struct EthRpc<T: Transport> {
    providers: Vec<Provider>,
    transport: T,
    chain: EthChain,
    /// One trusted node of the user's, alone.
    own: bool,
    need: usize,
    /// Providers already found on the right chain.
    checked: Mutex<Vec<String>>,
}

impl<T: Transport> EthRpc<T> {
    /// The default providers for `chain`, two of which must agree.
    pub fn public(chain: EthChain, transport: T) -> EthRpc<T> {
        EthRpc {
            providers: default_providers(chain),
            transport,
            chain,
            own: false,
            need: AGREEING,
            checked: Mutex::new(Vec::new()),
        }
    }

    /// The user's own node, trusted alone (Advanced mode), but still
    /// checked to be on `chain`.
    pub fn own_node(url: &str, chain: EthChain, transport: T) -> EthRpc<T> {
        EthRpc {
            providers: vec![Provider::new("your own node", url, "you")],
            transport,
            chain,
            own: true,
            need: 1,
            checked: Mutex::new(Vec::new()),
        }
    }

    pub fn providers(&self) -> &[Provider] {
        &self.providers
    }

    /// Whether this is the user's own node, trusted alone.
    pub fn is_own_node(&self) -> bool {
        self.own
    }

    /// One provider of each operator, in order.
    fn one_per_operator(&self) -> Vec<&Provider> {
        let mut seen: Vec<&str> = Vec::new();
        let mut out = Vec::new();
        for p in &self.providers {
            if !seen.contains(&p.operator.as_str()) {
                seen.push(&p.operator);
                out.push(p);
            }
        }
        out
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
        let answer = self.transport.post(&provider.url, &body)?;
        if answer.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(RpcError::TooBig);
        }
        let mut value: serde_json::Value =
            serde_json::from_slice(&answer).map_err(|_| RpcError::Malformed)?;
        if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
            let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
            return Err(RpcError::Refused(code));
        }
        value
            .get_mut("result")
            .map(serde_json::Value::take)
            .ok_or(RpcError::Malformed)
    }

    /// Whether `provider` is on the expected chain (asked once, then
    /// remembered; a wrong answer is asked again next time).
    fn on_chain(&self, provider: &Provider) -> Result<(), RpcError> {
        if let Ok(checked) = self.checked.lock() {
            if checked.contains(&provider.url) {
                return Ok(());
            }
        }
        let id = self.call(provider, "eth_chainId", serde_json::json!([]))?;
        if quantity(&id)? != u128::from(self.chain.chain_id()) {
            return Err(RpcError::WrongNetwork);
        }
        if let Ok(mut checked) = self.checked.lock() {
            checked.push(provider.url.clone());
        }
        Ok(())
    }

    fn ask(
        &self,
        provider: &Provider,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        self.on_chain(provider)
            .and_then(|()| self.call(provider, method, params))
    }

    /// The finalized block at least [`AGREEING`] operators agree on, and
    /// whether any gave another hash for it. Every operator is asked for
    /// its newest finalized block; if those differ, the newest number at
    /// least that many have reached is asked of each that reached it.
    pub fn finalized(&self) -> Result<(Block, bool), BalanceError> {
        let heads: Vec<(&Provider, Block)> = self
            .one_per_operator()
            .into_iter()
            .filter_map(|p| {
                self.ask(
                    p,
                    "eth_getBlockByNumber",
                    serde_json::json!(["finalized", false]),
                )
                .and_then(|r| block(&r))
                .ok()
                .map(|b| (p, b))
            })
            .collect();
        if heads.len() < self.need {
            return Err(BalanceError::TooFewAnswers {
                answered: heads.len(),
                needed: self.need,
            });
        }
        let blocks: Vec<Block> = heads.iter().map(|(_, b)| *b).collect();
        if let Quorum::Agreed { value, .. } = quorum(&blocks, self.need) {
            // A server an epoch behind isn't disagreeing; one that names
            // another block at the same height is.
            let dissent = blocks
                .iter()
                .any(|b| b.number == value.number && b.hash != value.hash);
            return Ok((value, dissent));
        }
        // The newest number at least `need` operators have reached: a
        // server claiming a far newer one, or a far older one, alone moves
        // nothing. If they split on its hash (one of them lying), the next
        // lower reported number is tried, which the honest ones share.
        let mut numbers: Vec<u64> = blocks.iter().map(|b| b.number).collect();
        numbers.sort_unstable_by(|a, b| b.cmp(a));
        numbers.dedup();
        let reached = |n: u64| blocks.iter().filter(|b| b.number >= n).count();
        let mut last = BalanceError::Disagree;
        for &number in numbers.iter().filter(|&&n| reached(n) >= self.need) {
            let at: Vec<Block> = heads
                .iter()
                .filter(|(_, b)| b.number >= number)
                .filter_map(|(p, b)| {
                    if b.number == number {
                        return Some(*b);
                    }
                    self.ask(
                        p,
                        "eth_getBlockByNumber",
                        serde_json::json!([hex_quantity(u128::from(number)), false]),
                    )
                    .and_then(|r| block(&r))
                    .ok()
                    .filter(|got| got.number == number)
                })
                .collect();
            match quorum(&at, self.need) {
                Quorum::Agreed { value, dissent, .. } => return Ok((value, dissent)),
                Quorum::NoQuorum { answers, .. } if answers < self.need => {
                    last = BalanceError::TooFewAnswers {
                        answered: answers,
                        needed: self.need,
                    }
                }
                Quorum::NoQuorum { .. } => last = BalanceError::Disagree,
            }
        }
        Err(last)
    }

    /// The ETH and USDC of `address`: at the agreed finalized block, two
    /// agreeing on each, and the newest balances (see [`Balances`]).
    pub fn balances(&self, address: &EthAddress) -> Result<Balances, BalanceError> {
        let (block, block_dissent) = self.finalized()?;
        let at = serde_json::json!({ "blockHash": hex_bytes(&block.hash) });
        let who = hex_bytes(address.as_bytes());
        let (eth, agreeing, eth_dissent) =
            self.agreed("eth_getBalance", &serde_json::json!([who, at]), wei)?;
        let (nonce, _, nonce_dissent) = self.agreed(
            "eth_getTransactionCount",
            &serde_json::json!([who, at]),
            nonce_u64,
        )?;
        let usdc_call = self.usdc_call(address);
        let usdc = self
            .agreed("eth_call", &serde_json::json!([usdc_call, at]), usdc_units)
            .map(|(value, _, dissent)| (value, dissent));
        let usdc_dissent = usdc.as_ref().is_ok_and(|(_, d)| *d);

        // Each operator's newest balances, read at its own head's number,
        // and only from a head at or past the finalized block (one stuck
        // behind it would show money already spent, or not yet received).
        let mut eth_heads = Vec::new();
        let mut usdc_heads = Vec::new();
        let mut nonce_heads = Vec::new();
        let mut sent_since_final = false;
        for p in self.one_per_operator() {
            let Ok(head) = self
                .ask(p, "eth_blockNumber", serde_json::json!([]))
                .and_then(|r| quantity(&r))
            else {
                continue;
            };
            if head < u128::from(block.number) {
                continue;
            }
            let tag = hex_quantity(head);
            let read = |method: &str, params: serde_json::Value| self.ask(p, method, params);
            if let Ok(n) = read("eth_getTransactionCount", serde_json::json!([who, tag]))
                .and_then(|r| nonce_u64(&r))
            {
                // A server may claim a newer payment out; that only means
                // nothing is shown as confirming (the cautious side).
                sent_since_final |= n > nonce;
                nonce_heads.push(n);
            }
            if let Ok(w) =
                read("eth_getBalance", serde_json::json!([who, tag])).and_then(|r| wei(&r))
            {
                eth_heads.push(w);
            }
            if let Ok(u) =
                read("eth_call", serde_json::json!([usdc_call, tag])).and_then(|r| usdc_units(&r))
            {
                usdc_heads.push(u);
            }
        }
        Ok(Balances {
            block,
            eth,
            usdc: usdc.map(|(value, _)| value),
            eth_now: nth_lowest(eth_heads, self.need),
            usdc_now: nth_lowest(usdc_heads, self.need),
            nonce,
            // The lowest: a nonce too high would leave a gap the next
            // payment waits behind for ever; one too low is only refused
            // by the network (review of stage 3, M1).
            nonce_now: nonce_heads.iter().copied().min().map(|n| n.max(nonce)),
            nonce_high: nonce_heads.into_iter().max().map(|n| n.max(nonce)),
            sent_since_final,
            agreeing,
            disagreement: block_dissent || eth_dissent || nonce_dissent || usdc_dissent,
        })
    }

    /// The network's going rates: the newest block's base fee and the
    /// suggested tip. With more answers than [`AGREEING`], the
    /// [`AGREEING`]-th lowest, which one server alone can't move; with just
    /// that many, the lowest, so one server alone can't make a payment
    /// overpay (at worst it waits longer for a block). The fee limit and
    /// [`crate::transfer::MAX_FEE_PER_GAS`] bound the rest.
    pub fn fee_quote(&self) -> Result<FeeQuote, BalanceError> {
        let mut bases = Vec::new();
        let mut tips = Vec::new();
        for p in self.one_per_operator() {
            if let Ok(base) = self
                .ask(
                    p,
                    "eth_getBlockByNumber",
                    serde_json::json!(["latest", false]),
                )
                .and_then(|r| quantity(r.get("baseFeePerGas").ok_or(RpcError::Malformed)?))
            {
                bases.push(base);
            }
            if let Ok(tip) = self
                .ask(p, "eth_maxPriorityFeePerGas", serde_json::json!([]))
                .and_then(|r| quantity(&r))
            {
                tips.push(tip);
            }
        }
        let answered = bases.len().min(tips.len());
        match (cautious(bases, self.need), cautious(tips, self.need)) {
            (Some(base_fee), Some(tip)) => Ok(FeeQuote { base_fee, tip }),
            _ => Err(BalanceError::TooFewAnswers {
                answered,
                needed: self.need,
            }),
        }
    }

    /// What code `address` holds at the newest blocks. Any operator
    /// reporting code is believed: ETH sent with plain-payment gas to code
    /// fails and loses its fee, and an account of the wallet's own that
    /// has handed control to a contract must be told; so the cautious
    /// answer wins, and a lying server can only hold a payment back or
    /// raise a needless warning.
    pub fn code(&self, address: &EthAddress) -> Result<Code, BalanceError> {
        let who = hex_bytes(address.as_bytes());
        let mut answers = 0;
        for p in self.one_per_operator() {
            if let Ok(code) = self
                .ask(p, "eth_getCode", serde_json::json!([who, "latest"]))
                .and_then(|r| code_kind(&r))
            {
                if code != Code::None {
                    return Ok(code);
                }
                answers += 1;
            }
        }
        if answers < self.need {
            return Err(BalanceError::TooFewAnswers {
                answered: answers,
                needed: self.need,
            });
        }
        Ok(Code::None)
    }

    /// Whether `address` holds any code: a contract, or an account
    /// delegated to one.
    pub fn is_contract(&self, address: &EthAddress) -> Result<bool, BalanceError> {
        Ok(self.code(address)? != Code::None)
    }

    /// Whether any operator knows the transaction `hash`, waiting or in a
    /// block. Any one saying so is believed; "no" needs [`AGREEING`]
    /// operators answering null, and none knowing it. A lying server can
    /// so only keep a payment counted as on its way, never have one
    /// forgotten that is out.
    pub fn knows_tx(&self, hash: &[u8; 32]) -> Result<bool, BalanceError> {
        let id = hex_bytes(hash);
        let mut unknown = 0;
        for p in self.one_per_operator() {
            match self.ask(p, "eth_getTransactionByHash", serde_json::json!([id])) {
                Ok(v) if v.is_null() => unknown += 1,
                Ok(v) if v.is_object() => return Ok(true),
                _ => {}
            }
        }
        if unknown < self.need {
            return Err(BalanceError::TooFewAnswers {
                answered: unknown,
                needed: self.need,
            });
        }
        Ok(false)
    }

    /// Hands a signed payment to one provider of each operator. Taken when
    /// at least one answers with the payment's own id; otherwise the most
    /// telling refusal (the network's word: no funds, a nonce used).
    pub fn send(&self, tx: &SignedTx) -> Result<(), RpcError> {
        let params = serde_json::json!([hex_bytes(&tx.bytes)]);
        let id = hex_bytes(&tx.hash);
        let mut last = RpcError::Unreachable;
        let mut taken = false;
        for p in self.one_per_operator() {
            match self.ask(p, "eth_sendRawTransaction", params.clone()) {
                Ok(r) if r.as_str().is_some_and(|got| got.eq_ignore_ascii_case(&id)) => {
                    taken = true;
                }
                // An id that isn't ours: not taken, and not trusted.
                Ok(_) => last = keep_telling(last, RpcError::Malformed),
                Err(e) => last = keep_telling(last, e),
            }
        }
        if taken {
            Ok(())
        } else {
            Err(last)
        }
    }

    /// The receipt of the transaction `hash`, as [`AGREEING`] operators
    /// give it: none while it isn't in a block (or isn't known). Two must
    /// give the same answer, so one server alone can neither invent a fee
    /// nor hide that a payment was mined.
    pub fn receipt(&self, hash: &[u8; 32]) -> Result<Option<Receipt>, BalanceError> {
        let params = serde_json::json!([hex_bytes(hash)]);
        self.agreed("eth_getTransactionReceipt", &params, |r| {
            receipt_of(r, hash)
        })
        .map(|(value, _, _)| value)
    }

    /// The USDC `Transfer` events from or to `address` in blocks `from` to
    /// `to` (both included, at most [`MAX_LOG_WINDOW`] blocks), on this
    /// chain's pinned contract only. Asked as two questions, one with the
    /// address as the `from` topic and one as the `to` topic, each of one
    /// provider per operator until [`AGREEING`] give the same list.
    ///
    /// When they don't, what at least that many reported is returned, with
    /// `disputed` set: shown, and said, never invented or silently dropped.
    /// Ask only about finalized blocks, whose events never change.
    pub fn usdc_transfers(
        &self,
        address: &EthAddress,
        from: u64,
        to: u64,
    ) -> Result<TransferLogs, LogError> {
        if from > to || to - from >= MAX_LOG_WINDOW {
            return Err(LogError::BadRange);
        }
        let out = self.transfer_side(address, from, to, Side::From)?;
        let into = self.transfer_side(address, from, to, Side::To)?;
        let mut transfers = out.transfers;
        for t in into.transfers {
            if !transfers
                .iter()
                .any(|k| k.tx == t.tx && k.log_index == t.log_index)
            {
                transfers.push(t);
            }
        }
        transfers.sort_by_key(|t| (t.block, t.log_index, t.tx));
        Ok(TransferLogs {
            transfers,
            disputed: out.disputed || into.disputed,
            dissent: out.dissent || into.dissent,
        })
    }

    fn transfer_side(
        &self,
        address: &EthAddress,
        from: u64,
        to: u64,
        side: Side,
    ) -> Result<TransferLogs, LogError> {
        let me = serde_json::json!(hex_bytes(&address_topic(address)));
        let topic = serde_json::json!(hex_bytes(&TRANSFER_TOPIC));
        let topics = match side {
            Side::From => serde_json::json!([topic, me, null]),
            Side::To => serde_json::json!([topic, null, me]),
        };
        let usdc = self.chain.usdc_contract();
        let params = serde_json::json!([{
            "fromBlock": hex_quantity(u128::from(from)),
            "toBlock": hex_quantity(u128::from(to)),
            "address": hex_bytes(usdc.as_bytes()),
            "topics": topics,
        }]);
        let mut answers: Vec<Vec<UsdcTransfer>> = Vec::new();
        let mut too_long = 0usize;
        for p in self.one_per_operator() {
            if matches!(quorum(&answers, self.need), Quorum::Agreed { .. }) {
                break;
            }
            // A server on another chain, or not answering at all, says
            // nothing about ranges.
            if self.on_chain(p).is_err() {
                continue;
            }
            match self
                .call(p, "eth_getLogs", params.clone())
                .and_then(|r| transfer_logs(&r, &usdc, address, side, from, to))
            {
                Ok(list) => answers.push(list),
                // Too many events, or a range the provider won't search:
                // the caller asks again over fewer blocks.
                Err(RpcError::TooBig | RpcError::Refused(_)) => too_long += 1,
                Err(_) => {}
            }
        }
        match quorum(&answers, self.need) {
            Quorum::Agreed { value, dissent, .. } => Ok(TransferLogs {
                transfers: value,
                disputed: false,
                dissent,
            }),
            Quorum::NoQuorum { answers: n, .. } if n < self.need => {
                if too_long > 0 {
                    Err(LogError::RangeTooLong)
                } else {
                    Err(LogError::TooFewAnswers {
                        answered: n,
                        needed: self.need,
                    })
                }
            }
            Quorum::NoQuorum { .. } => {
                // Each event at least `need` operators reported.
                let mut held: Vec<UsdcTransfer> = Vec::new();
                for t in answers.iter().flatten() {
                    let votes = answers.iter().filter(|a| a.contains(t)).count();
                    if votes >= self.need && !held.contains(t) {
                        held.push(*t);
                    }
                }
                held.sort_by_key(|t| (t.block, t.log_index, t.tx));
                Ok(TransferLogs {
                    transfers: held,
                    disputed: true,
                    dissent: true,
                })
            }
        }
    }

    /// `balanceOf(address)` on this chain's pinned USDC contract.
    fn usdc_call(&self, address: &EthAddress) -> serde_json::Value {
        // The function selector: the first 4 bytes of
        // keccak256("balanceOf(address)").
        let mut data = vec![0x70, 0xa0, 0x82, 0x31];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(address.as_bytes());
        serde_json::json!({
            "to": hex_bytes(self.chain.usdc_contract().as_bytes()),
            "data": hex_bytes(&data),
        })
    }

    /// `method`'s answer, read by `read`, from one provider per operator,
    /// asked in order until enough agree: the value, its votes, and whether
    /// any differed.
    fn agreed<A: Eq + Clone>(
        &self,
        method: &str,
        params: &serde_json::Value,
        read: impl Fn(&serde_json::Value) -> Result<A, RpcError>,
    ) -> Result<(A, usize, bool), BalanceError> {
        let mut answers: Vec<A> = Vec::new();
        for provider in self.one_per_operator() {
            // Enough agree: the rest are asked only on a split.
            if matches!(quorum(&answers, self.need), Quorum::Agreed { .. }) {
                break;
            }
            if let Ok(value) = self
                .ask(provider, method, params.clone())
                .and_then(|r| read(&r))
            {
                answers.push(value);
            }
        }
        match quorum(&answers, self.need) {
            Quorum::Agreed {
                value,
                votes,
                dissent,
            } => Ok((value, votes, dissent)),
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

/// keccak256("Transfer(address,address,uint256)"): an ERC-20 transfer's
/// first topic.
pub const TRANSFER_TOPIC: [u8; 32] = [
    0xdd, 0xf2, 0x52, 0xad, 0x1b, 0xe2, 0xc8, 0x9b, 0x69, 0xc2, 0xb0, 0x68, 0xfc, 0x37, 0x8d, 0xaa,
    0x95, 0x2b, 0xa7, 0xf1, 0x63, 0xc4, 0xa1, 0x16, 0x28, 0xf5, 0x5a, 0x4d, 0xf5, 0x23, 0xb3, 0xef,
];
/// The most blocks asked about in one `eth_getLogs` (public providers cap
/// ranges; a provider refusing even this is asked over fewer).
pub const MAX_LOG_WINDOW: u64 = 1_000;
/// The most events one answer may hold (per direction): more is refused as
/// too long, and the range asked again over fewer blocks.
pub const MAX_LOGS_PER_WINDOW: usize = 200;

/// A transaction's receipt: where it was mined, and what it cost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub block: u64,
    pub gas_used: u64,
    pub effective_gas_price: u128,
    /// The network ran it; a failed one only cost its fee.
    pub success: bool,
}

impl Receipt {
    /// The fee actually paid: gas used × effective gas price.
    pub fn fee(&self) -> Wei {
        Wei(u128::from(self.gas_used).saturating_mul(self.effective_gas_price))
    }
}

/// One USDC `Transfer` event on the pinned contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsdcTransfer {
    pub block: u64,
    pub log_index: u64,
    pub tx: [u8; 32],
    pub from: EthAddress,
    pub to: EthAddress,
    pub amount: UsdcUnits,
}

/// What [`EthRpc::usdc_transfers`] found, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferLogs {
    pub transfers: Vec<UsdcTransfer>,
    /// The servers didn't agree on the whole list: `transfers` holds only
    /// what enough of them reported. Ask again later.
    pub disputed: bool,
    /// Enough agreed, but another server said something else.
    pub dissent: bool,
}

/// Why USDC's events couldn't be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LogError {
    #[error("not enough Ethereum servers answered ({answered} of {needed} needed)")]
    TooFewAnswers { answered: usize, needed: usize },
    /// Ask again over fewer blocks.
    #[error("Ethereum's servers wouldn't search that many blocks at once")]
    RangeTooLong,
    #[error("that isn't a range of blocks that can be asked about")]
    BadRange,
}

/// Which topic holds the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    From,
    To,
}

/// An address as an event topic: 12 zero bytes, then its 20.
fn address_topic(address: &EthAddress) -> [u8; 32] {
    let mut topic = [0u8; 32];
    topic[12..].copy_from_slice(address.as_bytes());
    topic
}

/// A topic holding an address; anything above its 20 bytes is malformed.
fn topic_address(v: &serde_json::Value) -> Result<EthAddress, RpcError> {
    let word = bytes32(v)?;
    if word[..12].iter().any(|&b| b != 0) {
        return Err(RpcError::Malformed);
    }
    let mut bytes = [0u8; 20];
    bytes.copy_from_slice(&word[12..]);
    Ok(EthAddress::from_bytes(bytes))
}

/// Exactly `0x` and 40 hex digits, as an address.
fn address20(v: &serde_json::Value) -> Result<EthAddress, RpcError> {
    let text = v.as_str().ok_or(RpcError::Malformed)?;
    let digits = text.strip_prefix("0x").ok_or(RpcError::Malformed)?;
    if digits.len() != 40 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::Malformed);
    }
    let mut bytes = [0u8; 20];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| RpcError::Malformed)?;
    }
    Ok(EthAddress::from_bytes(bytes))
}

fn field<'a>(v: &'a serde_json::Value, name: &str) -> Result<&'a serde_json::Value, RpcError> {
    v.get(name).ok_or(RpcError::Malformed)
}

/// `eth_getLogs`' answer, as hostile input: at most
/// [`MAX_LOGS_PER_WINDOW`] events (more is "too long"); events of any
/// other contract, of another kind, removed by a reorganisation, or not
/// about `me` on `side` are passed over; one in a block outside the range
/// asked, or with an amount no USDC could be, spoils the whole answer.
fn transfer_logs(
    v: &serde_json::Value,
    usdc: &EthAddress,
    me: &EthAddress,
    side: Side,
    from: u64,
    to: u64,
) -> Result<Vec<UsdcTransfer>, RpcError> {
    let logs = v.as_array().ok_or(RpcError::Malformed)?;
    if logs.len() > MAX_LOGS_PER_WINDOW {
        return Err(RpcError::TooBig);
    }
    let mut out = Vec::with_capacity(logs.len());
    for log in logs {
        if log.get("removed").and_then(serde_json::Value::as_bool) == Some(true) {
            continue;
        }
        if address20(field(log, "address")?)? != *usdc {
            continue;
        }
        let topics = field(log, "topics")?
            .as_array()
            .ok_or(RpcError::Malformed)?;
        if topics.len() != 3 || bytes32(&topics[0])? != TRANSFER_TOPIC {
            continue;
        }
        let (payer, payee) = (topic_address(&topics[1])?, topic_address(&topics[2])?);
        let ours = match side {
            Side::From => payer == *me,
            Side::To => payee == *me,
        };
        if !ours {
            continue;
        }
        let block = nonce_u64(field(log, "blockNumber")?)?;
        if block < from || block > to {
            return Err(RpcError::Malformed);
        }
        out.push(UsdcTransfer {
            block,
            log_index: nonce_u64(field(log, "logIndex")?)?,
            tx: bytes32(field(log, "transactionHash")?)?,
            from: payer,
            to: payee,
            amount: usdc_units(field(log, "data")?)?,
        });
    }
    out.sort_by_key(|t| (t.block, t.log_index, t.tx));
    out.dedup();
    Ok(out)
}

/// `eth_getTransactionReceipt`'s answer: `null` while not in a block; a
/// receipt for another transaction, or with a status other than 0 or 1,
/// is malformed.
fn receipt_of(v: &serde_json::Value, hash: &[u8; 32]) -> Result<Option<Receipt>, RpcError> {
    if v.is_null() {
        return Ok(None);
    }
    if bytes32(field(v, "transactionHash")?)? != *hash {
        return Err(RpcError::Malformed);
    }
    let success = match quantity(field(v, "status")?)? {
        0 => false,
        1 => true,
        _ => return Err(RpcError::Malformed),
    };
    Ok(Some(Receipt {
        block: nonce_u64(field(v, "blockNumber")?)?,
        gas_used: nonce_u64(field(v, "gasUsed")?)?,
        effective_gas_price: quantity(field(v, "effectiveGasPrice")?)?,
        success,
    }))
}

/// For fees: none with fewer than `need` answers; the lowest with exactly
/// `need`; the `need`-th lowest with more.
fn cautious<A: Ord>(mut values: Vec<A>, need: usize) -> Option<A> {
    if values.len() < need.max(1) {
        return None;
    }
    if values.len() == need.max(1) {
        return values.into_iter().min();
    }
    values.sort_unstable();
    Some(values.swap_remove(need.max(1) - 1))
}

/// The `need`-th lowest of `values`, or none with fewer answers. With
/// three answers and two needed, one lying server alone can neither raise
/// nor lower it past both honest ones. With only two it is the higher of
/// the two: a liar could then raise the confirming amount shown, but never
/// what can be spent, which stays at most the finalized balance.
fn nth_lowest<A: Ord>(mut values: Vec<A>, need: usize) -> Option<A> {
    values.sort_unstable();
    let i = need.max(1) - 1;
    (values.len() > i).then(|| values.swap_remove(i))
}

/// `0x` and lower-case hex of `bytes`.
fn hex_bytes(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    s
}

/// A JSON-RPC quantity: `0x` and the hex number without leading zeros.
fn hex_quantity(n: u128) -> String {
    format!("{n:#x}")
}

/// A quantity (`"0x…"`, 1 to 32 hex digits, no leading zeros) as an exact
/// `u128`. Anything
/// else (a JSON number, a float, a negative, more than 128 bits) is
/// malformed.
fn quantity(v: &serde_json::Value) -> Result<u128, RpcError> {
    let text = v.as_str().ok_or(RpcError::Malformed)?;
    let digits = text.strip_prefix("0x").ok_or(RpcError::Malformed)?;
    if digits.is_empty() || digits.len() > 32 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::Malformed);
    }
    // Canonical: no leading zeros, but "0x0" for zero.
    if digits.len() > 1 && digits.starts_with('0') {
        return Err(RpcError::Malformed);
    }
    u128::from_str_radix(digits, 16).map_err(|_| RpcError::Malformed)
}

/// Exactly `0x` and 64 hex digits, as 32 bytes.
fn bytes32(v: &serde_json::Value) -> Result<[u8; 32], RpcError> {
    let text = v.as_str().ok_or(RpcError::Malformed)?;
    let digits = text.strip_prefix("0x").ok_or(RpcError::Malformed)?;
    if digits.len() != 64 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::Malformed);
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).map_err(|_| RpcError::Malformed)?;
    }
    Ok(out)
}

/// A block object's number and hash.
fn block(v: &serde_json::Value) -> Result<Block, RpcError> {
    let number = quantity(v.get("number").ok_or(RpcError::Malformed)?)?;
    Ok(Block {
        number: u64::try_from(number).map_err(|_| RpcError::Malformed)?,
        hash: bytes32(v.get("hash").ok_or(RpcError::Malformed)?)?,
    })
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

/// `eth_getCode`'s answer: `"0x"` for none, else `0x` and an even number of
/// hex digits; EIP-7702's delegation is `0xef0100` and the delegate's 20
/// bytes.
fn code_kind(v: &serde_json::Value) -> Result<Code, RpcError> {
    let text = v.as_str().ok_or(RpcError::Malformed)?;
    let digits = text.strip_prefix("0x").ok_or(RpcError::Malformed)?;
    if digits.len() % 2 != 0 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RpcError::Malformed);
    }
    if digits.is_empty() {
        return Ok(Code::None);
    }
    match digits.strip_prefix("ef0100") {
        Some(delegate) if delegate.len() == 40 => {
            let mut bytes = [0u8; 20];
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&delegate[2 * i..2 * i + 2], 16)
                    .map_err(|_| RpcError::Malformed)?;
            }
            Ok(Code::Delegated(EthAddress::from_bytes(bytes)))
        }
        _ => Ok(Code::Contract),
    }
}

fn nonce_u64(v: &serde_json::Value) -> Result<u64, RpcError> {
    u64::try_from(quantity(v)?).map_err(|_| RpcError::Malformed)
}

fn wei(v: &serde_json::Value) -> Result<Wei, RpcError> {
    quantity(v).map(Wei)
}

/// `balanceOf`'s answer: one 32-byte word, read as USDC units. More than a
/// `u64` holds is no real balance, so it is malformed.
fn usdc_units(v: &serde_json::Value) -> Result<UsdcUnits, RpcError> {
    let word = bytes32(v)?;
    if word[..24].iter().any(|&b| b != 0) {
        return Err(RpcError::Malformed);
    }
    let mut low = [0u8; 8];
    low.copy_from_slice(&word[24..]);
    Ok(UsdcUnits(u64::from_be_bytes(low)))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const ME: &str = "0x9858EfFD232B4033E47d90003D41EC34EcaEda94";
    const URLS: [&str; 3] = [
        "https://ethereum-sepolia-rpc.publicnode.com",
        "https://sepolia.gateway.tenderly.co",
        "https://1rpc.io/sepolia",
    ];

    fn me() -> EthAddress {
        crate::parse_address(ME).unwrap().address
    }

    fn hash(n: u8) -> String {
        hex_bytes(&[n; 32])
    }

    fn q(n: u128) -> String {
        format!(r#""{}""#, hex_quantity(n))
    }

    /// Each URL answers by a rule on the request: the method, and for
    /// balances and nonces the block asked about (a hash or a number).
    #[derive(Default)]
    struct Fake {
        /// (url, key) -> raw "result" JSON; anything else is refused.
        answers: HashMap<(String, String), String>,
        asked: Mutex<Vec<(String, String)>>,
    }

    impl Fake {
        fn set(mut self, url: &str, key: &str, result: &str) -> Self {
            self.answers.insert((url.into(), key.into()), result.into());
            self
        }

        /// A provider on Sepolia whose finalized block is `n` (hash all
        /// `n`) and whose head is `n + 2`, with these balances at each and
        /// no payments out since the finalized block.
        fn provider(self, url: &str, n: u8, eth: u128, eth_now: u128, usdc: u64) -> Self {
            let head = hex_quantity(u128::from(n) + 2);
            self.set(url, "eth_chainId", r#""0xaa36a7""#)
                .set(
                    url,
                    "finalized",
                    &format!(
                        r#"{{"number":"{}","hash":"{}"}}"#,
                        hex_quantity(n.into()),
                        hash(n)
                    ),
                )
                .set(url, "eth_blockNumber", &format!(r#""{head}""#))
                .set(url, &format!("bal@{}", hash(n)), &q(eth))
                .set(url, &format!("bal@{head}"), &q(eth_now))
                .set(url, &format!("nonce@{}", hash(n)), &q(0))
                .set(url, &format!("nonce@{head}"), &q(0))
                .set(
                    url,
                    &format!("usdc@{}", hash(n)),
                    &format!(r#""{}""#, usdc_word(usdc)),
                )
                .set(
                    url,
                    &format!("usdc@{head}"),
                    &format!(r#""{}""#, usdc_word(usdc)),
                )
        }

        /// What `url` says block number `n` is (when asked by number).
        fn block_at(self, url: &str, n: u8, h: u8) -> Self {
            let key = format!("block#{}", hex_quantity(n.into()));
            self.set(
                url,
                &key,
                &format!(
                    r#"{{"number":"{}","hash":"{}"}}"#,
                    hex_quantity(n.into()),
                    hash(h)
                ),
            )
        }

        /// `url`'s answers about finalized block `n` (hash all `n`), when
        /// asked by its hash.
        fn at_block(self, url: &str, n: u8, eth: u128, usdc: u64) -> Self {
            self.set(url, &format!("bal@{}", hash(n)), &q(eth))
                .set(url, &format!("nonce@{}", hash(n)), &q(0))
                .set(
                    url,
                    &format!("usdc@{}", hash(n)),
                    &format!(r#""{}""#, usdc_word(usdc)),
                )
        }

        fn key(body: &serde_json::Value) -> String {
            let method = body["method"].as_str().unwrap();
            let params = &body["params"];
            let at = |p: &serde_json::Value| match p.as_str() {
                Some(tag) => tag.to_string(),
                None => p["blockHash"].as_str().unwrap().to_string(),
            };
            match method {
                "eth_getBlockByNumber" => match params[0].as_str().unwrap() {
                    "finalized" => "finalized".into(),
                    n => format!("block#{n}"),
                },
                "eth_getBalance" => format!("bal@{}", at(&params[1])),
                "eth_getTransactionCount" => format!("nonce@{}", at(&params[1])),
                "eth_call" => format!("usdc@{}", at(&params[1])),
                // By range and by which topic holds the account.
                "eth_getLogs" => {
                    let f = &params[0];
                    let side = if f["topics"][1].is_null() {
                        "to"
                    } else {
                        "from"
                    };
                    format!(
                        "logs@{}-{}:{side}",
                        f["fromBlock"].as_str().unwrap(),
                        f["toBlock"].as_str().unwrap()
                    )
                }
                other => other.into(),
            }
        }
    }

    fn usdc_word(units: u64) -> String {
        let mut word = [0u8; 32];
        word[24..].copy_from_slice(&units.to_be_bytes());
        hex_bytes(&word)
    }

    impl Transport for Fake {
        fn post(&self, url: &str, body: &[u8]) -> Result<Vec<u8>, RpcError> {
            let body: serde_json::Value = serde_json::from_slice(body).unwrap();
            let key = Fake::key(&body);
            self.asked.lock().unwrap().push((url.into(), key.clone()));
            match self.answers.get(&(url.to_string(), key)) {
                // `"error": null` beside a result is no error.
                Some(result) => Ok(format!(
                    r#"{{"jsonrpc":"2.0","id":1,"error":null,"result":{result}}}"#
                )
                .into_bytes()),
                None => Ok(
                    br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no"}}"#.to_vec(),
                ),
            }
        }
    }

    fn rpc(fake: Fake) -> EthRpc<Fake> {
        EthRpc::public(EthChain::Sepolia, fake)
    }

    #[test]
    fn two_agreeing_give_the_balance_at_the_finalized_block() {
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 7, 1_000_000)
            .provider(URLS[1], 9, 5, 6, 1_000_000)
            .provider(URLS[2], 9, 5, 7, 1_000_000);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!(
            b.block,
            Block {
                number: 9,
                hash: [9; 32]
            }
        );
        assert_eq!((b.eth, b.usdc.clone()), (Wei(5), Ok(UsdcUnits(1_000_000))));
        assert!(!b.disagreement && !b.sent_since_final);
        assert_eq!(b.agreeing, 2);
        // The second lowest newest balance (6, 7, 7): 2 wei on its way,
        // not spendable yet.
        assert_eq!(b.eth_now, Some(Wei(7)));
        assert_eq!((b.spendable_eth(), b.confirming_eth()), (Wei(5), Wei(2)));
        assert_eq!(b.spendable_usdc(), Some(UsdcUnits(1_000_000)));
    }

    #[test]
    fn a_payment_going_out_lowers_what_can_be_spent_at_once() {
        let fake = Fake::default()
            .provider(URLS[0], 9, 50, 20, 0)
            .provider(URLS[1], 9, 50, 20, 0);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!((b.spendable_eth(), b.confirming_eth()), (Wei(20), Wei(0)));
    }

    #[test]
    fn money_in_and_out_at_once_claims_nothing_confirming() {
        // 50 finalized; then 30 in and 10 out, not final: the newest is 70.
        // The nonce moved, so the 20 more isn't shown as money coming in.
        let fake = Fake::default()
            .provider(URLS[0], 9, 50, 70, 0)
            .set(URLS[0], "nonce@0xb", &q(1))
            .provider(URLS[1], 9, 50, 70, 0)
            .set(URLS[1], "nonce@0xb", &q(1));
        let b = rpc(fake).balances(&me()).unwrap();
        assert!(b.sent_since_final);
        assert_eq!((b.spendable_eth(), b.confirming_eth()), (Wei(50), Wei(0)));
        assert_eq!(b.confirming_usdc(), Some(UsdcUnits(0)));
    }

    #[test]
    fn a_lagging_provider_is_met_at_the_newest_block_two_have_reached() {
        // 1RPC's finalized block runs an epoch behind; the other two
        // agree.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 5, 5, 0)
            .provider(URLS[2], 8, 4, 5, 0);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!(b.block.number, 9);
        assert!(!b.disagreement, "being behind is no disagreement");

        // Another hash at the same height is.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 5, 5, 0)
            .provider(URLS[2], 9, 5, 5, 0)
            .set(
                URLS[2],
                "finalized",
                &format!(r#"{{"number":"0x9","hash":"{}"}}"#, hash(77)),
            );
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!(b.block.hash, [9; 32]);
        assert!(b.disagreement);

        // Two at different blocks: the newer is asked for the older by
        // number.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .block_at(URLS[0], 8, 8)
            .at_block(URLS[0], 8, 4, 0)
            .provider(URLS[1], 8, 4, 5, 0);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!(
            b.block,
            Block {
                number: 8,
                hash: [8; 32]
            }
        );
        assert_eq!(b.eth, Wei(4));
    }

    #[test]
    fn a_liar_and_a_lagging_server_still_meet_at_an_honest_block() {
        // The liar claims block 200 and a false hash for block 10; the
        // honest two are at 10 and 9. Block 10 splits, so block 9, which
        // both honest servers have, is used.
        let fake = Fake::default()
            .provider(URLS[0], 200, 999, 999, 999)
            .block_at(URLS[0], 10, 66)
            .block_at(URLS[0], 9, 66)
            .provider(URLS[1], 10, 5, 5, 0)
            .block_at(URLS[1], 9, 9)
            .at_block(URLS[1], 9, 5, 0)
            .provider(URLS[2], 9, 5, 5, 0);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!((b.block.number, b.block.hash, b.eth), (9, [9; 32], Wei(5)));
        assert!(b.disagreement);
    }

    #[test]
    fn one_server_alone_moves_nothing() {
        // A server claiming a far newer finalized block: the newest two
        // have reached is used.
        let fake = Fake::default()
            .provider(URLS[0], 200, 999, 999, 999)
            .provider(URLS[1], 9, 5, 5, 0)
            .provider(URLS[2], 9, 5, 5, 0);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!((b.block.number, b.eth), (9, Wei(5)));

        // A server answering 0 for the newest balance lowers nothing, and
        // one answering a fortune raises nothing.
        for liar in [0, 1_000_000] {
            let fake = Fake::default()
                .provider(URLS[0], 9, 50, liar, 0)
                .provider(URLS[1], 9, 50, 60, 0)
                .provider(URLS[2], 9, 50, 60, 0);
            let b = rpc(fake).balances(&me()).unwrap();
            assert_eq!(
                (b.spendable_eth(), b.confirming_eth()),
                (Wei(50), Wei(10)),
                "liar {liar}"
            );
        }

        // Two at one block with different hashes, and nobody else: no
        // finalized block is agreed.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 5, 5, 0)
            .set(
                URLS[1],
                "finalized",
                &format!(r#"{{"number":"0x9","hash":"{}"}}"#, hash(77)),
            );
        assert_eq!(rpc(fake).balances(&me()), Err(BalanceError::Disagree));

        // Balances that differ at the same block: not shown.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 6, 6, 0);
        assert_eq!(rpc(fake).balances(&me()), Err(BalanceError::Disagree));

        // Only one answers.
        let fake = Fake::default().provider(URLS[0], 9, 5, 5, 0);
        assert_eq!(
            rpc(fake).balances(&me()),
            Err(BalanceError::TooFewAnswers {
                answered: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn a_head_behind_the_finalized_block_is_not_read() {
        // A stuck server whose head (block 5) is behind the finalized
        // block would show money already spent: it isn't even asked, and
        // the other two give the newest reading.
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 5, 5, 0)
            .provider(URLS[2], 9, 5, 5, 0)
            .set(URLS[2], "eth_blockNumber", r#""0x5""#)
            .set(URLS[2], "bal@0x5", &q(55));
        let rpc = rpc(fake);
        let b = rpc.balances(&me()).unwrap();
        assert_eq!(b.eth_now, Some(Wei(5)));
        assert!(!rpc
            .transport
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|(url, key)| url == URLS[2] && key == "bal@0x5"));
    }

    #[test]
    fn usdc_failing_never_hides_the_eth_balance() {
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 3)
            .set(URLS[0], &format!("usdc@{}", hash(9)), r#""0x""#)
            .provider(URLS[1], 9, 5, 5, 3)
            .set(URLS[1], &format!("usdc@{}", hash(9)), r#""0x""#);
        let b = rpc(fake).balances(&me()).unwrap();
        assert_eq!(b.eth, Wei(5));
        assert_eq!(
            b.usdc,
            Err(BalanceError::TooFewAnswers {
                answered: 0,
                needed: 2
            })
        );
        assert_eq!((b.spendable_usdc(), b.confirming_usdc()), (None, None));
    }

    #[test]
    fn a_server_on_another_chain_is_not_asked_for_balances() {
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .provider(URLS[1], 9, 999, 999, 0)
            // Ethereum mainnet's chain id.
            .set(URLS[1], "eth_chainId", r#""0x1""#)
            .provider(URLS[2], 9, 5, 5, 0);
        let rpc = rpc(fake);
        let b = rpc.balances(&me()).unwrap();
        assert_eq!(b.eth, Wei(5));
        let asked = rpc.transport.asked.lock().unwrap();
        assert!(!asked
            .iter()
            .any(|(url, key)| url == URLS[1] && key != "eth_chainId"));
    }

    #[test]
    fn your_own_node_alone_is_enough() {
        let fake = Fake::default().provider("http://127.0.0.1:8545", 9, 5, 6, 3);
        let rpc = EthRpc::own_node("http://127.0.0.1:8545", EthChain::Sepolia, fake);
        assert!(rpc.is_own_node());
        let b = rpc.balances(&me()).unwrap();
        assert_eq!(
            (b.eth, b.usdc.clone(), b.agreeing),
            (Wei(5), Ok(UsdcUnits(3)), 1)
        );
        assert_eq!(b.eth_now, Some(Wei(6)));
    }

    #[test]
    fn the_usdc_call_is_balance_of_on_the_pinned_contract() {
        let rpc = rpc(Fake::default());
        let call = rpc.usdc_call(&me());
        assert_eq!(call["to"], "0x1c7d4b196cb0c7b01d743fbc6116a902379c7238");
        assert_eq!(
            call["data"],
            "0x70a082310000000000000000000000009858effd232b4033e47d90003d41ec34ecaeda94"
        );
        // The selector is keccak256("balanceOf(address)")[..4].
        use sha3::{Digest, Keccak256};
        assert_eq!(
            Keccak256::digest(b"balanceOf(address)")[..4],
            [0x70, 0xa0, 0x82, 0x31]
        );
    }

    #[test]
    fn hostile_numbers_are_refused() {
        use serde_json::json;
        assert_eq!(quantity(&json!("0x0")), Ok(0));
        assert_eq!(
            quantity(&json!("0xde0b6b3a7640000")),
            Ok(1_000_000_000_000_000_000)
        );
        assert_eq!(
            quantity(&json!(format!("0x{}", "f".repeat(32)))),
            Ok(u128::MAX)
        );
        for bad in [
            json!(5),
            json!(5.0),
            json!("5"),
            json!("0x"),
            json!("-0x5"),
            json!("0x-5"),
            json!("0x+5"),
            json!("0xg"),
            // Not canonical: leading zeros.
            json!("0x00"),
            json!("0x0001"),
            json!(format!("0x1{}", "0".repeat(32))),
            json!(null),
        ] {
            assert_eq!(quantity(&bad), Err(RpcError::Malformed), "{bad}");
        }
        assert_eq!(
            usdc_units(&json!(usdc_word(u64::MAX))),
            Ok(UsdcUnits(u64::MAX))
        );
        let mut big = [0u8; 32];
        big[23] = 1;
        assert_eq!(
            usdc_units(&json!(hex_bytes(&big))),
            Err(RpcError::Malformed)
        );
        assert_eq!(usdc_units(&json!("0x01")), Err(RpcError::Malformed));
        assert_eq!(
            block(&json!({"number": "0x1", "hash": "0x12"})),
            Err(RpcError::Malformed)
        );
        assert_eq!(
            block(&json!({"number": format!("0x1{}", "0".repeat(16)), "hash": hash(1)})),
            Err(RpcError::Malformed)
        );
    }

    #[test]
    fn the_nth_lowest_needs_enough_answers() {
        assert_eq!(nth_lowest(vec![7, 6, 7], 2), Some(7));
        assert_eq!(nth_lowest(vec![0, 6, 9], 2), Some(6));
        assert_eq!(nth_lowest(vec![6], 2), None);
        assert_eq!(nth_lowest(vec![6], 1), Some(6));
        assert_eq!(nth_lowest(Vec::<u8>::new(), 1), None);
    }

    #[test]
    fn the_nonces_come_from_the_finalized_block_and_the_heads() {
        let fake = Fake::default()
            .provider(URLS[0], 9, 5, 5, 0)
            .set(URLS[0], &format!("nonce@{}", hash(9)), &q(4))
            .set(URLS[0], "nonce@0xb", &q(6))
            .provider(URLS[1], 9, 5, 5, 0)
            .set(URLS[1], &format!("nonce@{}", hash(9)), &q(4))
            .set(URLS[1], "nonce@0xb", &q(5));
        let b = rpc(fake).balances(&me()).unwrap();
        // The lowest head nonce: one server claiming more can't open a gap.
        assert_eq!((b.nonce, b.nonce_now), (4, Some(5)));
        assert!(b.sent_since_final);
    }

    /// A provider's answers about fees, code and sending.
    fn sender(fake: Fake, url: &str, base: u128, tip: u128, code: &str) -> Fake {
        fake.set(url, "eth_chainId", r#""0xaa36a7""#)
            .set(
                url,
                "block#latest",
                &format!(
                    r#"{{"number":"0x10","hash":"{}","baseFeePerGas":"{}"}}"#,
                    hash(16),
                    hex_quantity(base)
                ),
            )
            .set(url, "eth_maxPriorityFeePerGas", &q(tip))
            .set(url, "eth_getCode", &format!(r#""{code}""#))
    }

    #[test]
    fn one_server_alone_moves_no_fee() {
        let fake = sender(Fake::default(), URLS[0], 1_000_000, 1_000_000, "0x");
        let fake = sender(fake, URLS[1], 17, 51, "0x");
        let fake = sender(fake, URLS[2], 18, 50, "0x");
        assert_eq!(
            rpc(fake).fee_quote(),
            Ok(FeeQuote {
                base_fee: 18,
                tip: 51
            })
        );
        // Only two answer, one of them lying high: the lower is used.
        let fake = sender(Fake::default(), URLS[0], 1_000_000, 1_000_000, "0x");
        let fake = sender(fake, URLS[1], 17, 51, "0x");
        assert_eq!(
            rpc(fake).fee_quote(),
            Ok(FeeQuote {
                base_fee: 17,
                tip: 51
            })
        );
        let fake = sender(Fake::default(), URLS[0], 17, 51, "0x");
        assert_eq!(
            rpc(fake).fee_quote(),
            Err(BalanceError::TooFewAnswers {
                answered: 1,
                needed: 2
            })
        );
    }

    #[test]
    fn any_server_seeing_code_makes_a_contract() {
        let fake = sender(Fake::default(), URLS[0], 1, 1, "0x");
        let fake = sender(fake, URLS[1], 1, 1, "0x");
        let fake = sender(fake, URLS[2], 1, 1, "0x6080");
        assert_eq!(rpc(fake).is_contract(&me()), Ok(true));
        let fake = sender(Fake::default(), URLS[0], 1, 1, "0x");
        let fake = sender(fake, URLS[1], 1, 1, "0x");
        assert_eq!(rpc(fake).is_contract(&me()), Ok(false));
        let fake = sender(Fake::default(), URLS[0], 1, 1, "0x");
        assert!(rpc(fake).is_contract(&me()).is_err());
        assert_eq!(
            code_kind(&serde_json::json!("0x6")),
            Err(RpcError::Malformed)
        );
        assert_eq!(
            code_kind(&serde_json::json!(
                "0xef0100386fd05a0e6a8c51f2abf3d6af4a86b1e2f1972a"
            )),
            Ok(Code::Delegated(
                crate::parse_address("0x386fd05a0e6a8c51f2abf3d6af4a86b1e2f1972a")
                    .unwrap()
                    .address
            ))
        );
        // Not quite a delegation: a contract.
        assert_eq!(
            code_kind(&serde_json::json!(
                "0xef0100386fd05a0e6a8c51f2abf3d6af4a86b1e2f1972a00"
            )),
            Ok(Code::Contract)
        );
        assert_eq!(code_kind(&serde_json::json!("0x")), Ok(Code::None));
    }

    #[test]
    fn a_payment_is_known_if_any_server_knows_it_and_unknown_only_if_two_say_so() {
        let tx = [0xcd; 32];
        let on = |f: Fake, url: &str| f.set(url, "eth_chainId", r#""0xaa36a7""#);
        let fake = on(on(on(Fake::default(), URLS[0]), URLS[1]), URLS[2])
            .set(URLS[0], "eth_getTransactionByHash", "null")
            .set(URLS[1], "eth_getTransactionByHash", "null")
            .set(URLS[2], "eth_getTransactionByHash", r#"{"nonce":"0x0"}"#);
        assert_eq!(rpc(fake).knows_tx(&tx), Ok(true));
        let fake = on(on(Fake::default(), URLS[0]), URLS[1])
            .set(URLS[0], "eth_getTransactionByHash", "null")
            .set(URLS[1], "eth_getTransactionByHash", "null");
        assert_eq!(rpc(fake).knows_tx(&tx), Ok(false));
        // One "null" and a refusal: not enough to say it is gone.
        let fake = on(on(Fake::default(), URLS[0]), URLS[1]).set(
            URLS[0],
            "eth_getTransactionByHash",
            "null",
        );
        assert!(rpc(fake).knows_tx(&tx).is_err());
    }

    #[test]
    fn a_payment_is_taken_only_with_its_own_id() {
        let tx = SignedTx {
            bytes: vec![2, 1, 2, 3],
            hash: [0xab; 32],
            nonce: 0,
        };
        let id = format!(
            r#""{}""#,
            hex_bytes(&tx.hash).to_uppercase().replace("0X", "0x")
        );
        let fake = Fake::default()
            .set(URLS[0], "eth_chainId", r#""0xaa36a7""#)
            .set(URLS[0], "eth_sendRawTransaction", &id);
        assert_eq!(rpc(fake).send(&tx), Ok(()));
        let fake = Fake::default()
            .set(URLS[0], "eth_chainId", r#""0xaa36a7""#)
            .set(
                URLS[0],
                "eth_sendRawTransaction",
                &format!(r#""{}""#, hash(1)),
            );
        assert_eq!(rpc(fake).send(&tx), Err(RpcError::Malformed));
        let fake = Fake::default().set(URLS[1], "eth_chainId", r#""0xaa36a7""#);
        assert_eq!(rpc(fake).send(&tx), Err(RpcError::Refused(-32000)));
    }

    const USDC: &str = "0x1c7d4b196cb0c7b01d743fbc6116a902379c7238";

    fn topic(address: &str) -> String {
        format!("0x{}{}", "0".repeat(24), address[2..].to_ascii_lowercase())
    }

    /// One `Transfer` event as a provider gives it.
    fn log(contract: &str, from: &str, to: &str, units: u64, block: u64, tx: u8) -> String {
        format!(
            r#"{{"address":"{contract}","topics":["{}","{}","{}"],"data":"{}","blockNumber":"{}","logIndex":"0x0","transactionHash":"{}","removed":false}}"#,
            hex_bytes(&TRANSFER_TOPIC),
            topic(from),
            topic(to),
            usdc_word(units),
            hex_quantity(block.into()),
            hash(tx)
        )
    }

    fn logs(list: &[String]) -> String {
        format!("[{}]", list.join(","))
    }

    const OTHER: &str = "0x6Fac4D18c912343BF86fa7049364Dd4E424Ab9C0";

    fn on(fake: Fake, url: &str) -> Fake {
        fake.set(url, "eth_chainId", r#""0xaa36a7""#)
    }

    #[test]
    fn the_transfer_topic_is_keccak_of_the_event() {
        use sha3::{Digest, Keccak256};
        assert_eq!(
            Keccak256::digest(b"Transfer(address,address,uint256)")[..],
            TRANSFER_TOPIC
        );
    }

    #[test]
    fn usdc_events_split_in_and_out_and_other_contracts_are_ignored() {
        let out = log(USDC, ME, OTHER, 2_500_000, 105, 1);
        // Another token's event, from the same account: not USDC.
        let fake_token = log(
            "0x0000000000000000000000000000000000000bad",
            ME,
            OTHER,
            9,
            106,
            2,
        );
        let into = log(USDC, OTHER, ME, 7_000_000, 107, 3);
        // A server slipping in an event not about this account.
        let stranger = log(USDC, OTHER, OTHER, 1, 108, 4);
        let mut fake = Fake::default();
        for url in &URLS[..2] {
            fake = on(fake, url)
                .set(
                    url,
                    "logs@0x64-0xc7:from",
                    &logs(&[out.clone(), fake_token.clone()]),
                )
                .set(
                    url,
                    "logs@0x64-0xc7:to",
                    &logs(&[into.clone(), stranger.clone()]),
                );
        }
        let found = rpc(fake).usdc_transfers(&me(), 100, 199).unwrap();
        assert!(!found.disputed && !found.dissent);
        let other = crate::parse_address(OTHER).unwrap().address;
        assert_eq!(
            found
                .transfers
                .iter()
                .map(|t| (t.block, t.from == me(), t.to == me(), t.amount))
                .collect::<Vec<_>>(),
            vec![
                (105, true, false, UsdcUnits(2_500_000)),
                (107, false, true, UsdcUnits(7_000_000))
            ]
        );
        assert_eq!(
            (found.transfers[0].to, found.transfers[1].from),
            (other, other)
        );
        assert_eq!(found.transfers[1].tx, [3; 32]);
    }

    #[test]
    fn servers_disagreeing_give_only_what_enough_reported_and_say_so() {
        let a = log(USDC, OTHER, ME, 1_000_000, 101, 1);
        let b = log(USDC, OTHER, ME, 2_000_000, 102, 2);
        let c = log(USDC, OTHER, ME, 3_000_000, 103, 3);
        let fake = on(on(on(Fake::default(), URLS[0]), URLS[1]), URLS[2])
            .set(URLS[0], "logs@0x64-0xc7:to", &logs(&[a.clone(), b]))
            .set(
                URLS[1],
                "logs@0x64-0xc7:to",
                &logs(std::slice::from_ref(&a)),
            )
            .set(URLS[2], "logs@0x64-0xc7:to", &logs(&[a, c]));
        let fake = URLS
            .iter()
            .fold(fake, |f, url| f.set(url, "logs@0x64-0xc7:from", "[]"));
        let found = rpc(fake).usdc_transfers(&me(), 100, 199).unwrap();
        assert!(found.disputed, "said, never silent");
        // Only the one all three reported: nothing invented.
        assert_eq!(found.transfers.len(), 1);
        assert_eq!(found.transfers[0].amount, UsdcUnits(1_000_000));

        // Two agree, a third differs: agreed, with the dissent said.
        let one = log(USDC, OTHER, ME, 1, 101, 1);
        let fake = on(on(on(Fake::default(), URLS[0]), URLS[1]), URLS[2])
            .set(
                URLS[0],
                "logs@0x64-0xc7:to",
                &logs(std::slice::from_ref(&one)),
            )
            .set(URLS[1], "logs@0x64-0xc7:to", "[]")
            .set(URLS[2], "logs@0x64-0xc7:to", &logs(&[one]));
        let fake = URLS
            .iter()
            .fold(fake, |f, url| f.set(url, "logs@0x64-0xc7:from", "[]"));
        let found = rpc(fake).usdc_transfers(&me(), 100, 199).unwrap();
        assert!(!found.disputed && found.dissent);
        assert_eq!(found.transfers.len(), 1);
    }

    #[test]
    fn oversized_or_hostile_answers_are_refused() {
        let many: Vec<String> = (0..=MAX_LOGS_PER_WINDOW as u64)
            .map(|i| log(USDC, OTHER, ME, 1, 100 + i % 50, (i % 200) as u8))
            .collect();
        let mut fake = Fake::default();
        for url in &URLS[..2] {
            fake = on(fake, url).set(url, "logs@0x64-0xc7:from", "[]").set(
                url,
                "logs@0x64-0xc7:to",
                &logs(&many),
            );
        }
        // Too many events: asked again over fewer blocks, never cut short.
        assert_eq!(
            rpc(fake).usdc_transfers(&me(), 100, 199),
            Err(LogError::RangeTooLong)
        );

        // A range providers refuse reads the same way.
        let fake = on(on(Fake::default(), URLS[0]), URLS[1]);
        assert_eq!(
            rpc(fake).usdc_transfers(&me(), 100, 199),
            Err(LogError::RangeTooLong)
        );
        // Never more than a window, nor backwards.
        let fake = on(on(Fake::default(), URLS[0]), URLS[1]);
        let r = rpc(fake);
        assert_eq!(
            r.usdc_transfers(&me(), 0, MAX_LOG_WINDOW),
            Err(LogError::BadRange)
        );
        assert_eq!(r.usdc_transfers(&me(), 5, 4), Err(LogError::BadRange));

        // An event outside the range asked, or an amount past a u64, spoils
        // the answer; with only one other answering, too few.
        let mut word = [0u8; 32];
        word[0] = 1;
        let huge = log(USDC, OTHER, ME, 0, 150, 1).replace(&usdc_word(0), &hex_bytes(&word));
        for bad in [log(USDC, OTHER, ME, 1, 500, 1), huge] {
            let fake = on(on(Fake::default(), URLS[0]), URLS[1])
                .set(URLS[0], "logs@0x64-0xc7:from", "[]")
                .set(URLS[1], "logs@0x64-0xc7:from", "[]")
                .set(
                    URLS[0],
                    "logs@0x64-0xc7:to",
                    &logs(std::slice::from_ref(&bad)),
                )
                .set(URLS[1], "logs@0x64-0xc7:to", "[]");
            assert_eq!(
                rpc(fake).usdc_transfers(&me(), 100, 199),
                Err(LogError::TooFewAnswers {
                    answered: 1,
                    needed: 2
                })
            );
        }
    }

    #[test]
    fn a_receipt_needs_two_agreeing_and_gives_the_fee_paid() {
        let tx = [0xab; 32];
        let answer = format!(
            r#"{{"transactionHash":"{}","blockNumber":"0x9","gasUsed":"0x5208","effectiveGasPrice":"0x3b9aca00","status":"0x1"}}"#,
            hex_bytes(&tx)
        );
        let fake = on(on(Fake::default(), URLS[0]), URLS[1])
            .set(URLS[0], "eth_getTransactionReceipt", &answer)
            .set(URLS[1], "eth_getTransactionReceipt", &answer);
        let got = rpc(fake).receipt(&tx).unwrap().unwrap();
        assert_eq!((got.block, got.success), (9, true));
        assert_eq!(got.fee(), Wei(21_000 * 1_000_000_000));

        // Not mined: both say null.
        let fake = on(on(Fake::default(), URLS[0]), URLS[1])
            .set(URLS[0], "eth_getTransactionReceipt", "null")
            .set(URLS[1], "eth_getTransactionReceipt", "null");
        assert_eq!(rpc(fake).receipt(&tx), Ok(None));

        // One says mined, one null: neither believed.
        let fake = on(on(Fake::default(), URLS[0]), URLS[1])
            .set(URLS[0], "eth_getTransactionReceipt", &answer)
            .set(URLS[1], "eth_getTransactionReceipt", "null");
        assert_eq!(rpc(fake).receipt(&tx), Err(BalanceError::Disagree));

        // Another transaction's receipt, or an odd status: malformed.
        assert_eq!(
            receipt_of(&serde_json::from_str(&answer).unwrap(), &[1; 32]),
            Err(RpcError::Malformed)
        );
        let odd = answer.replace(r#""status":"0x1""#, r#""status":"0x2""#);
        assert_eq!(
            receipt_of(&serde_json::from_str(&odd).unwrap(), &tx),
            Err(RpcError::Malformed)
        );
        assert_eq!(receipt_of(&serde_json::Value::Null, &tx), Ok(None));
    }
}
