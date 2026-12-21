//! The exchange adapter's RPC (`apps/kstd-exchange`): what reaches it from
//! a caller, before and after the secret. The head and `Authorization`
//! parsers, an amount, and a body parsed and each call dispatched against a
//! real (temporary) index and seed holding credited coins, beside a
//! scripted node that answers for those coins and refuses every
//! transaction: so the sends go through coin selection, the node's check of
//! each input, signing and the refusal path, and nothing is ever sent.
//!
//! Properties: never panics; a head accepted announces a body within the
//! limit; a batch accepted is within its limit; only the right secret is
//! accepted (as a Bearer token, or as Basic auth's password); an amount
//! accepted is whole base units above zero, and the same amount as text
//! reads the same; the credited balance never changes (every withdrawal is
//! refused, so its coins are freed again).
#![no_main]

use std::cell::RefCell;

use base64::Engine as _;
use keystead_common::{Amount, Hash256};
use keystead_consensus::{LockHash, Network, OutPoint, SpendCondition, Tx, TxIn, TxOut, Witness};
use keystead_wallet_core::keystore::KdfParams;
use keystead_wallet_core::HdRoot;
use kstd_exchange::addresses::Chain;
use kstd_exchange::methods::{amount_units, dispatch, Ctx};
use kstd_exchange::node::{BlockData, ChainInfo, NodeApi, NodeRefused};
use kstd_exchange::server::{authorized, parse_calls, parse_head, Calls, MAX_BATCH, MAX_BODY};
use kstd_exchange::state::State;
use kstd_exchange::status::Policy;
use kstd_exchange::withdraw::Limits;
use libfuzzer_sys::fuzz_target;
use serde_json::{json, Value};
use zeroize::Zeroizing;

const SECRET: &str = "the-right-secret-0123456789";
const NET: Network = Network::Regtest;
const COIN: u64 = 100_000_000;

/// Every method but `getnewaddress` (each call would add an address, and
/// the index would grow for the whole run).
const METHODS: &[&str] = &[
    "validateaddress",
    "getbalance",
    "getunconfirmedbalance",
    "listunspent",
    "listtransactions",
    "listsinceblock",
    "gettransaction",
    "getblockchaininfo",
    "sendtoaddress",
    "sendmany",
    "settxfee",
    "abandontransaction",
    "dumpprivkey",
];

/// A chain of three blocks, the second paying our address three coins,
/// final; it refuses every transaction sent.
struct Node {
    blocks: Vec<BlockData>,
    sent: RefCell<u64>,
}

impl NodeApi for Node {
    fn info(&self) -> anyhow::Result<ChainInfo> {
        let tip = self.blocks.last().unwrap();
        Ok(ChainInfo {
            network: NET.name().into(),
            height: tip.height,
            best_block_hash: tip.hash,
            final_height: Some(tip.height),
            synced: true,
            warnings: vec![],
            raw: json!({"network": NET.name(), "height": tip.height}),
        })
    }
    fn block_hash(&self, height: u64) -> anyhow::Result<Option<Hash256>> {
        Ok(self.blocks.get(height as usize).map(|b| b.hash))
    }
    fn block(&self, hash: &Hash256) -> anyhow::Result<BlockData> {
        self.blocks
            .iter()
            .find(|b| b.hash == *hash)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("block not found"))
    }
    fn send_raw(&self, _tx: &Tx) -> anyhow::Result<Hash256> {
        *self.sent.borrow_mut() += 1;
        Err(NodeRefused {
            method: "sendrawtransaction".into(),
            message: "refused by the fuzz node".into(),
        }
        .into())
    }
    fn txout(&self, outpoint: &OutPoint) -> anyhow::Result<Option<(u64, LockHash)>> {
        Ok(self
            .blocks
            .iter()
            .flat_map(|b| &b.txs)
            .find(|t| t.txid() == outpoint.txid)
            .and_then(|t| t.outputs.get(outpoint.vout as usize))
            .map(|o| (o.amount.units(), o.lock)))
    }
    fn in_mempool(&self, _txid: &Hash256) -> anyhow::Result<bool> {
        Ok(false)
    }
}

struct World {
    _tmp: tempfile::TempDir,
    state: State,
    root: HdRoot,
    node: Node,
    balance: Value,
}

fn ctx(w: &World) -> Ctx<'_> {
    Ctx {
        state: &w.state,
        root: Some(&w.root),
        network: NET,
        policy: Policy::for_network(NET),
        limits: Limits::default(),
        node: Some(&w.node),
        now: 1_900_000_000,
    }
}

/// Inputs before the world is made afresh: each refused send leaves a
/// record and a change address behind, and the index would otherwise grow
/// for the whole run.
const FRESH_EVERY: u32 = 5_000;

thread_local! {
    static WORLD: RefCell<(u32, World)> = RefCell::new((0, world()));
}

fn world() -> World {
    {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let fast = KdfParams { memory_kib: 64, iterations: 1, parallelism: 1 };
        let pass = "a long enough fuzz password";
        kstd_exchange::seed::import(
            &dir,
            NET,
            "legal winner thank year wave sausage worth useful legal winner thank yellow",
            pass,
            fast,
        )
        .unwrap();
        let root = kstd_exchange::seed::unlock(&dir, NET, pass).unwrap();
        let state = State::open(&dir, &root).unwrap();
        let ours = state.new_address(&root, Chain::Deposit, "fuzz", 1).unwrap().lock;
        let pay = |units: u64, tag: u8| Tx {
            version: 2,
            inputs: vec![TxIn {
                prevout: OutPoint { txid: Hash256([tag; 32]), vout: 0 },
                witness: Witness::direct(SpendCondition::single([2; 33]), vec![]),
            }],
            outputs: vec![TxOut::pay(Amount::from_units(units), ours)],
            lock_time: 0,
            extensions: vec![],
        };
        let genesis = NET.params().genesis_block().id();
        let b1 = Hash256([1; 32]);
        let b2 = Hash256([2; 32]);
        let block = |hash, prev, height, txs| BlockData { hash, prev, height, time: 1_800_000_000 + height * 60, txs, cancelled: false };
        let node = Node {
            blocks: vec![
                block(genesis, Hash256::ZERO, 0, vec![]),
                block(b1, genesis, 1, vec![pay(COIN, 7), pay(2 * COIN, 8)]),
                block(b2, b1, 2, vec![]),
            ],
            sent: RefCell::new(0),
        };
        kstd_exchange::scanner::scan(&state, &node, NET.name(), 1, None).unwrap();
        let mut w = World { _tmp: tmp, state, root, node, balance: Value::Null };
        w.balance = dispatch(&ctx(&w), "getbalance", &json!([])).unwrap();
        assert_eq!(w.balance, json!(3.0));
        w
    }
}

fuzz_target!(|data: &[u8]| {
    // The head: anything accepted announces a body within the limit.
    if let Ok(head) = parse_head(data) {
        assert!(head.content_length <= MAX_BODY);
    }

    if let Ok(text) = std::str::from_utf8(data) {
        // Only the secret itself opens the door.
        let secrets = [Zeroizing::new(SECRET.to_string())];
        if authorized(Some(text), &secrets) {
            let bearer = text.strip_prefix("Bearer ").map(str::trim) == Some(SECRET);
            let basic = text
                .strip_prefix("Basic ")
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok())
                .and_then(|d| {
                    d.iter()
                        .position(|&c| c == b':')
                        .map(|i| d[i + 1..] == *SECRET.as_bytes())
                })
                == Some(true);
            assert!(bearer || basic, "accepted without the secret: {text:?}");
        }
        // An amount read from text is whole base units above zero, and
        // reads the same again from its own decimal form.
        if let Ok(units) = amount_units(&Value::String(text.to_string())) {
            assert!(units > 0);
            let again = format!("{}.{:08}", units / 100_000_000, units % 100_000_000);
            assert_eq!(amount_units(&Value::String(again)).unwrap(), units);
        }
    }

    // A body, each call dispatched.
    let calls = match parse_calls(data) {
        Err(_) => return,
        Ok(Calls::One(call)) => vec![call],
        Ok(Calls::Batch(calls)) => {
            assert!(!calls.is_empty() && calls.len() <= MAX_BATCH);
            calls
        }
    };
    WORLD.with(|cell| {
        let mut cell = cell.borrow_mut();
        cell.0 += 1;
        if cell.0 >= FRESH_EVERY {
            *cell = (0, world());
        }
        let w = &cell.1;
        for call in calls.into_iter().flatten() {
            // The method name from the input when it is one we run, else a
            // fixed one picked by its length, so every method gets params.
            let method = if METHODS.contains(&call.method.as_str()) {
                call.method.clone()
            } else {
                METHODS[call.method.len() % METHODS.len()].to_string()
            };
            let _ = dispatch(&ctx(w), &method, &call.params);
        }
        // Every withdrawal was refused: the balance is as it was.
        assert_eq!(dispatch(&ctx(w), "getbalance", &json!([])).unwrap(), w.balance);
        let _ = w.node.sent.borrow();
    });
});
