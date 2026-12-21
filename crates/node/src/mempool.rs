//! Unconfirmed transactions waiting for a block.
//!
//! Everything here is node policy, not consensus: a block may contain
//! transactions this mempool would refuse.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use keystead_common::{Amount, Hash256};
use keystead_consensus::validate::{check_tx, check_tx_inputs};
use keystead_consensus::{Block, MemoryUtxos, OutPoint, Tx, TxError, UtxoView};

use crate::chain::{is_record_tx, Chain, ChainError};

/// Minimum fee to relay, in base units per byte.
pub const MIN_RELAY_FEE_PER_BYTE: u64 = 1;
/// Total size of transactions held. Bounds memory under spam.
pub const MAX_MEMPOOL_BYTES: usize = 20_000_000;

#[derive(Debug, thiserror::Error)]
pub enum MempoolError {
    #[error("transaction is already in the mempool")]
    AlreadyKnown,
    #[error("transaction spends a coin another pending transaction already spends")]
    Conflict,
    #[error("fee {fee} is below the minimum of {required}")]
    FeeTooLow { fee: Amount, required: Amount },
    #[error("mempool is full")]
    Full,
    /// Valid, but not relayed or mined (ADR 0047): an extension type or
    /// output kind no upgrade has given rules yet. Coins put there now could
    /// be taken by anyone.
    #[error("not relayed: {0}")]
    NonStandard(&'static str),
    #[error("invalid transaction: {0}")]
    Invalid(#[from] TxError),
    /// A Stake output with a finality key burned by evidence (`finality.md`
    /// §8): any block holding it is invalid.
    #[error("creates a stake with a burned finality key")]
    BurnedKey,
    #[error(transparent)]
    Chain(#[from] ChainError),
}

struct Entry {
    tx: Tx,
    fee: Amount,
    size: usize,
}

/// What [`Mempool::cheap_checks`] works out on the way.
struct Cheap {
    txid: Hash256,
    size: usize,
    required: Amount,
    claims: Vec<Claim>,
}

/// The coins a transaction spends, as the chain had them at one tip, so
/// its signatures can be checked without the chain's lock (pentest F-11,
/// ADR 0086 item 15).
pub struct Snapshot {
    /// The witness hash, not the txid: the txid leaves the signatures
    /// out, so a copy with forged signatures shares it.
    wtxid: Hash256,
    tip: Hash256,
    height: u64,
    coins: Vec<(OutPoint, keystead_consensus::validate::UtxoEntry)>,
    params: &'static keystead_consensus::Params,
}

impl Snapshot {
    /// The costly part: every signature and every rule of the inputs, the
    /// same consensus function [`Mempool::accept`] calls, on the coins and
    /// height copied. Needs no lock.
    pub fn check(self, tx: &Tx) -> Checked {
        let mut view = MemoryUtxos::default();
        for (outpoint, coin) in &self.coins {
            view.add(*outpoint, *coin);
        }
        // The transaction actually checked is recorded, so the result is
        // never taken for another (`Checked::holds`).
        let wtxid = tx.wtxid();
        let matches = wtxid == self.wtxid;
        let result = if matches {
            check_tx_inputs(tx, &view, self.height + 1, self.params)
        } else {
            // A different transaction than the one the coins were copied
            // for: its inputs weren't read, so there is nothing to check
            // it against, and the result is marked never to hold.
            Err(TxError::MissingInput(0))
        };
        Checked {
            wtxid,
            matches,
            tip: self.tip,
            coins: self.coins,
            result,
        }
    }
}

/// [`Snapshot::check`]'s result, with what it was worked out on.
pub struct Checked {
    /// The witness hash of the transaction checked.
    wtxid: Hash256,
    /// Whether it was the transaction the coins were copied for.
    matches: bool,
    tip: Hash256,
    coins: Vec<(OutPoint, keystead_consensus::validate::UtxoEntry)>,
    result: Result<Amount, TxError>,
}

impl Checked {
    /// Whether the result is still the one checking `tx` on `chain` would
    /// give: the same transaction, signatures included (its witness hash), the same tip (so the same next height),
    /// and every coin still unspent and unchanged. The consensus check is
    /// a function of exactly those, so the outcome cannot differ.
    pub fn holds(&self, tx: &Tx, chain: &Chain) -> Result<bool, ChainError> {
        if !self.matches || self.wtxid != tx.wtxid() || self.tip != chain.tip_hash() {
            return Ok(false);
        }
        for (outpoint, coin) in &self.coins {
            if chain.utxo(outpoint)?.as_ref() != Some(coin) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The Stake outputs `tx` creates: each is a deposit signature a block
/// must check, within `max_bls_per_block` (`finality.md` §11).
fn new_stakes(tx: &Tx) -> usize {
    tx.outputs.iter().filter(|o| o.is_stake()).count()
}

pub struct Mempool {
    txs: BTreeMap<Hash256, Entry>,
    /// Which pending transaction spends each coin.
    spends: BTreeMap<OutPoint, Hash256>,
    /// Which pending transaction holds a record for each stake or node: a
    /// record uses its stake's (or node's) next sequence number, so two
    /// waiting at once could never both be mined, and one is refused as a
    /// conflict, as a double spend is (review H1).
    claims: BTreeMap<Claim, Hash256>,
    bytes: usize,
    max_bytes: usize,
}

/// What a record transaction claims: the stakes and nodes its records name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Claim {
    Stake(OutPoint),
    Node(keystead_consensus::delegation::NodeKey),
}

fn claims_of(tx: &Tx) -> Vec<Claim> {
    use keystead_consensus::delegation::{tx_records, Record};
    let mut claims = Vec::new();
    for record in tx_records(tx).unwrap_or_default() {
        match record {
            Record::Node(node) => claims.push(Claim::Node(node.node_key)),
            Record::Delegation(delegation) => {
                claims.extend(delegation.entries.iter().map(|e| Claim::Stake(e.stake)));
            }
        }
    }
    claims
}

impl Default for Mempool {
    fn default() -> Self {
        Mempool::with_capacity(MAX_MEMPOOL_BYTES)
    }
}

/// Orders two fee rates (fee / size) by cross-multiplying in 128 bits:
/// no floats and no overflow.
fn compare_fee_rate(fee_a: Amount, size_a: usize, fee_b: Amount, size_b: usize) -> Ordering {
    let left = fee_a.units() as u128 * size_b as u128;
    let right = fee_b.units() as u128 * size_a as u128;
    left.cmp(&right)
}

impl Mempool {
    pub fn with_capacity(max_bytes: usize) -> Self {
        Mempool {
            txs: BTreeMap::new(),
            spends: BTreeMap::new(),
            claims: BTreeMap::new(),
            bytes: 0,
            max_bytes,
        }
    }

    /// Frees space for a transaction of `size` bytes paying `fee`, evicting
    /// the lowest fee-rate transactions. Only transactions paying a strictly
    /// lower rate than the newcomer are evicted, so filling the pool with
    /// cheap spam cannot lock out better-paying transactions, and nothing is
    /// evicted unless the newcomer then fits.
    fn make_room(&mut self, size: usize, fee: Amount) -> Result<(), MempoolError> {
        if self.bytes + size <= self.max_bytes {
            return Ok(());
        }
        // One pass to find the lowest rate in the pool: if the newcomer does
        // not beat it, nothing can be evicted, so skip the sort entirely.
        let beats_someone = self
            .txs
            .values()
            .any(|e| compare_fee_rate(e.fee, e.size, fee, size) == Ordering::Less);
        if !beats_someone {
            return Err(MempoolError::Full);
        }
        let mut cheapest: Vec<(&Hash256, &Entry)> = self.txs.iter().collect();
        cheapest.sort_by(|(id_a, a), (id_b, b)| {
            compare_fee_rate(a.fee, a.size, b.fee, b.size).then(id_a.cmp(id_b))
        });
        let mut freed = 0;
        let mut evict = Vec::new();
        for (txid, entry) in cheapest {
            if self.bytes - freed + size <= self.max_bytes {
                break;
            }
            if compare_fee_rate(entry.fee, entry.size, fee, size) != Ordering::Less {
                return Err(MempoolError::Full);
            }
            freed += entry.size;
            evict.push(*txid);
        }
        if self.bytes - freed + size > self.max_bytes {
            return Err(MempoolError::Full);
        }
        for txid in evict {
            self.remove(&txid);
        }
        Ok(())
    }

    /// Whether [`Self::make_room`] could take a transaction of `size`
    /// bytes paying `fee`, without changing anything: one pass, checked
    /// before the transaction's signatures are.
    fn could_make_room(&self, size: usize, fee: Amount) -> bool {
        self.bytes + size <= self.max_bytes
            || self
                .txs
                .values()
                .any(|e| compare_fee_rate(e.fee, e.size, fee, size) == Ordering::Less)
    }

    pub fn len(&self) -> usize {
        self.txs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.txs.is_empty()
    }

    pub fn contains(&self, txid: &Hash256) -> bool {
        self.txs.contains_key(txid)
    }

    /// Every waiting transaction, in txid order.
    pub fn transactions(&self) -> Vec<Tx> {
        self.txs.values().map(|entry| entry.tx.clone()).collect()
    }

    /// One waiting transaction, if it is here.
    pub fn get(&self, txid: &Hash256) -> Option<Tx> {
        self.txs.get(txid).map(|entry| entry.tx.clone())
    }

    /// Up to `limit` waiting transaction IDs, highest fee rate first (the
    /// order blocks take them in), ties by txid. For light wallets (ADR
    /// 0034): when the queue holds more than they are sent, what is left
    /// out is what is least likely to confirm soon, not always the same
    /// arbitrary IDs.
    pub fn best_txids(&self, limit: usize) -> Vec<Hash256> {
        let mut order: Vec<(&Hash256, &Entry)> = self.txs.iter().collect();
        order.sort_by(|(id_a, a), (id_b, b)| {
            compare_fee_rate(b.fee, b.size, a.fee, a.size).then(id_a.cmp(id_b))
        });
        order.into_iter().take(limit).map(|(id, _)| *id).collect()
    }

    pub fn txids(&self) -> Vec<Hash256> {
        self.txs.keys().copied().collect()
    }

    /// Validates `tx` as if it were in the next block and adds it.
    ///
    /// Inputs must already be confirmed: spending another pending
    /// transaction's output is not supported yet.
    ///
    /// Checks the signatures here, under whatever lock the caller holds on
    /// `chain`; a node takes [`Mempool::snapshot`], [`Snapshot::check`] and
    /// [`Mempool::accept_checked`] instead, so the costly part runs without
    /// the chain's lock (ADR 0086 item 15).
    pub fn accept(&mut self, tx: Tx, chain: &Chain) -> Result<Hash256, MempoolError> {
        self.admit(tx, chain, None)
    }

    /// The first of the three steps: every check that is cheap (the same
    /// ones [`Mempool::accept`] makes before any signature), and a copy of
    /// the coins the transaction spends, for its signatures to be checked
    /// against once the caller has let go of the chain.
    pub fn snapshot(&self, tx: &Tx, chain: &Chain) -> Result<Snapshot, MempoolError> {
        self.cheap_checks(tx, chain)?;
        let mut coins = Vec::with_capacity(tx.inputs.len());
        for (i, input) in tx.inputs.iter().enumerate() {
            let coin = chain
                .utxo(&input.prevout)?
                .ok_or(TxError::MissingInput(i))?;
            coins.push((input.prevout, coin));
        }
        Ok(Snapshot {
            wtxid: tx.wtxid(),
            tip: chain.tip_hash(),
            height: chain.height(),
            coins,
            params: chain.params(),
        })
    }

    /// The last step: [`Mempool::accept`] with the signature check's
    /// result from [`Snapshot::check`], used only if it still holds on
    /// `chain` (the same tip, the same coins unspent); otherwise the
    /// signatures are checked again here, so the outcome is always the one
    /// `accept` would give.
    pub fn accept_checked(
        &mut self,
        tx: Tx,
        chain: &Chain,
        checked: Checked,
    ) -> Result<Hash256, MempoolError> {
        self.admit(tx, chain, Some(checked))
    }

    fn admit(
        &mut self,
        tx: Tx,
        chain: &Chain,
        checked: Option<Checked>,
    ) -> Result<Hash256, MempoolError> {
        let Cheap {
            txid,
            size,
            required,
            claims,
        } = self.cheap_checks(&tx, chain)?;
        let fee = Self::fee_of(&tx, chain, checked)?;
        // The cheap checks first, so a record that fails them costs no
        // read of every stake (review N2).
        if is_record_tx(&tx)
            && (!chain.precheck_records(&tx)?
                || !chain
                    .failing_records(None, std::slice::from_ref(&tx))?
                    .is_empty())
        {
            return Err(MempoolError::NonStandard(
                "a delegation or service-node record that doesn't hold on the tip",
            ));
        }
        if fee < required {
            return Err(MempoolError::FeeTooLow { fee, required });
        }
        self.make_room(size, fee)?;
        for input in &tx.inputs {
            self.spends.insert(input.prevout, txid);
        }
        for claim in claims {
            self.claims.insert(claim, txid);
        }
        self.bytes += size;
        self.txs.insert(txid, Entry { tx, fee, size });
        Ok(txid)
    }

    /// Everything [`Mempool::accept`] checks before a signature: policy,
    /// the inputs' existence and conditions, the form, conflicts with
    /// waiting transactions, and the fee and size policy.
    fn cheap_checks(&self, tx: &Tx, chain: &Chain) -> Result<Cheap, MempoolError> {
        let txid = tx.txid();
        if self.txs.contains_key(&txid) {
            return Err(MempoolError::AlreadyKnown);
        }
        if tx.is_coinbase() {
            return Err(TxError::UnexpectedCoinbase.into());
        }
        // Policy (ADR 0047): nothing no upgrade has given rules yet. The
        // delegation records (types 2 and 3, `docs/spec/delegation.md`)
        // have rules, so they are relayed once they hold on the tip.
        if tx.extensions.iter().any(|e| {
            e.kind != keystead_consensus::delegation::NODE_RECORD
                && e.kind != keystead_consensus::delegation::DELEGATION_RECORD
        }) {
            return Err(MempoolError::NonStandard(
                "an extension no upgrade has given rules",
            ));
        }
        if tx.outputs.iter().any(|o| o.is_extension()) {
            return Err(MempoolError::NonStandard(
                "an output kind no upgrade has given rules",
            ));
        }
        // Policy (`finality.md` §12d): each new stake costs a block one of
        // its BLS checks; a transaction taking more than half a block's
        // could crowd out attestations, or never fit.
        if new_stakes(tx) > chain.params().ffg.max_bls_per_block / 2 {
            return Err(MempoolError::NonStandard(
                "more new stakes than half a block's signature checks",
            ));
        }
        // Cheap checks first. A transaction whose inputs do not exist, or
        // whose revealed conditions do not match the coins, is dropped for
        // the price of a lookup and a hash, before any public key is parsed.
        let mut input_total = Amount::ZERO;
        for (i, input) in tx.inputs.iter().enumerate() {
            let coin = chain
                .utxo(&input.prevout)?
                .ok_or(TxError::MissingInput(i))?;
            input_total = input_total
                .checked_add(coin.output.amount)
                .ok_or(TxError::InputOverflow)?;
            if coin.output.is_extension() {
                return Err(MempoolError::NonStandard(
                    "spends an output kind no upgrade has given rules",
                ));
            }
            // Policy (ADR 0050): a witness version no upgrade has given
            // rules. Version 2 has them from `hashlock_height` (ADR 0088).
            if let keystead_consensus::SpendPath::Reserved { version, .. } = input.witness.path {
                let hashlock = version == keystead_consensus::hashlock::WITNESS_HASHLOCK
                    && chain.height().saturating_add(1) >= chain.params().hashlock_height;
                if !hashlock {
                    return Err(MempoolError::NonStandard(
                        "a witness version no upgrade has given rules",
                    ));
                }
            }
            if input.witness.lock_hash() != coin.output.lock {
                return Err(TxError::WrongCondition(i).into());
            }
        }
        check_tx(tx)?;
        let claims = claims_of(tx);
        if tx
            .inputs
            .iter()
            .any(|i| self.spends.contains_key(&i.prevout))
            || claims.iter().any(|c| self.claims.contains_key(c))
        {
            return Err(MempoolError::Conflict);
        }
        // The fee and size policy before any signature (pentest F-11): the
        // fee is the inputs' amounts, read above, less the outputs', which
        // is exactly what the full check below works out, so a transaction
        // paying too little to relay, or to fit, costs no signature check.
        let size = tx.encoded_len();
        let required = Amount::from_units(size as u64 * MIN_RELAY_FEE_PER_BYTE);
        let output_total = Amount::checked_sum(tx.outputs.iter().map(|o| o.amount))
            .ok_or(TxError::OutputOverflow)?;
        let claimed = input_total
            .checked_sub(output_total)
            .ok_or(TxError::Overspend)?;
        if claimed < required {
            return Err(MempoolError::FeeTooLow {
                fee: claimed,
                required,
            });
        }
        if !self.could_make_room(size, claimed) {
            return Err(MempoolError::Full);
        }
        Ok(Cheap {
            txid,
            size,
            required,
            claims,
        })
    }

    /// The fee, once every rule that reads the chain holds for the next
    /// block. Also run after a reorganisation or a cancellation, when an
    /// Unbonding output's withdrawable epoch may have moved. A `checked`
    /// result is taken in place of checking the signatures only if it was
    /// worked out on this tip from these same coins.
    fn fee_of(tx: &Tx, chain: &Chain, checked: Option<Checked>) -> Result<Amount, MempoolError> {
        let mut view = MemoryUtxos::default();
        for input in &tx.inputs {
            if let Some(entry) = chain.utxo(&input.prevout)? {
                view.add(input.prevout, entry);
            }
        }
        let fee = match checked {
            Some(checked) if checked.holds(tx, chain)? => checked.result?,
            _ => check_tx_inputs(tx, &view, chain.height() + 1, chain.params())?,
        };
        // A stake with a burned key makes its block invalid (§8): never
        // relayed or mined, or every template would carry it.
        for output in &tx.outputs {
            if let keystead_consensus::OutputKind::Stake { ffg_key, .. } = &output.kind {
                if chain.finality_key_burned(ffg_key)? {
                    return Err(MempoolError::BurnedKey);
                }
            }
        }
        // An Unbonding output waits for its withdrawable epoch as well as
        // its height (`finality.md` §2, D2): a block taking it early is
        // invalid, so it is never relayed or mined early.
        for (i, input) in tx.inputs.iter().enumerate() {
            let unbonding = view
                .get(&input.prevout)
                .is_some_and(|e| e.output.kind == keystead_consensus::OutputKind::Unbonding);
            if unbonding && !chain.unbonding_withdrawable_next(&input.prevout)? {
                return Err(TxError::StillUnbonding(i).into());
            }
        }
        Ok(fee)
    }

    fn remove(&mut self, txid: &Hash256) -> Option<Tx> {
        let entry = self.txs.remove(txid)?;
        for input in &entry.tx.inputs {
            self.spends.remove(&input.prevout);
        }
        for claim in claims_of(&entry.tx) {
            self.claims.remove(&claim);
        }
        self.bytes -= entry.size;
        Some(entry.tx)
    }

    /// Updates the pool after the active chain changed: drops transactions
    /// that were confirmed or are no longer valid, and gives transactions
    /// from disconnected blocks another chance.
    pub fn chain_changed(&mut self, connected: &[Block], disconnected: &[Block], chain: &Chain) {
        for tx in connected.iter().flat_map(|b| &b.txs) {
            self.remove(&tx.txid());
            // Anything else spending the same coins is now a double spend.
            for input in &tx.inputs {
                if let Some(conflict) = self.spends.get(&input.prevout).copied() {
                    self.remove(&conflict);
                }
            }
        }
        // A record can stop holding after any block: its sequence number
        // used by another, its expiry passed, its node retired. The waiting
        // ones claim different stakes and nodes, so they are judged in one
        // pass (one read of the stakes, not one per transaction).
        // In the order a block would take them (fee rate, then txid), so
        // where two can't both hold, the one kept is the one a miner picks
        // (review N4).
        let mut waiting: Vec<(&Hash256, &Entry)> = self
            .txs
            .iter()
            .filter(|(_, e)| is_record_tx(&e.tx))
            .collect();
        waiting.sort_by(|(id_a, a), (id_b, b)| {
            compare_fee_rate(b.fee, b.size, a.fee, a.size).then(id_a.cmp(id_b))
        });
        let records: Vec<Tx> = waiting.into_iter().map(|(_, e)| e.tx.clone()).collect();
        match chain.failing_records(None, &records) {
            Ok(failing) => {
                for txid in failing {
                    self.remove(&txid);
                }
            }
            Err(_) => {
                for tx in &records {
                    self.remove(&tx.txid());
                }
            }
        }
        // Only a reorg or a burn can invalidate what remains (for example a
        // coin that was confirmed on the old branch and no longer exists, or
        // a stake burned by evidence, `finality.md` §8).
        let burns = connected.iter().any(|b| !b.evidence.is_empty());
        if !disconnected.is_empty() || burns {
            for txid in self.txids() {
                let still_valid = self
                    .txs
                    .get(&txid)
                    .is_some_and(|e| Self::fee_of(&e.tx, chain, None).is_ok());
                if !still_valid {
                    self.remove(&txid);
                }
            }
            for tx in disconnected.iter().flat_map(|b| &b.txs) {
                if !tx.is_coinbase() {
                    // Best effort: it may conflict with the new branch.
                    let _ = self.accept(tx.clone(), chain);
                }
            }
        }
    }

    /// What `txid` pays, if it is waiting.
    pub fn fee(&self, txid: &Hash256) -> Option<Amount> {
        self.txs.get(txid).map(|e| e.fee)
    }

    /// Picks transactions for a block: highest fee per byte first, until
    /// `max_bytes` is used, with at most `max_stakes` new Stake outputs in
    /// all (each is a BLS check, `finality.md` §11). Returns them with
    /// their total fees.
    pub fn select(&self, max_bytes: usize, max_stakes: usize) -> (Vec<Tx>, Amount) {
        let mut order: Vec<(&Hash256, &Entry)> = self.txs.iter().collect();
        // Highest fee rate first. Ties break on txid for determinism.
        order.sort_by(|(id_a, a), (id_b, b)| {
            compare_fee_rate(b.fee, b.size, a.fee, a.size).then(id_a.cmp(id_b))
        });
        let mut picked = Vec::new();
        let mut used = 0;
        let mut stakes = 0;
        let mut fees = Amount::ZERO;
        for (_, entry) in order {
            let entry_stakes = new_stakes(&entry.tx);
            if used + entry.size > max_bytes || stakes + entry_stakes > max_stakes {
                continue;
            }
            // Each fee is below the supply cap, so a block's worth cannot
            // overflow; stop adding rather than panic if that ever changed.
            let Some(total) = fees.checked_add(entry.fee) else {
                break;
            };
            fees = total;
            used += entry.size;
            stakes += entry_stakes;
            picked.push(entry.tx.clone());
        }
        (picked, fees)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::tx::{LockHash, OutputKind, TxOut};

    /// A transaction creating `stakes` Stake outputs, told apart by
    /// `lock_time`. Never validated: `select` only reads what was accepted.
    fn with_stakes(stakes: usize, lock_time: u32) -> Tx {
        let stake = TxOut {
            amount: Amount::from_units(keystead_common::COIN * 10),
            lock: LockHash([1; 32]),
            kind: OutputKind::Stake {
                vote_key: [2; 33],
                reward_lock: LockHash([1; 32]),
                ffg_key: [3; 48],
                deposit_sig: [4; 96],
            },
        };
        Tx {
            version: 2,
            inputs: Vec::new(),
            outputs: vec![stake; stakes],
            lock_time,
            extensions: Vec::new(),
        }
    }

    /// The review's case: transactions under the byte limit whose new
    /// stakes together pass the block's signature budget. The template
    /// takes what fits, so it never builds an invalid block.
    #[test]
    fn selection_keeps_new_stakes_within_the_signature_budget() {
        let mut pool = Mempool::default();
        for (i, (stakes, fee)) in [(300, 9_000u64), (300, 8_000), (100, 1_000)]
            .into_iter()
            .enumerate()
        {
            let tx = with_stakes(stakes, i as u32);
            pool.txs.insert(
                tx.txid(),
                Entry {
                    size: tx.encoded_len(),
                    fee: Amount::from_units(fee * 1_000),
                    tx,
                },
            );
        }
        let (picked, _) = pool.select(MAX_BLOCK_SIZE_FOR_TEST, 512);
        let stakes: usize = picked.iter().map(new_stakes).sum();
        assert_eq!(stakes, 400, "the best-paying 300 and the 100 that fit");
        let (picked, _) = pool.select(MAX_BLOCK_SIZE_FOR_TEST, 1_000);
        assert_eq!(picked.len(), 3);
    }

    const MAX_BLOCK_SIZE_FOR_TEST: usize = keystead_consensus::block::MAX_BLOCK_SIZE;
}
