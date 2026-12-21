//! Bitcoin, and Litecoin, through the wallet (ADR 0090, review M3; phase
//! 8 L4).
//!
//! Litecoin shares Bitcoin's keys, scripts and wallet code
//! (`keystead-btc`), so its payments go through the same sign-off below,
//! counted as litecoin at litecoin's own price (each coin's dollar bucket
//! keeps its prices apart). Swap contracts work on both coins (KSTD<->LTC
//! as KSTD<->BTC, test networks only for Litecoin); speeding up a payment
//! stays Bitcoin's only.
//!
//! Spending safety lives in wallet-core (engineering-rules.md), so Bitcoin keys are
//! used only here: the seed never leaves this crate, and every Bitcoin
//! signature is made by a method below.
//!
//! - **Payments** are planned unsigned (`keystead-btc` knows the exact fee
//!   then), checked against the dollar limit, counted, and only then
//!   signed. The price is this crate's own latest one, however old (ADR
//!   0090 #12); the caller can't pass one, and the payment carries the
//!   price it was counted at so the app can say when it was stale.
//! - **Scheduled payments** may be made after their wait for at most the
//!   amount scheduled (review M4).
//! - **Replacements (RBF)** only of a payment signed off and sent here (a
//!   sealed record, pentest W-1), paying others exactly as it did and as
//!   the caller recorded (review M5); their extra fee is counted.
//! - **Swap contracts:** a lock is a send to a new address with its
//!   recovery note; claims and refunds pay this wallet's own change address,
//!   chosen here, and count against nothing (ADR 0090 #13). A claim is made
//!   only of a funding the light client saw confirmed to the agreed depth
//!   with exactly the agreed amount (review M6), and a bump only of a spend
//!   that pays this wallet. Each method works on the coin of the wallet it
//!   is handed: a Litecoin wallet gets Litecoin's contract (the same script,
//!   with the same per-swap key as Bitcoin's: one published swap key per
//!   counter), written and paid as Litecoin addresses, never Bitcoin ones.

use keystead_btc::bitcoin::hashes::Hash;
use keystead_btc::bitcoin::secp256k1::PublicKey;
use keystead_btc::bitcoin::{Amount as Sats, FeeRate, Network as BitcoinNetwork};
use keystead_btc::bitcoin::{Script, Transaction, Txid};
use keystead_btc::{
    data_outputs, inner_network, Bip84Account, BtcWallet, Coin, HighFee, Htlc, HtlcKey, HtlcParams,
    HtlcSecret, HtlcTimelock, HtlcWatchList, PlannedSend, TxStatus,
};

use super::{now, swap_next, swap_scan_bound, Wallet, WalletError};
use crate::safety::{usd_destination, MicroUsd, SafetyError, UsdPrice, UsdScheduledSend, UsdSend};
use crate::swap_note::{find_notes, NoteCoin, SwapNote, SwapRole, MAX_SWAP_AMOUNT, NOTE_LEN};

/// The dollar bucket's name for bitcoin.
pub const BTC: &str = "BTC";
/// The dollar bucket's name for litecoin.
pub const LTC: &str = "LTC";

/// The dollar bucket a wallet of `coin` counts in.
pub fn usd_asset(coin: Coin) -> &'static str {
    match coin {
        Coin::Bitcoin => BTC,
        Coin::Litecoin => LTC,
    }
}
const BTC_DECIMALS: u32 = 8;
const DAY: u64 = 24 * 60 * 60;
/// Confirmations a swap counts a Bitcoin lock as settled at (ADR 0088,
/// `atomic-swaps.md` §3 step 6; a proposal, tuned on testnet).
pub const BTC_SWAP_DEPTH: u32 = 3;
/// Confirmations a swap counts a Litecoin lock as settled at: 12 blocks of
/// 2.5 minutes, about the 30 minutes Bitcoin's 3 take (a proposal, tuned on
/// testnet).
pub const LTC_SWAP_DEPTH: u32 = 12;

/// Confirmations a swap counts a lock on `coin` as settled at.
pub fn swap_depth(coin: Coin) -> u32 {
    match coin {
        Coin::Bitcoin => BTC_SWAP_DEPTH,
        Coin::Litecoin => LTC_SWAP_DEPTH,
    }
}

fn coin_name(coin: Coin) -> &'static str {
    match coin {
        Coin::Bitcoin => "Bitcoin",
        Coin::Litecoin => "Litecoin",
    }
}

fn btc_err(e: impl std::fmt::Display) -> WalletError {
    WalletError::Bitcoin(e.to_string())
}

/// A Bitcoin payment signed after its sign-off, not yet broadcast. Hand
/// it to the network, then to [`Wallet::btc_sent`], or give it back with
/// [`Wallet::btc_not_sent`].
pub struct PreparedBtcSend {
    tx: Transaction,
    to: String,
    amount: Sats,
    fee: Sats,
    spend_id: u64,
    scheduled: Option<UsdScheduledSend>,
    new_recipient: bool,
    counted_at: Option<UsdPrice>,
}

impl std::fmt::Debug for PreparedBtcSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedBtcSend")
            .field("amount", &self.amount)
            .field("fee", &self.fee)
            .finish_non_exhaustive()
    }
}

impl PreparedBtcSend {
    pub fn tx(&self) -> &Transaction {
        &self.tx
    }

    pub fn txid(&self) -> Txid {
        self.tx.compute_txid()
    }

    /// The destination, as Bitcoin writes it.
    pub fn to(&self) -> &str {
        &self.to
    }

    /// What the recipient gets (a replacement: the same as before).
    pub fn amount(&self) -> Sats {
        self.amount
    }

    pub fn fee(&self) -> Sats {
        self.fee
    }

    /// This wallet has not paid the address (confirmed a day ago) before.
    pub fn new_recipient(&self) -> bool {
        self.new_recipient
    }

    /// The price this payment was counted against the dollar limit at,
    /// and how old it was then (ADR 0090 #12). `None` for payments not
    /// counted: claims and refunds of this wallet's own swap coins.
    pub fn counted_at(&self) -> Option<UsdPrice> {
        self.counted_at
    }
}

/// A Bitcoin swap lock found from its recovery note in one of this
/// wallet's own transactions (ADR 0090 #4): the note decrypted under the
/// counter, and the contract it rebuilds is an output of that transaction.
#[derive(Clone, Debug)]
pub struct RecoveredBtcSwap {
    pub counter: u32,
    pub note: SwapNote,
    /// This wallet's own contract (its refund key is ours).
    pub htlc: Htlc,
    pub txid: Txid,
    pub vout: u32,
    pub amount: Sats,
}

/// How a planned payment is signed off.
enum SignOff {
    /// A new payment; `Some(n)` when it is swap `n`'s lock (never to a
    /// known address, and the counter is spent once signed off).
    New { swap: Option<u32> },
    /// The scheduled payment `id`, whose wait is over.
    Scheduled(u64),
    /// A replacement: only its extra fee is counted.
    Bump { extra: Sats },
}

impl Wallet {
    /// The Bitcoin account's public half (BIP84, ADR 0090 #1), for opening
    /// the Bitcoin wallet. Holds no private key.
    pub fn btc_account(&self) -> Result<Bip84Account, WalletError> {
        self.root
            .with_seed(|seed| Bip84Account::from_seed(seed, self.params.network))
            .map_err(btc_err)
    }

    /// The Litecoin account's public half (BIP84 with Litecoin's coin
    /// type), for opening the Litecoin wallet. Holds no private key.
    pub fn ltc_account(&self) -> Result<Bip84Account, WalletError> {
        // Mainnet only once its switch is on (ADR 0092 #5),
        // here as well as in the app (review of L4, L1).
        keystead_btc::ltc_network_for(self.params.network)
            .map_err(|e| WalletError::Bitcoin(e.to_string()))?;
        self.root
            .with_seed(|seed| {
                Bip84Account::from_seed_for(seed, self.params.network, Coin::Litecoin)
            })
            .map_err(btc_err)
    }

    fn btc_network(&self) -> BitcoinNetwork {
        inner_network(Coin::Bitcoin, self.params.network)
    }

    /// Swaps on `coin` may be made here: Bitcoin's on any network this
    /// wallet runs, Litecoin's where its account may be (ADR 0092 #5; on
    /// mainnet only once its switch is on).
    fn check_swap_coin(&self, coin: Coin) -> Result<(), WalletError> {
        if coin == Coin::Litecoin {
            keystead_btc::ltc_network_for(self.params.network)
                .map_err(|e| WalletError::Bitcoin(e.to_string()))?;
        }
        Ok(())
    }

    /// Whether `btc` shows a payment to `to` confirmed at least a day ago:
    /// half of what makes an address known (the other half is the dollar
    /// bucket's own record).
    fn btc_paid_before(btc: &BtcWallet, script: &Script) -> bool {
        let day_ago = now().saturating_sub(DAY);
        btc.transactions().iter().any(|t| {
            matches!(t.status, TxStatus::Confirmed { block_time, .. } if block_time <= day_ago)
                && t.sent > Sats::ZERO
                && btc
                    .transaction(t.txid)
                    .is_some_and(|tx| tx.output.iter().any(|o| *o.script_pubkey == *script))
        })
    }

    /// What `btc`'s own history shows leaving in the last 24 hours, in
    /// dollars at the latest price of its coin (a floor for the dollar
    /// limit, as KSTD's history floor).
    /// The dollar limit's history floor across every coin this wallet
    /// holds (review of L4, M1): what `btc`'s history and each of `others`'
    /// (the user's wallets of the other coins) show leaving in the last 24
    /// hours, each at its own coin's price. So the same phrase on another
    /// computer can't spend the day's limit once per coin. A wallet of the
    /// coin being sent is counted once; passing any other wallet can only
    /// raise the floor (stricter), never lower it.
    /// [`Self::coins_history_floor`] for a coin with no wallet of this kind
    /// (SOL): every one of `wallets`, each coin once.
    pub(super) fn wallets_history_floor(
        &self,
        wallets: &[&BtcWallet],
    ) -> Result<MicroUsd, WalletError> {
        match wallets.split_first() {
            Some((first, rest)) => self.coins_history_floor(first, rest),
            None => Ok(MicroUsd::ZERO),
        }
    }

    fn coins_history_floor(
        &self,
        btc: &BtcWallet,
        others: &[&BtcWallet],
    ) -> Result<MicroUsd, WalletError> {
        let mut total = self.coin_history_floor(btc)?;
        let mut seen = vec![btc.coin()];
        for other in others {
            if seen.contains(&other.coin()) {
                continue;
            }
            seen.push(other.coin());
            total = MicroUsd(total.0.saturating_add(self.coin_history_floor(other)?.0));
        }
        Ok(total)
    }

    /// What can still be sent of other coins today, in dollars (`None`: no
    /// limit), with the same history floor a send meets: every one of
    /// `wallets`' last 24 hours, each at its coin's price. So the figure
    /// shown matches what a send is allowed (spending from another computer
    /// with the same phrase included). Fails like a send does when a coin
    /// with spending today has no price yet.
    pub fn usd_left_today_across(
        &self,
        wallets: &[&BtcWallet],
    ) -> Result<Option<MicroUsd>, WalletError> {
        let floor = match wallets.split_first() {
            Some((first, rest)) => self.coins_history_floor(first, rest)?,
            None => MicroUsd::ZERO,
        };
        self.usd_left_today(floor)
    }

    fn coin_history_floor(&self, btc: &BtcWallet) -> Result<MicroUsd, WalletError> {
        let day_ago = now().saturating_sub(DAY);
        let out: u64 = btc
            .transactions()
            .iter()
            .filter(|t| match t.status {
                TxStatus::Confirmed { block_time, .. } => block_time > day_ago,
                TxStatus::Unconfirmed { .. } => true,
            })
            .map(|t| t.sent.to_sat().saturating_sub(t.received.to_sat()))
            .fold(0u64, u64::saturating_add);
        if out == 0 {
            return Ok(MicroUsd::ZERO);
        }
        // Spending with no price ever seen for its coin can't be valued:
        // refused rather than counted as nothing (review of M1's fix).
        let price = self
            .load_safety()?
            .usd_price(usd_asset(btc.coin()), now())
            .ok_or(SafetyError::NoPrice)?
            // As sends count: twice the price once it is out of date.
            .counted_per_coin();
        let value = (u128::from(out) * u128::from(price)).div_ceil(100_000_000);
        Ok(MicroUsd(u64::try_from(value).unwrap_or(u64::MAX)))
    }

    /// Signs off `planned` (counted before any key is touched), then signs
    /// it. A refusal gives the change address back; a failure after the
    /// sign-off gives the count back.
    fn sign_off_btc(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        planned: PlannedSend,
        how: SignOff,
    ) -> Result<PreparedBtcSend, WalletError> {
        // Counted as the wallet's own coin, at that coin's price. Litecoin's
        // payments, speed-ups (ADR 0117 #2) and swap locks run on the test
        // networks only.
        let coin = btc.coin();
        let mainnet = self.params.network == keystead_consensus::Network::Mainnet;
        if coin != Coin::Bitcoin && mainnet {
            btc.cancel_planned(planned);
            return Err(btc_err(keystead_btc::WalletError::NotBitcoin));
        }
        let asset = usd_asset(coin);
        let to = planned.to_script().to_owned();
        let to_text = planned.to_text().to_string();
        let floor = match self.coins_history_floor(btc, others) {
            Ok(floor) => floor,
            Err(e) => {
                btc.cancel_planned(planned);
                return Err(e);
            }
        };
        let paid_before = Self::btc_paid_before(btc, &to);
        // The price the sign-off below counts at (nothing observes a price
        // between the two: the caller holds this wallet). A load failure
        // here fails the sign-off too.
        let counted_at = self
            .load_safety()
            .ok()
            .and_then(|s| s.usd_price(asset, now()));
        let send = UsdSend {
            asset,
            address: &to_text,
            amount_units: planned.amount().to_sat(),
            fee_units: planned.fee().to_sat(),
            decimals: BTC_DECIMALS,
            usd_value: None,
            confirmed_before: paid_before && matches!(how, SignOff::New { swap: None }),
            history_floor: floor,
        };
        let signed_off: Result<(u64, Option<UsdScheduledSend>), WalletError> = match &how {
            SignOff::New { swap } => self.usd_sign_off(&send).and_then(|id| {
                if let Some(n) = swap {
                    // The counter is spent from now on, sent or not (H1).
                    let mut safety = self.load_safety()?;
                    safety.mark_swap_locked(*n);
                    self.save_safety(&safety)?;
                }
                Ok((id, None))
            }),
            SignOff::Scheduled(id) => self
                .usd_sign_off_scheduled(*id, &send)
                .map(|(held, spend)| (spend, Some(held))),
            SignOff::Bump { extra } => {
                let extra_send = UsdSend {
                    amount_units: 0,
                    fee_units: extra.to_sat(),
                    ..send
                };
                self.valued(&extra_send).and_then(|valued| {
                    let mut safety = self.load_safety()?;
                    let id = safety.usd_sign_off_extra(&valued, now())?;
                    self.save_safety(&safety)?;
                    Ok((id, None))
                })
            }
        };
        let (spend_id, scheduled) = match signed_off {
            Ok(v) => v,
            Err(e) => {
                btc.cancel_planned(planned);
                return Err(e);
            }
        };
        let (amount, fee) = (planned.amount(), planned.fee());
        match self.root.with_seed(|seed| btc.sign_planned(seed, planned)) {
            Ok(signed) => Ok(PreparedBtcSend {
                tx: signed.tx,
                to: to_text,
                amount,
                fee,
                spend_id,
                scheduled,
                new_recipient: !paid_before,
                counted_at,
            }),
            Err(e) => {
                let _ = self.give_back_btc(spend_id, scheduled);
                Err(btc_err(e))
            }
        }
    }

    fn give_back_btc(
        &self,
        spend_id: u64,
        scheduled: Option<UsdScheduledSend>,
    ) -> Result<(), WalletError> {
        match scheduled {
            Some(held) => self.usd_restore_scheduled(held, spend_id),
            None => self.usd_release(spend_id),
        }
    }

    /// Plans, signs off and signs a payment of `amount` to `to` at
    /// `fee_rate`. `others` are the user's wallets of the other coins, for
    /// the dollar limit's history floor across all coins (see
    /// `coins_history_floor`); the same holds for every sign-off below. A
    /// large one to a new address is refused with
    /// [`SafetyError::NeedsWait`]: schedule it with
    /// [`Self::schedule_btc_send`].
    pub fn prepare_btc_send(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        to: &str,
        amount: Sats,
        fee_rate: FeeRate,
    ) -> Result<PreparedBtcSend, WalletError> {
        let planned = btc
            .plan_send(to, amount, fee_rate, HighFee::Refuse, None)
            .map_err(btc_err)?;
        self.sign_off_btc(btc, others, planned, SignOff::New { swap: None })
    }

    /// Schedules a payment to wait out 24 hours: nothing signed, its value
    /// (with the fee it would cost now) held against the dollar limit.
    pub fn schedule_btc_send(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        to: &str,
        amount: Sats,
        fee_rate: FeeRate,
    ) -> Result<UsdScheduledSend, WalletError> {
        // Held as the wallet's own coin, at its own price (ADR 0093,
        // pentest W-4).
        let asset = usd_asset(btc.coin());
        let planned = btc
            .plan_send(to, amount, fee_rate, HighFee::Refuse, None)
            .map_err(btc_err)?;
        let to_text = planned.to_text().to_string();
        let fee = planned.fee();
        btc.cancel_planned(planned);
        let send = UsdSend {
            asset,
            address: &to_text,
            amount_units: amount.to_sat(),
            fee_units: fee.to_sat(),
            decimals: BTC_DECIMALS,
            usd_value: None,
            confirmed_before: false,
            history_floor: self.coins_history_floor(btc, others)?,
        };
        self.usd_schedule(&send)
    }

    /// Makes the scheduled payment `id` once its wait is over, for at most
    /// the amount scheduled (review M4), at `fee_rate`.
    pub fn prepare_scheduled_btc_send(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        id: u64,
        fee_rate: FeeRate,
    ) -> Result<PreparedBtcSend, WalletError> {
        let scheduled = self
            .load_safety()?
            .usd
            .scheduled
            .iter()
            .find(|s| s.id == id && s.asset == usd_asset(btc.coin()))
            .cloned()
            .ok_or(SafetyError::NoSuchScheduled)?;
        let planned = btc
            .plan_send(
                &scheduled.address,
                Sats::from_sat(scheduled.amount_units),
                fee_rate,
                HighFee::Refuse,
                None,
            )
            .map_err(btc_err)?;
        self.sign_off_btc(btc, others, planned, SignOff::Scheduled(id))
    }

    /// A prepared payment went out: recorded in `btc` (its coins count as
    /// spent at once) and in the dollar bucket (its address on the way to
    /// being known).
    pub fn btc_sent(
        &self,
        prepared: PreparedBtcSend,
        btc: &mut BtcWallet,
    ) -> Result<Txid, WalletError> {
        let txid = prepared.txid();
        let asset = usd_asset(btc.coin());
        // It is out: `btc` shows its coins spent first, so a failed save
        // below can't make them look spendable (review of ADR 0093).
        let recorded = btc.record_broadcast(prepared.tx, now()).map_err(btc_err);
        self.usd_mark_paid(prepared.spend_id)?;
        // Sealed: only payments signed off here can be replaced (W-1).
        let mut safety = self.load_safety()?;
        safety.record_signed_tx(asset, txid.to_byte_array());
        self.save_safety(&safety)?;
        recorded?;
        Ok(txid)
    }

    /// A prepared payment never went out: its count is given back (a
    /// scheduled one goes back on the schedule).
    pub fn btc_not_sent(&self, prepared: PreparedBtcSend) -> Result<(), WalletError> {
        self.give_back_btc(prepared.spend_id, prepared.scheduled)
    }

    /// Replaces the unconfirmed payment `txid` at `new_rate` (RBF). Only a
    /// payment this wallet signed off and sent (its sealed record, ADR
    /// 0093, pentest W-1), and only as the same payment: every output to
    /// others, and every data output, exactly as before, anything else
    /// going to this wallet's own addresses. The caller also says what the
    /// payment was, from its own sealed record (`expected_to`,
    /// `expected_amount`, review M5: `btc.db` isn't encrypted). The extra
    /// fee is counted against the dollar limit, and the fee guard applies.
    ///
    /// Litecoin too (ADR 0117 #2, LTC speed-up), by the same rules: its
    /// sealed record is under `LTC`, the address is read as Litecoin's,
    /// and like every Litecoin payment it is refused on mainnet.
    pub fn bump_btc_send(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        txid: Txid,
        expected_to: &str,
        expected_amount: Sats,
        new_rate: FeeRate,
    ) -> Result<PreparedBtcSend, WalletError> {
        let not_ours = || {
            WalletError::Bitcoin(
                "that payment isn't the one this wallet recorded; not replacing it".into(),
            )
        };
        let coin = btc.coin();
        let expected = match coin {
            Coin::Bitcoin => keystead_btc::parse_address(expected_to, self.btc_network())
                .map_err(btc_err)?
                .script_pubkey(),
            Coin::Litecoin => keystead_btc::parse_ltc_address(
                expected_to,
                keystead_btc::LitecoinNetwork::for_keystead(self.params.network),
            )
            .map_err(btc_err)?,
        };
        if !self
            .load_safety()?
            .is_signed_tx(usd_asset(coin), &txid.to_byte_array())
        {
            return Err(WalletError::Bitcoin(
                "this payment can't be sped up here: this wallet has no sealed record of \
                 signing it (for example, it was sent before a restore). Wait for it to \
                 confirm"
                    .into(),
            ));
        }
        // The payment as signed: its id commits to every byte, so a copy in
        // `btc.db` that differs isn't it.
        let old = btc
            .transaction(txid)
            .filter(|tx| tx.compute_txid() == txid)
            .ok_or_else(not_ours)?;
        let planned = btc
            .plan_bump(txid, new_rate, HighFee::Refuse)
            .map_err(btc_err)?;
        let Some((_, old_fee)) = planned.replaces() else {
            btc.cancel_planned(planned);
            return Err(WalletError::Bitcoin("that is not a replacement".into()));
        };
        let same_payment = {
            let others = |tx: &Transaction| {
                let mut outs: Vec<(Vec<u8>, u64)> = tx
                    .output
                    .iter()
                    .filter(|o| {
                        o.script_pubkey.is_op_return() || !btc.is_own_script(&o.script_pubkey)
                    })
                    .map(|o| (o.script_pubkey.to_bytes(), o.value.to_sat()))
                    .collect();
                outs.sort_unstable();
                outs
            };
            others(&old) == others(planned.unsigned_tx())
        };
        if !same_payment || *planned.to_script() != *expected || planned.amount() != expected_amount
        {
            btc.cancel_planned(planned);
            return Err(not_ours());
        }
        let extra = planned.fee().checked_sub(old_fee).unwrap_or(Sats::ZERO);
        self.sign_off_btc(btc, others, planned, SignOff::Bump { extra })
    }

    // --- Swap contracts ---------------------------------------------------

    fn swap_btc_key(&self, n: u32) -> Result<(HtlcKey, PublicKey), WalletError> {
        let key = self
            .swap_key(n)?
            .with_secret_bytes(HtlcKey::from_bytes)
            .map_err(btc_err)?;
        let public = key.public_key();
        Ok((key, public))
    }

    /// Swap `n`'s Bitcoin contract as `note` describes it: this wallet's
    /// own (`ours`: the other side claims, we refund after our timeout) or
    /// the other side's (we claim, they refund after theirs). Absolute
    /// height locks (`btc-wallet.md`: recommended).
    pub fn swap_htlc(&self, n: u32, note: &SwapNote, ours: bool) -> Result<Htlc, WalletError> {
        self.coin_swap_htlc(Coin::Bitcoin, n, note, ours)
    }

    /// [`Self::swap_htlc`] on Litecoin: the same script and keys, its
    /// heights Litecoin's, for a Litecoin wallet's watch list (test
    /// networks only).
    pub fn ltc_swap_htlc(&self, n: u32, note: &SwapNote, ours: bool) -> Result<Htlc, WalletError> {
        self.coin_swap_htlc(Coin::Litecoin, n, note, ours)
    }

    /// Swap `n`'s contract on `coin` (see [`Self::swap_htlc`]). The key is
    /// swap `n`'s one key whatever the coin: the one
    /// [`Self::swap_public_key`] publishes, which the KSTD lock uses too.
    pub fn coin_swap_htlc(
        &self,
        coin: Coin,
        n: u32,
        note: &SwapNote,
        ours: bool,
    ) -> Result<Htlc, WalletError> {
        self.check_swap_coin(coin)?;
        let (_, mine) = self.swap_btc_key(n)?;
        let theirs = PublicKey::from_slice(&note.their_key).map_err(btc_err)?;
        let (claim, refund, height) = if ours {
            (theirs, mine, note.our_timeout)
        } else {
            (mine, theirs, note.their_timeout)
        };
        Htlc::new(
            HtlcParams {
                hash: note.hash,
                claim,
                refund,
                timelock: HtlcTimelock::AfterHeight(height),
            },
            inner_network(coin, self.params.network),
        )
        .map_err(btc_err)
    }

    /// Swap `n`'s lock on `btc`'s coin (Bitcoin or Litecoin): `amount` to
    /// this wallet's own contract, with the note encrypted in an
    /// `OP_RETURN` (ADR 0090 #4). A send to a new address under the dollar
    /// bucket's rules (ADR 0090 #13), counted at that coin's price: a large
    /// one is refused with [`SafetyError::NeedsWait`]. The note's other
    /// side is the KSTD lock, so its coin bits must be 0
    /// ([`NoteCoin::Btc`]).
    pub fn prepare_btc_swap_lock(
        &self,
        btc: &mut BtcWallet,
        others: &[&BtcWallet],
        n: u32,
        note: &SwapNote,
        amount: Sats,
        fee_rate: FeeRate,
    ) -> Result<PreparedBtcSend, WalletError> {
        if amount.to_sat() > MAX_SWAP_AMOUNT || note.their_amount > MAX_SWAP_AMOUNT {
            return Err(WalletError::Swap("that swap amount is too large".into()));
        }
        if note.role == SwapRole::Maker && note.hash != self.swap_hash(n) {
            return Err(WalletError::Swap(
                "that swap's hash is not this wallet's secret for it".into(),
            ));
        }
        if note.their_coin != NoteCoin::Btc {
            return Err(WalletError::Swap(
                "a coin lock's other side is the KSTD lock".into(),
            ));
        }
        self.check_counter_unused(n)?;
        let coin = btc.coin();
        let htlc = self.coin_swap_htlc(coin, n, note, true)?;
        let data = note
            .encrypt(&self.root, n)
            .ok_or_else(|| WalletError::Swap("that swap amount is too large".into()))?;
        let address = match coin {
            Coin::Bitcoin => htlc.address().map_err(btc_err)?.to_string(),
            // Written as Litecoin writes it (`rltc1...`), which `plan_send`
            // parses back as Litecoin's only.
            Coin::Litecoin => btc
                .address_text(&htlc.script_pubkey())
                .ok_or_else(|| WalletError::Swap("the swap contract has no address".into()))?,
        };
        let planned = btc
            .plan_send(&address, amount, fee_rate, HighFee::Refuse, Some(&data))
            .map_err(btc_err)?;
        self.use_swap_counter(n)?;
        self.sign_off_btc(btc, others, planned, SignOff::New { swap: Some(n) })
    }

    /// The watched funding of `htlc` holding exactly `expected`, confirmed
    /// at least `depth` deep (`depth` 0: any, even unconfirmed).
    fn checked_funding(
        btc: &BtcWallet,
        watch: &HtlcWatchList,
        htlc: &Htlc,
        expected: Sats,
        depth: u32,
    ) -> Result<keystead_btc::HtlcFunding, WalletError> {
        let not_as_agreed = || {
            WalletError::Swap(format!(
                "the {} lock isn't on the chain as agreed; not spending it",
                coin_name(btc.coin())
            ))
        };
        // The contract, its watch and the wallet paid are of one chain: a
        // Bitcoin contract is never spent into a Litecoin wallet, nor the
        // reverse.
        if htlc.network() != btc.network()
            || watch.network() != btc.network()
            || watch.genesis() != btc.checkpoint_at_or_below(0).hash()
        {
            return Err(not_as_agreed());
        }
        let watched = watch.get(htlc).ok_or_else(not_as_agreed)?;
        let funding = watched
            .funding(expected)
            .map_err(|_| not_as_agreed())?
            .ok_or_else(not_as_agreed)?;
        if depth > 0 {
            let height = funding.height.ok_or_else(not_as_agreed)?;
            let confirmations = watched
                .tip_height()
                .saturating_sub(height)
                .saturating_add(1);
            if confirmations < depth {
                return Err(not_as_agreed());
            }
        }
        Ok(funding.funding)
    }

    /// Claims the contract `htlc` of swap `n` with `secret`, paying this
    /// wallet's own change address (on `btc`'s coin). Only a funding the
    /// light client saw confirmed at least `depth` deep with exactly
    /// `expected` (review M6). Counts against nothing (ADR 0090 #13). Not
    /// broadcast.
    #[allow(clippy::too_many_arguments)]
    pub fn btc_swap_claim(
        &self,
        btc: &mut BtcWallet,
        watch: &HtlcWatchList,
        n: u32,
        htlc: &Htlc,
        expected: Sats,
        depth: u32,
        secret: &[u8; 32],
        fee_rate: FeeRate,
    ) -> Result<Transaction, WalletError> {
        self.check_swap_coin(btc.coin())?;
        let funding = Self::checked_funding(btc, watch, htlc, expected, depth.max(1))?;
        let secret = HtlcSecret::from_slice(secret).map_err(btc_err)?;
        let (key, _) = self.swap_btc_key(n)?;
        // This wallet's own change script: the same bytes Bitcoin's
        // `change_address` pays, and on Litecoin never written as Bitcoin.
        let to = btc.change_script().map_err(btc_err)?;
        htlc.claim_to_script(&funding, &to, fee_rate, HighFee::Refuse, &secret, &key)
            .map_err(btc_err)
    }

    /// Refunds this wallet's own contract `htlc` of swap `n`, paying its
    /// own change address (on `btc`'s coin). Not broadcast; the network
    /// takes it only from the contract's refund height.
    pub fn btc_swap_refund(
        &self,
        btc: &mut BtcWallet,
        watch: &HtlcWatchList,
        n: u32,
        htlc: &Htlc,
        expected: Sats,
        fee_rate: FeeRate,
    ) -> Result<Transaction, WalletError> {
        self.check_swap_coin(btc.coin())?;
        let funding = Self::checked_funding(btc, watch, htlc, expected, 0)?;
        let (key, _) = self.swap_btc_key(n)?;
        let to = btc.change_script().map_err(btc_err)?;
        htlc.refund_to_script(&funding, &to, fee_rate, HighFee::Refuse, &key)
            .map_err(btc_err)
    }

    /// Replaces this wallet's unconfirmed claim (with `secret`) or refund
    /// `prev` of `htlc` at `new_rate`. `prev` must pay this wallet's own
    /// address alone (review M5): a spend that pays anyone else is not
    /// rebuilt.
    #[allow(clippy::too_many_arguments)]
    pub fn btc_swap_bump(
        &self,
        btc: &mut BtcWallet,
        watch: &HtlcWatchList,
        n: u32,
        htlc: &Htlc,
        expected: Sats,
        prev: &Transaction,
        secret: Option<&[u8; 32]>,
        new_rate: FeeRate,
    ) -> Result<Transaction, WalletError> {
        // Bitcoin's, or Litecoin's on a test network: a swap's own claim or
        // refund, never a payment (payments: `bump_btc_send`).
        self.check_swap_coin(btc.coin())?;
        let own = prev.output.len() == 1 && btc.is_own_script(&prev.output[0].script_pubkey);
        if !own {
            return Err(WalletError::Swap(
                "that spend doesn't pay this wallet; not replacing it".into(),
            ));
        }
        let funding = Self::checked_funding(btc, watch, htlc, expected, 0)?;
        let (key, _) = self.swap_btc_key(n)?;
        match secret {
            Some(secret) => {
                let secret = HtlcSecret::from_slice(secret).map_err(btc_err)?;
                htlc.bump_claim(prev, &funding, new_rate, HighFee::Refuse, &secret, &key)
            }
            None => htlc.bump_refund(prev, &funding, new_rate, HighFee::Refuse, &key),
        }
        .map_err(btc_err)
    }

    /// Swaps found from recovery notes in `btc`'s own transactions (ADR
    /// 0090 #4, review H1): each in a transaction this wallet signed (W-2),
    /// each note decrypting under a counter in reach, and the contract it
    /// rebuilds an output of the same transaction; the amount locked is read
    /// from that output, never the note. Each counter found is marked used
    /// and locked (W-3). The app's sealed records come first; this is the
    /// fallback. On a Litecoin wallet, its Litecoin swaps. A coin lock's
    /// note names the KSTD lock as its other side (coin bits 0): one with
    /// other bits is skipped.
    pub fn btc_recovered_swaps(
        &self,
        btc: &BtcWallet,
    ) -> Result<Vec<RecoveredBtcSwap>, WalletError> {
        let coin = btc.coin();
        if self.check_swap_coin(coin).is_err() {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for t in btc.transactions() {
            // A lock spends this wallet's own coins.
            if t.sent == Sats::ZERO {
                continue;
            }
            let Some(tx) = btc.transaction(t.txid) else {
                continue;
            };
            // The note is trusted only in a transaction this wallet signed
            // with its own keys, which covers every output (ADR 0093,
            // pentest W-2): a copy planted in or edited in `btc.db` is
            // ignored. The note has no room for a tag of its own. Checked
            // only where a note-sized output is, to keep the scan cheap.
            if !data_outputs(&tx).iter().any(|d| d.len() == NOTE_LEN)
                || !btc.signed_by_this_wallet(&tx)
            {
                continue;
            }
            for data in data_outputs(&tx) {
                if data.len() != NOTE_LEN {
                    continue;
                }
                let next = swap_next(&self.db)?.max(self.load_safety()?.swap_next());
                for (n, note) in find_notes(&self.root, data, 0..swap_scan_bound(next)) {
                    if note.their_coin != NoteCoin::Btc {
                        continue;
                    }
                    let Ok(htlc) = self.coin_swap_htlc(coin, n, &note, true) else {
                        continue;
                    };
                    let script = htlc.script_pubkey();
                    let Some(vout) = tx.output.iter().position(|o| o.script_pubkey == script)
                    else {
                        continue;
                    };
                    self.use_swap_counter(n)?;
                    // Its lock is on chain: the counter never locks again
                    // (ADR 0093, pentest W-3).
                    let mut safety = self.load_safety()?;
                    if !safety.is_swap_locked(n) {
                        safety.mark_swap_locked(n);
                        self.save_safety(&safety)?;
                    }
                    found.push(RecoveredBtcSwap {
                        counter: n,
                        note,
                        htlc,
                        txid: t.txid,
                        vout: u32::try_from(vout).unwrap_or(u32::MAX),
                        amount: tx.output[vout].value,
                    });
                    break;
                }
            }
        }
        Ok(found)
    }

    /// Whether the dollar bucket has a destination on record for this
    /// address (for tests and display).
    pub fn btc_destination_key(address: &str) -> [u8; 32] {
        usd_destination(BTC, address)
    }
}

// Pentest 2026-10 (wallets): attack tests, off by default.
#[cfg(all(test, feature = "pentest"))]
#[path = "pentest_btc.rs"]
mod pentest_btc;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keystore::KdfParams;
    use crate::safety::SafetyState;
    use keystead_btc::bitcoin::hashes::Hash;
    use keystead_btc::bitcoin::{
        absolute, transaction, Address, OutPoint, ScriptBuf, Sequence, TxIn, TxOut,
    };
    use keystead_consensus::Network;

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    /// A wallet synced (by the safety clock), priced at $60,000 a coin, and
    /// a regtest Bitcoin wallet holding one confirmed coin of `sats`.
    fn funded(sats: u64) -> (tempfile::TempDir, Wallet, BtcWallet) {
        let dir = tempfile::tempdir().unwrap();
        let (wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        let mut state: SafetyState = wallet.load_safety().unwrap();
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        wallet.observe_usd_price(BTC, 60_000_000_000).unwrap();
        let mut btc = BtcWallet::open_in_memory(&wallet.btc_account().unwrap()).unwrap();
        let to = btc.receive_address().unwrap();
        let coin = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([1; 32]), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value: Sats::from_sat(sats),
                script_pubkey: to.script_pubkey(),
            }],
        };
        btc.apply_update(confirm(&btc, vec![coin], 3)).unwrap();
        (dir, wallet, btc)
    }

    /// An update adding blocks up to `tip`, with `txs` in block 1.
    fn confirm(btc: &BtcWallet, txs: Vec<Transaction>, tip: u32) -> keystead_btc::testing::Update {
        keystead_btc::testing::blocks(btc.checkpoint_at_or_below(0), tip, txs, 1)
    }

    /// A funded Litecoin wallet of this wallet's own phrase.
    fn funded_ltc(wallet: &Wallet, lits: u64) -> (BtcWallet, String) {
        let mut ltc = BtcWallet::open_in_memory(&wallet.ltc_account().unwrap()).unwrap();
        let mine = ltc.receive_address_text().unwrap();
        let script =
            keystead_btc::parse_ltc_address(&mine, keystead_btc::LitecoinNetwork::Regtest).unwrap();
        let coin = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([2; 32]), 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value: Sats::from_sat(lits),
                script_pubkey: script,
            }],
        };
        // 6 deep: Litecoin's confirmations_needed.
        ltc.apply_update(confirm(&ltc, vec![coin], 6)).unwrap();
        (ltc, mine)
    }

    /// Phase 8 L4: a Litecoin payment is counted as litecoin, at
    /// litecoin's own price, never bitcoin's: with no litecoin price yet it
    /// is refused before anything is counted or signed (a bitcoin price is
    /// known); once there is one it counts at it, and large ones to a new
    /// address wait, as for Bitcoin.
    #[test]
    fn a_litecoin_payment_counts_at_litecoins_own_price() {
        let (_dir, wallet, _) = funded(10_000_000);
        let (mut ltc, _mine) = funded_ltc(&wallet, 2_000_000_000);
        let elsewhere = &keystead_btc::ltc_address(
            &ScriptBuf::new_p2wpkh(&keystead_btc::bitcoin::WPubkeyHash::from_byte_array(
                [9; 20],
            )),
            keystead_btc::LitecoinNetwork::Regtest,
        )
        .unwrap();
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap();
        let refused =
            wallet.prepare_btc_send(&mut ltc, &[], elsewhere, Sats::from_sat(10_000), rate());
        assert!(refused.is_err(), "no litecoin price: refused");
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), left);
        assert_eq!(ltc.balance().spendable, Sats::from_sat(2_000_000_000));

        // $100 a litecoin: 0.1 LTC is $10, small, counted with its fee.
        wallet.observe_usd_price(LTC, 100_000_000).unwrap();
        // 6 LTC = $600 to a new address is large: it waits.
        let big = wallet.prepare_btc_send(
            &mut ltc,
            &[],
            elsewhere,
            Sats::from_sat(600_000_000),
            rate(),
        );
        assert!(
            matches!(big, Err(WalletError::Safety(SafetyError::NeedsWait))),
            "{:?}",
            big.err()
        );
        let scheduled = wallet
            .schedule_btc_send(
                &mut ltc,
                &[],
                elsewhere,
                Sats::from_sat(600_000_000),
                rate(),
            )
            .unwrap();
        let small = wallet
            .prepare_btc_send(&mut ltc, &[], elsewhere, Sats::from_sat(10_000_000), rate())
            .unwrap();
        assert!(small.new_recipient());
        let after = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        // The schedule holds its $600 too.
        assert!(
            after < MicroUsd::dollars(390) && after > MicroUsd::dollars(389),
            "{after:?}"
        );
        // Signed with Litecoin's key, paying the Litecoin address.
        assert!(small.to().starts_with("rltc1"));
        let txid = wallet.btc_sent(small, &mut ltc).unwrap();
        assert!(wallet
            .load_safety()
            .unwrap()
            .is_signed_tx(LTC, &txid.to_byte_array()));
        assert!(!wallet
            .load_safety()
            .unwrap()
            .is_signed_tx(BTC, &txid.to_byte_array()));

        assert_eq!(
            wallet
                .load_safety()
                .unwrap()
                .usd
                .scheduled
                .last()
                .unwrap()
                .asset,
            LTC
        );
        // A Bitcoin wallet can't make the Litecoin schedule's payment.
        let (_d2, _w2, mut btc) = funded(10_000_000);
        assert!(wallet
            .prepare_scheduled_btc_send(&mut btc, &[], scheduled.id, rate())
            .is_err());
        // Litecoin speed-ups: `a_litecoin_payment_is_sped_up_as_recorded`.
    }

    /// ADR 0117 #2 (LTC speed-up): a Litecoin payment this wallet sent is
    /// sped up by Bitcoin's rules. It must match the record (a Bitcoin
    /// address or another amount is refused), it pays the same Litecoin
    /// address, its extra fee counts at litecoin's price, and the
    /// replacement is sealed under `LTC`, never `BTC`.
    #[test]
    fn a_litecoin_payment_is_sped_up_as_recorded() {
        let (_dir, wallet, _) = funded(10_000_000);
        let (mut ltc, _mine) = funded_ltc(&wallet, 2_000_000_000);
        wallet.observe_usd_price(LTC, 100_000_000).unwrap();
        let to = ltc_to();
        let sent = wallet
            .prepare_btc_send(&mut ltc, &[], &to, Sats::from_sat(10_000_000), rate())
            .unwrap();
        let old_fee = sent.fee();
        // The payment itself signals replaceability (BIP125, nSequence
        // below 0xfffffffe on every input), or no peer would relay its
        // speed-up. BDK sets it by default; this catches a change there.
        assert!(sent.tx().input.iter().all(|i| i.sequence.is_rbf()));
        let txid = wallet.btc_sent(sent, &mut ltc).unwrap();
        let faster = FeeRate::from_sat_per_vb_u32(5);
        // A Bitcoin address in the record is never read as Litecoin's.
        assert!(matches!(
            wallet.bump_btc_send(
                &mut ltc,
                &[],
                txid,
                &elsewhere(),
                Sats::from_sat(10_000_000),
                faster
            ),
            Err(WalletError::Bitcoin(_))
        ));
        // Another amount than recorded: refused.
        assert!(matches!(
            wallet.bump_btc_send(&mut ltc, &[], txid, &to, Sats::from_sat(9_000_000), faster),
            Err(WalletError::Bitcoin(_))
        ));
        // Too small a raise: refused, as on Bitcoin.
        assert!(wallet
            .bump_btc_send(&mut ltc, &[], txid, &to, Sats::from_sat(10_000_000), rate())
            .is_err());
        // As recorded: replaced, the extra fee counted at litecoin's price
        // (review of ADR 0117 #2, L-1): exactly the fee's rise at $100 a
        // coin, 1 millionth of a dollar per lit, rounded up. At bitcoin's
        // $60,000 it would be 600 times as much.
        let before = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        let bump = |wallet: &Wallet, ltc: &mut BtcWallet| {
            wallet
                .bump_btc_send(ltc, &[], txid, &to, Sats::from_sat(10_000_000), faster)
                .unwrap()
        };
        let declined = bump(&wallet, &mut ltc);
        let extra = declined.fee().to_sat() - old_fee.to_sat();
        assert!(extra > 0);
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap(),
            MicroUsd(before.0 - extra),
        );
        assert_eq!(declined.counted_at().unwrap().per_coin, 100_000_000);
        // Turned down: the count comes back exactly.
        wallet.btc_not_sent(declined).unwrap();
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap(),
            before
        );
        let bumped = bump(&wallet, &mut ltc);
        assert_eq!(bumped.amount(), Sats::from_sat(10_000_000));
        assert_eq!(bumped.to(), to);
        assert!(bumped.tx().input[0].sequence.is_rbf());
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap(),
            MicroUsd(before.0 - extra),
        );
        let new_txid = wallet.btc_sent(bumped, &mut ltc).unwrap();
        assert_ne!(new_txid, txid);
        let safety = wallet.load_safety().unwrap();
        assert!(safety.is_signed_tx(LTC, &new_txid.to_byte_array()));
        assert!(!safety.is_signed_tx(BTC, &new_txid.to_byte_array()));
    }

    /// `wallet`'s coin in `btc`, spent today from another computer: the
    /// whole coin leaves, so its history shows `spend` gone.
    fn spent_elsewhere(btc: &mut BtcWallet, spend: u64) {
        let coin = btc.transactions()[0].txid;
        let tx = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(coin, 0),
                script_sig: ScriptBuf::new(),
                sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
                witness: Default::default(),
            }],
            output: vec![TxOut {
                value: Sats::from_sat(spend),
                script_pubkey: ScriptBuf::new_op_return([1u8; 4]),
            }],
        };
        btc.record_broadcast(tx, now()).unwrap();
    }

    fn ltc_to() -> String {
        keystead_btc::ltc_address(
            &ScriptBuf::new_p2wpkh(&keystead_btc::bitcoin::WPubkeyHash::from_byte_array(
                [9; 20],
            )),
            keystead_btc::LitecoinNetwork::Regtest,
        )
        .unwrap()
    }

    fn over_limit<T: std::fmt::Debug>(r: Result<T, WalletError>) -> bool {
        matches!(
            r,
            Err(WalletError::Safety(SafetyError::OverUsdLimit { .. }))
        )
    }

    /// Review of L4, M1: the dollar limit's history floor counts every
    /// coin. Another computer with the same phrase spent this wallet's
    /// bitcoin today (seen in the Bitcoin wallet's history, never counted
    /// here): a litecoin payment that the Litecoin history alone would allow
    /// is refused once the Bitcoin wallet is passed along, sent or scheduled.
    #[test]
    fn the_dollar_limit_counts_every_coins_history() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        // The whole coin, 0.1 BTC at $60,000: $6,000, far over $1,000.
        spent_elsewhere(&mut btc, 9_990_000);
        let (mut ltc, _) = funded_ltc(&wallet, 2_000_000_000);
        wallet.observe_usd_price(LTC, 100_000_000).unwrap();
        let alone = wallet
            .prepare_btc_send(&mut ltc, &[], &ltc_to(), Sats::from_sat(10_000_000), rate())
            .unwrap();
        wallet.btc_not_sent(alone).unwrap();
        assert!(over_limit(wallet.prepare_btc_send(
            &mut ltc,
            &[&btc],
            &ltc_to(),
            Sats::from_sat(10_000_000),
            rate()
        )));
        assert!(over_limit(wallet.schedule_btc_send(
            &mut ltc,
            &[&btc],
            &ltc_to(),
            Sats::from_sat(600_000_000),
            rate()
        )));
    }

    /// The other direction: litecoin spent elsewhere today stops a bitcoin
    /// payment. Without any litecoin price that spending can't be valued,
    /// so the payment is refused rather than counting it as nothing.
    #[test]
    fn litecoin_spent_elsewhere_counts_against_bitcoin_and_needs_its_price() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        // 20 LTC, all spent elsewhere today.
        let (mut ltc, _) = funded_ltc(&wallet, 2_000_000_000);
        spent_elsewhere(&mut ltc, 1_999_990_000);
        let send = |btc: &mut BtcWallet, others: &[&BtcWallet]| {
            wallet.prepare_btc_send(btc, others, &elsewhere(), Sats::from_sat(10_000), rate())
        };
        // No litecoin price yet: refused, nothing counted.
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap();
        assert!(matches!(
            send(&mut btc, &[&ltc]),
            Err(WalletError::Safety(SafetyError::NoPrice))
        ));
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), left);
        // $100 a litecoin: $2,000 spent today, over the limit.
        wallet.observe_usd_price(LTC, 100_000_000).unwrap();
        assert!(over_limit(send(&mut btc, &[&ltc])));
        // The figure shown says the same: nothing left today.
        assert_eq!(
            wallet.usd_left_today_across(&[&btc, &ltc]).unwrap(),
            Some(MicroUsd::ZERO)
        );
        assert_eq!(
            wallet.usd_left_today_across(&[]).unwrap(),
            Some(MicroUsd::dollars(1_000))
        );
        // A second wallet of the coin being sent, with the same history,
        // counts once.
        let mut twin = BtcWallet::open_in_memory(&wallet.btc_account().unwrap()).unwrap();
        spent_elsewhere(&mut btc, 9_990_000);
        for t in btc.transactions() {
            if let Some(tx) = btc.transaction(t.txid) {
                let _ = twin.record_broadcast((*tx).clone(), now());
            }
        }
        let alone = wallet.coins_history_floor(&btc, &[]).unwrap();
        assert!(alone > MicroUsd::dollars(5_000), "{alone:?}");
        assert_eq!(wallet.coins_history_floor(&btc, &[&twin]).unwrap(), alone);
    }

    /// Review of L4, L1: no Litecoin account on mainnet, in wallet-core
    /// as well as in the app, until its switch is on (ADR 0092 #5).
    #[test]
    fn litecoin_is_refused_on_mainnet() {
        let dir = tempfile::tempdir().unwrap();
        let (wallet, _) = Wallet::create(dir.path(), Network::Mainnet, "a password", FAST).unwrap();
        let on = keystead_btc::LTC_MAINNET_ENABLED;
        assert_eq!(wallet.ltc_account().is_ok(), on);
        assert_eq!(wallet.check_swap_coin(Coin::Litecoin).is_ok(), on);
        assert!(wallet.check_swap_coin(Coin::Bitcoin).is_ok());
        assert!(wallet.btc_account().is_ok());
    }

    fn rate() -> FeeRate {
        FeeRate::from_sat_per_vb_u32(2)
    }

    fn elsewhere() -> String {
        Address::p2wsh(&ScriptBuf::new(), BitcoinNetwork::Regtest).to_string()
    }

    /// Review M3: a Bitcoin payment is counted, in dollars at the wallet's
    /// own latest price, before it is signed; a stale price still counts
    /// (ADR 0090 #12), and a refused payment is never signed.
    #[test]
    fn a_bitcoin_payment_is_counted_before_it_is_signed() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        // 0.0001 BTC at $60,000: $6, small; counted with its fee.
        let small = wallet
            .prepare_btc_send(&mut btc, &[], &elsewhere(), Sats::from_sat(10_000), rate())
            .unwrap();
        assert!(small.new_recipient());
        assert!(small.counted_at().unwrap().is_fresh());
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        assert!(left < MicroUsd::dollars(994) && left > MicroUsd::dollars(993));
        wallet.btc_not_sent(small).unwrap();
        assert_eq!(
            wallet.usd_left_today(MicroUsd::ZERO).unwrap(),
            Some(MicroUsd::dollars(1_000))
        );
        // 0.01 BTC = $600: large, to a new address, so it must wait.
        assert!(matches!(
            wallet.prepare_btc_send(
                &mut btc,
                &[],
                &elsewhere(),
                Sats::from_sat(1_000_000),
                rate()
            ),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
        // Two hours on (by the safety clock), the price is stale: a small
        // send still goes, counted at twice the last known price (Block 2
        // A1-b); a large one still waits.
        let mut state = wallet.load_safety().unwrap();
        state.observe_chain(now() + 2 * 3_600);
        wallet.save_safety(&state).unwrap();
        assert!(!wallet
            .load_safety()
            .unwrap()
            .usd_price(BTC, now() + 2 * 3_600)
            .unwrap()
            .is_fresh());
        let stale = wallet
            .prepare_btc_send(&mut btc, &[], &elsewhere(), Sats::from_sat(10_000), rate())
            .unwrap();
        // The payment carries the stale price it was counted at.
        let counted = stale.counted_at().unwrap();
        assert!(!counted.is_fresh() && counted.is_counted_double() && counted.per_coin > 0);
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        assert!(left < MicroUsd::dollars(988) && left > MicroUsd::dollars(987));
        wallet.btc_not_sent(stale).unwrap();
        // 0.002 BTC at twice $60,000: $240, large (0.01 would now be over
        // the whole daily limit, refused before the wait applies).
        assert!(matches!(
            wallet.prepare_btc_send(&mut btc, &[], &elsewhere(), Sats::from_sat(200_000), rate()),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
    }

    /// Review M4: a scheduled payment can't be made for more than was
    /// scheduled (the amount is taken from the schedule itself).
    #[test]
    fn a_scheduled_bitcoin_payment_pays_what_was_scheduled() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        let scheduled = wallet
            .schedule_btc_send(
                &mut btc,
                &[],
                &elsewhere(),
                Sats::from_sat(1_000_000),
                rate(),
            )
            .unwrap();
        assert_eq!(scheduled.amount_units, 1_000_000);
        // Not ready yet.
        assert!(wallet
            .prepare_scheduled_btc_send(&mut btc, &[], scheduled.id, rate())
            .is_err());
        // Through the safety state: more than scheduled is refused.
        let mut state = wallet.load_safety().unwrap();
        state.observe_chain(scheduled.ready_at + 1);
        let more = UsdSend {
            asset: BTC,
            address: &scheduled.address,
            amount_units: scheduled.amount_units + 1,
            fee_units: 0,
            decimals: 8,
            usd_value: None,
            confirmed_before: false,
            history_floor: MicroUsd::ZERO,
        };
        assert_eq!(
            state.usd_sign_off_scheduled(scheduled.id, &more, scheduled.ready_at + 1),
            Err(SafetyError::MoreThanScheduled)
        );
    }

    /// Review M5: a replacement must match the payment recorded, and a
    /// stored payment changed outside the wallet is not replaced.
    #[test]
    fn a_replacement_must_match_the_recorded_payment() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        let to = elsewhere();
        let sent = wallet
            .prepare_btc_send(&mut btc, &[], &to, Sats::from_sat(20_000), rate())
            .unwrap();
        let txid = wallet.btc_sent(sent, &mut btc).unwrap();
        let faster = FeeRate::from_sat_per_vb_u32(5);
        // The record says another amount (as if btc.db had been edited to
        // show a different payment): refused.
        assert!(matches!(
            wallet.bump_btc_send(&mut btc, &[], txid, &to, Sats::from_sat(25_000), faster),
            Err(WalletError::Bitcoin(_))
        ));
        let other =
            Address::p2wsh(&ScriptBuf::from_bytes(vec![1]), BitcoinNetwork::Regtest).to_string();
        assert!(matches!(
            wallet.bump_btc_send(&mut btc, &[], txid, &other, Sats::from_sat(20_000), faster),
            Err(WalletError::Bitcoin(_))
        ));
        // As recorded: replaced, and the extra fee counted.
        let before = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        let bumped = wallet
            .bump_btc_send(&mut btc, &[], txid, &to, Sats::from_sat(20_000), faster)
            .unwrap();
        assert_eq!(bumped.amount(), Sats::from_sat(20_000));
        assert!(wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap() < before);
    }

    /// Review M6 and M5 for contracts: a claim needs a confirmed funding of
    /// exactly the agreed amount, and pays this wallet; a bump of a spend
    /// paying anyone else is refused. Claims count against nothing.
    #[test]
    fn a_claim_needs_the_agreed_funding_and_pays_this_wallet() {
        let (_dir, wallet, mut btc) = funded(10_000_000);
        let n = 4;
        let their = crate::keys::SecretKey::from_bytes(&[9; 32]).unwrap();
        let secret = [5u8; 32];
        let note = SwapNote {
            role: SwapRole::Taker,
            their_coin: NoteCoin::Btc,
            their_key: their.public_key(),
            hash: crate::swap::secret_hash(&secret),
            our_timeout: 500,
            their_timeout: 300,
            their_amount: 50_000,
        };
        let theirs = wallet.swap_htlc(n, &note, false).unwrap();
        let mut watch = HtlcWatchList::new(BitcoinNetwork::Regtest);
        watch
            .watch(theirs.clone(), btc.checkpoint_at_or_below(0))
            .unwrap();
        // Not funded yet.
        assert!(wallet
            .btc_swap_claim(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(50_000),
                1,
                &secret,
                rate()
            )
            .is_err());
        let funding = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([7; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Sats::from_sat(49_999),
                script_pubkey: theirs.script_pubkey(),
            }],
        };
        let id = watch.get(&theirs).unwrap().id();
        let up = keystead_btc::testing::blocks(btc.checkpoint_at_or_below(0), 3, vec![funding], 2);
        watch.apply_update(id, up).unwrap();
        // One satoshi short: refused.
        assert!(wallet
            .btc_swap_claim(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(50_000),
                1,
                &secret,
                rate()
            )
            .is_err());
        // As agreed, but not deep enough.
        assert!(wallet
            .btc_swap_claim(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(49_999),
                3,
                &secret,
                rate()
            )
            .is_err());
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap();
        let claim = wallet
            .btc_swap_claim(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(49_999),
                2,
                &secret,
                rate(),
            )
            .unwrap();
        assert!(btc.is_own_script(&claim.output[0].script_pubkey));
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), left);
        // A bump keeps paying this wallet; one of a spend that pays someone
        // else is refused.
        let bumped = wallet
            .btc_swap_bump(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(49_999),
                &claim,
                Some(&secret),
                FeeRate::from_sat_per_vb_u32(5),
            )
            .unwrap();
        assert_eq!(
            bumped.output[0].script_pubkey,
            claim.output[0].script_pubkey
        );
        let mut stolen = claim.clone();
        stolen.output[0].script_pubkey =
            ScriptBuf::new_p2wsh(&keystead_btc::bitcoin::WScriptHash::all_zeros());
        assert!(wallet
            .btc_swap_bump(
                &mut btc,
                &watch,
                n,
                &theirs,
                Sats::from_sat(49_999),
                &stolen,
                Some(&secret),
                FeeRate::from_sat_per_vb_u32(5),
            )
            .is_err());
    }

    /// ADR 0090 #4 on Bitcoin, review H1: a lock's note brings the swap
    /// back from the phrase, with the counterparty amount, and marks the
    /// counter used; the same counter can't lock again.
    #[test]
    fn a_bitcoin_lock_comes_back_from_its_note() {
        let (dir, wallet, mut btc) = funded(10_000_000);
        let n = wallet.next_swap_counter().unwrap();
        wallet.use_swap_counter(n).unwrap();
        let their = crate::keys::SecretKey::from_bytes(&[9; 32]).unwrap();
        let note = SwapNote {
            role: SwapRole::Maker,
            their_coin: NoteCoin::Btc,
            their_key: their.public_key(),
            hash: wallet.swap_hash(n),
            our_timeout: 600,
            their_timeout: 300,
            their_amount: 123_456,
        };
        let lock = wallet
            .prepare_btc_swap_lock(&mut btc, &[], n, &note, Sats::from_sat(30_000), rate())
            .unwrap();
        wallet.btc_sent(lock, &mut btc).unwrap();
        // The counter can't lock twice.
        assert!(matches!(
            wallet.prepare_btc_swap_lock(&mut btc, &[], n, &note, Sats::from_sat(30_000), rate()),
            Err(WalletError::Swap(_))
        ));
        let found = wallet.btc_recovered_swaps(&btc).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].counter, found[0].note), (n, note));
        assert_eq!(found[0].amount, Sats::from_sat(30_000));
        assert_eq!(
            found[0].htlc.script_pubkey(),
            wallet.swap_htlc(n, &note, true).unwrap().script_pubkey()
        );
        drop(dir);
    }

    /// One swap key per counter, whatever the chain: the key the wallet
    /// publishes for swap `n` (and the KSTD lock uses) is the key in its
    /// Bitcoin contract and in its Litecoin one. The two contracts are the
    /// same script; only their chains differ.
    #[test]
    fn a_swaps_key_is_the_same_on_bitcoin_and_litecoin() {
        let (_dir, wallet, _) = funded(10_000_000);
        let their = crate::keys::SecretKey::from_bytes(&[9; 32]).unwrap();
        for n in [0, 1, 7, 1_000] {
            let (_, key) = wallet.swap_btc_key(n).unwrap();
            assert_eq!(key.serialize(), wallet.swap_public_key(n).unwrap());
            let note = SwapNote {
                role: SwapRole::Maker,
                their_coin: NoteCoin::Btc,
                their_key: their.public_key(),
                hash: wallet.swap_hash(n),
                our_timeout: 600,
                their_timeout: 300,
                their_amount: 1,
            };
            let btc = wallet.swap_htlc(n, &note, true).unwrap();
            let ltc = wallet.ltc_swap_htlc(n, &note, true).unwrap();
            assert_eq!(btc.params(), ltc.params());
            assert_eq!(ltc.params().refund, key);
            assert_eq!(btc.script_pubkey(), ltc.script_pubkey());
            let theirs = wallet.ltc_swap_htlc(n, &note, false).unwrap();
            assert_eq!(theirs.params().claim, key);
        }
    }

    /// Litecoin swaps (KSTD<->LTC as KSTD<->BTC): the lock is a Litecoin
    /// send to the contract's Litecoin address with its note, counted at
    /// litecoin's price; its note brings it back from the phrase; a claim
    /// of the other side's Litecoin contract pays this Litecoin wallet, and
    /// only through a Litecoin watch list. A coin lock's note must name the
    /// KSTD lock as its other side (coin bits 0).
    #[test]
    fn a_litecoin_swap_locks_comes_back_and_claims_on_litecoin() {
        let (_dir, wallet, btc) = funded(10_000_000);
        let (mut ltc, _) = funded_ltc(&wallet, 2_000_000_000);
        wallet.observe_usd_price(LTC, 100_000_000).unwrap();
        let n = wallet.next_swap_counter().unwrap();
        wallet.use_swap_counter(n).unwrap();
        let their = crate::keys::SecretKey::from_bytes(&[9; 32]).unwrap();
        let note = SwapNote {
            role: SwapRole::Maker,
            their_coin: NoteCoin::Btc,
            their_key: their.public_key(),
            hash: wallet.swap_hash(n),
            our_timeout: 600,
            their_timeout: 300,
            their_amount: 123_456,
        };
        let wrong = SwapNote {
            their_coin: NoteCoin::Ltc,
            ..note
        };
        assert!(matches!(
            wallet.prepare_btc_swap_lock(&mut ltc, &[&btc], n, &wrong, Sats::from_sat(1), rate()),
            Err(WalletError::Swap(_))
        ));
        let lock = wallet
            .prepare_btc_swap_lock(
                &mut ltc,
                &[&btc],
                n,
                &note,
                Sats::from_sat(30_000_000),
                rate(),
            )
            .unwrap();
        // To the Litecoin address of the Litecoin contract.
        assert!(lock.to().starts_with("rltc1"), "{}", lock.to());
        let htlc = wallet.ltc_swap_htlc(n, &note, true).unwrap();
        assert!(lock
            .tx()
            .output
            .iter()
            .any(|o| o.script_pubkey == htlc.script_pubkey()));
        let txid = wallet.btc_sent(lock, &mut ltc).unwrap();
        assert!(wallet
            .load_safety()
            .unwrap()
            .is_signed_tx(LTC, &txid.to_byte_array()));
        let found = wallet.btc_recovered_swaps(&ltc).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].counter, found[0].note), (n, note));
        assert_eq!(found[0].amount, Sats::from_sat(30_000_000));
        assert_eq!(found[0].htlc.script_pubkey(), htlc.script_pubkey());

        // The other side's Litecoin contract, funded and 12 deep.
        let m = 9;
        let secret = [5u8; 32];
        let taker = SwapNote {
            role: SwapRole::Taker,
            hash: crate::swap::secret_hash(&secret),
            ..note
        };
        let theirs = wallet.ltc_swap_htlc(m, &taker, false).unwrap();
        let mut watch = HtlcWatchList::for_wallet(&ltc);
        watch
            .watch(theirs.clone(), ltc.checkpoint_at_or_below(0))
            .unwrap();
        let funding = Transaction {
            version: transaction::Version::TWO,
            lock_time: absolute::LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint::new(Txid::from_byte_array([7; 32]), 0),
                ..Default::default()
            }],
            output: vec![TxOut {
                value: Sats::from_sat(50_000),
                script_pubkey: theirs.script_pubkey(),
            }],
        };
        let id = watch.get(&theirs).unwrap().id();
        let up = keystead_btc::testing::blocks(ltc.checkpoint_at_or_below(0), 13, vec![funding], 2);
        watch.apply_update(id, up).unwrap();
        let claim = |ltc: &mut BtcWallet, watch: &HtlcWatchList, depth| {
            wallet.btc_swap_claim(
                ltc,
                watch,
                m,
                &theirs,
                Sats::from_sat(50_000),
                depth,
                &secret,
                rate(),
            )
        };
        // 12 deep: a claim at Litecoin's depth goes, one deeper doesn't.
        assert!(claim(&mut ltc, &watch, LTC_SWAP_DEPTH + 1).is_err());
        let tx = claim(&mut ltc, &watch, LTC_SWAP_DEPTH).unwrap();
        assert!(ltc.is_own_script(&tx.output[0].script_pubkey));
        // Never into the Bitcoin wallet, nor through a Bitcoin watch list.
        let (_d2, _w2, mut other_btc) = funded(10_000_000);
        assert!(claim(&mut other_btc, &watch, 1).is_err());
        let btc_list = HtlcWatchList::new(BitcoinNetwork::Regtest);
        assert!(claim(&mut ltc, &btc_list, 1).is_err());
        // The claim can be bumped, still paying this Litecoin wallet.
        let bumped = wallet
            .btc_swap_bump(
                &mut ltc,
                &watch,
                m,
                &theirs,
                Sats::from_sat(50_000),
                &tx,
                Some(&secret),
                FeeRate::from_sat_per_vb_u32(5),
            )
            .unwrap();
        assert_eq!(bumped.output[0].script_pubkey, tx.output[0].script_pubkey);
    }
}
