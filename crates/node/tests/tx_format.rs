//! Transaction format version 3 (ADR 0047): data outputs relay, are mined,
//! and never become coins; what no upgrade has given rules (extensions,
//! extension outputs) is valid in a block but never relayed or mined here.

mod common;

use common::*;
use keystead_common::Hash256;
use keystead_consensus::filter::{block_items, filter_root};
use keystead_consensus::pow::mine;
use keystead_consensus::{
    Block, IndexedSig, OutPoint, OutputKind, Tx, TxExtension, TxIn, TxOut, Witness,
    TX_VERSION_EXTENSIONS,
};
use keystead_node::chain::Chain;
use keystead_node::mempool::{Mempool, MempoolError};
use keystead_node::node::unix_now;
use keystead_wallet_core::sign_input;

/// The next block, with `extra` added by hand (as a miner with other
/// policy would), its roots recomputed, mined. `extra` pays no fee, so the
/// coinbase the template made stays right.
fn block_with(chain: &Chain, extra: Vec<Tx>) -> Block {
    let mut block = next_block(chain, &Mempool::default(), lock_of(&key(1)));
    block.txs.extend(extra);
    block.header.merkle_root = block.compute_merkle_root();
    block.header.filter_root = filter_root(&block, &chain.tip_filter_root());
    mine(&mut block.header, params()).unwrap();
    block
}

/// A matured coin of key 1's, from the first of 101 blocks mined.
fn matured(chain: &mut Chain) -> OutPoint {
    let blocks = mine_blocks(chain, 101, lock_of(&key(1)));
    finder_coin(&blocks[0])
}

#[test]
fn a_data_output_is_relayed_and_mined_and_never_becomes_a_coin() {
    let mut chain = new_chain();
    let coin = matured(&mut chain);
    let miner = key(1);
    let mut tx = spend(
        &chain,
        coin,
        &condition(&miner),
        &[&miner],
        lock_of(&key(2)),
        400_000,
    );
    tx.outputs.push(TxOut::data(b"rent, October").unwrap());
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    sign_input(&mut tx, 0, &spent, &condition(&miner), &[&miner], params()).unwrap();
    let mut mempool = Mempool::default();
    let txid = mempool.accept(tx, &chain).unwrap();
    let block = next_block(&chain, &mempool, lock_of(&miner));
    assert_eq!(block.txs.len(), 2);
    chain.accept_block(&block, unix_now()).unwrap();
    // The payment is a coin; the data output isn't, nor in the filter.
    assert!(chain.utxo(&OutPoint { txid, vout: 0 }).unwrap().is_some());
    assert!(chain.utxo(&OutPoint { txid, vout: 1 }).unwrap().is_none());
    assert!(!block_items(&block).contains(&vec![0u8; 32]));
    assert_eq!(utxo_total(&chain), chain.totals().minted);
}

#[test]
fn what_no_upgrade_has_given_rules_is_valid_in_a_block_but_never_relayed() {
    let mut chain = new_chain();
    let coin = matured(&mut chain);
    let miner = key(1);
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    // A version 3 transaction with an extension, and an extension output.
    let mut tx = Tx {
        version: TX_VERSION_EXTENSIONS,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness {
                condition: condition(&miner),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: spent.amount,
            lock: lock_of(&key(2)),
            kind: OutputKind::extension(9, b"later").unwrap(),
        }],
        lock_time: 0,
        extensions: vec![TxExtension {
            kind: 1,
            data: b"a later rule's".to_vec(),
        }],
    };
    sign_input(&mut tx, 0, &spent, &condition(&miner), &[&miner], params()).unwrap();
    // Never relayed: the extension, and (without it) the output.
    assert!(matches!(
        Mempool::default().accept(tx.clone(), &chain),
        Err(MempoolError::NonStandard(_))
    ));
    let mut bare = tx.clone();
    bare.extensions.clear();
    sign_input(
        &mut bare,
        0,
        &spent,
        &condition(&miner),
        &[&miner],
        params(),
    )
    .unwrap();
    assert!(matches!(
        Mempool::default().accept(bare, &chain),
        Err(MempoolError::NonStandard(_))
    ));
    // A miner with other policy puts it in a block: valid.
    let block = block_with(&chain, vec![tx.clone()]);
    chain.accept_block(&block, unix_now()).unwrap();
    let made = OutPoint {
        txid: tx.txid(),
        vout: 0,
    };
    assert!(chain.utxo(&made).unwrap().unwrap().output.is_extension());
    // Anyone may spend it (no signature is checked), but not through relay.
    let thief = key(7);
    let take = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: made,
            witness: Witness {
                condition: condition(&thief),
                sigs: vec![IndexedSig {
                    key_index: 0,
                    sig: [1; 64],
                }],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut::pay(spent.amount, lock_of(&thief))],
        lock_time: 0,
        extensions: Vec::new(),
    };
    assert!(matches!(
        Mempool::default().accept(take.clone(), &chain),
        Err(MempoolError::NonStandard(_))
    ));
    let block = block_with(&chain, vec![take.clone()]);
    chain.accept_block(&block, unix_now()).unwrap();
    assert!(chain.utxo(&made).unwrap().is_none());
    assert_eq!(balance(&chain, &lock_of(&thief)), spent.amount.units());
    assert_eq!(utxo_total(&chain), chain.totals().minted);
    let _ = Hash256::ZERO;
}

/// A block creating an extension output and one spending it, taken away by
/// a reorganisation: the coin set is as before, and neither transaction
/// comes back to the mempool (node policy, ADR 0047).
#[test]
fn a_reorganisation_takes_extension_outputs_away_cleanly() {
    use keystead_node::chain::Accepted;
    let mut chain = new_chain();
    let coin = matured(&mut chain);
    let miner = key(1);
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    let mut make = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness {
                condition: condition(&miner),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: spent.amount,
            lock: lock_of(&key(2)),
            kind: OutputKind::extension(9, b"").unwrap(),
        }],
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_input(
        &mut make,
        0,
        &spent,
        &condition(&miner),
        &[&miner],
        params(),
    )
    .unwrap();
    let made = OutPoint {
        txid: make.txid(),
        vout: 0,
    };
    let take = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: made,
            witness: Witness {
                condition: condition(&key(7)),
                sigs: vec![IndexedSig {
                    key_index: 0,
                    sig: [1; 64],
                }],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut::pay(spent.amount, lock_of(&key(7)))],
        lock_time: 0,
        extensions: Vec::new(),
    };
    let utxos_before = chain.utxos().unwrap();
    for tx in [make.clone(), take.clone()] {
        let block = block_with(&chain, vec![tx]);
        chain.accept_block(&block, unix_now()).unwrap();
    }
    assert!(chain.utxo(&made).unwrap().is_none());
    // A longer chain from genesis, without them.
    let mut other = new_chain();
    let longer = mine_blocks(&mut other, 104, lock_of(&key(5)));
    let mut mempool = Mempool::default();
    for block in &longer {
        if let Accepted::NewTip {
            connected,
            disconnected,
        } = chain.accept_block(block, unix_now()).unwrap()
        {
            mempool.chain_changed(&connected, &disconnected, &chain);
        }
    }
    assert_eq!(chain.tip_hash(), other.tip_hash());
    assert!(chain.utxo(&made).unwrap().is_none());
    assert!(!mempool.contains(&make.txid()) && !mempool.contains(&take.txid()));
    assert_eq!(utxo_total(&chain), chain.totals().minted);
    // None of the first chain's coins remain: its blocks are all undone.
    assert!(utxos_before
        .iter()
        .all(|(o, _)| chain.utxo(o).unwrap().is_none()));
}

/// An extension output naming the liquidity pool's lock is anyone's to
/// spend, so it is no part of the pool's total (ADR 0047 review).
#[test]
fn an_extension_output_never_counts_toward_a_funds_total() {
    use keystead_node::node::Node;
    let mut chain = new_chain();
    let coin = matured(&mut chain);
    let miner = key(1);
    let spent = chain.utxo(&coin).unwrap().unwrap().output;
    let mut fake = Tx {
        version: 2,
        inputs: vec![TxIn {
            prevout: coin,
            witness: Witness {
                condition: condition(&miner),
                sigs: vec![],
                path: keystead_consensus::SpendPath::Direct,
            },
        }],
        outputs: vec![TxOut {
            amount: spent.amount,
            lock: params().lp_lock,
            kind: OutputKind::extension(9, b"").unwrap(),
        }],
        lock_time: 0,
        extensions: Vec::new(),
    };
    sign_input(
        &mut fake,
        0,
        &spent,
        &condition(&miner),
        &[&miner],
        params(),
    )
    .unwrap();
    let block = block_with(&chain, vec![fake]);
    chain.accept_block(&block, unix_now()).unwrap();
    let held: u64 = chain
        .utxos_for(&params().lp_lock)
        .unwrap()
        .iter()
        .filter(|(_, e)| e.output.is_held())
        .map(|(_, e)| e.output.amount.units())
        .sum();
    // The extension output is there, at the pool's lock...
    assert_eq!(
        balance(&chain, &params().lp_lock),
        held + spent.amount.units()
    );
    // ...but the pool's total leaves it out.
    let node = Node::new(chain).unwrap();
    assert_eq!(node.chain_stats().unwrap().lp_units, held);
}
