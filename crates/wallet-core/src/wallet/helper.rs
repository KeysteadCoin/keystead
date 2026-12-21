//! Running a helper node from this wallet (owner, 2026-12-09;
//! `docs/design/helper-node-ui.md` Screen 2): its node key, its self-stake,
//! and the node records that register, update and retire it.
//!
//! **The node key never leaves Rust.** For "on this computer" it is made at
//! random the first time and kept in this wallet's own database, which is
//! encrypted at rest (ADR 0122): never a file of its own, never derived
//! from the recovery phrase (so a copy restored on another computer can't
//! sign alongside this one), and never handed out, only lent as a
//! [`ServiceKey`] that signs votes and records. A build without the at-rest
//! encryption refuses to make or use one. For "on a server" the key is the
//! operator's sealed file (ADR 0109 #75), opened only to sign a record.

use keystead_common::{Amount, Encode, Hash256};
use keystead_consensus::delegation::{
    NodeAction, NodeKey, NodeRecord, MAX_ADDRESS_BYTES, MAX_COMMISSION, NODE_RECORD,
};
use keystead_consensus::{LockHash, Tx, TxExtension, TxOut};

use super::{plan_lock, PreparedStaking, SendOptions, Wallet, WalletError};
use crate::service_key::ServiceKey;
use crate::source::ChainSource;
use crate::SecretKey;
use zeroize::Zeroizing;

/// Where this wallet keeps its helper's node key (encrypted at rest).
const HELPER_KEY: &str = "helper_node_key";
/// A record extension's kind and length (`delegation.md` §2).
const EXTENSION_OVERHEAD: u64 = 4 + 4;
/// A version 3 transaction's extension list and witness versions, counted
/// for up to 16 inputs, as delegation records count them.
const V3_BYTES: u64 = 4 + 16;

/// "5" or "2.25" percent as basis points, from 0 to the consensus cap of
/// 10% (ADR 0016). Empty is no choice: the form starts empty (owner,
/// 2026-12-09), so a commission is always one the operator typed.
pub fn commission_bp(text: &str) -> Result<u16, WalletError> {
    let bad =
        || WalletError::Helper("The commission is a percent from 0 to 10, like 5 or 2.5.".into());
    let text = text.trim();
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || whole.len() > 2
        || frac.len() > 2
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let whole: u16 = whole.parse().map_err(|_| bad())?;
    let frac: u16 = format!("{frac:0<2}").parse().map_err(|_| bad())?;
    let bp = whole
        .checked_mul(100)
        .and_then(|w| w.checked_add(frac))
        .ok_or_else(bad)?;
    if bp > MAX_COMMISSION {
        return Err(bad());
    }
    Ok(bp)
}

/// What a register or update record says. A retire says nothing more.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperTerms {
    /// Public label only (delegators judge a helper by its record on chain).
    pub name: String,
    /// Basis points, 0 to [`MAX_COMMISSION`].
    pub commission_bp: u16,
    /// Where commission is paid. Never the node key's own address.
    pub payout: LockHash,
}

/// A node record transaction, signed and ready to send.
#[derive(Clone, Debug)]
pub struct PreparedNodeRecord {
    tx: Tx,
    record: NodeRecord,
    pub action: NodeAction,
    pub node_key: NodeKey,
    pub fee: Amount,
    /// The last block it can be mined in.
    pub expires: u32,
}

impl PreparedNodeRecord {
    pub fn tx(&self) -> &Tx {
        &self.tx
    }

    /// The signed record the transaction carries (for the approval text:
    /// what is shown is what is sent).
    pub fn record(&self) -> Option<&NodeRecord> {
        Some(&self.record)
    }
}

impl Wallet {
    /// This wallet's helper-node key, made the first time it is asked for.
    /// Lent as a signer only; the secret stays in the wallet's encrypted
    /// database.
    pub fn helper_key(&mut self) -> Result<ServiceKey, WalletError> {
        if let Some(key) = self.existing_helper_key()? {
            return Ok(key);
        }
        let secret = SecretKey::generate()
            .map_err(|_| WalletError::Helper("No randomness for a new key.".into()))?;
        secret.with_secret_bytes(|b| self.set_meta(HELPER_KEY, b))?;
        Ok(ServiceKey::from_secret(secret, self.network()))
    }

    /// This wallet's helper key if it has made one: never makes one (a
    /// restored wallet must not quietly run a key nothing registered,
    /// helper review M1).
    pub fn existing_helper_key(&self) -> Result<Option<ServiceKey>, WalletError> {
        if !crate::at_rest::ENABLED {
            return Err(WalletError::Helper(
                "This build can't keep a helper's key encrypted, so it can't run one.".into(),
            ));
        }
        let Some(bytes) = self.meta(HELPER_KEY)? else {
            return Ok(None);
        };
        // Copies of the secret are wiped when dropped (review L2).
        let bytes = Zeroizing::new(bytes);
        let mut raw = Zeroizing::new([0u8; 32]);
        if bytes.len() != raw.len() {
            return Err(WalletError::Corrupt("the helper's key is damaged".into()));
        }
        raw.copy_from_slice(&bytes);
        let secret = SecretKey::from_bytes(&raw)
            .map_err(|_| WalletError::Corrupt("the helper's key is damaged".into()))?;
        Ok(Some(ServiceKey::from_secret(secret, self.network())))
    }

    /// This wallet's helper's node key (public), if it has made one.
    pub fn helper_node_key(&self) -> Result<Option<NodeKey>, WalletError> {
        if !crate::at_rest::ENABLED {
            return Ok(None);
        }
        Ok(self.existing_helper_key()?.map(|k| k.public_key()))
    }

    /// A helper's self-stake: an ordinary stake of this wallet (its coins,
    /// its reward and finality keys) whose block votes are signed by
    /// `node_key` (the helper's). Only this wallet can unstake it.
    pub fn prepare_helper_stake(
        &self,
        amount: Amount,
        node_key: NodeKey,
    ) -> Result<PreparedStaking, WalletError> {
        self.prepare_stake_voted_by(amount, Some(node_key))
    }

    /// Builds and signs a node record transaction: `action` with `terms`
    /// (none for a retire), record number `seq`, signed by `signer` (the
    /// node key) over this transaction's first input, paid from this
    /// wallet. `height` is the chain's tip: the record is good for a voter
    /// period past it.
    ///
    /// Refuses a payout to the node key's own address (ADR 0109 #75): the
    /// commission paid there could be spent by whoever holds the key.
    /// Consensus checks the rest when it is mined (the self-stake for a
    /// register, the sequence, the commission delay).
    pub fn prepare_node_record(
        &self,
        signer: &ServiceKey,
        action: NodeAction,
        terms: Option<&HelperTerms>,
        seq: u32,
        height: u64,
    ) -> Result<PreparedNodeRecord, WalletError> {
        let refuse = |why: &str| Err(WalletError::Helper(why.into()));
        if height.saturating_add(1) < self.params.delegation_height {
            return refuse("Helper nodes aren't open on this network yet.");
        }
        if seq == 0 {
            return refuse("A record's number starts at 1.");
        }
        let expires = u32::try_from(height.saturating_add(self.params.voter_period))
            .map_err(|_| WalletError::Helper("The chain is too long for a record.".into()))?;
        let node_key = signer.public_key();
        let mut record = match (action, terms) {
            (NodeAction::Retire, _) => NodeRecord {
                action,
                node_key,
                seq,
                expires,
                reward_lock: LockHash([0; 32]),
                commission: 0,
                services: 0,
                address: Vec::new(),
                sig: [0; 64],
            },
            (_, None) => return refuse("A register or update needs its terms."),
            (_, Some(terms)) => {
                let name = terms.name.trim();
                if name.len() > MAX_ADDRESS_BYTES {
                    return refuse("The name is at most 64 bytes.");
                }
                // Control characters and the bidirectional overrides and
                // isolates (review L4): a name can't reorder what is shown
                // around it.
                let hidden = |c: char| {
                    c.is_control()
                        || matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}')
                        || ('\u{202A}'..='\u{202E}').contains(&c)
                        || ('\u{2066}'..='\u{2069}').contains(&c)
                };
                if name.chars().any(hidden) {
                    return refuse("The name can't hold control or text-direction characters.");
                }
                if terms.commission_bp > MAX_COMMISSION {
                    return refuse("The commission is at most 10%.");
                }
                NodeRecord {
                    action,
                    node_key,
                    seq,
                    expires,
                    reward_lock: terms.payout,
                    commission: terms.commission_bp,
                    services: 0,
                    address: name.as_bytes().to_vec(),
                    sig: [0; 64],
                }
            }
        };
        let record_bytes = EXTENSION_OVERHEAD + record.to_bytes().len() as u64 + V3_BYTES;
        let (inputs, fee, change) =
            self.plan_spend(Amount::ZERO, record_bytes, &SendOptions::default())?;
        if change.is_zero() {
            return Err(WalletError::InsufficientFunds {
                available: Amount::ZERO,
                needed: fee,
            });
        }
        let anchor = inputs
            .first()
            .map(|c| c.outpoint)
            .ok_or(WalletError::CoinNotAvailable)?;
        signer.sign_record(&mut record, &anchor).map_err(|e| match e {
            crate::service_key::ServiceKeyError::RewardLockIsNodeKey => WalletError::Helper(
                "Commission can't be paid to the helper's own key: choose one of your wallet's addresses.".into(),
            ),
            other => WalletError::Helper(other.to_string()),
        })?;
        let change_lock = match self.active_plan()? {
            Some(note) => plan_lock(&self.root, &note)?,
            None => self.change_lock()?,
        };
        let tx = self.build_signed_with(
            &inputs,
            vec![TxOut::pay(change, change_lock)],
            vec![TxExtension {
                kind: NODE_RECORD,
                data: record.to_bytes(),
            }],
        )?;
        Ok(PreparedNodeRecord {
            tx,
            record,
            action,
            node_key,
            fee,
            expires,
        })
    }

    /// What this wallet received at `lock` in coinbases (a helper's
    /// commission, paid in the blocks its votes are carried in), from
    /// blocks it checked itself; `None` when `lock` isn't this wallet's.
    pub fn received_at(&self, lock: &LockHash) -> Result<Option<Amount>, WalletError> {
        let ours: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM addresses WHERE lock = ?1)",
            rusqlite::params![lock.0.to_vec()],
            |row| row.get(0),
        )?;
        if !ours {
            return Ok(None);
        }
        let sum: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(amount), 0) FROM coins WHERE lock = ?1 AND coinbase = 1",
            rusqlite::params![lock.0.to_vec()],
            |row| row.get(0),
        )?;
        Ok(Some(Amount::from_units(u64::try_from(sum).unwrap_or(0))))
    }

    /// Sends a prepared node record; only the fee leaves the wallet.
    pub fn send_node_record(
        &mut self,
        prepared: &PreparedNodeRecord,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commission_is_0_to_10_percent_as_typed() {
        assert_eq!(commission_bp("0").unwrap(), 0);
        assert_eq!(commission_bp("5").unwrap(), 500);
        assert_eq!(commission_bp("2.5").unwrap(), 250);
        assert_eq!(commission_bp(" 9.99 ").unwrap(), 999);
        assert_eq!(commission_bp("10").unwrap(), 1_000);
        for bad in [
            "", " ", "10.01", "11", "-1", "5%", "2.555", ".5", "1e1", "abc", "100",
        ] {
            assert!(commission_bp(bad).is_err(), "{bad:?}");
        }
    }
}
