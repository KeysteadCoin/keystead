//! The wallet's side of atomic swaps (ADR 0088, 0090) and the dollar bucket
//! of spending safety (ADR 0090 #11–#13).
//!
//! - **Keys and secrets** come from the recovery phrase, one counter per
//!   swap ([`Wallet::swap_key`], [`Wallet::swap_secret`]).
//! - **Locking** KSTD into a swap is a send to a new address with a
//!   recovery note beside it, under the same spending-safety sign-off as
//!   any send ([`Wallet::prepare_swap_lock`]); a large one waits 24 hours.
//! - **Claims and refunds** of swap coins pay this wallet's own address and
//!   count against no limit ([`Wallet::prepare_swap_spend`]).
//! - **Watching:** the scan follows every watched swap lock (both sides'),
//!   in full-node and light mode alike, since both check block filters the
//!   same way ([`Wallet::watch_swap_lock`], [`Wallet::swap_coins`]).
//! - **Restoring:** the scan finds recovery notes in this wallet's own
//!   transactions ([`Wallet::recovered_swaps`]).
//!
//! Limits, plainly:
//! - The watch list lives in `wallet.db`, which isn't encrypted: an edit
//!   can drop a lock from it. The app's encrypted swap records are the
//!   source; it registers every open swap's locks again at each start.
//! - **One phrase on two devices is unsafe for swaps.** Each swap's secret
//!   comes from its counter, and the counters in use are known only to the
//!   device that used them (and, once a lock is on chain, from its note).
//!   Two devices swapping at once could both use counter `n` and so lock
//!   under the same secret: whoever learns it from one swap can take the
//!   other. A wallet restored from the phrase starts its new counters one
//!   lookahead past the highest it found (review H1), which protects a
//!   restore, not two devices in use together.
//! - A light source can hide a block's body only by failing the filter
//!   check, which stops the sync; it can still withhold what is waiting
//!   for a block, so a claim is learned from the mempool only when the
//!   source shows it (and then checked against the lock's hash).
//! - Claims and refunds are priced at a fixed fee rate. Keystead's node
//!   has no replace-by-fee, so the fee bumping ADR 0090 #10 asks for
//!   applies to the Bitcoin side; here a stuck claim is sent again.

use std::collections::BTreeSet;

use keystead_common::address;
use keystead_common::{Amount, Decode, Hash256};
use keystead_consensus::hashlock::HashLock;
use keystead_consensus::{LockHash, OutPoint, Tx, TxOut};
use rusqlite::{params, OptionalExtension};
use zeroize::Zeroizing;

use super::{
    add_swap_watch, apply_swap_events, hash_from, lock_from, now, raise_swap_next, swap_next,
    swap_note_mac, swap_spend_secret, ChainSource, PreparedSend, PreparedSwapSpend, RecoveredSwap,
    SendOptions, SourceError, SwapCoin, SwapCoinSpend, Wallet, WalletError, MAX_SWAP_COUNTER,
    PAY_OUTPUT_SIZE, SWAP_COUNTER_LOOKAHEAD, SWAP_NOTE_OUTPUT_SIZE, SWAP_RESCAN_FROM,
};
use crate::keys::SecretKey;
use crate::keystore::{self, KeystoreError};
use crate::safety::{MicroUsd, UsdScheduledSend, UsdSend, UsdSettings};
use crate::sealed::SealedBlob;
use crate::swap::{self, own_lock, spend_swap_coin};
use crate::swap_note::{SwapNote, SwapRole, MAX_SWAP_AMOUNT};
use keystead_consensus::filter::chain_filter_hash;
use keystead_consensus::Block;

/// The app's sealed swap records, beside the wallet (ADR 0090 #5).
pub const SWAP_RECORDS_FILE: &str = "swaps.sealed";
/// HKDF label of their key: theirs alone.
const SWAP_RECORDS_INFO: &str = "keystead/swap-records/v1";
/// The `meta` key set once a restored wallet has moved its new swap
/// counters past those another device may have used (review H1).
const SWAP_FLOOR_SET: &str = "swap_floor_set";

fn meta_u64(db: &rusqlite::Connection, key: &str) -> Result<Option<u64>, WalletError> {
    Ok(db
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?
        .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
        .map(u64::from_le_bytes))
}

fn set_meta_u64(db: &rusqlite::Connection, key: &str, value: u64) -> Result<(), WalletError> {
    db.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value.to_le_bytes().to_vec()],
    )?;
    Ok(())
}

/// A data output's encoded size holding an offer fee's 32-byte commitment
/// (as `SWAP_NOTE_OUTPUT_SIZE` for a note).
const OFFER_FEE_NOTE_SIZE: u64 = 8 + 32 + 1 + 4 + 32;

/// Whether `tx` paid a swap offer's posting fee: an ordinary payment of at
/// least `fee` to `dev_fund` and a data output holding exactly
/// `commitment`. That it is in a block, that the block stands, and that it
/// isn't the block's coinbase (which pays the dev fund in every block, so a
/// miner would get offers for nothing) are the caller's to check.
pub fn pays_offer_fee(tx: &Tx, dev_fund: LockHash, commitment: &[u8; 32], fee: Amount) -> bool {
    let paid = tx.outputs.iter().any(|out| {
        out.lock == dev_fund
            && out.kind == keystead_consensus::OutputKind::Pay
            && out.amount.units() >= fee.units()
    });
    let named = tx.outputs.iter().any(|out| {
        matches!(&out.kind, keystead_consensus::OutputKind::Data(d) if d.as_slice() == commitment)
    });
    paid && named
}

impl Wallet {
    // --- Keys and secrets (ADR 0090 #3) -----------------------------------

    /// Swap `n`'s key, for signing in this crate only (the KSTD claim or
    /// refund, and the Bitcoin contract's spends). Never sent to the
    /// interface, never logged.
    pub(crate) fn swap_key(&self, n: u32) -> Result<SecretKey, WalletError> {
        Ok(self.root.swap_key(n)?)
    }

    /// Swap `n`'s public key, to give the other side.
    pub fn swap_public_key(&self, n: u32) -> Result<[u8; 33], WalletError> {
        Ok(self.root.swap_key(n)?.public_key())
    }

    /// Swap `n`'s secret (this wallet as maker). As sensitive as a key
    /// until a claim reveals it: in this process only, never logged.
    pub fn swap_secret(&self, n: u32) -> Zeroizing<[u8; 32]> {
        self.root.swap_secret(n)
    }

    /// The hash of swap `n`'s secret, to give the other side.
    pub fn swap_hash(&self, n: u32) -> [u8; 32] {
        swap::secret_hash(&self.root.swap_secret(n))
    }

    /// The next swap counter not known to be used: past the highest in
    /// `wallet.db` and in the sealed safety file (review H1). A wallet
    /// restored from the phrase moves its first new counter one lookahead
    /// past the highest it has found, once, so it can't reuse one another
    /// device took but hasn't locked under yet; scan first (the app does).
    pub fn next_swap_counter(&self) -> Result<u32, WalletError> {
        let mut next = swap_next(&self.db)?.max(self.load_safety()?.swap_next());
        if self.meta("restored")?.is_some() && self.meta(SWAP_FLOOR_SET)?.is_none() {
            next = next.saturating_add(SWAP_COUNTER_LOOKAHEAD);
            set_meta_u64(&self.db, SWAP_FLOOR_SET, 1)?;
            if next > 0 && next < MAX_SWAP_COUNTER {
                self.use_swap_counter(next - 1)?;
            }
        }
        if next >= MAX_SWAP_COUNTER {
            return Err(WalletError::Corrupt(
                "the wallet's swap counter is out of range".into(),
            ));
        }
        Ok(next)
    }

    /// Hands out a new swap counter and marks it used: at most
    /// [`crate::safety::MAX_NEW_SWAP_COUNTERS`] a day and
    /// [`crate::safety::MAX_UNLOCKED_SWAP_COUNTERS`] above the highest lock
    /// (ADR 0093, pentest P-3), so counters burned without a swap can't
    /// hide a later one from a restore's scan.
    ///
    /// A counter handed out before and never used is given again first
    /// (review of ADR 0093): nothing locked under it, no secret of it revealed,
    /// no note of it on chain, and not in `avoid` (the app's swap records).
    /// Its key and hash may have been shown to someone who never went
    /// ahead; that exposes nothing, as nothing of ours was locked under it.
    /// So the caps bind only when swaps really were set up and failed.
    pub fn reserve_swap_counter(&self, avoid: &BTreeSet<u32>) -> Result<u32, WalletError> {
        let unused = self.load_safety()?.unlocked_swap_counters();
        for n in unused {
            if !avoid.contains(&n) && self.check_counter_unused(n).is_ok() {
                return Ok(n);
            }
        }
        let n = self.next_swap_counter()?;
        let mut safety = self.load_safety()?;
        safety.count_new_swap_counter(n, now())?;
        self.save_safety(&safety)?;
        self.use_swap_counter(n)?;
        Ok(n)
    }

    /// Records that swap counter `n` is used (on either chain), so a
    /// restore looks for notes past it, and so it is never handed out
    /// again: in `wallet.db` and in the sealed safety file (review H1).
    pub fn use_swap_counter(&self, n: u32) -> Result<(), WalletError> {
        raise_swap_next(&self.db, n)?;
        let mut safety = self.load_safety()?;
        if safety.swap_next() <= n {
            safety.raise_swap_next(n);
            self.save_safety(&safety)?;
        }
        Ok(())
    }

    /// Refuses a second lock under counter `n` (review H1): a lock already
    /// made under it (the sealed record), a secret of it already revealed,
    /// or a note of it already on chain. Each would mean the counter's
    /// secret or note keystream is used twice.
    pub(super) fn check_counter_unused(&self, n: u32) -> Result<(), WalletError> {
        let reused = || {
            WalletError::Swap(
                "that swap number was used before; start the swap again for a new one".into(),
            )
        };
        if self.load_safety()?.is_swap_locked(n)
            || self.learned_secret(&self.swap_hash(n))?.is_some()
        {
            return Err(reused());
        }
        let noted: Option<i64> = self
            .db
            .query_row(
                "SELECT 1 FROM swap_notes WHERE counter = ?1",
                params![n],
                |row| row.get(0),
            )
            .optional()?;
        if noted.is_some() {
            return Err(reused());
        }
        Ok(())
    }

    // --- The app's swap records (ADR 0090 #5) -----------------------------

    fn swap_records_file(&self) -> Result<SealedBlob, WalletError> {
        let dir = self
            .keystore_path
            .parent()
            .ok_or_else(|| WalletError::Corrupt("the wallet has no folder".into()))?;
        Ok(self.root.with_seed(|seed| {
            SealedBlob::new(
                dir,
                SWAP_RECORDS_FILE,
                seed,
                SWAP_RECORDS_INFO,
                self.params.network.name(),
            )
        })?)
    }

    /// The app's swap records as last saved (`swaps.sealed` beside the
    /// wallet), or `None` if none were. A damaged or altered file is an
    /// error, never an empty list: the app then restores from the notes on
    /// chain ([`Self::recovered_swaps`]) instead of forgetting a swap.
    pub fn load_swap_records(&self) -> Result<Option<Zeroizing<Vec<u8>>>, WalletError> {
        Ok(self.swap_records_file()?.load()?)
    }

    /// Replaces the app's swap records, sealed under a key from the seed.
    /// Never put a swap's secret or keys here: they come from its counter.
    pub fn save_swap_records(&self, records: &[u8]) -> Result<(), WalletError> {
        Ok(self.swap_records_file()?.save(records)?)
    }

    // --- Locking KSTD (ADR 0090 #4, #13) ----------------------------------

    /// This wallet's KSTD lock for swap `n` as `note` describes it.
    pub fn swap_lock(&self, n: u32, note: &SwapNote) -> Result<HashLock, WalletError> {
        Ok(own_lock(&self.root, n, note)?)
    }

    /// The address of that lock: what a large swap lock is scheduled to
    /// with [`Self::schedule_send`] before [`Self::prepare_scheduled_swap_lock`].
    pub fn swap_lock_address(&self, n: u32, note: &SwapNote) -> Result<String, WalletError> {
        Ok(address::encode(
            self.params.hrp,
            &self.swap_lock(n, note)?.lock_hash().0,
        )?)
    }

    /// A maker's note must carry its own secret's hash: a counter mixed up
    /// with another swap's would lock coins nobody here can claim against.
    fn check_note(&self, n: u32, note: &SwapNote) -> Result<HashLock, WalletError> {
        if note.their_amount > MAX_SWAP_AMOUNT {
            return Err(WalletError::Swap("that swap amount is too large".into()));
        }
        if note.role == SwapRole::Maker && note.hash != self.swap_hash(n) {
            return Err(WalletError::Swap(
                "that swap's hash is not this wallet's secret for it".into(),
            ));
        }
        let lock = self.swap_lock(n, note)?;
        if lock.refund_after == 0 {
            return Err(WalletError::Swap("a swap lock needs a refund wait".into()));
        }
        Ok(lock)
    }

    /// The posting fee of a swap offer (`keystead_wire::offer`): `fee` to
    /// the dev fund, with `commitment` (the offer key's
    /// `offer::fee_commitment`) in a data output, so the payment names one
    /// offer key. An ordinary payment under the spending-safety rules,
    /// signed but not sent: send it with [`Self::send`];
    /// [`Self::cancel_prepared`] gives it back.
    pub fn prepare_offer_fee(
        &self,
        commitment: &[u8; 32],
        fee: Amount,
    ) -> Result<PreparedSend, WalletError> {
        if fee.is_zero() {
            return Err(WalletError::ZeroAmount);
        }
        let data = TxOut::data(commitment)
            .ok_or_else(|| WalletError::Swap("the offer's fee note didn't fit".into()))?;
        let (coins, network_fee, change) = self.plan_spend(
            fee,
            PAY_OUTPUT_SIZE + OFFER_FEE_NOTE_SIZE,
            &SendOptions::default(),
        )?;
        let total = fee.checked_add(network_fee).unwrap_or(fee);
        let recipient = self.params.dev_fund_lock;
        let mut safety = self.load_safety()?;
        let floor = self.history_floor(&safety)?;
        // Known: the dev fund is the network's own, in every release.
        let spend_id = safety.sign_off(total, &recipient.0, true, now(), floor)?;
        self.save_safety(&safety)?;
        self.sign_payment_with(
            recipient,
            fee,
            coins,
            network_fee,
            change,
            vec![data],
            spend_id,
            None,
        )
        .inspect_err(|_| {
            let _ = self.give_back(spend_id, None);
        })
    }

    /// Checks a swap lock against the spending-safety rules and, only if
    /// they allow it, builds and signs it without sending: `amount` to this
    /// wallet's lock for swap `n` (output 0), and `note` encrypted in a
    /// data output (ADR 0090 #4). It is a send to a new address (ADR 0090
    /// #13): counted against the limit now, and a large one is refused with
    /// [`crate::safety::SafetyError::NeedsWait`]: schedule it to
    /// [`Self::swap_lock_address`] with [`Self::schedule_send`]. Send it
    /// with [`Self::send`]; [`Self::cancel_prepared`] gives it back. The
    /// lock is watched from now on.
    pub fn prepare_swap_lock(
        &self,
        n: u32,
        note: &SwapNote,
        amount: Amount,
        options: &SendOptions,
    ) -> Result<PreparedSend, WalletError> {
        if amount.is_zero() {
            return Err(WalletError::ZeroAmount);
        }
        if amount.units() > MAX_SWAP_AMOUNT {
            return Err(WalletError::Swap("that swap amount is too large".into()));
        }
        let lock = self.check_note(n, note)?;
        self.check_counter_unused(n)?;
        let data = note_output(&self.root, n, note)?;
        let (coins, fee, change) =
            self.plan_spend(amount, PAY_OUTPUT_SIZE + SWAP_NOTE_OUTPUT_SIZE, options)?;
        let total = amount.checked_add(fee).unwrap_or(amount);
        let recipient = lock.lock_hash();
        let mut safety = self.load_safety()?;
        let floor = self.history_floor(&safety)?;
        // Never "known": every swap has a lock of its own.
        let spend_id = safety.sign_off(total, &recipient.0, false, now(), floor)?;
        // The counter is spent from now on, sent or not (review H1).
        safety.mark_swap_locked(n);
        self.save_safety(&safety)?;
        self.lock_prepared(n, recipient)
            .and_then(|()| {
                self.sign_payment_with(
                    recipient,
                    amount,
                    coins,
                    fee,
                    change,
                    vec![data],
                    spend_id,
                    None,
                )
            })
            .map(|prepared| PreparedSend {
                chosen_coins: options.coins.len(),
                ..prepared
            })
            .inspect_err(|_| {
                let _ = self.give_back(spend_id, None);
            })
    }

    /// Builds a scheduled swap lock whose 24-hour wait is over: as
    /// [`Self::prepare_swap_lock`], for the scheduled payment `id`, which
    /// must be to this swap's lock address. Its amount is the scheduled
    /// one. Check that the swap's deadlines still allow locking before
    /// sending it (the swap logic does, at the moment of acting).
    pub fn prepare_scheduled_swap_lock(
        &self,
        id: u64,
        n: u32,
        note: &SwapNote,
    ) -> Result<PreparedSend, WalletError> {
        let lock = self.check_note(n, note)?;
        self.check_counter_unused(n)?;
        let recipient = lock.lock_hash();
        let mut safety = self.load_safety()?;
        let ready = safety.ready(id, now())?;
        if LockHash(address::decode(self.params.hrp, &ready.address)?) != recipient {
            return Err(WalletError::Swap(
                "that scheduled payment is not to this swap's lock".into(),
            ));
        }
        let data = note_output(&self.root, n, note)?;
        let (coins, fee, change) = self.plan_spend(
            ready.amount,
            PAY_OUTPUT_SIZE + SWAP_NOTE_OUTPUT_SIZE,
            &SendOptions::default(),
        )?;
        let total = ready.amount.checked_add(fee).unwrap_or(ready.amount);
        let floor = self.history_floor(&safety)?;
        let (held, spend_id) = safety.sign_off_scheduled(id, total, &recipient.0, now(), floor)?;
        safety.mark_swap_locked(n);
        self.save_safety(&safety)?;
        let amount = held.amount;
        self.lock_prepared(n, recipient)
            .and_then(|()| {
                self.sign_payment_with(
                    recipient,
                    amount,
                    coins,
                    fee,
                    change,
                    vec![data],
                    spend_id,
                    Some(held.clone()),
                )
            })
            .inspect_err(|_| {
                let _ = self.give_back(spend_id, Some(held));
            })
    }

    /// A lock about to be paid: its counter is in use, and it is watched
    /// from the next block.
    fn lock_prepared(&self, n: u32, lock: LockHash) -> Result<(), WalletError> {
        raise_swap_next(&self.db, n)?;
        let next = self.synced_height()?.saturating_add(1);
        add_swap_watch(&self.db, &lock, next)?;
        Ok(())
    }

    // --- Claims and refunds (ADR 0090 #13) --------------------------------

    /// Builds and signs a claim (with `secret`) or refund (without) of the
    /// swap coin `coin` at `lock`, paying it, less the fee, to this
    /// wallet's own address. It returns coins to this wallet, so it counts
    /// against no limit and needs no wait (ADR 0090 #13). The coin must be
    /// one the scan saw at a watched lock and not yet spent; this wallet's
    /// swap `n` key must be the claim key (a claim) or the refund key (a
    /// refund), and a refund is refused before its wait is over.
    /// `fee_per_byte`: as [`SendOptions::fee_per_byte`].
    ///
    /// A claim reveals the secret (the maker's, when the maker claims), so
    /// before one is built the coin is checked against the chain itself
    /// (review M6), not taken from `wallet.db`: its block is fetched from
    /// `source` by the hash this wallet's own scan recorded at its height,
    /// checked against its header and merkle root, and must hold the coin,
    /// a Pay output (not a coinbase) of exactly `expected` at `lock`.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_swap_spend(
        &self,
        n: u32,
        lock: &HashLock,
        coin: OutPoint,
        secret: Option<[u8; 32]>,
        expected: Option<Amount>,
        fee_per_byte: Option<u64>,
        source: &dyn ChainSource,
    ) -> Result<PreparedSwapSpend, WalletError> {
        let rate = SendOptions {
            fee_per_byte,
            coins: Vec::new(),
        }
        .fee_rate()?;
        let row: Option<(Vec<u8>, u64, Option<u64>)> = self
            .db
            .query_row(
                "SELECT output, height, spent_height FROM swap_coins WHERE txid = ?1 AND vout = ?2",
                params![coin.txid.0.to_vec(), coin.vout],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((output, height, spent)) = row else {
            return Err(WalletError::Swap(
                "that swap coin hasn't been seen at a watched lock".into(),
            ));
        };
        if spent.is_some() {
            return Err(WalletError::Swap("that swap coin is already spent".into()));
        }
        let spent_output =
            TxOut::from_bytes(&output).map_err(|e| WalletError::Corrupt(e.to_string()))?;
        if spent_output.lock != lock.lock_hash() {
            return Err(WalletError::Swap(
                "that coin isn't at this swap's lock".into(),
            ));
        }
        if secret.is_some() {
            let expected = expected.ok_or_else(|| {
                WalletError::Swap("a claim needs the agreed amount to check".into())
            })?;
            self.verify_swap_coin(source, coin, height, lock, expected)?;
        }
        if secret.is_none() {
            let opens = height.saturating_add(u64::from(lock.refund_after));
            if self.synced_height()?.saturating_add(1) < opens {
                return Err(WalletError::Swap(format!(
                    "the refund can be made from block {opens}"
                )));
            }
        }
        let key = self.root.swap_key(n)?;
        let to = self.change_lock()?;
        let build = |fee: Amount| {
            spend_swap_coin(
                coin,
                &spent_output,
                lock,
                to,
                fee,
                secret,
                &key,
                self.params,
            )
        };
        // The size doesn't depend on the fee (amounts are fixed width).
        let size = build(Amount::from_units(1))?.encoded_len() as u64;
        let fee = Amount::from_units(size.saturating_mul(rate));
        let tx = build(fee)?;
        let amount = tx.outputs.first().map(|o| o.amount).unwrap_or(Amount::ZERO);
        Ok(PreparedSwapSpend {
            tx,
            amount,
            fee,
            claim: secret.is_some(),
        })
    }

    /// Checks that the block this wallet's scan recorded at `height` holds
    /// `coin` as a Pay output of exactly `expected` at `lock`, not in a
    /// coinbase, reading the block from `source` and checking it against
    /// its header (review M6).
    fn verify_swap_coin(
        &self,
        source: &dyn ChainSource,
        coin: OutPoint,
        height: u64,
        lock: &HashLock,
        expected: Amount,
    ) -> Result<(), WalletError> {
        let not_as_agreed = || {
            WalletError::Swap(
                "the other side's lock isn't on the chain as agreed; not claiming it".into(),
            )
        };
        let hash: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT hash FROM blocks WHERE height = ?1",
                params![height],
                |row| row.get(0),
            )
            .optional()?;
        let hash = hash_from(hash.ok_or_else(not_as_agreed)?)?;
        if source.body_voided(&hash)? {
            return Err(not_as_agreed());
        }
        let block = source
            .block(&hash)?
            .ok_or_else(|| SourceError("the network did not return a block".into()))?;
        if block.id() != hash || block.compute_merkle_root() != block.header.merkle_root {
            return Err(WalletError::SourceMismatch(
                "block does not match its header",
            ));
        }
        let tx = block
            .txs
            .iter()
            .find(|tx| tx.txid() == coin.txid)
            .ok_or_else(not_as_agreed)?;
        let output = usize::try_from(coin.vout)
            .ok()
            .and_then(|i| tx.outputs.get(i))
            .ok_or_else(not_as_agreed)?;
        let as_agreed = !tx.is_coinbase()
            && output.kind == keystead_consensus::OutputKind::Pay
            && output.lock == lock.lock_hash()
            && output.amount == expected;
        if !as_agreed {
            return Err(not_as_agreed());
        }
        Ok(())
    }

    /// Broadcasts a claim or refund and records it as on its way back to
    /// this wallet (not spendable until in a block).
    pub fn send_swap_spend(
        &mut self,
        prepared: PreparedSwapSpend,
        source: &dyn ChainSource,
    ) -> Result<Hash256, WalletError> {
        let txid = source.broadcast(&prepared.tx)?;
        self.record_pending(
            txid,
            &prepared.tx,
            Amount::ZERO,
            prepared.amount,
            Some(prepared.fee),
            None,
            Some("swap"),
            None,
        )?;
        Ok(txid)
    }

    // --- Watching (ADR 0090) ----------------------------------------------

    /// Watches the swap lock `lock` (this wallet's or the other side's),
    /// which nothing paid before block `from_height`. If the scan has
    /// already passed that height, the next sync reads the blocks from it
    /// again for this lock (every block read is checked against its header
    /// and filter commitment, as the scan checks them). Registering a lock
    /// already watched from that height or earlier changes nothing, so the
    /// app can register every open swap's locks at each start.
    pub fn watch_swap_lock(&mut self, lock: LockHash, from_height: u64) -> Result<(), WalletError> {
        let before = add_swap_watch(&self.db, &lock, from_height)?;
        if before.is_some_and(|b| b <= from_height) {
            return Ok(());
        }
        if from_height <= self.synced_height()? {
            let earliest =
                meta_u64(&self.db, SWAP_RESCAN_FROM)?.map_or(from_height, |h| h.min(from_height));
            set_meta_u64(&self.db, SWAP_RESCAN_FROM, earliest)?;
        }
        Ok(())
    }

    /// Stops watching `lock` (a swap that is over), and forgets its coins.
    pub fn unwatch_swap_lock(&mut self, lock: &LockHash) -> Result<(), WalletError> {
        let db = self.db.transaction()?;
        db.execute(
            "DELETE FROM swap_watch WHERE lock = ?1",
            params![lock.0.to_vec()],
        )?;
        db.execute(
            "DELETE FROM swap_coins WHERE lock = ?1",
            params![lock.0.to_vec()],
        )?;
        db.commit()?;
        Ok(())
    }

    /// The swap locks being watched.
    pub fn watched_swap_locks(&self) -> Result<Vec<LockHash>, WalletError> {
        self.db
            .prepare("SELECT lock FROM swap_watch ORDER BY lock")?
            .query_map([], |row| row.get::<_, Vec<u8>>(0))?
            .map(|lock| lock_from(lock?))
            .collect()
    }

    /// The coins the scan has seen at the watched lock `lock`, oldest
    /// first, with how each was spent. `final_height`: the first height
    /// not yet final (as the app's `final_height` gives it); a block below
    /// it is final once the wallet has scanned that far.
    pub fn swap_coins(
        &self,
        lock: &LockHash,
        final_height: u64,
    ) -> Result<Vec<SwapCoin>, WalletError> {
        let synced = self.synced_height()?;
        let is_final = |h: u64| synced >= final_height && h < final_height;
        type Row = (
            Vec<u8>,
            u32,
            Vec<u8>,
            u64,
            bool,
            Option<Vec<u8>>,
            Option<u32>,
            Option<u64>,
            Option<Vec<u8>>,
        );
        let rows: Vec<Row> = self
            .db
            .prepare(
                "SELECT txid, vout, output, height, coinbase, spent_tx, spent_input,
                        spent_height, secret
                 FROM swap_coins WHERE lock = ?1 ORDER BY height, txid, vout",
            )?
            .query_map(params![lock.0.to_vec()], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        fn corrupt(e: impl std::fmt::Display) -> WalletError {
            WalletError::Corrupt(e.to_string())
        }
        rows.into_iter()
            .map(
                |(txid, vout, output, height, coinbase, tx, input, spent_height, _)| {
                    let output = TxOut::from_bytes(&output).map_err(corrupt)?;
                    let spend = match (tx, input, spent_height) {
                        (Some(tx), Some(input), Some(spent_height)) => {
                            let tx = Tx::from_bytes(&tx).map_err(corrupt)?;
                            // Read again from the spending transaction and
                            // checked against the coin's lock, rather than
                            // taken from an editable column.
                            let secret = usize::try_from(input)
                                .ok()
                                .and_then(|i| tx.inputs.get(i))
                                .and_then(|i| swap_spend_secret(i, &output.lock));
                            Some(SwapCoinSpend {
                                tx,
                                input,
                                height: spent_height,
                                secret,
                                is_final: is_final(spent_height),
                            })
                        }
                        _ => None,
                    };
                    Ok(SwapCoin {
                        outpoint: OutPoint {
                            txid: hash_from(txid)?,
                            vout,
                        },
                        output,
                        height,
                        coinbase,
                        confirmations: (synced + 1).saturating_sub(height),
                        is_final: is_final(height),
                        spend,
                    })
                },
            )
            .collect()
    }

    /// A secret revealed by a claim of a watched swap coin (in a block or
    /// still waiting for one), by its hash. Checked against the hash when
    /// learned.
    pub fn learned_secret(&self, hash: &[u8; 32]) -> Result<Option<[u8; 32]>, WalletError> {
        Ok(self
            .db
            .query_row(
                "SELECT secret FROM swap_secrets WHERE hash = ?1",
                params![hash.to_vec()],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .and_then(|s| <[u8; 32]>::try_from(s).ok())
            .filter(|s| swap::secret_hash(s) == *hash))
    }

    // --- Restoring from the phrase (ADR 0090 #4) --------------------------

    /// The swaps found from recovery notes in this wallet's own lock
    /// transactions, as the scan found them, oldest first: each note was
    /// accepted only because the lock it rebuilds is an output of the same
    /// transaction, and each row is used only if its MAC (a key from the
    /// seed) checks out (review M1), so an edit of `wallet.db` can drop one
    /// but not add or change one. The note itself is not authenticated on
    /// chain (`swap_note.rs`): the app's sealed records come first, and the
    /// swap logic checks the other side's lock against the note's amount
    /// before claiming. It resumes each from the chain's state (see
    /// [`Self::swap_coins`]).
    pub fn recovered_swaps(&self) -> Result<Vec<RecoveredSwap>, WalletError> {
        type Row = (Vec<u8>, u32, u32, Vec<u8>, u64, Vec<u8>, Vec<u8>);
        let rows: Vec<Row> = self
            .db
            .prepare(
                "SELECT txid, counter, vout, lock, height, note, mac FROM swap_notes
                 ORDER BY height, counter",
            )?
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut found = Vec::new();
        for (txid, counter, vout, lock, height, sealed, mac) in rows {
            // Only a row this wallet wrote (review M1): the MAC covers every
            // column read here, compared in constant time.
            let (Ok(txid_hash), Ok(lock_hash)) = (hash_from(txid.clone()), lock_from(lock.clone()))
            else {
                continue;
            };
            let expected = swap_note_mac(
                &self.root, &txid_hash, counter, vout, &lock_hash, height, &sealed,
            );
            if !bool::from(subtle::ConstantTimeEq::ct_eq(&expected[..], mac.as_slice())) {
                continue;
            }
            let Some(note) = SwapNote::decrypt(&self.root, counter, &sealed) else {
                continue;
            };
            let Ok(rebuilt) = own_lock(&self.root, counter, &note) else {
                continue;
            };
            if rebuilt.lock_hash() != lock_from(lock)? {
                continue;
            }
            found.push(RecoveredSwap {
                counter,
                note,
                lock: rebuilt,
                txid: hash_from(txid)?,
                vout,
                height,
            });
        }
        Ok(found)
    }

    /// Reads the blocks from where a lock registered late could have been
    /// paid ([`Self::watch_swap_lock`]) up to the scan point, for watched
    /// swap locks only. Every block is checked as the scan checks it, and
    /// the headers read must link up to the scan point's block before
    /// anything is recorded.
    pub(super) fn catch_up_swaps(&mut self, source: &dyn ChainSource) -> Result<(), WalletError> {
        let Some(from) = meta_u64(&self.db, SWAP_RESCAN_FROM)? else {
            return Ok(());
        };
        let from = from.max(1);
        let (tip, tip_hash, _) = self.scan_tip()?;
        if from > tip {
            self.db
                .execute("DELETE FROM meta WHERE key = ?1", params![SWAP_RESCAN_FROM])?;
            return Ok(());
        }
        let missing = |what| SourceError(format!("the network did not return {what}"));
        let watched: std::collections::BTreeSet<Vec<u8>> = self
            .db
            .prepare("SELECT lock FROM swap_watch")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut watch = self.swap_watch_items()?;
        let start_hash = source
            .block_hash(from - 1)?
            .ok_or_else(|| missing("a block hash"))?;
        let start = source
            .header(&start_hash)?
            .ok_or_else(|| missing("a block header"))?;
        let (start_id, start) = (start.id(), start.header);
        if start_id != start_hash {
            return Err(WalletError::SourceMismatch(
                "header does not match its hash",
            ));
        }
        let (mut prev_hash, mut prev_root) = (start_hash, start.filter_root);
        let mut found: Vec<(Block, u64)> = Vec::new();
        for height in from..=tip {
            let hash = source
                .block_hash(height)?
                .ok_or_else(|| missing("a block hash"))?;
            let header = source
                .header(&hash)?
                .ok_or_else(|| missing("a block header"))?;
            let (header_id, header) = (header.id(), header.header);
            if header_id != hash || header.prev_hash != prev_hash {
                return Err(WalletError::SourceMismatch(
                    "headers do not link up; sync and try again",
                ));
            }
            let filter = source
                .filter(&hash)?
                .ok_or_else(|| missing("a block filter"))?;
            if chain_filter_hash(&filter.hash(), &prev_root) != header.filter_root {
                return Err(WalletError::SourceMismatch(
                    "block filter does not match the header",
                ));
            }
            if filter.matches_any(&header.prev_hash, watch.iter().map(Vec::as_slice)) {
                // A block below the scan point whose transactions a vote
                // cancelled changed nothing; one at the scan point is
                // judged by the next sync, as the scan judges it.
                let voided = height < tip && source.body_voided(&hash)?;
                if !voided {
                    let block = source.block(&hash)?.ok_or_else(|| missing("a block"))?;
                    if block.header != header || block.compute_merkle_root() != header.merkle_root {
                        return Err(WalletError::SourceMismatch(
                            "block does not match its header",
                        ));
                    }
                    // Coins found here are watched for their spends.
                    for tx in &block.txs {
                        let txid = tx.txid();
                        for (vout, output) in tx.outputs.iter().enumerate() {
                            if watched.contains(output.lock.0.as_slice()) {
                                let mut item = txid.0.to_vec();
                                item.extend_from_slice(&(vout as u32).to_le_bytes());
                                watch.push(item);
                            }
                        }
                    }
                    found.push((block, height));
                }
            }
            prev_hash = hash;
            prev_root = header.filter_root;
        }
        // Anchored to the block the scan stands on, so a source can't feed
        // a branch of its own here.
        if prev_hash != tip_hash {
            return Err(WalletError::SourceMismatch(
                "the chain changed while reading swap locks; sync again",
            ));
        }
        let db = self.db.transaction()?;
        for (block, height) in &found {
            for tx in &block.txs {
                apply_swap_events(&db, tx, &tx.txid(), *height)?;
            }
        }
        db.execute("DELETE FROM meta WHERE key = ?1", params![SWAP_RESCAN_FROM])?;
        db.commit()?;
        Ok(())
    }

    // --- The wallet-wide dollar limit (ADR 0090 #11, #12) ----------------
    //
    // For coins with a price, whose wallets live elsewhere
    // (`keystead-btc`): the caller asks here before it signs anything,
    // exactly as KSTD sends are asked about. Claims and refunds of this
    // wallet's own swap coins are not asked about (ADR 0090 #13).

    /// `send` to be valued by the safety state at the latest price it has
    /// seen (review M3): what the caller put in `usd_value` is ignored.
    pub(crate) fn valued<'a>(&self, send: &UsdSend<'a>) -> Result<UsdSend<'a>, WalletError> {
        Ok(UsdSend {
            usd_value: None,
            ..*send
        })
    }

    /// Records an agreed price of `asset` (millionths of a dollar per whole
    /// coin): sends are valued at the highest of the last 7 days, however
    /// old the latest; past an hour the app says so (ADR 0090 #12, ADR
    /// 0093).
    pub fn observe_usd_price(&self, asset: &str, per_coin: u64) -> Result<(), WalletError> {
        // USDC is never counted below $1, so a depeg never loosens the
        // limit (ADR 0098 #7).
        let per_coin = if asset == super::eth::USDC {
            per_coin.max(super::eth::USDC_FLOOR_MICRO)
        } else {
            per_coin
        };
        let mut safety = self.load_safety()?;
        safety.observe_usd_price(asset, per_coin, now());
        self.save_safety(&safety)
    }

    /// Records that `asset`'s price sources disagreed: sends count at twice
    /// its highest recent price until they agree (ADR 0093).
    pub fn observe_usd_disagreement(&self, asset: &str) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.observe_usd_disagreement(asset);
        self.save_safety(&safety)
    }

    /// Checks a send of another coin **before it is signed**; if allowed,
    /// counts it at once and returns its id. Then [`Self::usd_mark_paid`]
    /// once it is broadcast, or [`Self::usd_release`] if it never is. A
    /// large send to a new address is refused with
    /// [`crate::safety::SafetyError::NeedsWait`]: schedule it with
    /// [`Self::usd_schedule`].
    pub(crate) fn usd_sign_off(&self, send: &UsdSend<'_>) -> Result<u64, WalletError> {
        let send = self.valued(send)?;
        let mut safety = self.load_safety()?;
        let id = safety.usd_sign_off(&send, now())?;
        self.save_safety(&safety)?;
        Ok(id)
    }

    /// A counted send of another coin was broadcast: its address starts on
    /// the way to being known.
    pub(crate) fn usd_mark_paid(&self, spend_id: u64) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.usd_mark_paid(spend_id);
        self.save_safety(&safety)
    }

    /// A counted send of another coin was never broadcast: given back.
    pub(crate) fn usd_release(&self, spend_id: u64) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.usd_release(spend_id);
        self.save_safety(&safety)
    }

    /// Schedules a send of another coin to wait out 24 hours (nothing
    /// signed; its value held against the dollar limit).
    pub fn usd_schedule(&self, send: &UsdSend<'_>) -> Result<UsdScheduledSend, WalletError> {
        let send = self.valued(send)?;
        let mut safety = self.load_safety()?;
        let scheduled = safety.usd_schedule(&send, now())?;
        self.save_safety(&safety)?;
        Ok(scheduled)
    }

    /// Cancels a scheduled send of another coin.
    pub fn usd_cancel_scheduled(&self, id: u64) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.usd_cancel(id)?;
        self.save_safety(&safety)
    }

    /// Signs off a scheduled send of another coin whose wait is over, as
    /// it is finally made. Put it back with [`Self::usd_restore_scheduled`]
    /// if it fails to go out; [`Self::usd_mark_paid`] once it is out.
    pub(crate) fn usd_sign_off_scheduled(
        &self,
        id: u64,
        send: &UsdSend<'_>,
    ) -> Result<(UsdScheduledSend, u64), WalletError> {
        let send = self.valued(send)?;
        let mut safety = self.load_safety()?;
        let signed = safety.usd_sign_off_scheduled(id, &send, now())?;
        self.save_safety(&safety)?;
        Ok(signed)
    }

    pub(crate) fn usd_restore_scheduled(
        &self,
        scheduled: UsdScheduledSend,
        spend_id: u64,
    ) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.usd_restore_scheduled(scheduled, spend_id);
        self.save_safety(&safety)
    }

    /// What can still be sent of other coins in the next 24 hours, in
    /// dollars (`None`: no limit). `floor`: what the coins' own histories
    /// show leaving in that time.
    pub fn usd_left_today(&self, floor: MicroUsd) -> Result<Option<MicroUsd>, WalletError> {
        let safety = self.load_safety()?.settled(now());
        Ok(safety.usd_left(now(), floor))
    }

    /// Changes the dollar settings. Stricter parts apply at once; anything
    /// looser needs the wallet password and takes effect after 24 hours
    /// (the time returned).
    pub fn change_usd_safety(
        &mut self,
        new: UsdSettings,
        password: Option<&str>,
    ) -> Result<Option<u64>, WalletError> {
        let mut safety = self.load_safety()?;
        if safety.is_usd_loosening(&new) {
            let password = password.ok_or(KeystoreError::WrongPasswordOrCorrupt)?;
            keystore::unlock(&self.keystore_path, password, self.params.network)?;
        }
        let pending = safety.change_usd_settings(new, now());
        self.save_safety(&safety)?;
        Ok(pending.map(|p| p.effective_at))
    }

    /// Drops a pending loosening of the dollar settings.
    pub fn cancel_usd_safety_change(&mut self) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.cancel_usd_pending();
        self.save_safety(&safety)
    }

    /// Whether the price feed is on (ADR 0090 #12): the app fetches prices
    /// only while it is.
    pub fn price_feed_on(&self) -> Result<bool, WalletError> {
        let mut safety = self.load_safety()?;
        Ok(safety.price_feed_on(now()))
    }

    /// Switches the price feed. On applies at once. Off freezes the price
    /// sends count at, so it is a loosening: it needs the wallet password
    /// and takes effect after 24 hours, at the time returned.
    pub fn set_price_feed(
        &mut self,
        on: bool,
        password: Option<&str>,
    ) -> Result<Option<u64>, WalletError> {
        if !on {
            let password = password.ok_or(KeystoreError::WrongPasswordOrCorrupt)?;
            keystore::unlock(&self.keystore_path, password, self.params.network)?;
        }
        let mut safety = self.load_safety()?;
        let at = safety.set_price_feed(on, now());
        self.save_safety(&safety)?;
        Ok(at)
    }
}

/// `note` encrypted for swap `n`, as a data output.
fn note_output(root: &crate::hd::HdRoot, n: u32, note: &SwapNote) -> Result<TxOut, WalletError> {
    note.encrypt(root, n)
        .and_then(|sealed| TxOut::data(&sealed))
        .ok_or_else(|| WalletError::Swap("the swap note doesn't fit a data output".into()))
}

#[cfg(test)]
mod tests {
    use super::super::record_swap_notes;
    use super::*;
    use crate::keystore::KdfParams;
    use crate::safety::{SafetyError, SafetyState};
    use crate::swap_note::NoteCoin;
    use keystead_consensus::Network;

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    fn wallet_pair() -> (tempfile::TempDir, Wallet, tempfile::TempDir, Wallet) {
        let a_dir = tempfile::tempdir().unwrap();
        let (a, phrase) =
            Wallet::create(a_dir.path(), Network::Regtest, "a password", FAST).unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let b =
            Wallet::restore(b_dir.path(), Network::Regtest, &phrase, "b password", FAST).unwrap();
        (a_dir, a, b_dir, b)
    }

    fn their_key() -> [u8; 33] {
        SecretKey::from_bytes(&[9; 32]).unwrap().public_key()
    }

    fn lock_tx(outputs: Vec<TxOut>) -> Tx {
        Tx {
            version: keystead_consensus::tx::TX_VERSION,
            inputs: vec![keystead_consensus::TxIn {
                prevout: OutPoint {
                    txid: Hash256::sha256(b"funding"),
                    vout: 0,
                },
                witness: keystead_consensus::Witness::direct(
                    keystead_consensus::SpendCondition::single(their_key()),
                    Vec::new(),
                ),
            }],
            outputs,
            lock_time: 0,
            extensions: Vec::new(),
        }
    }

    /// ADR 0090 #4: a restored wallet finds a swap from its note alone, and
    /// only when the lock the note rebuilds is in the same transaction.
    #[test]
    fn a_note_in_a_lock_transaction_brings_the_swap_back_from_the_phrase() {
        let (_a_dir, a, _b_dir, b) = wallet_pair();
        let n = 3;
        let note = SwapNote {
            role: SwapRole::Maker,
            their_coin: NoteCoin::Btc,
            their_key: their_key(),
            hash: a.swap_hash(n),
            our_timeout: 1_440,
            their_timeout: 72,
            their_amount: 5_000_000,
        };
        let lock = a.swap_lock(n, &note).unwrap();
        let data = note_output(&a.root, n, &note).unwrap();
        let amount = Amount::from_units(5_000_000);
        let tx = lock_tx(vec![
            TxOut::pay(Amount::from_units(1_000), LockHash([1; 32])),
            TxOut::pay(amount, lock.lock_hash()),
            data,
        ]);
        record_swap_notes(&b.db, &b.root, &tx, &tx.txid(), 12).unwrap();
        let found = b.recovered_swaps().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].counter,
                found[0].note,
                found[0].vout,
                found[0].height
            ),
            (n, note, 1, 12)
        );
        assert_eq!(found[0].lock, lock);
        assert_eq!(found[0].txid, tx.txid());
        // The restored wallet holds the same key and secret.
        assert_eq!(b.swap_hash(n), note.hash);
        assert_eq!(b.swap_public_key(n).unwrap(), a.swap_public_key(n).unwrap());
        // Its lock is watched, and a restore looks past its counter: b was
        // restored, so its own first new counter is one lookahead further
        // still (review H1), once.
        assert_eq!(b.watched_swap_locks().unwrap(), vec![lock.lock_hash()]);
        let first = n + 1 + SWAP_COUNTER_LOOKAHEAD;
        assert_eq!(b.next_swap_counter().unwrap(), first);
        assert_eq!(b.next_swap_counter().unwrap(), first);

        // A note without its lock in the transaction is not taken.
        let (_c_dir, _c, _d_dir, d) = wallet_pair();
        let lone = lock_tx(vec![
            TxOut::pay(amount, LockHash([2; 32])),
            note_output(&a.root, n, &note).unwrap(),
        ]);
        record_swap_notes(&b.db, &b.root, &lone, &lone.txid(), 13).unwrap();
        assert_eq!(b.recovered_swaps().unwrap().len(), 1);
        // Another wallet's phrase finds nothing in it.
        record_swap_notes(&d.db, &d.root, &tx, &tx.txid(), 12).unwrap();
        assert!(d.recovered_swaps().unwrap().is_empty());
        assert!(d.watched_swap_locks().unwrap().is_empty());

        // A counter past the lookahead is out of reach until a lower one is
        // known; then it is found.
        let far = 800;
        let far_note = SwapNote {
            hash: a.swap_hash(far),
            ..note
        };
        let far_lock = a.swap_lock(far, &far_note).unwrap();
        let far_tx = lock_tx(vec![
            TxOut::pay(amount, far_lock.lock_hash()),
            note_output(&a.root, far, &far_note).unwrap(),
        ]);
        // b knows counters up to 103, so it looks up to 704.
        record_swap_notes(&b.db, &b.root, &far_tx, &far_tx.txid(), 20).unwrap();
        assert_eq!(b.recovered_swaps().unwrap().len(), 1);
        b.use_swap_counter(250).unwrap();
        record_swap_notes(&b.db, &b.root, &far_tx, &far_tx.txid(), 20).unwrap();
        let found = b.recovered_swaps().unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!((found[1].counter, &found[1].lock), (far, &far_lock));
    }

    #[test]
    fn a_maker_note_must_carry_its_own_secrets_hash() {
        let (_a_dir, a, _b_dir, _b) = wallet_pair();
        let note = SwapNote {
            role: SwapRole::Maker,
            their_coin: NoteCoin::Btc,
            their_key: their_key(),
            hash: a.swap_hash(1),
            our_timeout: 1_440,
            their_timeout: 72,
            their_amount: 5_000_000,
        };
        assert!(matches!(a.check_note(2, &note), Err(WalletError::Swap(_))));
        assert!(a.check_note(1, &note).is_ok());
        // A taker's note carries the maker's hash, whatever it is.
        let taker = SwapNote {
            role: SwapRole::Taker,
            hash: [7; 32],
            ..note
        };
        assert!(a.check_note(2, &taker).is_ok());
        let no_wait = SwapNote {
            our_timeout: 0,
            ..taker
        };
        assert!(matches!(
            a.check_note(2, &no_wait),
            Err(WalletError::Swap(_))
        ));
    }

    /// Review M1: a note row edited in `wallet.db` (its height, its note,
    /// or its counter) is not trusted; only rows this wallet wrote count.
    #[test]
    fn an_edited_note_row_is_ignored() {
        let (_a_dir, a, _b_dir, b) = wallet_pair();
        let n = 2;
        let note = SwapNote {
            role: SwapRole::Taker,
            their_coin: NoteCoin::Btc,
            their_key: their_key(),
            hash: [3; 32],
            our_timeout: 720,
            their_timeout: 144,
            their_amount: 1_000,
        };
        let lock = a.swap_lock(n, &note).unwrap();
        let tx = lock_tx(vec![
            TxOut::pay(Amount::from_units(9_000), lock.lock_hash()),
            note_output(&a.root, n, &note).unwrap(),
        ]);
        record_swap_notes(&b.db, &b.root, &tx, &tx.txid(), 12).unwrap();
        assert_eq!(b.recovered_swaps().unwrap().len(), 1);
        for edit in [
            "UPDATE swap_notes SET height = 11",
            "UPDATE swap_notes SET vout = 1",
            "UPDATE swap_notes SET note = CAST(substr(note, 1, 79) || x'00' AS BLOB)",
            "UPDATE swap_notes SET mac = zeroblob(32)",
        ] {
            let before: (u64, u32, Vec<u8>, Vec<u8>) =
                b.db.query_row("SELECT height, vout, note, mac FROM swap_notes", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .unwrap();
            b.db.execute(edit, []).unwrap();
            assert!(b.recovered_swaps().unwrap().is_empty(), "{edit}");
            b.db.execute(
                "UPDATE swap_notes SET height = ?1, vout = ?2, note = ?3, mac = ?4",
                params![before.0, before.1, before.2, before.3],
            )
            .unwrap();
            assert_eq!(b.recovered_swaps().unwrap().len(), 1);
        }
    }

    /// Review H1: a counter is never used for a second lock: not after a
    /// lock was made under it (kept in the sealed safety file, so deleting
    /// `wallet.db`'s mark changes nothing), not once its secret is known,
    /// and not while a note of it is on chain. Review L1: a counter mark
    /// past the cap is damage, and nothing more is handed out.
    #[test]
    fn a_swap_counter_is_never_used_twice() {
        let (_a_dir, a, _b_dir, _b) = wallet_pair();
        let note = |n: u32| SwapNote {
            role: SwapRole::Maker,
            their_coin: NoteCoin::Btc,
            their_key: their_key(),
            hash: a.swap_hash(n),
            our_timeout: 1_440,
            their_timeout: 72,
            their_amount: 1_000,
        };
        let amount = Amount::from_units(1_000);
        let reused = |n: u32| {
            matches!(
                a.prepare_swap_lock(n, &note(n), amount, &SendOptions::default()),
                Err(WalletError::Swap(_))
            )
        };
        // Unused: refused only for want of money.
        assert!(matches!(
            a.prepare_swap_lock(5, &note(5), amount, &SendOptions::default()),
            Err(WalletError::InsufficientFunds { .. })
        ));
        // A lock was made under 5 (sealed record): refused, and the next
        // counter is past it even with wallet.db's mark gone.
        let mut state = a.load_safety().unwrap();
        state.mark_swap_locked(5);
        a.save_safety(&state).unwrap();
        assert!(reused(5));
        a.db.execute("DELETE FROM meta WHERE key = 'swap_next'", [])
            .unwrap();
        assert_eq!(a.next_swap_counter().unwrap(), 6);
        // Counter 7's secret is already known (a claim revealed it).
        super::super::keep_secret(&a.db, &a.swap_secret(7)).unwrap();
        assert!(reused(7));
        // A note of counter 8 is on chain.
        let lock = a.swap_lock(8, &note(8)).unwrap();
        let tx = lock_tx(vec![
            TxOut::pay(amount, lock.lock_hash()),
            note_output(&a.root, 8, &note(8)).unwrap(),
        ]);
        record_swap_notes(&a.db, &a.root, &tx, &tx.txid(), 3).unwrap();
        assert!(reused(8));
        // An edited mark past the cap stops new counters.
        a.db.execute(
            "INSERT INTO meta (key, value) VALUES ('swap_next', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![MAX_SWAP_COUNTER.to_le_bytes().to_vec()],
        )
        .unwrap();
        assert!(matches!(
            a.next_swap_counter(),
            Err(WalletError::Corrupt(_))
        ));
    }

    /// Registering a lock again (as the app does at each start) asks for no
    /// re-read; a lock new to the wallet, or watched from earlier than
    /// before, does when the scan has passed its height.
    #[test]
    fn only_a_lock_registered_late_is_read_again() {
        let (_a_dir, mut a, _b_dir, _b) = wallet_pair();
        let lock = LockHash([5; 32]);
        // The scan stands at genesis: nothing to read again.
        a.watch_swap_lock(lock, 1).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), None);
        // Pretend the scan is at 50.
        a.db.execute(
            "INSERT INTO blocks (height, hash, filter_root) VALUES (50, ?1, ?1)",
            params![vec![0u8; 32]],
        )
        .unwrap();
        a.watch_swap_lock(lock, 1).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), None);
        a.watch_swap_lock(LockHash([6; 32]), 40).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), Some(40));
        a.watch_swap_lock(LockHash([7; 32]), 45).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), Some(40));
        a.watch_swap_lock(LockHash([6; 32]), 30).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), Some(30));
        // Ahead of the scan: the scan itself will see it.
        a.watch_swap_lock(LockHash([8; 32]), 51).unwrap();
        assert_eq!(meta_u64(&a.db, SWAP_RESCAN_FROM).unwrap(), Some(30));
        assert_eq!(a.watched_swap_locks().unwrap().len(), 4);
        a.unwatch_swap_lock(&lock).unwrap();
        assert_eq!(a.watched_swap_locks().unwrap().len(), 3);
    }

    /// The swap records are sealed under the seed: the same phrase on
    /// another install reads them, another phrase can't.
    #[test]
    fn swap_records_are_sealed_under_the_seed() {
        let (a_dir, a, _b_dir, b) = wallet_pair();
        assert!(a.load_swap_records().unwrap().is_none());
        a.save_swap_records(b"records").unwrap();
        assert_eq!(
            a.load_swap_records().unwrap().unwrap().as_slice(),
            b"records"
        );
        // b holds the same phrase: copy the file over and it reads.
        let b_dir_path = b.keystore_path.parent().unwrap().to_path_buf();
        std::fs::copy(
            a_dir.path().join(SWAP_RECORDS_FILE),
            b_dir_path.join(SWAP_RECORDS_FILE),
        )
        .unwrap();
        assert_eq!(
            b.load_swap_records().unwrap().unwrap().as_slice(),
            b"records"
        );
        let (_c_dir, c, _d_dir, _d) = wallet_pair();
        let c_dir_path = c.keystore_path.parent().unwrap().to_path_buf();
        std::fs::copy(
            a_dir.path().join(SWAP_RECORDS_FILE),
            c_dir_path.join(SWAP_RECORDS_FILE),
        )
        .unwrap();
        assert!(matches!(c.load_swap_records(), Err(WalletError::Sealed(_))));
    }

    /// The dollar bucket through the wallet: kept in the encrypted safety
    /// file, so it holds across reopening.
    #[test]
    fn the_dollar_bucket_is_kept_in_the_safety_file() {
        let dir = tempfile::tempdir().unwrap();
        let (mut wallet, _) =
            Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        // What the caller puts in `usd_value` is ignored (review M3): the
        // wallet values the send at its own latest price.
        let send = UsdSend {
            asset: "BTC",
            address: "bcrt1qexample",
            amount_units: 9_000,
            fee_units: 1_000,
            decimals: 8,
            usd_value: Some(1),
            confirmed_before: false,
            history_floor: MicroUsd::ZERO,
        };
        // Not synced and never priced: nothing signs.
        assert!(wallet.usd_sign_off(&send).is_err());
        let mut state: SafetyState = wallet.load_safety().unwrap();
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        // 10,000 sats at $500,000 a coin: $50.
        wallet.observe_usd_price("BTC", 500_000_000_000).unwrap();
        let id = wallet.usd_sign_off(&send).unwrap();
        wallet.usd_mark_paid(id).unwrap();
        wallet.observe_usd_price("BTC", 60_000_000_000).unwrap();
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap(),
            Some(MicroUsd::dollars(950))
        );
        // Tighter at once, without the password; looser needs it.
        let tight = UsdSettings {
            daily_limit: Some(MicroUsd::dollars(100)),
            large_send: Some(MicroUsd::dollars(10)),
        };
        assert_eq!(wallet.change_usd_safety(tight, None).unwrap(), None);
        assert!(wallet
            .change_usd_safety(UsdSettings::default(), None)
            .is_err());
        assert!(wallet
            .change_usd_safety(UsdSettings::default(), Some("a password"))
            .unwrap()
            .is_some());
        drop(wallet);
        let wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        let state = wallet.safety_state().unwrap();
        assert_eq!(state.usd.settings, tight);
        assert!(state.usd.pending.is_some());
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap(),
            Some(MicroUsd::dollars(50))
        );
        // To the same address again, with the $50 already sent there,
        // it's large for the tighter setting, so it waits.
        assert!(matches!(
            wallet.usd_sign_off(&send),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
    }

    /// ADR 0090 #12: switching the price feed off needs the password and
    /// waits a day, kept in the sealed safety file; on needs neither.
    #[test]
    fn switching_the_price_feed_off_needs_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let (mut wallet, _) =
            Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        assert!(wallet.price_feed_on().unwrap());
        assert!(wallet.set_price_feed(false, None).is_err());
        assert!(wallet.set_price_feed(false, Some("wrong")).is_err());
        assert_eq!(wallet.safety_state().unwrap().usd.feed_off_at, None);
        let at = wallet
            .set_price_feed(false, Some("a password"))
            .unwrap()
            .unwrap();
        assert!(at >= now() + 24 * 60 * 60);
        assert!(wallet.price_feed_on().unwrap());
        drop(wallet);
        let mut wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        assert_eq!(wallet.safety_state().unwrap().usd.feed_off_at, Some(at));
        assert_eq!(wallet.set_price_feed(true, None).unwrap(), None);
        assert_eq!(wallet.safety_state().unwrap().usd.feed_off_at, None);
    }
}

#[cfg(test)]
mod offer_fee_tests {
    use keystead_consensus::Network;

    use super::*;

    fn dev_fund() -> LockHash {
        Network::Regtest.params().dev_fund_lock
    }

    fn tx(outputs: Vec<TxOut>) -> Tx {
        Tx {
            version: 1,
            inputs: Vec::new(),
            outputs,
            lock_time: 0,
            extensions: Vec::new(),
        }
    }

    #[test]
    fn an_offer_fee_pays_the_dev_fund_enough_and_names_the_offer_key() {
        let commitment = [7u8; 32];
        let fee = Amount::from_units(1_000_000);
        let note = TxOut::data(&commitment).unwrap();
        let paid = |amount: u64, to: LockHash| TxOut::pay(Amount::from_units(amount), to);
        assert!(pays_offer_fee(
            &tx(vec![paid(1_000_000, dev_fund()), note]),
            dev_fund(),
            &commitment,
            fee
        ));
        // More is fine; less isn't.
        assert!(pays_offer_fee(
            &tx(vec![paid(2_000_000, dev_fund()), note]),
            dev_fund(),
            &commitment,
            fee
        ));
        assert!(!pays_offer_fee(
            &tx(vec![paid(999_999, dev_fund()), note]),
            dev_fund(),
            &commitment,
            fee
        ));
        // Paid elsewhere, or naming another key, or no note at all.
        assert!(!pays_offer_fee(
            &tx(vec![paid(1_000_000, LockHash([1; 32])), note]),
            dev_fund(),
            &commitment,
            fee
        ));
        assert!(!pays_offer_fee(
            &tx(vec![
                paid(1_000_000, dev_fund()),
                TxOut::data(&[8; 32]).unwrap()
            ]),
            dev_fund(),
            &commitment,
            fee
        ));
        assert!(!pays_offer_fee(
            &tx(vec![paid(1_000_000, dev_fund())]),
            dev_fund(),
            &commitment,
            fee
        ));
    }
}
