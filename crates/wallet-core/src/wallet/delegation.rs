//! Delegating a stake's block votes to a helper node, and taking them back
//! (`docs/spec/delegation.md` §2, ADR 0075; test networks only, owner
//! 2026-11-26).
//!
//! - **What is signed.** Each entry is signed by the stake's own vote key,
//!   derived here from the recovery phrase, over `deleg_msg`
//!   (`KSTD/delegate/v1`): the network, the transaction's first input, the
//!   stake, the target, `seq` and `expires`. That tag is apart from every
//!   sighash and from block votes (`KSTD/vote/v2`), so the signature can't
//!   authorize a payment or a vote. The transaction's inputs are signed as
//!   any payment's, and its only output is this wallet's own change: it
//!   moves no coins but the fee.
//! - **What it can't do.** Delegation moves only who signs the stake's
//!   block votes; the stake stays this wallet's, and finality is still
//!   signed by this wallet's own finality key (owner E1).
//! - **Only this wallet's stakes,** whose vote key this wallet derives:
//!   a stake voted by another key (a helper's own self-stake, say) is
//!   refused, as consensus would refuse its signature.

use std::collections::BTreeSet;

use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::delegation::{
    DelegationEntry, DelegationRecord, NodeKey, DELEGATION_RECORD, MAX_ENTRIES,
};
use keystead_consensus::{OutPoint, OutputKind, Tx, TxExtension, TxOut};

use super::{plan_lock, CoinState, KeyChain, SendOptions, Wallet, WalletError, VOTE_KEY_LOOKAHEAD};
use crate::source::ChainSource;

/// An entry's encoded size (`delegation.md` §2.1: 141 bytes).
const ENTRY_SIZE: u64 = 36 + 33 + 4 + 4 + 64;
/// The extension's kind and length, and the record's entry count.
const EXTENSION_OVERHEAD: u64 = 4 + 4 + 4;
/// A version 3 transaction's extension list, and a version byte per
/// witness, counted for up to 16 inputs (review L1): a few bytes over
/// rather than under the rate.
const V3_BYTES: u64 = 4 + 16;

/// One stake to delegate (or take back), with the `seq` its record must
/// carry: one more than the chain's last for that stake (§2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegationStake {
    pub stake: OutPoint,
    pub seq: u32,
}

/// A signed transaction delegating this wallet's stakes' block votes to a
/// helper node, or taking them back. It moves no coins but its fee, to
/// this wallet's own change. Read-only, so it can't be swapped for a
/// payment.
#[derive(Clone, Debug)]
pub struct PreparedDelegation {
    tx: Tx,
    /// The stakes it names, in the order of its entries.
    pub stakes: Vec<OutPoint>,
    /// The helper node, or `None` to take the votes back.
    pub target: Option<NodeKey>,
    pub fee: Amount,
    /// The last block it can be mined in (`expires`).
    pub expires: u32,
}

impl PreparedDelegation {
    pub fn tx(&self) -> &Tx {
        &self.tx
    }
}

impl Wallet {
    /// Builds and signs one delegation transaction: each of `stakes` (1 to
    /// 7, this wallet's own, unspent and not being unlocked) delegated to
    /// `target`, or taken back with `None`. `height` is the chain's tip:
    /// the record is valid until a voter period past it, then signed again.
    ///
    /// Consensus checks the rest when it is mined (the target registered
    /// and not retiring, the concentration cap, `seq`); the caller checks
    /// them first against the chain so the user hears why in plain words.
    pub fn prepare_delegation(
        &self,
        stakes: &[DelegationStake],
        target: Option<NodeKey>,
        height: u64,
    ) -> Result<PreparedDelegation, WalletError> {
        let refuse = |why: &str| Err(WalletError::Delegation(why.into()));
        if height.saturating_add(1) < self.params.delegation_height {
            return refuse("Helper nodes aren't open on this network yet.");
        }
        if stakes.is_empty() {
            return refuse("Choose at least one stake.");
        }
        if stakes.len() > MAX_ENTRIES {
            return refuse("Choose at most 7 stakes at a time.");
        }
        let mut seen = BTreeSet::new();
        if !stakes.iter().all(|s| seen.insert(s.stake)) {
            return refuse("The same stake was chosen twice.");
        }
        // Valid from the next block until a voter period past the tip: well
        // inside consensus' bound of one epoch (`expires <= H + epoch`).
        let expires = u32::try_from(height.saturating_add(self.params.voter_period))
            .map_err(|_| WalletError::Delegation("The chain is too long for a record.".into()))?;

        // Each stake: this wallet's, unspent, not being unlocked, and voted
        // by a key this wallet derives.
        let synced = self.synced_height()?;
        let coins = self.unspent_coins()?;
        let mut keys = Vec::with_capacity(stakes.len());
        for chosen in stakes {
            let coin = coins
                .iter()
                .find(|c| c.outpoint == chosen.stake && c.output.is_stake())
                .ok_or(WalletError::NoSuchStake)?;
            if self.claim_wait(&coin.output.lock).is_some()
                || self.state(coin, synced) == CoinState::Burned
            {
                return Err(WalletError::NoSuchStake);
            }
            let OutputKind::Stake { vote_key, .. } = coin.output.kind else {
                return Err(WalletError::NoSuchStake);
            };
            if target == Some(vote_key) {
                return refuse("A stake can't be handed to its own voting key.");
            }
            let index = self.vote_key_index(&vote_key)?.ok_or_else(|| {
                WalletError::Delegation(
                    "This stake's votes are signed by another key, not this wallet's.".into(),
                )
            })?;
            keys.push(index);
        }

        // The fee: the record's bytes, on coins chosen as for a payment of
        // nothing. The first chosen coin anchors every signature.
        let record_bytes = EXTENSION_OVERHEAD + ENTRY_SIZE * stakes.len() as u64 + V3_BYTES;
        let (inputs, fee, change) =
            self.plan_spend(Amount::ZERO, record_bytes, &SendOptions::default())?;
        if change.is_zero() {
            // Every coin chosen would go to the fee, leaving a transaction
            // with no output: not worth sending.
            return Err(WalletError::InsufficientFunds {
                available: Amount::ZERO,
                needed: fee,
            });
        }
        let anchor = inputs
            .first()
            .map(|c| c.outpoint)
            .ok_or(WalletError::CoinNotAvailable)?;
        // All zero revokes (`delegation.md` §2).
        let to = target.unwrap_or([0; 33]);
        let mut entries = Vec::with_capacity(stakes.len());
        for (chosen, index) in stakes.iter().zip(keys) {
            let mut entry = DelegationEntry {
                stake: chosen.stake,
                target: to,
                seq: chosen.seq,
                expires,
                sig: [0; 64],
            };
            let key = self.root.derive(KeyChain::Vote, index)?;
            entry.sig = key.sign(&entry.digest(self.params.magic, &anchor));
            entries.push(entry);
        }
        let extension = TxExtension {
            kind: DELEGATION_RECORD,
            data: DelegationRecord { entries }.to_bytes(),
        };
        // The change goes where a stake's change goes: the plan's address
        // while a plan is on (ADR 0051), else a change address.
        let change_lock = match self.active_plan()? {
            Some(note) => plan_lock(&self.root, &note)?,
            None => self.change_lock()?,
        };
        let tx = self.build_signed_with(
            &inputs,
            vec![TxOut::pay(change, change_lock)],
            vec![extension],
        )?;
        Ok(PreparedDelegation {
            tx,
            stakes: stakes.iter().map(|s| s.stake).collect(),
            target,
            fee,
            expires,
        })
    }

    /// Sends a prepared delegation and records it as a move to itself
    /// (only the fee leaves the wallet).
    pub fn send_delegation(
        &mut self,
        prepared: &PreparedDelegation,
        source: &dyn ChainSource,
    ) -> Result<Hash256, WalletError> {
        let txid = source.broadcast(&prepared.tx)?;
        let change = Amount::checked_sum(prepared.tx.outputs.iter().map(|o| o.amount))
            .ok_or_else(|| WalletError::Corrupt("output amounts overflow".into()))?;
        let spent = change.checked_add(prepared.fee).unwrap_or(change);
        self.record_pending(
            txid,
            &prepared.tx,
            spent,
            change,
            Some(prepared.fee),
            None,
            None,
            None,
        )?;
        Ok(txid)
    }

    /// Whether `vote_key` is one of this wallet's voting keys.
    pub fn owns_vote_key(&self, vote_key: &NodeKey) -> Result<bool, WalletError> {
        Ok(self.vote_key_index(vote_key)?.is_some())
    }

    /// The index of `vote_key` among this wallet's voting keys, if it is
    /// one of them (as [`Wallet::sign_vote`] looks it up).
    fn vote_key_index(&self, vote_key: &NodeKey) -> Result<Option<u32>, WalletError> {
        let known = self.next_vote_index()?.saturating_add(VOTE_KEY_LOOKAHEAD);
        let mut table = self.vote_keys.borrow_mut();
        while (table.len() as u32) < known {
            let index = table.len() as u32;
            table.push(self.root.derive(KeyChain::Vote, index)?.public_key());
        }
        Ok(table
            .iter()
            .take(known as usize)
            .position(|key| key == vote_key)
            .map(|i| i as u32))
    }
}
