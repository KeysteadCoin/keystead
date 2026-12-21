//! Transaction and block validation.
//!
//! Checks are layered so cheap ones run first:
//! 1. [`check_tx`] / [`check_block`]: need only the object itself.
//! 2. [`check_header_contextual`]: needs recent ancestor headers.
//! 3. [`check_tx_inputs`] / [`connect_block`]: need the UTXO set.

use std::collections::{BTreeMap, BTreeSet};

use keystead_common::{Amount, Decode, DecodeError, Encode, Hash256, Reader, MAX_SUPPLY};
use secp256k1::ecdsa::Signature;
use secp256k1::{Message, PublicKey, SECP256K1};

use crate::block::{
    header_format, Block, BlockExtension, BlockHeader, PowProof, MAX_BLOCK_EXTENSIONS,
    MAX_BLOCK_EXTENSION_BYTES, MAX_BLOCK_SIZE,
};
use crate::error::{BlockError, TxError};
use crate::filter::filter_root;
use crate::multi::{Ancestry, PowEngines};
use crate::params::Params;
use crate::pow::{median_time_past, HeaderInfo};
use crate::reward::StakingPayouts;
use crate::stake::max_unstake_fee;
use crate::subsidy::{coinbase_split, subsidy_parts};
use crate::tx::{
    OutPoint, OutputKind, SpendPath, Tx, TxExtension, TxOut, MAX_EXTENSION_BYTES,
    MAX_TX_EXTENSIONS, MAX_TX_INPUTS, MAX_TX_OUTPUTS, MAX_TX_SIZE, TX_VERSION,
    TX_VERSION_EXTENSIONS,
};

/// An unspent output plus what is needed to validate spending it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UtxoEntry {
    pub output: TxOut,
    /// Height of the block that created it.
    pub height: u64,
    pub coinbase: bool,
}

impl Encode for UtxoEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        self.output.encode(out);
        self.height.encode(out);
        u8::from(self.coinbase).encode(out);
    }
}

impl Decode for UtxoEntry {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(UtxoEntry {
            output: TxOut::decode(r)?,
            height: r.u64()?,
            coinbase: match r.u8()? {
                0 => false,
                1 => true,
                _ => return Err(DecodeError::Invalid("coinbase flag must be 0 or 1")),
            },
        })
    }
}

impl UtxoEntry {
    /// True if this coin may be spent as an ordinary input in a block at
    /// `height`. Staked coins never are (they can only be unstaked); mining
    /// rewards and unstaked coins are once their waiting period has passed.
    pub fn spendable_at(&self, height: u64, params: &Params) -> bool {
        let age = height.saturating_sub(self.height);
        match self.output.kind {
            OutputKind::Stake { .. } | OutputKind::Data(_) => false,
            OutputKind::Unbonding => age >= params.unbonding_delay,
            OutputKind::Pay | OutputKind::Extension(_) => {
                !self.coinbase || age >= params.coinbase_maturity
            }
        }
    }
}

pub trait UtxoView {
    fn get(&self, outpoint: &OutPoint) -> Option<UtxoEntry>;
    fn add(&mut self, outpoint: OutPoint, entry: UtxoEntry);
    /// Removes and returns the entry, if present.
    fn spend(&mut self, outpoint: &OutPoint) -> Option<UtxoEntry>;
}

/// An in-memory UTXO set (ordered, so iteration is deterministic).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryUtxos(pub BTreeMap<OutPoint, UtxoEntry>);

impl UtxoView for MemoryUtxos {
    fn get(&self, outpoint: &OutPoint) -> Option<UtxoEntry> {
        self.0.get(outpoint).copied()
    }

    fn add(&mut self, outpoint: OutPoint, entry: UtxoEntry) {
        self.0.insert(outpoint, entry);
    }

    fn spend(&mut self, outpoint: &OutPoint) -> Option<UtxoEntry> {
        self.0.remove(outpoint)
    }
}

/// Context-free transaction checks.
pub fn check_tx(tx: &Tx) -> Result<(), TxError> {
    match tx.version {
        // Version 2 never carries extensions (its encoding has no room for
        // them, so this keeps one encoding per transaction).
        TX_VERSION if tx.extensions.is_empty() => {}
        TX_VERSION => return Err(TxError::BadExtensions),
        TX_VERSION_EXTENSIONS => check_extensions(&tx.extensions)?,
        other => return Err(TxError::BadVersion(other)),
    }
    // Delegation and service-node records: their form, and none in a
    // coinbase (`docs/spec/delegation.md` §2.1).
    crate::delegation::tx_records(tx)?;
    if tx.inputs.len() > MAX_TX_INPUTS || tx.outputs.len() > MAX_TX_OUTPUTS {
        return Err(TxError::TooManyItems);
    }
    if tx.encoded_len() > MAX_TX_SIZE {
        return Err(TxError::TooLarge);
    }
    let total =
        Amount::checked_sum(tx.outputs.iter().map(|o| o.amount)).ok_or(TxError::OutputOverflow)?;
    if total > MAX_SUPPLY {
        return Err(TxError::OutputOverflow);
    }
    if tx.is_coinbase() {
        // Coinbase output rules depend on height and fees: see connect_block.
        return Ok(());
    }
    if tx.outputs.is_empty() {
        return Err(TxError::NoOutputs);
    }
    // A data output carries no coin: amount zero, an all-zero lock, one per
    // transaction. Every other output carries some.
    let mut data = 0usize;
    for output in &tx.outputs {
        if output.is_data() {
            data += 1;
            if !output.amount.is_zero() || output.lock.0 != [0; 32] || data > 1 {
                return Err(TxError::BadDataOutput);
            }
        } else if output.amount.is_zero() {
            return Err(TxError::ZeroOutput);
        }
    }
    for output in &tx.outputs {
        if let OutputKind::Stake {
            vote_key, ffg_key, ..
        } = &output.kind
        {
            // A stake with a junk voting key could never vote: reject it
            // now rather than let coins be locked uselessly.
            if PublicKey::from_slice(vote_key).is_err() {
                return Err(TxError::BadVoteKey);
            }
            // KeyValidate (finality.md §1); the deposit signature needs the
            // network, so it is checked with the inputs.
            if !crate::bls::key_validate(ffg_key) {
                return Err(TxError::BadFfgKey);
            }
        }
    }
    let mut seen = BTreeSet::new();
    for input in &tx.inputs {
        if !seen.insert(input.prevout) {
            return Err(TxError::DuplicateInput);
        }
        // Version 2 has room for nothing but today's witness (ADR 0050).
        if tx.version == TX_VERSION && input.witness.path != SpendPath::Direct {
            return Err(TxError::BadWitness);
        }
        input.witness.check_structure()?;
    }
    Ok(())
}

/// A version 3 transaction's extensions (ADR 0047): at most
/// [`MAX_TX_EXTENSIONS`], at most [`MAX_EXTENSION_BYTES`] of data in all,
/// and types strictly ascending (so none twice, and one order). Their
/// meaning is a later upgrade's: today's rules check nothing else.
fn check_extensions(extensions: &[TxExtension]) -> Result<(), TxError> {
    if extensions.len() > MAX_TX_EXTENSIONS {
        return Err(TxError::BadExtensions);
    }
    let bytes = extensions
        .iter()
        .try_fold(0usize, |sum, e| sum.checked_add(e.data.len()))
        .ok_or(TxError::BadExtensions)?;
    if bytes > MAX_EXTENSION_BYTES || !extensions.windows(2).all(|w| w[0].kind < w[1].kind) {
        return Err(TxError::BadExtensions);
    }
    Ok(())
}

/// Checks a non-coinbase transaction against the UTXO set and returns its
/// fee. Assumes [`check_tx`] already passed. `height` is the height of the
/// block the transaction is (or would be) included in.
pub fn check_tx_inputs(
    tx: &Tx,
    view: &impl UtxoView,
    height: u64,
    params: &Params,
) -> Result<Amount, TxError> {
    if tx.is_coinbase() {
        return Err(TxError::UnexpectedCoinbase);
    }
    if u64::from(tx.lock_time) > height {
        return Err(TxError::NotFinal);
    }
    let txid = tx.txid();
    let mut input_total = Amount::ZERO;
    let mut stake_inputs = 0usize;
    // An unstaking transaction spends the stakes of one finality key, so
    // every Unbonding output belongs to one validator (finality.md §2).
    let mut stake_key: Option<[u8; 48]> = None;
    // Locks of Stake coins unstaked through a branch with a wait.
    let mut waited_stake_locks = Vec::new();
    for (i, input) in tx.inputs.iter().enumerate() {
        let entry = view.get(&input.prevout).ok_or(TxError::MissingInput(i))?;
        if entry.coinbase && height.saturating_sub(entry.height) < params.coinbase_maturity {
            return Err(TxError::ImmatureCoinbase(i));
        }
        match entry.output.kind {
            OutputKind::Pay => {}
            OutputKind::Stake { ffg_key, .. } => {
                stake_inputs += 1;
                if stake_key.is_some_and(|k| k != ffg_key) {
                    return Err(TxError::StakesOfSeveralKeys);
                }
                stake_key = Some(ffg_key);
            }
            OutputKind::Unbonding => {
                if height.saturating_sub(entry.height) < params.unbonding_delay {
                    return Err(TxError::StillUnbonding(i));
                }
            }
            // Never in the coin set (amount zero); refused all the same.
            OutputKind::Data(_) => return Err(TxError::SpendsData(i)),
            OutputKind::Extension(_) => {}
        }
        // A kind today's rules don't know is anyone's to spend until an
        // upgrade gives it rules (ADR 0047): its witness is not checked
        // beyond its form (`check_tx`).
        if !entry.output.is_extension() {
            // A policy branch with a wait spends only once the coin has sat
            // unmoved that many blocks (ADR 0050).
            if let SpendPath::Branch { after, .. } = &tx.inputs[i].witness.path {
                if height.saturating_sub(entry.height) < u64::from(*after) {
                    return Err(TxError::TooSoon(i));
                }
                if *after > 0 && entry.output.is_stake() {
                    waited_stake_locks.push((i, entry.output.lock));
                }
            }
            verify_input(tx, &txid, i, &entry.output, params)?;
            // A hash-locked coin (§3.7, ADR 0088): from its activation,
            // version 2 is no longer anyone's who knows the program.
            if let SpendPath::Reserved {
                version: crate::hashlock::WITNESS_HASHLOCK,
                program,
                data,
            } = &tx.inputs[i].witness.path
            {
                if height >= params.hashlock_height {
                    let spent = crate::hashlock::verify(
                        &txid,
                        i,
                        &entry.output,
                        entry.height,
                        height,
                        params.magic,
                        program,
                        data,
                    )?;
                    // A refund waits, so it unstakes as a waited policy
                    // branch does: back to the same lock only (§3.6).
                    if let crate::hashlock::Spent::Refund { after } = spent {
                        if after > 0 && entry.output.is_stake() {
                            waited_stake_locks.push((i, entry.output.lock));
                        }
                    }
                }
            }
        }
        input_total = input_total
            .checked_add(entry.output.amount)
            .ok_or(TxError::InputOverflow)?;
    }
    // Unstaking is all-or-nothing per transaction: staked coins may only go
    // into unlocking outputs, and unlocking outputs may only come from
    // staked coins. That keeps the delay impossible to dodge.
    let unbonding_outputs = tx
        .outputs
        .iter()
        .filter(|o| o.kind == OutputKind::Unbonding)
        .count();
    if stake_inputs > 0 {
        if stake_inputs != tx.inputs.len() || unbonding_outputs != tx.outputs.len() {
            return Err(TxError::BadUnstake);
        }
    } else if unbonding_outputs > 0 {
        return Err(TxError::UnexpectedUnbonding);
    }
    // Voting never moves a stake, so a branch's wait keeps running while
    // the owner stakes. A branch with a wait may unstake, but only back to
    // the same lock: the unbonding coins are new, so the wait starts again,
    // and the owner can take them back meanwhile (ADR 0050 review).
    for (i, lock) in waited_stake_locks {
        if tx.outputs.iter().any(|o| o.lock != lock) {
            return Err(TxError::UnstakeLeavesPolicy(i));
        }
    }
    if tx
        .outputs
        .iter()
        .any(|o| o.is_stake() && o.amount < params.min_stake)
    {
        return Err(TxError::StakeTooSmall);
    }
    let output_total =
        Amount::checked_sum(tx.outputs.iter().map(|o| o.amount)).ok_or(TxError::OutputOverflow)?;
    let fee = input_total
        .checked_sub(output_total)
        .ok_or(TxError::Overspend)?;
    if stake_inputs > 0 {
        // Stake must leave through unbonding outputs, not through the fee.
        let max_fee = max_unstake_fee(tx.encoded_len() as u64, stake_inputs as u64);
        if fee.units() > max_fee {
            return Err(TxError::UnstakeFeeTooHigh);
        }
    }
    // Each new stake's deposit signature: possession of its finality key,
    // bound to this output's owner, reward lock and amount (finality.md §2).
    // Last, as a pairing each costs far more than every other check: an
    // invalid transaction is turned away before any is spent on it.
    for output in &tx.outputs {
        if let OutputKind::Stake {
            reward_lock,
            ffg_key,
            deposit_sig,
            ..
        } = &output.kind
        {
            let data = crate::tx::deposit_data(ffg_key, &output.lock, reward_lock, output.amount);
            if !crate::bls::verify(ffg_key, &params.ffg_root("deposit", &data), deposit_sig) {
                return Err(TxError::BadDepositSignature);
            }
        }
    }
    Ok(fee)
}

fn verify_input(
    tx: &Tx,
    txid: &Hash256,
    index: usize,
    spent: &TxOut,
    params: &Params,
) -> Result<(), TxError> {
    let witness = &tx.inputs[index].witness;
    if witness.lock_hash() != spent.lock {
        return Err(TxError::WrongCondition(index));
    }
    // index < MAX_TX_INPUTS, so it fits in u32. A policy branch's
    // signatures commit to the branch too (ADR 0050); a reserved version
    // has none to check.
    let digest = match &witness.path {
        SpendPath::Direct => tx.sighash(params.magic, txid, index as u32, spent),
        SpendPath::Branch { index: branch, .. } => {
            tx.sighash_branch(params.magic, txid, index as u32, spent, *branch)
        }
        SpendPath::Reserved { .. } => return Ok(()),
    };
    let message = Message::from_digest(digest.0);
    for indexed in &witness.sigs {
        let key_bytes = witness
            .condition
            .pubkeys
            .get(indexed.key_index as usize)
            .ok_or(TxError::BadSignatureList)?;
        let pubkey = PublicKey::from_slice(key_bytes).map_err(|_| TxError::BadPubkey(index))?;
        let sig =
            Signature::from_compact(&indexed.sig).map_err(|_| TxError::BadSignature(index))?;
        // libsecp256k1 rejects high-S signatures, so each signature has one
        // valid encoding.
        SECP256K1
            .verify_ecdsa(&message, &sig, &pubkey)
            .map_err(|_| TxError::BadSignature(index))?;
    }
    Ok(())
}

/// Checks a block's body against its header. `parent_filter_root` is the
/// `filter_root` of the parent's header (32 zero bytes for genesis). Does
/// not check proof of work: that needs the expected difficulty, see
/// [`check_header_contextual`].
pub fn check_block(block: &Block, parent_filter_root: &Hash256) -> Result<(), BlockError> {
    if block.txs.is_empty() {
        return Err(BlockError::Empty);
    }
    if block.size_without_proof() > MAX_BLOCK_SIZE {
        return Err(BlockError::TooLarge);
    }
    // The merkle root commits to the stake-change leaf, whose lists are
    // capped (spec §4.2 rule 8). The cap is for the leaf's readers: a light
    // client checks a served list's count against it before allocating. A
    // block can only reach it by breaking other rules, so it is checked here
    // for the rule's sake, not to bound anything.
    let changes = block.stake_changes();
    if changes.spent.len() > crate::block::MAX_STAKE_CHANGES
        || changes.created.len() > crate::block::MAX_STAKE_CHANGES
        || changes.records.len() > crate::block::MAX_STAKE_CHANGES
    {
        return Err(BlockError::TooManyStakeChanges);
    }
    if block.header.merkle_root != block.merkle_root_with(&changes) {
        return Err(BlockError::BadMerkleRoot);
    }
    check_block_extensions(&block.extensions)?;
    if block.header.filter_root != filter_root(block, parent_filter_root) {
        return Err(BlockError::BadFilterRoot);
    }
    if !block.txs[0].is_coinbase() {
        return Err(BlockError::MissingCoinbase);
    }
    for (index, tx) in block.txs.iter().enumerate() {
        let wrap = |source| BlockError::Tx {
            index,
            txid: tx.txid(),
            source,
        };
        if index > 0 && tx.is_coinbase() {
            return Err(wrap(TxError::UnexpectedCoinbase));
        }
        check_tx(tx).map_err(wrap)?;
    }
    Ok(())
}

/// A block's extension area (spec §4.2 rule 7, ADR 0053): at most
/// [`MAX_BLOCK_EXTENSIONS`], at most [`MAX_BLOCK_EXTENSION_BYTES`] of data
/// in all, and types strictly ascending. Their meaning is a later soft
/// fork's: today's rules check nothing else.
fn check_block_extensions(extensions: &[BlockExtension]) -> Result<(), BlockError> {
    if extensions.len() > MAX_BLOCK_EXTENSIONS {
        return Err(BlockError::BadExtensions);
    }
    let bytes = extensions
        .iter()
        .try_fold(0usize, |sum, e| sum.checked_add(e.data.len()))
        .ok_or(BlockError::BadExtensions)?;
    if bytes > MAX_BLOCK_EXTENSION_BYTES || !extensions.windows(2).all(|w| w[0].kind < w[1].kind) {
        return Err(BlockError::BadExtensions);
    }
    Ok(())
}

#[cfg(test)]
mod extension_tests {
    use super::*;

    fn ext(kind: u32, len: usize) -> BlockExtension {
        BlockExtension {
            kind,
            data: vec![0; len],
        }
    }

    #[test]
    fn the_extension_area_keeps_its_limits() {
        assert!(check_block_extensions(&[]).is_ok());
        let eight: Vec<_> = (0..8).map(|k| ext(k, 512)).collect();
        assert!(check_block_extensions(&eight).is_ok());
        let nine: Vec<_> = (0..9).map(|k| ext(k, 0)).collect();
        assert!(check_block_extensions(&nine).is_err());
        // 65,536 bytes in all, not one more.
        assert!(check_block_extensions(&[ext(0, 65_000), ext(1, 536)]).is_ok());
        assert!(check_block_extensions(&[ext(0, 65_000), ext(1, 537)]).is_err());
        // Types strictly ascending: no repeats, one order.
        assert!(check_block_extensions(&[ext(1, 0), ext(1, 0)]).is_err());
        assert!(check_block_extensions(&[ext(2, 0), ext(1, 0)]).is_err());
        assert!(check_block_extensions(&[ext(0, 0), ext(u32::MAX, 0)]).is_ok());
    }
}

/// What a header's contextual checks need about the chain it extends.
pub struct HeaderContext<'a> {
    /// The block's ancestors in ascending height order, ending at its
    /// parent: at least the last [`crate::pow::MEDIAN_TIME_SPAN`] (fewer
    /// only near genesis).
    pub recent: &'a [HeaderInfo],
    /// Each algorithm's history and the last 100 ancestors' algorithms
    /// (multi-algo §6, §7).
    pub ancestry: &'a Ancestry,
    /// The hash of the block at [`crate::multi::seed_height`] on this
    /// header's chain: the only seed a native RandomX block may name (§8.1).
    pub native_seed: Hash256,
}

/// Header checks that depend on the chain the block extends (multi-algo
/// §2, in its order: cheapest first, and no proof-of-work hashing until
/// everything else passes). `now` is the validating node's clock in Unix
/// seconds; it is the only use of wall-clock time in consensus. `proof` is
/// the block's proof of work, checked last: [`check_header_rules`] then
/// the proof. `parent_hash` is the parent's id. Returns the proof's work
/// output, which seeds the block's draws (ADR 0114).
pub fn check_header_contextual(
    header: &BlockHeader,
    proof: &PowProof,
    parent_hash: &Hash256,
    context: &HeaderContext<'_>,
    engines: &mut dyn PowEngines,
    now: u64,
    params: &Params,
) -> Result<crate::multi::WorkOutput, BlockError> {
    check_header_rules(header, parent_hash, context, now, params)?;
    // 7. The proof.
    crate::multi::check_proof(
        header,
        proof,
        context.ancestry.height,
        &context.native_seed,
        &context.ancestry.seeds,
        engines,
        params,
    )
}

/// Every header rule but the proof of work itself (multi-algo §2, rules 1
/// to 6): what headers-first presync checks before deciding whether a
/// branch is worth its proofs (ADR 0074). No proof-of-work hashing.
///
/// The seed rule here is the part headers decide: a RandomX header names
/// its native seed or a merged seed the rule allows at its height (§8.1,
/// §8.2). That a native proof names the native seed is the proof's check.
pub fn check_header_rules(
    header: &BlockHeader,
    parent_hash: &Hash256,
    context: &HeaderContext<'_>,
    now: u64,
    params: &Params,
) -> Result<(), BlockError> {
    // 1. Linkage.
    if header.prev_hash != *parent_hash {
        return Err(BlockError::WrongParent);
    }
    // 2. Version, algorithm, and the fields that must be zero. The high
    // version bits are upgrade signals (spec §4.9), never a reason to
    // refuse a block. The format is the one due at this height (ADR 0114:
    // 5 from the switch, 4 below it), so a block is never named by the
    // wrong id rule.
    if header_format(header.version) != params.header_format_at(context.ancestry.height) {
        return Err(BlockError::BadVersion(header.version));
    }
    if usize::from(header.algo) >= crate::multi::ALGOS {
        return Err(BlockError::BadAlgo(header.algo));
    }
    // `extra` is RandomX's seed or KawPow's mix; the others have none.
    if matches!(header.algo, crate::multi::SHA256D | crate::multi::SCRYPT)
        && !header.extra.is_zero()
    {
        return Err(BlockError::BadExtraField);
    }
    // `reserved` takes any value (ADR 0081): a soft fork may define it
    // later, as a UTXO-set commitment, by adding a rule.
    // 3. The algorithm's own difficulty.
    let expected = crate::multi::next_bits(header.algo, context.ancestry, params)?;
    if header.bits != expected {
        return Err(BlockError::WrongBits {
            got: header.bits,
            expected,
        });
    }
    // 4. Time.
    if header.time <= median_time_past(context.recent) {
        return Err(BlockError::TimeTooOld);
    }
    if header.time > now.saturating_add(params.max_future_secs) {
        return Err(BlockError::TimeTooNew);
    }
    // 5. The cap, unless the block takes the escape.
    let parent_time = context.recent.last().map_or(0, |p| p.time);
    if crate::multi::breaks_cap(header.algo, context.ancestry)
        && !crate::multi::is_escape(parent_time, header.time, params)
    {
        return Err(BlockError::CapExceeded(header.algo));
    }
    // 6. The seed, before any RandomX work.
    if header.algo == crate::multi::RANDOMX && header.extra != context.native_seed {
        context
            .ancestry
            .seeds
            .classify(&header.extra, context.ancestry.height)?;
    }
    Ok(())
}

/// The work a block adds to its chain for fork choice: multi-algo §6.1's
/// relative work, or none for a block that waited out the vote timeout
/// where its parent's period could have voters (ADR 0054) or that is
/// stamped at least `cap_escape_secs` after its parent (§7). The rule uses
/// only headers, so a light client applies it exactly as a full node does.
pub fn counted_work(
    block: &Block,
    parent: &BlockHeader,
    parent_height: u64,
    ancestry: &Ancestry,
    params: &Params,
) -> Result<primitive_types::U256, BlockError> {
    crate::multi::header_work(&block.header, parent, parent_height, ancestry, params)
}

/// [`counted_work`] from the header alone: the one statement of the rule,
/// shared by the full node and the light client (ADR 0034).
pub fn header_work(
    header: &BlockHeader,
    parent: &BlockHeader,
    parent_height: u64,
    ancestry: &Ancestry,
    params: &Params,
) -> Result<primitive_types::U256, BlockError> {
    crate::multi::header_work(header, parent, parent_height, ancestry, params)
}

/// What connecting a block changed, beyond the UTXO view itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectOutcome {
    /// Coins this block spent, in spend order. Replaying them restores the
    /// UTXO set if the block is later disconnected.
    pub spent: Vec<(OutPoint, UtxoEntry)>,
    pub fees: Amount,
    /// New coins paid out through the coinbase.
    pub minted: Amount,
    /// Subsidy set aside (not issued) by this block: unpaid staking budget,
    /// and the PoW share its votes did not earn.
    pub reserved: Amount,
    /// Taken out of the Staking Reserve by this block, when its staking
    /// rewards were topped up beyond its own budget. At most one of
    /// `reserved` and `reserve_drawn` is non-zero.
    pub reserve_drawn: Amount,
}

/// Applies `block` at `height` to `view`, enforcing every rule that needs
/// the UTXO set, including the coinbase reward split.
///
/// Assumes [`check_block`] and [`check_header_contextual`] already passed.
/// On error the view may be partly modified and must be discarded.
pub fn connect_block(
    block: &Block,
    height: u64,
    view: &mut impl UtxoView,
    params: &Params,
    staking: &StakingPayouts,
) -> Result<ConnectOutcome, BlockError> {
    let coinbase = block.txs.first().ok_or(BlockError::Empty)?;
    if !coinbase.is_coinbase() {
        return Err(BlockError::MissingCoinbase);
    }

    let mut spent = Vec::new();
    let mut fees = Amount::ZERO;
    for (index, tx) in block.txs.iter().enumerate().skip(1) {
        let txid = tx.txid();
        let fee = check_tx_inputs(tx, view, height, params).map_err(|source| BlockError::Tx {
            index,
            txid,
            source,
        })?;
        fees = fees.checked_add(fee).ok_or(BlockError::RewardOverflow)?;
        for input in &tx.inputs {
            // check_tx_inputs just confirmed every input exists.
            if let Some(entry) = view.spend(&input.prevout) {
                spent.push((input.prevout, entry));
            }
        }
        add_outputs(view, tx, &txid, height, false);
    }

    let parts = subsidy_parts(height, params);
    // On a voted parent the miner issues only its votes' share of the PoW
    // subsidy; fees are never scaled.
    let pow = staking.pow_issued(parts.pow);
    let total = pow.checked_add(fees).ok_or(BlockError::RewardOverflow)?;
    check_coinbase(coinbase, height, total, params, staking)?;
    let staking_gross = staking.gross_total().ok_or(BlockError::RewardOverflow)?;
    add_outputs(view, coinbase, &coinbase.txid(), height, true);

    // Everything of the subsidy that was not issued goes to the reserve:
    // the PoW share the votes did not earn, and the staking budget not paid
    // out. A top-up beyond the budget comes out of the reserve instead.
    let pow_unissued = parts
        .pow
        .checked_sub(pow)
        .ok_or(BlockError::RewardOverflow)?;
    let set_aside = parts
        .staking
        .checked_add(pow_unissued)
        .ok_or(BlockError::RewardOverflow)?;
    Ok(ConnectOutcome {
        spent,
        fees,
        minted: pow
            .checked_add(staking_gross)
            .ok_or(BlockError::RewardOverflow)?,
        reserved: set_aside.checked_sub(staking_gross).unwrap_or(Amount::ZERO),
        reserve_drawn: staking_gross.checked_sub(set_aside).unwrap_or(Amount::ZERO),
    })
}

/// Enforces the coinbase layout:
/// - `lock_time` equals the block height;
/// - output 0 pays the dev fund exactly 0.5% of `total`, plus its 0.5% of
///   each staking reward paid in this block;
/// - output 1 pays the liquidity pool exactly the same;
/// - then, per paid (committee) vote, an output paying that vote's stake
///   its reward less any commission, and one paying its node the
///   commission if that isn't zero;
/// - the remaining outputs are non-zero and sum to exactly the finder's share;
/// - on a network with a launch beacon (ADR 0126), block 1's coinbase ends
///   with one more output: a data output holding the beacon round's drand
///   signature, which must verify. It is in no other block, and in block 1
///   only there.
///
/// Paying less than the full reward is invalid too, so supply is always
/// exactly what the schedule says.
fn check_coinbase(
    coinbase: &Tx,
    height: u64,
    total: Amount,
    params: &Params,
    staking: &StakingPayouts,
) -> Result<(), BlockError> {
    if u64::from(coinbase.lock_time) != height {
        return Err(BlockError::BadCoinbaseHeight);
    }
    let outputs = launch_beacon_checked(coinbase, height, params)?;
    let split = coinbase_split(total);
    let [dev, lp, rest @ ..] = outputs else {
        return Err(BlockError::MissingFundOutputs);
    };
    // The funds' 0.5% of every staking reward is added to their existing
    // outputs, so a block always has exactly one output for each fund.
    let staking_fee = staking.fund_fee_total().ok_or(BlockError::RewardOverflow)?;
    let dev_due = split
        .dev_fund
        .checked_add(staking_fee)
        .ok_or(BlockError::RewardOverflow)?;
    let lp_due = split
        .liquidity_pool
        .checked_add(staking_fee)
        .ok_or(BlockError::RewardOverflow)?;
    if dev.lock != params.dev_fund_lock || dev.amount != dev_due {
        return Err(BlockError::BadDevFundOutput);
    }
    if lp.lock != params.lp_lock || lp.amount != lp_due {
        return Err(BlockError::BadLpOutput);
    }
    // Next, the staking outputs, in vote order: each paid vote's stake
    // exactly its share, then its node's commission if any. Then the
    // finder's outputs.
    let due = staking.outputs();
    if rest.len() < due.len() {
        return Err(BlockError::BadStakingOutputs);
    }
    let (rewards, finder) = rest.split_at(due.len());
    for (output, (lock, amount)) in rewards.iter().zip(&due) {
        if output.lock != *lock || output.amount != *amount {
            return Err(BlockError::BadStakingOutputs);
        }
    }
    // New coins start life as ordinary coins. (Staking rewards will be
    // ordinary coinbase outputs too.)
    if outputs.iter().any(|o| o.kind != OutputKind::Pay) {
        return Err(BlockError::BadCoinbaseOutputKind);
    }
    if finder.iter().any(|o| o.amount.is_zero()) {
        return Err(BlockError::BadFinderOutputs);
    }
    let finder_total =
        Amount::checked_sum(finder.iter().map(|o| o.amount)).ok_or(BlockError::RewardOverflow)?;
    if finder_total != split.finder {
        return Err(BlockError::BadFinderOutputs);
    }
    Ok(())
}

/// The coinbase's outputs the rest of [`check_coinbase`] checks: all of them,
/// except block 1's launch beacon output where the network has one (ADR
/// 0126), which is checked here: the last output, a data output with no
/// coin and no lock, holding a signature that verifies for the beacon's
/// round. A missing, misplaced or wrong beacon is refused.
fn launch_beacon_checked<'a>(
    coinbase: &'a Tx,
    height: u64,
    params: &Params,
) -> Result<&'a [crate::tx::TxOut], BlockError> {
    let outputs = coinbase.outputs.as_slice();
    let Some(beacon) = params.launch_beacon.filter(|_| height == 1) else {
        return Ok(outputs);
    };
    let (last, rest) = outputs.split_last().ok_or(BlockError::BadLaunchBeacon)?;
    let signature = last.kind.data_bytes().ok_or(BlockError::BadLaunchBeacon)?;
    if !last.amount.is_zero() || last.lock != crate::LockHash([0; 32]) || !beacon.verify(signature)
    {
        return Err(BlockError::BadLaunchBeacon);
    }
    Ok(rest)
}

/// Whether `block`, taken as block 1, carries `params`' launch beacon as
/// consensus requires (ADR 0126): the check [`connect_block`] makes, for
/// clients that follow headers only and fetch block 1 to check it. Always
/// true on a network without a beacon.
pub fn block_one_carries_launch_beacon(block: &Block, params: &Params) -> bool {
    params.launch_beacon.is_none()
        || block
            .txs
            .first()
            .is_some_and(|coinbase| launch_beacon_checked(coinbase, 1, params).is_ok())
}

fn add_outputs(view: &mut impl UtxoView, tx: &Tx, txid: &Hash256, height: u64, coinbase: bool) {
    for (vout, output) in tx.outputs.iter().enumerate() {
        // Zero-value outputs (only possible for the fund outputs of a tiny
        // coinbase) are unspendable and stay out of the UTXO set.
        if output.amount.is_zero() {
            continue;
        }
        view.add(
            OutPoint {
                txid: *txid,
                // vout < MAX_TX_OUTPUTS, so it fits in u32.
                vout: vout as u32,
            },
            UtxoEntry {
                output: *output,
                height,
                coinbase,
            },
        );
    }
}

/// Reverses [`connect_block`] using the `spent` list it returned.
pub fn disconnect_block(block: &Block, spent: &[(OutPoint, UtxoEntry)], view: &mut impl UtxoView) {
    // Restore first, then delete what the block created: a coin created and
    // spent inside this block is restored and then correctly removed again.
    for (outpoint, entry) in spent.iter().rev() {
        view.add(*outpoint, *entry);
    }
    for tx in &block.txs {
        let txid = tx.txid();
        for vout in 0..tx.outputs.len() {
            view.spend(&OutPoint {
                txid,
                vout: vout as u32,
            });
        }
    }
}

#[cfg(test)]
mod work_rule_tests {
    use super::*;
    use crate::block::BLOCK_VERSION;
    use crate::params::Network;

    /// A mainnet block on a lane with no blocks yet must carry the lane's
    /// starting bits (multi-algo §7): the limit is refused as wrong bits,
    /// the starting bits pass that rule.
    #[test]
    fn a_new_lane_must_use_its_starting_bits_on_mainnet() {
        let p = Network::Mainnet.params();
        let genesis = p.genesis_block();
        let ancestry = crate::multi::Ancestry {
            height: 1,
            ..Default::default()
        };
        let recent = [HeaderInfo::from(&genesis.header)];
        let context = HeaderContext {
            recent: &recent,
            ancestry: &ancestry,
            native_seed: Hash256::ZERO,
        };
        let mut h = genesis.header;
        h.prev_hash = genesis.id();
        h.version = p.header_format_at(1);
        h.time = genesis.header.time + 60;
        for a in 0..crate::multi::ALGOS {
            h.algo = u8::try_from(a).unwrap();
            h.bits = p.pow_limits[a];
            assert!(
                matches!(
                    check_header_rules(&h, &genesis.id(), &context, h.time, p),
                    Err(BlockError::WrongBits { .. })
                ),
                "algo {a} at its limit"
            );
            h.bits = p.start_bits[a];
            let r = check_header_rules(&h, &genesis.id(), &context, h.time, p);
            assert!(
                !matches!(r, Err(BlockError::WrongBits { .. })),
                "algo {a}: {r:?}"
            );
        }
    }

    fn header_at(time: u64) -> BlockHeader {
        BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: Hash256::ZERO,
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo: 0,
            extra: Hash256::ZERO,
            time,
            bits: Network::Regtest.params().pow_limit_bits,
            nonce: 0,
        }
    }

    proptest::proptest! {
        /// For every pair of times (a child stamped before its parent, or
        /// near the largest time, included) and every vote count, a block's
        /// work is a function of its header alone (ADR 0054): the votes it
        /// carries never change it.
        #[test]
        fn work_depends_only_on_headers(
            parent_time in proptest::prelude::any::<u64>(),
            child_time in proptest::prelude::any::<u64>(),
            votes in 0usize..=5,
            parent_height in 0u64..=100,
        ) {
            let params = Network::Regtest.params();
            let (parent, header) = (header_at(parent_time), header_at(child_time));
            let block = Block {
                pow_proof: crate::block::PowProof::Native,
                header,
                txs: Vec::new(),
                votes: (0..votes)
                    .map(|i| crate::vote::Vote {
                        stake: OutPoint { txid: Hash256::ZERO, vout: i as u32 },
                        block: Hash256::ZERO,
                        approve: true,
                        signals: 0,
                        sig: [0; 64],
                    })
                    .collect(),
                extensions: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            };
            let ancestry = Ancestry::default();
            let work = counted_work(&block, &parent, parent_height, &ancestry, params).unwrap();
            proptest::prop_assert_eq!(
                work,
                header_work(&header, &parent, parent_height, &ancestry, params).unwrap()
            );
            // Zero exactly where the parent's period could have voters
            // (ADR 0036) and the child waited out the timeout, or where the
            // child is stamped at least the escape after its parent
            // (multi-algo §7, the literal wording).
            proptest::prop_assert_eq!(
                work.is_zero(),
                (crate::stake::voting_possible(parent_height, params)
                    && crate::vote::timed_out(parent_time, child_time, params))
                    || crate::multi::is_escape(parent_time, child_time, params)
            );
        }
    }

    /// The fork-choice work rule at the timeout boundary, whatever the
    /// block carries.
    #[test]
    fn a_late_block_adds_no_work_whatever_it_carries() {
        let params = Network::Regtest.params();
        let parent = BlockHeader {
            version: BLOCK_VERSION,
            prev_hash: Hash256::ZERO,
            merkle_root: Hash256::ZERO,
            filter_root: Hash256::ZERO,
            reserved: Hash256::ZERO,
            stake_root: Hash256::ZERO,
            algo: 0,
            extra: Hash256::ZERO,
            time: 10_000,
            bits: params.pow_limit_bits,
            nonce: 0,
        };
        // With no history the block is its algorithm's only reference, so
        // its relative work is its own work (multi-algo §6.1).
        let full = crate::pow::block_work(parent.bits);
        let ancestry = Ancestry::default();
        // A parent whose period can have voters.
        let h = crate::stake::first_voting_height(params);
        for (gap, votes, counts) in [
            (60, 0, true),
            // The escape (multi-algo §7): 600 s or more adds no work, before
            // the vote timeout and whatever the block carries.
            (params.cap_escape_secs - 1, 0, true),
            (params.cap_escape_secs, 0, false),
            (params.cap_escape_secs, 3, false),
            (params.vote_timeout_secs - 1, 0, false),
            (params.vote_timeout_secs, 0, false),
            (params.vote_timeout_secs, 2, false),
            // ADR 0054 (2B): three or more votes no longer give a late
            // block its work back.
            (params.vote_timeout_secs, 3, false),
            (params.vote_timeout_secs * 5, 5, false),
        ] {
            let header = BlockHeader {
                time: parent.time + gap,
                ..parent
            };
            let expected = if counts {
                full
            } else {
                primitive_types::U256::zero()
            };
            let block = Block {
                pow_proof: crate::block::PowProof::Native,
                header,
                txs: Vec::new(),
                votes: (0..votes)
                    .map(|i| crate::vote::Vote {
                        stake: OutPoint {
                            txid: Hash256::ZERO,
                            vout: i as u32,
                        },
                        block: Hash256::ZERO,
                        approve: true,
                        signals: 0,
                        sig: [0; 64],
                    })
                    .collect(),
                extensions: Vec::new(),
                attestations: Vec::new(),
                evidence: Vec::new(),
            };
            assert_eq!(
                counted_work(&block, &parent, h, &ancestry, params).unwrap(),
                expected,
                "{gap} {votes}"
            );
            // Before voting can start, the vote timeout doesn't apply (ADR
            // 0036), but the escape does.
            let before = header_work(&header, &parent, h - 1, &ancestry, params).unwrap();
            assert_eq!(before, expected, "{gap} before voting");
        }
    }
}
