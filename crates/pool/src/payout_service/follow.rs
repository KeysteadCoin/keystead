//! Following the chain (payout plan §2.8, §2.9): every few seconds, and
//! right after each send.
//!
//! 1. **Reorganisations.** The last block followed must still be the
//!    node's block at that height; if not, the journal is rewound to the
//!    fork point (payouts in dropped blocks go back to pending, coins
//!    received in them go).
//! 2. **New blocks**, up to [`MAX_BLOCKS_PER_POLL`] at a time: payouts found
//!    in them confirm; coins paying the service's address are recorded
//!    (coinbases too, for `gettransaction`'s `immature`/`generate`/
//!    `orphan`). Once a block has a successor, its cancellation by the
//!    successor's votes is final, and is recorded: payouts in a cancelled
//!    block go back to pending (the node returns them to its mempool), and
//!    its coins are marked cancelled.
//! 3. **Pending payouts**: waiting in the mempool is fine; neither waiting
//!    nor in a block, with every input still unspent, means **rebroadcast**
//!    the same signed bytes (same txid: it can't pay twice); an input spent
//!    by something else means **conflicted**, an alert, and never re-signed.
//! 4. **Unknown spends**: a coin that left the address without being an
//!    input of a journaled payout (and not lost to a reorganisation or a
//!    cancelled block) means the key was used elsewhere: sending **halts**
//!    until the operator runs `kstd-payout resume`.

use std::collections::BTreeMap;

use keystead_common::{Decode, Hash256};
use keystead_consensus::{LockHash, OutPoint, Tx};

use super::journal::{BlockRef, Journal, JournalError, PayoutState, Received};
use super::node::{NodeBlock, NodeClient, NodeCoin, NodeError};

/// Blocks followed in one poll, so catching up after a long stop is done
/// in steps between which the RPC still answers.
pub const MAX_BLOCKS_PER_POLL: u64 = 200;
/// On the very first start, how far below the tip the follower begins:
/// far enough back to know every coinbase still maturing (100 blocks).
pub const FIRST_START_DEPTH: u64 = 200;

/// What the follower needs from the node: [`NodeClient`], or a fake in
/// tests.
pub trait Chain {
    fn block_count(&self) -> Result<u64, NodeError>;
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, NodeError>;
    fn block(&self, hash: &Hash256) -> Result<NodeBlock, NodeError>;
    fn unspent(&self, address: &str) -> Result<Vec<NodeCoin>, NodeError>;
    fn is_unspent(&self, outpoint: &OutPoint) -> Result<bool, NodeError>;
    fn in_mempool(&self, txid: &Hash256) -> Result<bool, NodeError>;
    fn send(&self, tx: &Tx) -> Result<Hash256, NodeError>;
}

impl Chain for NodeClient {
    fn block_count(&self) -> Result<u64, NodeError> {
        NodeClient::block_count(self)
    }
    fn block_hash(&self, height: u64) -> Result<Option<Hash256>, NodeError> {
        NodeClient::block_hash(self, height)
    }
    fn block(&self, hash: &Hash256) -> Result<NodeBlock, NodeError> {
        NodeClient::block(self, hash)
    }
    fn unspent(&self, address: &str) -> Result<Vec<NodeCoin>, NodeError> {
        NodeClient::unspent(self, address)
    }
    fn is_unspent(&self, outpoint: &OutPoint) -> Result<bool, NodeError> {
        NodeClient::is_unspent(self, outpoint)
    }
    fn in_mempool(&self, txid: &Hash256) -> Result<bool, NodeError> {
        NodeClient::in_mempool(self, txid)
    }
    fn send(&self, tx: &Tx) -> Result<Hash256, NodeError> {
        NodeClient::send(self, tx)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FollowError {
    #[error("{0}")]
    Node(#[from] NodeError),
    #[error("{0}")]
    Journal(#[from] JournalError),
}

/// What one poll saw, for the log and the alerts.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PollReport {
    /// The node's tip height.
    pub tip: u64,
    /// The height the journal was rewound to, if a reorganisation happened.
    pub rewound_to: Option<u64>,
    pub confirmed: Vec<Hash256>,
    /// Payouts put back to pending by a cancelled block.
    pub uncancelled: Vec<Hash256>,
    pub rebroadcast: Vec<Hash256>,
    /// Pending payouts the node refused to take again, and why.
    pub refused: Vec<(Hash256, String)>,
    pub conflicted: Vec<Hash256>,
    /// Every block the node had was followed.
    pub caught_up: bool,
    /// Set when this poll halted sending: why.
    pub halted: Option<String>,
    /// The address's coins now.
    pub coins: Vec<NodeCoin>,
}

/// One poll. `lock` and `address` are the service's. Run it while holding
/// the service's send lock, so a rebroadcast never races a send (review H1).
pub fn poll(
    journal: &mut Journal,
    chain: &dyn Chain,
    lock: &LockHash,
    address: &str,
) -> Result<PollReport, FollowError> {
    let tip = chain.block_count()?;
    let mut report = PollReport {
        tip,
        ..PollReport::default()
    };

    // 1. A reorganisation since the last poll? The fork block itself is
    //    followed again too: its cancellation may have gone with its child
    //    (review H2c).
    let mut next = match journal.tip()? {
        None => tip.saturating_sub(FIRST_START_DEPTH).max(1),
        Some((height, hash)) => {
            if chain.block_hash(height)? == Some(hash) {
                height + 1
            } else {
                let fork = fork_point(journal, chain, height)?.saturating_sub(1);
                journal.rewind_above(fork)?;
                journal.note_rewind(fork)?;
                report.rewound_to = Some(fork);
                fork + 1
            }
        }
    };

    // 2. New blocks. A block's parent's cancellation is applied before the
    //    block is recorded, so an error leaves both for the next poll
    //    (review M1).
    let last = tip.min(next.saturating_add(MAX_BLOCKS_PER_POLL - 1));
    while next <= last {
        let Some(hash) = chain.block_hash(next)? else {
            break;
        };
        let block = chain.block(&hash)?;
        if next > 1 {
            if let Some(parent) = journal.block_at(next - 1)? {
                if journal.block_holds_entries(&parent)? {
                    let parent_block = chain.block(&parent)?;
                    apply_cancellation(journal, &parent_block, &mut report)?;
                }
            }
        }
        follow_block(journal, &block, lock, &mut report)?;
        journal.set_block(next, &hash)?;
        next += 1;
    }
    // Conflicts and unknown spends are judged only when every block the
    // node has is followed and no new one arrived meanwhile (review H2,
    // M2): otherwise a payout or a cancellation may sit in a block not yet
    // seen.
    let followed_to_tip = journal.tip()?.map(|(h, _)| h) == Some(tip);
    report.caught_up = followed_to_tip;

    // 3. Pending payouts.
    for p in journal.pending()? {
        if chain.in_mempool(&p.txid)? {
            continue;
        }
        let mut spent_elsewhere = false;
        for input in &p.inputs {
            if !chain.is_unspent(input)? {
                spent_elsewhere = true;
                break;
            }
        }
        if spent_elsewhere {
            if followed_to_tip && chain.block_count()? == tip {
                journal.set_payout_state(&p.txid, PayoutState::Conflicted, None)?;
                report.conflicted.push(p.txid);
            }
            continue;
        }
        let tx = Tx::from_bytes(&p.raw).map_err(|_| JournalError::Malformed)?;
        match chain.send(&tx) {
            Ok(_) => report.rebroadcast.push(p.txid),
            // Left for the next poll to retry, and said (review L3).
            Err(e) => report.refused.push((p.txid, e.0)),
        }
    }

    // 4. Unknown spends, against the snapshot of the last check.
    let now = chain.unspent(address)?;
    let now_map: BTreeMap<OutPoint, u64> = now.iter().map(|c| (c.outpoint, c.height)).collect();
    if followed_to_tip && chain.block_count()? == tip {
        if let Some(before) = journal.coins()? {
            // Coins of payouts that may still confirm; a conflicted
            // payout's coin taken by another transaction is an unknown
            // spend (review M2).
            let locked = journal.active_inputs()?;
            let rewound = journal.take_rewind()?;
            for (coin, height) in &before {
                if now_map.contains_key(coin) || locked.contains(coin) {
                    continue;
                }
                // Lost to a reorganisation, not spent.
                if rewound.is_some_and(|fork| *height > fork) {
                    continue;
                }
                // Its block's transactions were cancelled: it never existed.
                if journal.received_coin(coin)?.is_some_and(|r| r.cancelled) {
                    continue;
                }
                let reason = format!(
                    "a coin ({}:{}) was spent outside kstd-payout; check the key isn't used \
                     elsewhere, then run `kstd-payout resume`",
                    coin.txid, coin.vout
                );
                journal.set_halted(Some(&reason))?;
                report.halted = Some(reason);
                break;
            }
        }
        journal.set_coins(&now_map)?;
    } else if journal.coins()?.is_none() {
        journal.set_coins(&now_map)?;
    }
    report.coins = now;
    Ok(report)
}

/// The highest height below `from` whose followed block is still the
/// node's; as far down as the journal keeps blocks, then the bottom of what
/// it keeps (everything above is rescanned).
fn fork_point(journal: &Journal, chain: &dyn Chain, from: u64) -> Result<u64, FollowError> {
    let mut height = from;
    while height > 0 {
        height -= 1;
        match journal.block_at(height)? {
            Some(ours) if chain.block_hash(height)? == Some(ours) => return Ok(height),
            Some(_) => continue,
            None => return Ok(height),
        }
    }
    Ok(0)
}

/// Payouts confirmed and coins received in `block`.
fn follow_block(
    journal: &Journal,
    block: &NodeBlock,
    lock: &LockHash,
    report: &mut PollReport,
) -> Result<(), FollowError> {
    // Pending payouts, and conflicted ones: one marked so wrongly is put
    // right when its block is seen (review H2).
    let pending: BTreeMap<Hash256, ()> = journal
        .unresolved()?
        .into_iter()
        .map(|p| (p.txid, ()))
        .collect();
    for (index, tx) in block.block.txs.iter().enumerate() {
        let txid = tx.txid();
        let at = BlockRef {
            hash: block.hash,
            height: block.height,
            index: u32::try_from(index).unwrap_or(u32::MAX),
            time: block.time,
        };
        if pending.contains_key(&txid) {
            journal.set_payout_state(&txid, PayoutState::Confirmed, Some(at))?;
            report.confirmed.push(txid);
        }
        for (vout, output) in tx.outputs.iter().enumerate() {
            if output.lock == *lock {
                journal.add_received(&Received {
                    outpoint: OutPoint {
                        txid,
                        vout: u32::try_from(vout).unwrap_or(u32::MAX),
                    },
                    amount: output.amount.units(),
                    coinbase: index == 0,
                    block: at,
                    cancelled: block.cancelled,
                })?;
            }
        }
    }
    Ok(())
}

/// Records `block`'s cancellation as its successor's votes decided it.
fn apply_cancellation(
    journal: &Journal,
    block: &NodeBlock,
    report: &mut PollReport,
) -> Result<(), FollowError> {
    journal.set_block_cancelled(&block.hash, block.cancelled)?;
    if block.cancelled {
        for p in journal.payouts_in_block(&block.hash)? {
            journal.set_payout_state(&p.txid, PayoutState::Pending, None)?;
            report.uncancelled.push(p.txid);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_common::Amount;
    use keystead_consensus::TxOut;
    use std::cell::RefCell;

    use crate::payout_service::journal::{PaidOutput, Payout};

    const ME: &str = "rkstd1me";

    fn me() -> LockHash {
        LockHash([0xAA; 32])
    }

    /// A tiny chain the follower can read: blocks by height, coins, the
    /// mempool and what was sent.
    #[derive(Default)]
    struct Fake {
        blocks: RefCell<Vec<NodeBlock>>,
        coins: RefCell<Vec<NodeCoin>>,
        mempool: RefCell<Vec<Hash256>>,
        spent: RefCell<Vec<OutPoint>>,
        sent: RefCell<Vec<Hash256>>,
    }

    fn tx_paying(lock: LockHash, amount: u64, salt: u32) -> Tx {
        Tx {
            version: 2,
            inputs: Vec::new(),
            outputs: vec![TxOut::pay(Amount::from_units(amount), lock)],
            lock_time: salt,
            extensions: Vec::new(),
        }
    }

    impl Fake {
        /// Appends a block holding `txs` (the first is its coinbase).
        fn mine(&self, txs: Vec<Tx>, tag: u8) -> Hash256 {
            let mut blocks = self.blocks.borrow_mut();
            let height = blocks.len() as u64 + 1;
            let mut block = keystead_consensus::Network::Regtest
                .params()
                .genesis_block();
            block.txs = txs;
            let hash = Hash256([tag; 32]);
            blocks.push(NodeBlock {
                hash,
                height,
                time: height * 60,
                cancelled: false,
                block,
            });
            hash
        }

        fn cancel(&self, height: u64) {
            self.blocks.borrow_mut()[height as usize - 1].cancelled = true;
        }

        /// Drops blocks above `height` (a reorganisation).
        fn rewind(&self, height: u64) {
            self.blocks.borrow_mut().truncate(height as usize);
        }
    }

    impl Chain for Fake {
        fn block_count(&self) -> Result<u64, NodeError> {
            Ok(self.blocks.borrow().len() as u64)
        }
        fn block_hash(&self, height: u64) -> Result<Option<Hash256>, NodeError> {
            Ok(height
                .checked_sub(1)
                .and_then(|i| self.blocks.borrow().get(i as usize).map(|b| b.hash)))
        }
        fn block(&self, hash: &Hash256) -> Result<NodeBlock, NodeError> {
            self.blocks
                .borrow()
                .iter()
                .find(|b| b.hash == *hash)
                .cloned()
                .ok_or_else(|| NodeError("block not found".into()))
        }
        fn unspent(&self, _: &str) -> Result<Vec<NodeCoin>, NodeError> {
            Ok(self.coins.borrow().clone())
        }
        fn is_unspent(&self, o: &OutPoint) -> Result<bool, NodeError> {
            Ok(!self.spent.borrow().contains(o))
        }
        fn in_mempool(&self, txid: &Hash256) -> Result<bool, NodeError> {
            Ok(self.mempool.borrow().contains(txid))
        }
        fn send(&self, tx: &Tx) -> Result<Hash256, NodeError> {
            self.sent.borrow_mut().push(tx.txid());
            Ok(tx.txid())
        }
    }

    fn coin(o: OutPoint, height: u64) -> NodeCoin {
        NodeCoin {
            outpoint: o,
            amount: 1_000,
            height,
            coinbase: false,
            kind: "pay".into(),
            spendable: true,
        }
    }

    fn journaled(journal: &mut Journal, tx: &Tx, inputs: Vec<OutPoint>) {
        journal
            .record_payout(&Payout {
                txid: tx.txid(),
                raw: keystead_common::Encode::to_bytes(tx),
                created: 1,
                state: PayoutState::Pending,
                block: None,
                fee: 1,
                total: 10,
                change: 0,
                comment: None,
                request_key: format!("{}", tx.txid()),
                outputs: vec![PaidOutput {
                    address: "rkstd1them".into(),
                    amount: 10,
                    vout: 0,
                }],
                inputs,
            })
            .unwrap();
    }

    #[test]
    fn coinbases_and_payouts_are_followed_through_cancellation() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        let coinbase = tx_paying(me(), 499, 1);
        let b1 = chain.mine(vec![coinbase.clone()], 1);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.tip, 1);
        let got = j.received_by(&coinbase.txid()).unwrap();
        assert!(got[0].coinbase && !got[0].cancelled && got[0].block.hash == b1);

        // A payout, journaled before broadcast, then mined in block 2.
        let payout = tx_paying(LockHash([7; 32]), 10, 2);
        let input = OutPoint {
            txid: Hash256([0x11; 32]),
            vout: 0,
        };
        journaled(&mut j, &payout, vec![input]);
        chain.mine(
            vec![tx_paying(LockHash([1; 32]), 499, 3), payout.clone()],
            2,
        );
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.confirmed, vec![payout.txid()]);
        let p = j.payout(&payout.txid()).unwrap().unwrap();
        assert_eq!(p.state, PayoutState::Confirmed);
        assert_eq!(p.block.unwrap().index, 1);

        // Block 3's votes cancel block 2: the payout goes back to pending.
        chain.cancel(2);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 499, 4)], 3);
        chain.mempool.borrow_mut().push(payout.txid());
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.uncancelled, vec![payout.txid()]);
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Pending
        );
        // Waiting in the mempool: not rebroadcast.
        assert!(r.rebroadcast.is_empty());
    }

    #[test]
    fn a_cancelled_coinbase_is_marked_orphaned() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        let coinbase = tx_paying(me(), 499, 1);
        chain.mine(vec![coinbase.clone()], 1);
        poll(&mut j, &chain, &me(), ME).unwrap();
        chain.cancel(1);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 499, 2)], 2);
        poll(&mut j, &chain, &me(), ME).unwrap();
        assert!(j.received_by(&coinbase.txid()).unwrap()[0].cancelled);
    }

    #[test]
    fn a_reorganisation_rewinds_and_refollows() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let payout = tx_paying(LockHash([7; 32]), 10, 9);
        journaled(&mut j, &payout, vec![]);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 2), payout.clone()], 2);
        let mine_coin = tx_paying(me(), 5, 3);
        chain.mine(vec![mine_coin.clone()], 3);
        poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Confirmed
        );
        // Blocks 2 and 3 are replaced by another branch without them.
        chain.rewind(1);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 4)], 0x22);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.rewound_to, Some(0));
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Pending
        );
        assert!(j.received_by(&mine_coin.txid()).unwrap().is_empty());
        // Not in the mempool and its (no) inputs unspent: rebroadcast.
        assert_eq!(r.rebroadcast, vec![payout.txid()]);
        assert_eq!(chain.sent.borrow().as_slice(), &[payout.txid()]);
    }

    #[test]
    fn a_payout_whose_coin_was_spent_elsewhere_is_conflicted() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let payout = tx_paying(LockHash([7; 32]), 10, 2);
        let input = OutPoint {
            txid: Hash256([0x33; 32]),
            vout: 1,
        };
        journaled(&mut j, &payout, vec![input]);
        chain.spent.borrow_mut().push(input);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.conflicted, vec![payout.txid()]);
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Conflicted
        );
        assert!(chain.sent.borrow().is_empty());
    }

    /// §2.9 step 4: a coin gone without a journaled payout spending it
    /// halts sending; one spent by a journaled payout doesn't.
    #[test]
    fn a_coin_spent_outside_the_service_halts_sending() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let ours = OutPoint {
            txid: Hash256([0x44; 32]),
            vout: 0,
        };
        let other = OutPoint {
            txid: Hash256([0x45; 32]),
            vout: 0,
        };
        *chain.coins.borrow_mut() = vec![coin(ours, 1), coin(other, 1)];
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.halted, None);
        // `ours` is spent by a journaled payout: fine.
        journaled(&mut j, &tx_paying(LockHash([7; 32]), 10, 5), vec![ours]);
        chain
            .mempool
            .borrow_mut()
            .push(tx_paying(LockHash([7; 32]), 10, 5).txid());
        *chain.coins.borrow_mut() = vec![coin(other, 1)];
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.halted, None);
        assert_eq!(j.halted().unwrap(), None);
        // `other` leaves with no payout behind it: halt.
        chain.coins.borrow_mut().clear();
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert!(r.halted.is_some());
        assert!(j
            .halted()
            .unwrap()
            .unwrap()
            .contains("spent outside kstd-payout"));
    }

    /// Review H2: a payout mined in a block the follower hasn't reached
    /// (catching up) isn't marked conflicted; once followed, it confirms.
    #[test]
    fn a_payout_in_a_block_not_yet_followed_is_not_conflicted() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        poll(&mut j, &chain, &me(), ME).unwrap();
        let payout = tx_paying(LockHash([7; 32]), 10, 2);
        let input = OutPoint {
            txid: Hash256([0x51; 32]),
            vout: 0,
        };
        journaled(&mut j, &payout, vec![input]);
        // Mined, then many blocks on top: more than one poll can follow.
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 3)], 2);
        let n = MAX_BLOCKS_PER_POLL + 5;
        for i in 0..n {
            chain.mine(
                vec![tx_paying(LockHash([1; 32]), 1, 100 + i as u32)],
                (3 + (i % 200)) as u8,
            );
        }
        // The payout sits at height 2+..., put it in a late block instead:
        // the input is spent, the payout not yet seen.
        chain.mine(
            vec![tx_paying(LockHash([1; 32]), 1, 9_999), payout.clone()],
            0xFE,
        );
        chain.spent.borrow_mut().push(input);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert!(!r.caught_up);
        assert!(r.conflicted.is_empty(), "judged before its block was seen");
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert!(r.caught_up);
        assert_eq!(r.confirmed, vec![payout.txid()]);
        assert!(r.conflicted.is_empty());
    }

    /// Review H2: a payout marked conflicted that turns up in a block is
    /// confirmed, not left conflicted for ever.
    #[test]
    fn a_conflicted_payout_found_in_a_block_is_confirmed() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let payout = tx_paying(LockHash([7; 32]), 10, 2);
        journaled(&mut j, &payout, vec![]);
        j.set_payout_state(&payout.txid(), PayoutState::Conflicted, None)
            .unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 3), payout.clone()], 2);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.confirmed, vec![payout.txid()]);
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Confirmed
        );
    }

    /// Review H2c: the block that cancelled a payout's block is reorganised
    /// away; the payout's block stands, and the payout is confirmed again.
    #[test]
    fn an_undone_cancellation_confirms_the_payout_again() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let payout = tx_paying(LockHash([7; 32]), 10, 2);
        journaled(&mut j, &payout, vec![]);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 3), payout.clone()], 2);
        chain.cancel(2);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 4)], 3);
        chain.mempool.borrow_mut().push(payout.txid());
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.uncancelled, vec![payout.txid()]);
        // Block 3 is replaced by one whose votes approve block 2.
        chain.rewind(2);
        chain.blocks.borrow_mut()[1].cancelled = false;
        chain.mempool.borrow_mut().clear();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 5)], 0x33);
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert!(r.rewound_to.is_some());
        assert_eq!(
            j.payout(&payout.txid()).unwrap().unwrap().state,
            PayoutState::Confirmed
        );
        assert!(r.conflicted.is_empty());
    }

    #[test]
    fn a_coin_lost_to_a_reorganisation_doesnt_halt() {
        let chain = Fake::default();
        let mut j = Journal::in_memory("regtest", ME).unwrap();
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 1)], 1);
        let paid = tx_paying(me(), 5, 2);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 3), paid.clone()], 2);
        let o = OutPoint {
            txid: paid.txid(),
            vout: 0,
        };
        *chain.coins.borrow_mut() = vec![coin(o, 2)];
        poll(&mut j, &chain, &me(), ME).unwrap();
        chain.rewind(1);
        chain.mine(vec![tx_paying(LockHash([1; 32]), 1, 4)], 0x33);
        chain.coins.borrow_mut().clear();
        let r = poll(&mut j, &chain, &me(), ME).unwrap();
        assert_eq!(r.rewound_to, Some(0));
        assert_eq!(r.halted, None);
    }
}
