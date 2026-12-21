//! Test helpers for other crates (feature `test-util`, never in a shipped
//! build): light-client updates made by hand, so wallet-core and the app
//! can test their Bitcoin and swap logic with no network, as this crate's
//! own tests do.

use std::sync::Arc;

use bdk_wallet::chain::{BlockId, CheckPoint, ConfirmationBlockTime, TxUpdate};
pub use bdk_wallet::Update;
use bitcoin::hashes::Hash;
use bitcoin::{BlockHash, Transaction};

/// The fake block at `height` (heights from 1): the same hash every time,
/// so updates made separately connect.
pub fn block(height: u32) -> BlockId {
    let mut bytes = [0u8; 32];
    bytes[..4].copy_from_slice(&height.to_le_bytes());
    bytes[31] = 0xb7;
    BlockId {
        height,
        hash: BlockHash::from_byte_array(bytes),
    }
}

/// An update from `start` (a wallet's or watch's checkpoint at or below
/// genesis or any earlier tip) adding fake blocks up to `tip`, with `txs`
/// confirmed in the block at `at`.
pub fn blocks(start: CheckPoint, tip: u32, txs: Vec<Transaction>, at: u32) -> Update {
    chain(
        start,
        tip,
        txs.into_iter().map(|tx| (tx, at)).collect(),
        Vec::new(),
    )
}

/// An update from `start` adding fake blocks up to `tip`, with each of
/// `confirmed` in the block at its height, and `unconfirmed` seen at time
/// 1,000.
pub fn chain(
    start: CheckPoint,
    tip: u32,
    confirmed: Vec<(Transaction, u32)>,
    unconfirmed: Vec<Transaction>,
) -> Update {
    chain_from(1_700_000_000, start, tip, confirmed, unconfirmed)
}

/// [`chain`], with block `h` stamped `base + 600 h`: for a test whose
/// payments must fall after a time it chose.
pub fn chain_from(
    base: u64,
    start: CheckPoint,
    tip: u32,
    confirmed: Vec<(Transaction, u32)>,
    unconfirmed: Vec<Transaction>,
) -> Update {
    let mut cp = start;
    for h in cp.height() + 1..=tip {
        cp = cp.insert(block(h));
    }
    let mut tx_update = TxUpdate::default();
    for (tx, height) in confirmed {
        let anchor = ConfirmationBlockTime {
            block_id: block(height),
            confirmation_time: base + u64::from(height) * 600,
        };
        tx_update.anchors.insert((anchor, tx.compute_txid()));
        tx_update.txs.push(Arc::new(tx));
    }
    for tx in unconfirmed {
        tx_update.seen_ats.insert((tx.compute_txid(), 1_000));
        tx_update.txs.push(Arc::new(tx));
    }
    Update {
        tx_update,
        chain: Some(cp),
        ..Default::default()
    }
}
