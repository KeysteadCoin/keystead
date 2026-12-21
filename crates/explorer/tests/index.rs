//! The transaction and address index (ADR 0110) against a pretend node:
//! payments and spends, blocks whose transactions the next block's votes
//! cancel, reorganisations, and the API's answers from it.

use std::sync::{Arc, Mutex};

use keystead_common::{address, Amount, Encode, Hash256};
use keystead_consensus::block::{PowProof, ID_FORMAT};
use keystead_consensus::tx::FIRST_EXTENSION_KIND;
use keystead_consensus::{
    Block, BlockHeader, LockHash, Network, OutPoint, OutputKind, SpendCondition, Tx, TxIn, TxOut,
    Witness,
};
use keystead_explorer::api::{Api, Body};
use keystead_explorer::backend::{Backend, BackendError};
use keystead_explorer::index::{AddressTx, Index, InputInfo};
use keystead_explorer::route::{Cursor, Route};
use serde_json::{json, Value};

const A: [u8; 32] = [0xa; 32];
const B: [u8; 32] = [0xb; 32];
const C: [u8; 32] = [0xc; 32];
const D: [u8; 32] = [0xd; 32];

/// One block of the pretend chain: whether the next block's votes
/// cancelled its transactions, and how many of its votes reject its
/// parent.
#[derive(Clone)]
struct Entry {
    block: Block,
    cancelled: bool,
    rejecting: u64,
}

/// A node serving an active chain, and the blocks it left.
#[derive(Default)]
struct Chain {
    active: Mutex<Vec<Entry>>,
    stale: Mutex<Vec<Block>>,
}

impl Chain {
    fn push(&self, txs: Vec<Tx>) -> Hash256 {
        self.push_tagged(txs, 0)
    }

    /// A block on the tip; `tag` makes another branch's block differ.
    fn push_tagged(&self, txs: Vec<Tx>, tag: u64) -> Hash256 {
        let mut active = self.active.lock().unwrap();
        let height = active.len() as u64;
        let prev_hash = active.last().map_or(Hash256::ZERO, |e| e.block.id());
        let block = Block {
            header: BlockHeader {
                // As regtest: genesis format 4, then ids that cover the
                // proof (ADR 0114), so a commitment isn't an id.
                version: if height == 0 { 4 } else { ID_FORMAT },
                prev_hash,
                merkle_root: Hash256::ZERO,
                filter_root: Hash256::ZERO,
                stake_root: Hash256::ZERO,
                reserved: Hash256::ZERO,
                time: height,
                bits: 0,
                algo: 0,
                nonce: height | tag << 32,
                extra: Hash256::ZERO,
            },
            pow_proof: PowProof::default(),
            txs,
            votes: Vec::new(),
            extensions: Vec::new(),
            attestations: Vec::new(),
            evidence: Vec::new(),
        };
        let hash = block.id();
        active.push(Entry {
            block,
            cancelled: false,
            rejecting: 0,
        });
        hash
    }

    /// The tip's votes cancel its parent's transactions.
    fn cancel_parent(&self) {
        let mut active = self.active.lock().unwrap();
        let n = active.len();
        active[n - 1].rejecting = 3;
        active[n - 2].cancelled = true;
    }

    /// Takes the active chain back to `height` blocks.
    fn truncate(&self, height: usize) {
        let mut active = self.active.lock().unwrap();
        for e in active.drain(height..) {
            self.stale.lock().unwrap().push(e.block);
        }
        if let Some(last) = active.last_mut() {
            last.cancelled = false;
        }
    }

    fn block_json(entry: &Entry, height: Option<u64>, active: bool) -> Value {
        json!({
            "hash": entry.block.id().to_string(),
            "height": height,
            "in_active_chain": active,
            "transactions_cancelled": entry.cancelled,
            "votes_rejecting_parent": entry.rejecting,
            "hex": hex::encode(entry.block.to_bytes()),
            "txids": entry.block.txs.iter().map(|t| t.txid().to_string()).collect::<Vec<_>>(),
            "time": entry.block.header.time,
            "algo": 0,
            "votes": 0,
        })
    }
}

impl Backend for Chain {
    fn rpc(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let active = self.active.lock().unwrap();
        let failed = |message: &str| BackendError::Rpc {
            code: -1,
            message: message.into(),
        };
        match method {
            "getblockcount" => Ok(json!(active.len() as u64 - 1)),
            "getblockhash" => {
                let height = params[0].as_u64().unwrap() as usize;
                active
                    .get(height)
                    .map(|e| json!(e.block.id().to_string()))
                    .ok_or_else(|| failed("height is beyond the chain tip"))
            }
            "getblock" => {
                let hash = params[0].as_str().unwrap();
                if let Some((h, e)) = active
                    .iter()
                    .enumerate()
                    .find(|(_, e)| e.block.id().to_string() == hash)
                {
                    return Ok(Self::block_json(e, Some(h as u64), true));
                }
                let stale = self.stale.lock().unwrap();
                match stale.iter().find(|b| b.id().to_string() == hash) {
                    Some(b) => Ok(Self::block_json(
                        &Entry {
                            block: b.clone(),
                            cancelled: false,
                            rejecting: 0,
                        },
                        None,
                        false,
                    )),
                    None => Err(failed("block not found")),
                }
            }
            "getmempoolentry" => Ok(Value::Null),
            "getblockchaininfo" => Ok(json!({"height": active.len() as u64 - 1})),
            _ => Err(BackendError::Unavailable),
        }
    }

    fn pool_stats(&self, _url: &str) -> Option<Value> {
        None
    }
}

fn coinbase(height: u32, to: [u8; 32], units: u64) -> Tx {
    Tx {
        version: 2,
        inputs: Vec::new(),
        outputs: vec![TxOut::pay(Amount::from_units(units), LockHash(to))],
        lock_time: height,
        extensions: Vec::new(),
    }
}

fn spend(coins: &[(Hash256, u32)], outputs: &[([u8; 32], u64)]) -> Tx {
    Tx {
        version: 2,
        inputs: coins
            .iter()
            .map(|&(txid, vout)| TxIn {
                prevout: OutPoint { txid, vout },
                witness: Witness::direct(SpendCondition::single([2; 33]), Vec::new()),
            })
            .collect(),
        outputs: outputs
            .iter()
            .map(|&(to, units)| TxOut::pay(Amount::from_units(units), LockHash(to)))
            .collect(),
        lock_time: 0,
        extensions: Vec::new(),
    }
}

fn balance(index: &Index, lock: &[u8; 32]) -> Option<u64> {
    index.address(lock).unwrap().map(|a| a.balance)
}

/// A pays C 30 and itself 19 back, a fee of 1, from its 50 at genesis.
fn paid() -> (Chain, Tx, Tx) {
    let chain = Chain::default();
    let genesis_pay = coinbase(0, A, 50);
    chain.push(vec![genesis_pay.clone()]);
    let pay = spend(&[(genesis_pay.txid(), 0)], &[(C, 30), (A, 19)]);
    chain.push(vec![coinbase(1, B, 5), pay.clone()]);
    (chain, genesis_pay, pay)
}

#[test]
fn payments_and_spends_are_found_by_txid_and_address() {
    let (chain, genesis_pay, pay) = paid();
    let index = Index::in_memory().unwrap();
    assert_eq!(index.sync(&chain, 100).unwrap(), 2);
    assert_eq!(index.sync(&chain, 100).unwrap(), 0);

    let tx = index.tx(&pay.txid()).unwrap().unwrap();
    assert_eq!(tx.height, 1);
    assert_eq!(tx.block_hash, chain.active.lock().unwrap()[1].block.id());
    assert_eq!(tx.time, 1);
    assert!(!tx.coinbase);
    assert_eq!(tx.size, pay.to_bytes().len() as u64);
    assert_eq!(tx.fee, 1);
    let outputs: Vec<_> = tx
        .outputs
        .iter()
        .map(|o| (o.lock, o.amount, o.kind.as_str()))
        .collect();
    assert_eq!(outputs, vec![(C, 30, "pay"), (A, 19, "pay")]);
    // The output it spent, with who held it.
    assert_eq!(
        tx.inputs,
        vec![InputInfo {
            prev_txid: genesis_pay.txid(),
            prev_vout: 0,
            lock: A,
            amount: 50,
        }]
    );
    let cb = index.tx(&genesis_pay.txid()).unwrap().unwrap();
    assert_eq!((cb.height, cb.fee, cb.coinbase), (0, 0, true));
    assert!(cb.inputs.is_empty());

    let a = index.address(&A).unwrap().unwrap();
    assert_eq!((a.balance, a.tx_count), (19, 2));
    // Change back to itself counts on both sides.
    assert_eq!((a.total_received, a.total_sent), (69, 50));
    assert!(!a.more);
    // Newest first, each with what it changed A's coins by.
    assert_eq!(
        a.txs,
        vec![
            AddressTx {
                txid: pay.txid(),
                height: 1,
                position: 1,
                time: 1,
                change: -31
            },
            AddressTx {
                txid: genesis_pay.txid(),
                height: 0,
                position: 0,
                time: 0,
                change: 50
            },
        ]
    );
    assert_eq!(balance(&index, &B), Some(5));
    assert_eq!(balance(&index, &C), Some(30));
    // Never touched: not found.
    assert_eq!(index.address(&D).unwrap(), None);
    assert_eq!(index.tx(&Hash256([9; 32])).unwrap(), None);
}

#[test]
fn a_block_whose_transactions_were_cancelled_counts_for_nothing_until_mined_again() {
    let (chain, _, pay) = paid();
    let index = Index::in_memory().unwrap();
    // C pays D in block 2; block 3's votes cancel block 2.
    let to_d = spend(&[(pay.txid(), 0)], &[(D, 30)]);
    chain.push(vec![coinbase(2, B, 5), to_d.clone()]);
    index.sync(&chain, 100).unwrap();
    assert_eq!(balance(&index, &D), Some(30));
    assert_eq!(balance(&index, &C), Some(0));
    chain.push(vec![coinbase(3, B, 5)]);
    chain.cancel_parent();
    index.sync(&chain, 100).unwrap();
    // It did not happen: D has nothing, C still has its 30, and the
    // payment (and block 2's coinbase) aren't found.
    assert_eq!(balance(&index, &D), None);
    assert_eq!(balance(&index, &C), Some(30));
    assert_eq!(index.tx(&to_d.txid()).unwrap(), None);
    assert_eq!(balance(&index, &B), Some(10));
    // Back in the mempool and mined again in block 4: found there.
    chain.push(vec![coinbase(4, B, 5), to_d.clone()]);
    index.sync(&chain, 100).unwrap();
    assert_eq!(index.tx(&to_d.txid()).unwrap().unwrap().height, 4);
    assert_eq!(balance(&index, &D), Some(30));
    assert_eq!(balance(&index, &C), Some(0));
    assert_eq!(index.address(&C).unwrap().unwrap().tx_count, 2);
}

/// The network page's active addresses, checked by hand against the chain:
/// block 0 pays A; block 1 pays B and has A pay C and itself; block 2 pays
/// D, but block 3's votes cancel block 2 (D never counts); block 3 pays B.
#[test]
fn active_addresses_count_each_address_once_and_skip_cancelled_blocks() {
    let (chain, _, _) = paid();
    let index = Index::in_memory().unwrap();
    chain.push(vec![coinbase(2, D, 5)]);
    chain.push(vec![coinbase(3, B, 5)]);
    chain.cancel_parent();
    index.sync(&chain, 100).unwrap();
    // Since time 0: A, B, C (D's block was cancelled).
    assert_eq!(index.active_addresses(0).unwrap(), 3);
    // Since time 1: block 1 touched A (spent and paid), B and C.
    assert_eq!(index.active_addresses(1).unwrap(), 3);
    // Since time 2: only block 3's B (block 2 cancelled).
    assert_eq!(index.active_addresses(2).unwrap(), 1);
    // Nothing that recent.
    assert_eq!(index.active_addresses(4).unwrap(), 0);
}

#[test]
fn a_reorganisation_drops_the_old_branch_and_follows_the_new() {
    let (chain, _, pay) = paid();
    let index = Index::in_memory().unwrap();
    let to_d = spend(&[(pay.txid(), 0)], &[(D, 30)]);
    chain.push(vec![coinbase(2, B, 5), to_d.clone()]);
    chain.push(vec![coinbase(3, B, 5)]);
    index.sync(&chain, 100).unwrap();
    assert_eq!(balance(&index, &D), Some(30));
    // Another branch from block 1, longer, without the payment to D.
    chain.truncate(2);
    for h in 2..5 {
        chain.push_tagged(vec![coinbase(h, A, 1)], 1);
    }
    index.sync(&chain, 100).unwrap();
    assert_eq!(
        index.top().unwrap().map(|(h, _)| h),
        Some(4),
        "follows the new tip"
    );
    assert_eq!(index.tx(&to_d.txid()).unwrap(), None);
    assert_eq!(balance(&index, &D), None);
    assert_eq!(balance(&index, &B), Some(5));
    assert_eq!(balance(&index, &A), Some(19 + 3));
}

#[test]
fn a_long_catch_up_goes_in_rounds_and_a_shorter_chain_is_followed_down() {
    let chain = Chain::default();
    for h in 0..10 {
        chain.push(vec![coinbase(h, A, 1)]);
    }
    let index = Index::in_memory().unwrap();
    assert_eq!(index.sync(&chain, 4).unwrap(), 4);
    assert_eq!(index.sync(&chain, 4).unwrap(), 4);
    assert_eq!(index.sync(&chain, 4).unwrap(), 2);
    assert_eq!(balance(&index, &A), Some(10));
    // The node's chain is now shorter (a restart from the same genesis):
    // what it no longer has is dropped.
    chain.truncate(3);
    index.sync(&chain, 4).unwrap();
    assert_eq!(index.top().unwrap().map(|(h, _)| h), Some(2));
    assert_eq!(balance(&index, &A), Some(3));
}

#[test]
fn the_index_is_kept_on_disk_and_reopened() {
    let (chain, _, pay) = paid();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.sqlite");
    Index::open(&path).unwrap().sync(&chain, 100).unwrap();
    let index = Index::open(&path).unwrap();
    assert_eq!(index.top().unwrap().map(|(h, _)| h), Some(1));
    assert!(index.tx(&pay.txid()).unwrap().is_some());
    assert_eq!(index.sync(&chain, 100).unwrap(), 0);
}

#[test]
fn only_coins_an_address_holds_count_toward_it() {
    // A's 50 at genesis; block 1 pays A 19 back, plus an extension output
    // naming A's lock (anyone's to spend, ADR 0047) worth 7.
    let chain = Chain::default();
    let genesis_pay = coinbase(0, A, 50);
    chain.push(vec![genesis_pay.clone()]);
    let mut pay = spend(&[(genesis_pay.txid(), 0)], &[(A, 19)]);
    pay.outputs.push(TxOut {
        amount: Amount::from_units(7),
        lock: LockHash(A),
        kind: OutputKind::extension(FIRST_EXTENSION_KIND, &[1, 2, 3]).unwrap(),
    });
    chain.push(vec![coinbase(1, B, 5), pay.clone()]);
    // Block 2: someone (B) spends that extension output.
    let take = spend(&[(pay.txid(), 1)], &[(B, 7)]);
    chain.push(vec![coinbase(2, B, 5), take.clone()]);
    let index = Index::in_memory().unwrap();
    index.sync(&chain, 100).unwrap();

    let a = index.address(&A).unwrap().unwrap();
    // Not 26, and the extension output's spend isn't A sending anything.
    assert_eq!(a.balance, 19);
    assert_eq!((a.total_received, a.total_sent), (69, 50));
    assert_eq!(a.tx_count, 2);
    assert_eq!(
        index.address_totals(&A).unwrap().unwrap().total_received,
        69
    );
    // The transaction itself still shows the output, by its kind.
    let shown = index.tx(&pay.txid()).unwrap().unwrap();
    assert_eq!(shown.outputs[1].kind, "extension");
    assert_eq!(balance(&index, &B), Some(5 + 5 + 7));
}

#[test]
fn a_block_left_on_top_by_a_reorganisation_is_no_longer_cancelled() {
    let (chain, _, pay) = paid();
    let to_d = spend(&[(pay.txid(), 0)], &[(D, 30)]);
    chain.push(vec![coinbase(2, B, 5), to_d.clone()]);
    chain.push(vec![coinbase(3, B, 5)]);
    chain.cancel_parent();
    let index = Index::in_memory().unwrap();
    index.sync(&chain, 100).unwrap();
    assert_eq!(balance(&index, &D), None);
    // The block that cancelled block 2 is replaced by nothing: block 2 is
    // the tip again, and nothing has cancelled it.
    chain.truncate(3);
    index.sync(&chain, 100).unwrap();
    assert_eq!(index.top().unwrap().map(|(h, _)| h), Some(2));
    assert_eq!(balance(&index, &D), Some(30));
    assert_eq!(index.tx(&to_d.txid()).unwrap().unwrap().height, 2);
}

#[test]
fn a_transaction_from_a_block_the_node_left_is_not_shown_as_mined() {
    let (chain, _, pay) = paid();
    let to_d = spend(&[(pay.txid(), 0)], &[(D, 30)]);
    chain.push(vec![coinbase(2, B, 5), to_d.clone()]);
    let chain = Arc::new(chain);
    let index = Arc::new(Index::in_memory().unwrap());
    index.sync(&*chain, 100).unwrap();
    let api = Api::new(chain.clone(), Network::Testnet.params(), Vec::new()).with_index(index);
    let route = Route::Tx {
        txid: to_d.txid().to_string(),
    };
    assert_eq!(api.answer(&route).status, 200);
    // The node drops block 2 before the index's next round: no longer
    // mined (and not waiting in this fake's mempool either).
    chain.truncate(2);
    assert_eq!(api.answer(&route).status, 404);
    // Another block 2 in its place: the index's copy names another hash.
    chain.push_tagged(vec![coinbase(2, A, 1)], 1);
    assert_eq!(api.answer(&route).status, 404);
}

#[test]
fn an_address_pages_back_through_its_transactions() {
    // A is paid by blocks 0 to 9's coinbases, then pays C from two of
    // them in block 10, beside block 10's own coinbase to A.
    let chain = Chain::default();
    let mut paid = Vec::new();
    for h in 0..10 {
        let cb = coinbase(h, A, 10);
        paid.push(cb.txid());
        chain.push(vec![cb]);
    }
    let pay = spend(&[(paid[0], 0), (paid[1], 0)], &[(C, 15)]);
    chain.push(vec![coinbase(10, A, 10), pay.clone()]);
    let index = Index::in_memory().unwrap();
    index.sync(&chain, 100).unwrap();

    let page = |limit, before| index.address_page(&A, limit, before).unwrap().unwrap();
    let first = page(3, None);
    assert_eq!(first.tx_count, 12);
    assert_eq!(
        (first.balance, first.total_received, first.total_sent),
        (90, 110, 20)
    );
    // Newest first; block 10 holds two of A's transactions, the payment
    // (position 1) before its coinbase (position 0).
    let at = |p: &keystead_explorer::index::AddressInfo| -> Vec<(u64, u64)> {
        p.txs.iter().map(|t| (t.height, t.position)).collect()
    };
    assert_eq!(at(&first), [(10, 1), (10, 0), (9, 0)]);
    assert!(first.more);
    // The next page starts after the last one shown, even inside a block.
    let cursor = first.txs[0].cursor();
    assert_eq!(cursor.text(), "10-1");
    assert_eq!(at(&page(2, Some(cursor))), [(10, 0), (9, 0)]);
    let second = page(3, Some(first.txs[2].cursor()));
    assert_eq!(at(&second), [(8, 0), (7, 0), (6, 0)]);
    // A bare height: everything below it.
    let low = page(
        100,
        Some(Cursor {
            height: 2,
            position: None,
        }),
    );
    assert_eq!(at(&low), [(1, 0), (0, 0)]);
    assert!(!low.more);
    // The last page says so; past the end is empty.
    assert!(page(
        100,
        Some(Cursor {
            height: 0,
            position: None
        })
    )
    .txs
    .is_empty());
    // A page of none still gives the totals.
    assert_eq!(page(0, None).total_received, 110);

    // What block 10's payment spent: its fee is 20 - 15.
    let hash10 = chain.active.lock().unwrap()[10].block.id();
    let spent = index.block_spent(10, &hash10).unwrap().unwrap();
    assert_eq!(spent.get(&pay.txid()), Some(&20));
    // Another hash at that height (the index is behind, or on a branch
    // the node left): not known.
    assert_eq!(index.block_spent(10, &Hash256([5; 32])).unwrap(), None);
    assert_eq!(index.block_spent(11, &hash10).unwrap(), None);
}

#[test]
fn the_api_answers_mined_transactions_and_addresses_from_the_index() {
    let (chain, genesis_pay, pay) = paid();
    let chain = Arc::new(chain);
    let index = Arc::new(Index::in_memory().unwrap());
    index.sync(&*chain, 100).unwrap();
    let params = Network::Testnet.params();
    let without = Api::new(chain.clone(), params, Vec::new());
    let api = Api::new(chain.clone(), params, Vec::new()).with_index(index);
    let search = Route::Search {
        hash: pay.txid().to_string(),
    };
    let by_txid = Route::Tx {
        txid: pay.txid().to_string(),
    };
    let address_of = |lock| Route::Address {
        lock,
        limit: 25,
        before: None,
    };
    // Without an index, as before: not found.
    assert_eq!(without.answer(&search).status, 404);
    assert_eq!(without.answer(&by_txid).status, 404);
    assert_eq!(without.answer(&address_of(A)).status, 404);

    let got = api.answer(&by_txid);
    assert_eq!(got.status, 200);
    assert_eq!(api.answer(&search), got);
    let Body::Json(tx) = got.body else {
        panic!("json")
    };
    let block1 = chain.active.lock().unwrap()[1].block.id().to_string();
    let addr = |lock: &[u8; 32]| address::encode(params.hrp, lock).unwrap();
    assert_eq!(
        tx,
        json!({
            "kind": "standard",
            "txid": pay.txid().to_string(),
            "block_height": 1,
            "block_hash": block1,
            "time": 1,
            "confirmations": 1,
            "final": false,
            "inputs": [{
                "txid": genesis_pay.txid().to_string(), "vout": 0,
                "address": addr(&A), "amount": "0.0000005",
            }],
            "input_count": 1,
            "outputs": [
                {"n": 0, "address": addr(&C), "amount": "0.0000003", "kind": "pay"},
                {"n": 1, "address": addr(&A), "amount": "0.00000019", "kind": "pay"},
            ],
            "output_count": 2,
            "fee": "0.00000001",
            "size": pay.to_bytes().len(),
        })
    );
    let Body::Json(cb) = api
        .answer(&Route::Tx {
            txid: genesis_pay.txid().to_string(),
        })
        .body
    else {
        panic!("json")
    };
    assert_eq!(cb["kind"], "coinbase");
    assert_eq!(cb["inputs"], json!([]));

    let got = api.answer(&address_of(A));
    assert_eq!(got.status, 200);
    let Body::Json(a) = got.body else {
        panic!("json")
    };
    assert_eq!(
        a,
        json!({
            "kind": "address",
            "address": addr(&A),
            "balance": "0.00000019",
            "total_received": "0.00000069",
            "total_sent": "0.0000005",
            "tx_count": 2,
            "txs": [
                {"txid": pay.txid().to_string(), "height": 1, "time": 1, "amount": "-0.00000031"},
                {"txid": genesis_pay.txid().to_string(), "height": 0, "time": 0, "amount": "0.0000005"},
            ],
            "next": null,
        })
    );
    // One a page: the cursor to the next.
    let Body::Json(one) = api
        .answer(&Route::Address {
            lock: A,
            limit: 1,
            before: None,
        })
        .body
    else {
        panic!("json")
    };
    assert_eq!(one["txs"].as_array().unwrap().len(), 1);
    assert_eq!(one["next"], "1-1");
    // An address never paid: not found.
    assert_eq!(api.answer(&address_of(D)).status, 404);
}

#[test]
fn a_block_is_found_by_its_commitment_and_the_answer_says_so() {
    let (chain, _, _) = paid();
    let chain = Arc::new(chain);
    let index = Arc::new(Index::in_memory().unwrap());
    index.sync(&*chain, 100).unwrap();
    let block = chain.active.lock().unwrap()[1].block.clone();
    let (id, commitment) = (block.id(), block.header.commitment());
    assert_ne!(id, commitment, "a format-5 block's id covers its proof");
    assert_eq!(index.by_commitment(&commitment).unwrap(), vec![id]);
    assert!(index.by_commitment(&id).unwrap().is_empty());

    let params = Network::Testnet.params();
    let without = Api::new(chain.clone(), params, Vec::new());
    let api = Api::new(chain.clone(), params, Vec::new()).with_index(index);
    let by = |hash: &Hash256| Route::BlockHash {
        hash: hash.to_string(),
    };
    let found = api.answer(&by(&id));
    assert_eq!(found.status, 200);
    let Body::Json(plain) = &found.body else {
        panic!("json")
    };
    assert!(plain.get("matched_commitment").is_none());
    // A commitment (what a pool shows) finds the block, and says so.
    let got = api.answer(&by(&commitment));
    assert_eq!(got.status, 200);
    let Body::Json(matched) = &got.body else {
        panic!("json")
    };
    assert_eq!(matched["hash"], json!(id.to_string()));
    assert_eq!(matched["matched_commitment"], json!(commitment.to_string()));
    let mut same = matched.clone();
    same.as_object_mut().unwrap().remove("matched_commitment");
    assert_eq!(&same, plain);
    // Without an index only the id finds it.
    assert_eq!(without.answer(&by(&commitment)).status, 404);
    assert_eq!(without.answer(&by(&id)).status, 200);
}
