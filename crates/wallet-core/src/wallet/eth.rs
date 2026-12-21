//! Ethereum through the wallet (ADR 0098; phase 8, stages 1 and 3): the
//! first account's address, which holds both ETH and USDC, and its
//! payments. Spending safety lives here, as for Bitcoin and SOL: a payment
//! is counted against the one dollar limit before anything is signed, and
//! a large one to a new address waits 24 hours. A signature is made only
//! for a payment signed off here ([`PreparedEthSend`] can't be made
//! elsewhere), only once, after the user's approval; the seed never leaves
//! this crate.
//!
//! How each is counted in dollars:
//! - ETH in gwei (9 decimals), so a `u64` holds any real amount; payments
//!   go to whole gwei, so a scheduled one is made for exactly its amount.
//!   Counted with the most its fee can be.
//! - USDC at its own price, never below $1 (ADR 0098 #7: a depeg never
//!   loosens the limit). Its fee is ETH: counted in dollars at ETH's price
//!   and added, a millionth of a dollar per USDC unit.
//!
//! What this wallet can't know, it doesn't claim: balances come from
//! servers (the caller passes what two agreed on, with the wallet's own
//! payments not final yet), and ETH has no history here, so no address
//! counts as paid before.

use keystead_btc::{BtcWallet, HighFee};
use keystead_eth::{
    chain_for, fee_limit, parse_address, Asset, Balances, EthAddress, EthChain, EthKey, Fees,
    OwnSend, Payment, SignedTx, Wei, HIGH_FEE_FLOOR,
};

use super::{now, Wallet, WalletError};
use crate::safety::{
    EthMined, EthPending, EthSent, EthSentVersion, SafetyError, UsdPrice, UsdScheduledSend,
    UsdSend, MAX_ETH_PENDING, MAX_ETH_REPLACEMENTS,
};

/// The dollar bucket's names (ADR 0098: one wallet-wide limit).
pub const ETH: &str = "ETH";
pub const USDC: &str = crate::safety::USDC_ASSET;
/// ETH is counted in gwei.
const ETH_COUNTED_DECIMALS: u32 = 9;
const WEI_PER_GWEI: u128 = 1_000_000_000;
const USDC_DECIMALS: u32 = 6;
/// USDC is never counted below $1, in millionths of a dollar.
pub const USDC_FLOOR_MICRO: u64 = crate::safety::USDC_FLOOR_MICRO;

fn eth_err(e: impl std::fmt::Display) -> WalletError {
    WalletError::Eth(e.to_string())
}

/// What the caller knows of the account just now: the balances two
/// servers agreed on, and whether the recipient holds code. The wallet's
/// own payments not final yet are kept here, in the safety file (review of
/// stage 3, M2), and taken off by the wallet itself.
#[derive(Clone, Copy, Debug)]
pub struct EthAccount<'a> {
    pub balances: &'a Balances,
    pub recipient_is_contract: bool,
}

/// An ETH or USDC payment signed off (counted against the dollar limit),
/// not yet signed or sent. Sign it with [`Wallet::sign_eth_send`] just
/// before sending, then hand it to [`Wallet::eth_sent`] or give it back
/// with [`Wallet::eth_not_sent`].
pub struct PreparedEthSend {
    chain: EthChain,
    payment: Payment,
    fees: Fees,
    spend_id: u64,
    scheduled: Option<UsdScheduledSend>,
    counted_at: Option<UsdPrice>,
    /// Signed already: one sign-off, one payment.
    signed: bool,
}

impl std::fmt::Debug for PreparedEthSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedEthSend")
            .field("asset", &self.payment.asset())
            .field("amount", &self.payment.amount())
            .finish_non_exhaustive()
    }
}

impl PreparedEthSend {
    pub fn asset(&self) -> Asset {
        self.payment.asset()
    }
    pub fn to(&self) -> EthAddress {
        self.payment.to()
    }
    /// Wei for ETH, USDC units for USDC.
    pub fn amount(&self) -> u128 {
        self.payment.amount()
    }
    /// The most the fee can be, in wei.
    pub fn max_fee(&self) -> Wei {
        self.payment.max_fee(&self.fees)
    }
    pub fn fees(&self) -> Fees {
        self.fees
    }
    /// Always true for now: ETH has no history here to know otherwise.
    pub fn new_recipient(&self) -> bool {
        true
    }
    /// The price the payment was counted at.
    pub fn counted_at(&self) -> Option<UsdPrice> {
        self.counted_at
    }
    /// The scheduled payment it makes, if it was one.
    pub fn scheduled_id(&self) -> Option<u64> {
        self.scheduled.as_ref().map(|s| s.id)
    }
}

/// How a payment is signed off.
enum EthSignOff {
    New,
    /// The scheduled payment `id`, whose wait is over.
    Scheduled(u64),
}

/// One payment's terms, as the caller asks for it.
#[derive(Clone, Copy, Debug)]
pub struct EthSendRequest<'a> {
    pub asset: Asset,
    pub to: &'a str,
    /// Wei for ETH (whole gwei), USDC units for USDC.
    pub amount: u128,
    pub fees: Fees,
    /// `Allow` only for a high fee the user confirmed in large type.
    pub high_fee: HighFee,
}

impl Wallet {
    /// The address of MetaMask's first account, `m/44'/60'/0'/0/0`, holding
    /// no private key. Refused on mainnet until ETH's review (ADR 0098 #3).
    pub fn eth_address(&self) -> Result<EthAddress, WalletError> {
        self.eth_chain()?;
        // The key is wiped when dropped, at the end of the closure.
        self.root
            .with_seed(|seed| EthKey::from_seed(seed).map(|key| key.address()))
            .map_err(eth_err)
    }

    fn eth_chain(&self) -> Result<EthChain, WalletError> {
        chain_for(self.params.network).map_err(eth_err)
    }

    /// Plans a payment and signs it off: refused when it and its most
    /// possible fee are more than can be spent now, and counted against
    /// the dollar limit. A large one to a new address is refused with
    /// [`SafetyError::NeedsWait`]: schedule it with
    /// [`Self::schedule_eth_send`]. `others`: the user's Bitcoin and
    /// Litecoin wallets, for the limit's history floor.
    pub fn prepare_eth_send(
        &self,
        request: &EthSendRequest<'_>,
        account: &EthAccount<'_>,
        others: &[&BtcWallet],
    ) -> Result<PreparedEthSend, WalletError> {
        self.sign_off_eth(request, account, others, EthSignOff::New)
    }

    /// Schedules a payment to wait out 24 hours: nothing signed, its value
    /// (with the most its fee can be) held against the dollar limit.
    pub fn schedule_eth_send(
        &self,
        request: &EthSendRequest<'_>,
        account: &EthAccount<'_>,
        others: &[&BtcWallet],
    ) -> Result<UsdScheduledSend, WalletError> {
        let payment = self.plan_eth(request, account)?;
        let to_text = payment.to().to_string();
        let send = self.eth_usd_send(&payment, &request.fees, &to_text, others)?;
        self.usd_schedule(&send)
    }

    /// Makes the scheduled payment `id` once its wait is over, for exactly
    /// the address, the asset and at most the amount scheduled, with fees
    /// as they are now.
    pub fn prepare_scheduled_eth_send(
        &self,
        id: u64,
        fees: Fees,
        high_fee: HighFee,
        account: &EthAccount<'_>,
        others: &[&BtcWallet],
    ) -> Result<PreparedEthSend, WalletError> {
        let scheduled = self
            .load_safety()?
            .usd
            .scheduled
            .iter()
            .find(|s| s.id == id && (s.asset == ETH || s.asset == USDC))
            .cloned()
            .ok_or(SafetyError::NoSuchScheduled)?;
        let (asset, amount) = if scheduled.asset == ETH {
            (
                Asset::Eth,
                u128::from(scheduled.amount_units) * WEI_PER_GWEI,
            )
        } else {
            (Asset::Usdc, u128::from(scheduled.amount_units))
        };
        let request = EthSendRequest {
            asset,
            to: &scheduled.address,
            amount,
            fees,
            high_fee,
        };
        self.sign_off_eth(&request, account, others, EthSignOff::Scheduled(id))
    }

    /// Signs `prepared` with the first account's key, at the next nonce
    /// after every payment the servers show and every one of this wallet's
    /// own not final yet. Checked again against `account` as it is now.
    /// Only a payment signed off here can be signed, and only once; it is
    /// kept in the safety file before it is returned, so a restart never
    /// reuses its nonce and its amount stays off the spendable balance
    /// until it is final.
    pub fn sign_eth_send(
        &self,
        prepared: &mut PreparedEthSend,
        account: &EthAccount<'_>,
    ) -> Result<SignedTx, WalletError> {
        let chain = self.eth_chain()?;
        if chain != prepared.chain {
            return Err(eth_err("this payment was planned for another network"));
        }
        if prepared.signed {
            return Err(eth_err(
                "this payment was already signed; review it again to make another",
            ));
        }
        if prepared.payment.asset() == Asset::Eth && account.recipient_is_contract {
            return Err(eth_err(CONTRACT_REFUSAL));
        }
        let mut safety = self.load_safety()?;
        safety.usd.forget_final_eth(account.balances.nonce);
        let own = own_sends(safety.usd.eth_pending());
        if own.len() >= MAX_ETH_PENDING {
            return Err(eth_err(TOO_MANY_WAITING));
        }
        check_room(&prepared.payment, &prepared.fees, account, &own)?;
        let nonce = account.balances.next_nonce(&own);
        let tx = prepared.payment.transaction(chain, nonce, &prepared.fees);
        let signed = self.root.with_seed(|seed| {
            EthKey::from_seed(seed)
                .map_err(eth_err)
                .and_then(|key| tx.sign(&key).map_err(eth_err))
        })?;
        let kept = safety.usd.keep_eth_pending(EthPending {
            nonce,
            hash: signed.hash,
            eth_out: prepared.payment.eth_out(&prepared.fees).0,
            usdc_out: prepared.payment.usdc_out().0,
            raw: signed.bytes.clone(),
            signed_at: now(),
            asset: prepared.payment.asset().ticker().into(),
            recipient: *prepared.payment.to().as_bytes(),
            amount: prepared.payment.amount(),
            gas_limit: prepared.payment.gas_limit(),
            max_fee_per_gas: prepared.fees.max_fee_per_gas(),
            tip: prepared.fees.max_priority_fee_per_gas(),
            cancelled: false,
            replaced: Vec::new(),
        });
        if !kept {
            return Err(eth_err(TOO_MANY_WAITING));
        }
        // Its history row, kept in the same save: a payment signed is
        // listed, whatever the servers say about it next.
        safety.usd.keep_eth_sent(EthSent {
            nonce,
            asset: prepared.payment.asset().ticker().into(),
            recipient: *prepared.payment.to().as_bytes(),
            amount: prepared.payment.amount(),
            signed_at: now(),
            versions: vec![EthSentVersion {
                hash: signed.hash,
                cancel: false,
                max_fee: prepared.payment.max_fee(&prepared.fees).0,
            }],
            mined: None,
            dropped: false,
            taken_over: false,
        });
        self.save_safety(&safety)?;
        prepared.signed = true;
        Ok(signed)
    }

    /// This wallet's ETH and USDC payments not yet known final, as they
    /// come off the spendable amounts ([`Balances::spendable_eth_after`]).
    pub fn eth_own_sends(&self) -> Result<Vec<OwnSend>, WalletError> {
        Ok(own_sends(self.load_safety()?.usd.eth_pending()))
    }

    /// The signed bytes of every payment not yet known final, with when
    /// each was signed, oldest nonce first: the app hands them out again
    /// until they are, so one no server kept still goes out before the
    /// next.
    pub fn eth_waiting(&self) -> Result<Vec<(SignedTx, u64)>, WalletError> {
        let mut waiting: Vec<(SignedTx, u64)> = self
            .load_safety()?
            .usd
            .eth_pending()
            .iter()
            .map(|p| {
                (
                    SignedTx {
                        bytes: p.raw.clone(),
                        hash: p.hash,
                        nonce: p.nonce,
                    },
                    p.signed_at,
                )
            })
            .collect();
        waiting.sort_by_key(|(t, _)| t.nonce);
        Ok(waiting)
    }

    /// Forgets the payment `hash`, which the servers agree they don't have,
    /// waiting or in a block, long after it was signed (the app checks;
    /// review of stage 4, H1): it no longer holds its nonce or its amount.
    /// Its dollar count stays, as for any payment that may be out. Never
    /// called when a sending merely failed: a server that timed out may
    /// have passed it on.
    pub fn eth_forget_unsent(&self, hash: &[u8; 32]) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        safety.usd.forget_eth(hash);
        if let Some(sent) = safety.usd.eth_sent_mut(hash) {
            sent.dropped = true;
        }
        self.save_safety(&safety)
    }

    /// This wallet's ETH and USDC payments for the history, newest first:
    /// every one signed here and still remembered, final or not.
    pub fn eth_sent_payments(&self) -> Result<Vec<EthSent>, WalletError> {
        let mut list = self.load_safety()?.usd.eth_sent().to_vec();
        list.reverse();
        Ok(list)
    }

    /// The version `hash` of a payment was mined at `block`, costing `fee`
    /// wei, as servers agreed once its nonce was final. Refused for a hash
    /// this wallet didn't sign, or a fee above what that version offered
    /// (no honest receipt says so). Whether anything changed comes back.
    pub fn eth_sent_mined(
        &self,
        hash: &[u8; 32],
        block: u64,
        fee: u128,
        success: bool,
    ) -> Result<bool, WalletError> {
        let mut safety = self.load_safety()?;
        let Some(sent) = safety.usd.eth_sent_mut(hash) else {
            return Err(eth_err("that isn't a payment of this wallet's"));
        };
        let offered = sent
            .versions
            .iter()
            .find(|v| &v.hash == hash)
            .map_or(0, |v| v.max_fee);
        if fee > offered {
            return Err(eth_err("that fee is more than the payment offered"));
        }
        let mined = Some(EthMined {
            hash: *hash,
            block,
            fee,
            success,
        });
        if sent.mined == mined {
            return Ok(false);
        }
        sent.mined = mined;
        sent.dropped = false;
        sent.taken_over = false;
        self.save_safety(&safety)?;
        Ok(true)
    }

    /// The payment `hash` (any of its versions) had its nonce made final
    /// by another transaction: servers agree none of its versions was
    /// mined.
    pub fn eth_sent_taken_over(&self, hash: &[u8; 32]) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        match safety.usd.eth_sent_mut(hash) {
            Some(sent) if sent.mined.is_none() && !sent.taken_over => {
                sent.taken_over = true;
                self.save_safety(&safety)
            }
            Some(_) => Ok(()),
            None => Err(eth_err("that isn't a payment of this wallet's")),
        }
    }

    /// Forgets the payments the finalized block of `balances` counts.
    pub fn eth_forget_final(&self, balances: &Balances) -> Result<(), WalletError> {
        let mut safety = self.load_safety()?;
        let before = safety.usd.eth_pending().len();
        safety.usd.forget_final_eth(balances.nonce);
        if safety.usd.eth_pending().len() != before {
            self.save_safety(&safety)?;
        }
        Ok(())
    }

    /// A prepared payment went out: the dollar bucket marks it paid.
    pub fn eth_sent(&self, prepared: PreparedEthSend) -> Result<(), WalletError> {
        self.usd_mark_paid(prepared.spend_id)
    }

    /// A signed payment was handed to the servers but none confirmed
    /// taking it: it may still have gone out, so its count stays until it
    /// ages out, and it isn't given back (as SOL's).
    pub fn eth_maybe_sent(&self, prepared: PreparedEthSend) {
        drop(prepared);
    }

    /// A prepared payment never went out: its count is given back (a
    /// scheduled one goes back on the schedule). Refused for one that was
    /// signed: it may be out (use [`Self::eth_maybe_sent`]).
    pub fn eth_not_sent(&self, prepared: PreparedEthSend) -> Result<(), WalletError> {
        if prepared.signed {
            return Err(eth_err("a signed payment may be out; its count stays"));
        }
        match prepared.scheduled {
            Some(held) => self.usd_restore_scheduled(held, prepared.spend_id),
            None => self.usd_release(prepared.spend_id),
        }
    }

    /// The payment, checked: this network, an Ethereum address that isn't
    /// ours or a contract (for ETH), above zero, whole gwei for ETH, a fee
    /// that isn't too high, and within what can be spent with its fee.
    fn plan_eth(
        &self,
        request: &EthSendRequest<'_>,
        account: &EthAccount<'_>,
    ) -> Result<Payment, WalletError> {
        let chain = self.eth_chain()?;
        let to = parse_address(request.to.trim()).map_err(eth_err)?.address;
        if to == self.eth_address()? {
            return Err(eth_err("that is this wallet's own Ethereum address"));
        }
        // Precompiles and other system addresses sit at the bottom of the
        // address space and hold no code: money sent there is lost (review
        // of stage 3, L6).
        if to.as_bytes()[..18].iter().all(|&b| b == 0) {
            return Err(eth_err(
                "that is one of Ethereum's system addresses: money sent there is lost",
            ));
        }
        if request.asset == Asset::Eth {
            if !request.amount.is_multiple_of(WEI_PER_GWEI) {
                return Err(eth_err("ETH amounts go to 9 decimal places (whole gwei)"));
            }
            if account.recipient_is_contract {
                return Err(eth_err(CONTRACT_REFUSAL));
            }
        }
        let payment = Payment::new(chain, request.asset, to, request.amount).map_err(eth_err)?;
        if request.high_fee == HighFee::Refuse {
            let fee = payment.max_fee(&request.fees);
            let limit = match request.asset {
                Asset::Eth => fee_limit(Wei(request.amount)),
                Asset::Usdc => self.usdc_fee_limit(request.amount)?,
            };
            if fee > limit {
                return Err(eth_err(format!(
                    "the fee could be up to {}, more than this payment should cost (at most {}); \
                     choose a lower fee or confirm this one",
                    eth_amount(fee.0),
                    eth_amount(limit.0)
                )));
            }
        }
        let own = self.eth_own_sends()?;
        check_room(&payment, &request.fees, account, &own)?;
        Ok(payment)
    }

    /// A USDC payment's fee may be up to [`HIGH_FEE_FLOOR`], and never more
    /// in dollars (at ETH's counted price) than the USDC sent at $1. With
    /// no ETH price yet, the floor alone: the sign-off needs that price
    /// anyway and refuses without it.
    fn usdc_fee_limit(&self, units: u128) -> Result<Wei, WalletError> {
        let Some(price) = self.load_safety()?.usd_price(ETH, now()) else {
            return Ok(HIGH_FEE_FLOOR);
        };
        let per_eth = u128::from(price.counted_per_coin().max(1));
        // units are millionths of a dollar at $1; wei = micro × 1e18 / per_eth.
        let at_amount = units
            .saturating_mul(1_000_000_000_000_000_000)
            .div_euclid(per_eth);
        Ok(Wei(HIGH_FEE_FLOOR.0.min(at_amount)))
    }

    fn eth_usd_send<'a>(
        &self,
        payment: &Payment,
        fees: &Fees,
        to_text: &'a str,
        others: &[&BtcWallet],
    ) -> Result<UsdSend<'a>, WalletError> {
        let fee = payment.max_fee(fees).0;
        let (asset, amount_units, fee_units, decimals) = match payment.asset() {
            Asset::Eth => (
                ETH,
                gwei_up(payment.amount()),
                gwei_up(fee),
                ETH_COUNTED_DECIMALS,
            ),
            Asset::Usdc => {
                // The fee in dollars at ETH's counted price, as USDC units
                // (a millionth of a dollar each): never less than it costs,
                // since USDC is counted at $1 or more.
                let per_eth = self
                    .load_safety()?
                    .usd_price(ETH, now())
                    .ok_or(SafetyError::NoPrice)?
                    .counted_per_coin();
                let micro = fee
                    .checked_mul(u128::from(per_eth))
                    .map_or(u128::MAX, |p| p.div_ceil(1_000_000_000_000_000_000));
                (
                    USDC,
                    payment.usdc_out().0,
                    u64::try_from(micro).unwrap_or(u64::MAX),
                    USDC_DECIMALS,
                )
            }
        };
        Ok(UsdSend {
            asset,
            address: to_text,
            amount_units,
            fee_units,
            decimals,
            usd_value: None,
            // No ETH history here: never known from it.
            confirmed_before: false,
            history_floor: self.wallets_history_floor(others)?,
        })
    }

    fn sign_off_eth(
        &self,
        request: &EthSendRequest<'_>,
        account: &EthAccount<'_>,
        others: &[&BtcWallet],
        how: EthSignOff,
    ) -> Result<PreparedEthSend, WalletError> {
        let chain = self.eth_chain()?;
        let payment = self.plan_eth(request, account)?;
        let to_text = payment.to().to_string();
        let send = self.eth_usd_send(&payment, &request.fees, &to_text, others)?;
        let counted_at = self
            .load_safety()
            .ok()
            .and_then(|s| s.usd_price(send.asset, now()));
        let (spend_id, scheduled) = match how {
            EthSignOff::New => (self.usd_sign_off(&send)?, None),
            EthSignOff::Scheduled(id) => {
                let (held, spend) = self.usd_sign_off_scheduled(id, &send)?;
                (spend, Some(held))
            }
        };
        Ok(PreparedEthSend {
            chain,
            payment,
            fees: request.fees,
            spend_id,
            scheduled,
            counted_at,
            signed: false,
        })
    }
}

/// Speeding up or cancelling a payment not yet final (stage 4b; review of
/// stage 4, M-a): a new transaction at the same nonce, offering more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EthReplace {
    /// The same payment, at a higher fee.
    SpeedUp,
    /// 0 ETH to this wallet's own address instead, at a higher fee: if it
    /// is mined first, the payment never happens.
    Cancel,
}

/// A replacement offers at least this much more than the one it
/// replaces, in percent, on both its fee and its tip (nodes take one
/// offering 10% more; as BTC's bumps, 25%).
pub const REPLACE_PERCENT: u128 = 125;

/// A replacement signed off (its extra fee counted against the dollar
/// limit), not yet signed. Sign it with [`Wallet::sign_eth_replace`].
pub struct PreparedEthReplace {
    chain: EthChain,
    kind: EthReplace,
    /// The waiting payment it replaces.
    replaces: [u8; 32],
    tx: keystead_eth::Eip1559,
    /// The most that can leave with it: its amount (a sped-up ETH payment)
    /// and its most possible fee.
    eth_out: Wei,
    extra_fee: Wei,
    spend_id: u64,
    signed: bool,
}

impl std::fmt::Debug for PreparedEthReplace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedEthReplace")
            .field("kind", &self.kind)
            .field("nonce", &self.tx.nonce)
            .finish_non_exhaustive()
    }
}

impl PreparedEthReplace {
    pub fn kind(&self) -> EthReplace {
        self.kind
    }
    pub fn replaces(&self) -> [u8; 32] {
        self.replaces
    }
    pub fn nonce(&self) -> u64 {
        self.tx.nonce
    }
    /// The most the new fee can be, in wei.
    pub fn max_fee(&self) -> Wei {
        Wei(u128::from(self.tx.gas_limit).saturating_mul(self.tx.max_fee_per_gas))
    }
    /// What it adds against the dollar limit, in wei: the fee above the
    /// old one for a speed-up, the whole fee for a cancel.
    pub fn extra_fee(&self) -> Wei {
        self.extra_fee
    }
    pub fn fees(&self) -> (u128, u128) {
        (self.tx.max_fee_per_gas, self.tx.max_priority_fee_per_gas)
    }
}

impl Wallet {
    /// This wallet's ETH and USDC payments not yet known final, as kept.
    pub fn eth_pending_list(&self) -> Result<Vec<EthPending>, WalletError> {
        let mut list = self.load_safety()?.usd.eth_pending().to_vec();
        list.sort_by_key(|p| p.nonce);
        Ok(list)
    }

    /// Plans a replacement of the waiting payment `hash` and signs off its
    /// extra fee: offering the network's going rate (`going`) or 25% more
    /// than before, whichever is higher. Refused when the payment is final
    /// already, the higher fee doesn't fit what can be spent, or it is
    /// too high (unless `high_fee` allows it). A cancel of a payment
    /// cancelled already offers more again; a speed-up of one speeds up
    /// its cancel.
    pub fn prepare_eth_replace(
        &self,
        hash: &[u8; 32],
        kind: EthReplace,
        going: Fees,
        high_fee: HighFee,
        account: &EthAccount<'_>,
        others: &[&BtcWallet],
    ) -> Result<PreparedEthReplace, WalletError> {
        let chain = self.eth_chain()?;
        let mine = self.eth_address()?;
        let pending = self.eth_pending_list()?;
        let old = pending
            .iter()
            .find(|p| &p.hash == hash)
            .ok_or_else(|| eth_err("that payment isn't waiting any more"))?;
        if old.nonce < account.balances.nonce {
            return Err(eth_err("that payment is already final"));
        }
        // In a block at the newest heads already (it, or another at its
        // nonce): a replacement would only be refused (review of 4b, L3).
        if account.balances.nonce_high.is_some_and(|n| n > old.nonce) {
            return Err(eth_err(
                "that payment is already in a block; it will be final in a few minutes",
            ));
        }
        if old.replaced.len() >= MAX_ETH_REPLACEMENTS {
            return Err(eth_err(
                "that payment has been replaced too many times already",
            ));
        }
        if old.gas_limit == 0 {
            return Err(eth_err(
                "that payment was made by an older version of the wallet and can't be replaced",
            ));
        }
        // 25% more, or the going rate, capped at the highest fee allowed;
        // nodes need at least 10% more on both (review of 4b, L1).
        let raise = |n: u128| n.saturating_mul(REPLACE_PERCENT) / 100 + 1;
        let max = going
            .max_fee_per_gas()
            .max(raise(old.max_fee_per_gas))
            .min(keystead_eth::MAX_FEE_PER_GAS);
        let tip = going
            .max_priority_fee_per_gas()
            .max(raise(old.tip))
            .min(max);
        let enough = |new: u128, old: u128| new > old.saturating_mul(110) / 100;
        if !enough(max, old.max_fee_per_gas) || !enough(tip, old.tip) {
            return Err(eth_err(
                "that payment already offers close to the highest fee allowed, so it can't be \
                 sped up or cancelled; it will go through once the network's fees come down",
            ));
        }
        let fees = Fees::new(max, tip).map_err(eth_err)?;
        let cancel = kind == EthReplace::Cancel || old.cancelled;
        let (tx, value, to_text) = if cancel {
            let tx = keystead_eth::Eip1559 {
                chain_id: chain.chain_id(),
                nonce: old.nonce,
                max_priority_fee_per_gas: tip,
                max_fee_per_gas: max,
                gas_limit: keystead_eth::ETH_GAS,
                to: mine,
                value: Wei(0),
                data: Vec::new(),
            };
            (tx, 0, mine.to_string())
        } else {
            let asset = match old.asset.as_str() {
                "ETH" => Asset::Eth,
                "USDC" => Asset::Usdc,
                _ => return Err(eth_err("that payment can't be replaced")),
            };
            let to = EthAddress::from_bytes(old.recipient);
            let payment = Payment::new(chain, asset, to, old.amount).map_err(eth_err)?;
            let value = if asset == Asset::Eth { old.amount } else { 0 };
            (
                payment.transaction(chain, old.nonce, &fees),
                value,
                to.to_string(),
            )
        };
        let new_fee = u128::from(tx.gas_limit).saturating_mul(max);
        let old_fee = u128::from(old.gas_limit).saturating_mul(old.max_fee_per_gas);
        let extra = if cancel {
            new_fee
        } else {
            new_fee.saturating_sub(old_fee)
        };
        let eth_out = Wei(value.saturating_add(new_fee));
        if high_fee == HighFee::Refuse {
            // As for a new payment (USDC's limit by its amount, review of 4b,
            // L2), or up to twice the fee already approved, whichever is
            // higher: a fee spike's speed-up shouldn't need confirming
            // each time (M2).
            let usual = match old.asset.as_str() {
                "USDC" if !cancel => self.usdc_fee_limit(old.amount)?,
                _ => HIGH_FEE_FLOOR.max(fee_limit(Wei(value))),
            };
            let limit = usual.max(Wei(old_fee.saturating_mul(2)));
            if Wei(new_fee) > limit {
                return Err(eth_err(format!(
                    "the new fee could be up to {}, more than this payment should cost (at most \
                     {}); confirm it to go ahead",
                    eth_amount(new_fee),
                    eth_amount(limit.0)
                )));
            }
        }
        // What more could leave than is already kept off for it.
        let own = own_sends(&pending);
        let growth = eth_out.0.saturating_sub(old.eth_out);
        let spendable = account.balances.spendable_eth_after(&own);
        if Wei(growth) > spendable {
            return Err(eth_err(format!(
                "not enough spendable ETH for the higher fee: {} more is needed, {} can be spent now",
                eth_amount(growth),
                eth_amount(spendable.0)
            )));
        }
        // The extra fee, counted like a BTC fee bump: the destination was
        // approved with the payment, so no new-address wait.
        let send = UsdSend {
            asset: ETH,
            address: &to_text,
            amount_units: 0,
            fee_units: gwei_up(extra),
            decimals: ETH_COUNTED_DECIMALS,
            usd_value: None,
            confirmed_before: false,
            history_floor: self.wallets_history_floor(others)?,
        };
        let valued = self.valued(&send)?;
        let mut safety = self.load_safety()?;
        let spend_id = safety.usd_sign_off_extra(&valued, now())?;
        self.save_safety(&safety)?;
        Ok(PreparedEthReplace {
            chain,
            kind: if cancel {
                EthReplace::Cancel
            } else {
                EthReplace::SpeedUp
            },
            replaces: *hash,
            tx,
            eth_out,
            extra_fee: Wei(extra),
            spend_id,
            signed: false,
        })
    }

    /// Signs `prepared` and keeps it in place of the payment it replaces:
    /// the record holds the larger of what either could take out (either
    /// may be the one mined), and is handed out as the new one. Once only.
    pub fn sign_eth_replace(
        &self,
        prepared: &mut PreparedEthReplace,
        account: &EthAccount<'_>,
    ) -> Result<SignedTx, WalletError> {
        if self.eth_chain()? != prepared.chain {
            return Err(eth_err("this replacement was planned for another network"));
        }
        if prepared.signed {
            return Err(eth_err("this replacement was already signed"));
        }
        let mut safety = self.load_safety()?;
        let own = own_sends(safety.usd.eth_pending());
        let spendable = account.balances.spendable_eth_after(&own);
        let Some(old) = safety.usd.eth_pending_mut(&prepared.replaces) else {
            return Err(eth_err(
                "that payment was replaced or became final meanwhile; nothing was signed",
            ));
        };
        if old.nonce != prepared.tx.nonce {
            return Err(eth_err(
                "that payment changed meanwhile; nothing was signed",
            ));
        }
        if account.balances.nonce_high.is_some_and(|n| n > old.nonce) {
            return Err(eth_err(
                "that payment is already in a block; nothing was signed",
            ));
        }
        // Checked again with the balances as they are now: a payment made
        // since may have used the room (review of 4b, M1). A replacement
        // the network refuses for funds would leave the original in the
        // pools with a record nobody has.
        let growth = prepared.eth_out.0.saturating_sub(old.eth_out);
        if Wei(growth) > spendable {
            return Err(eth_err(format!(
                "not enough spendable ETH for the higher fee now: {} more is needed, {} can be \
                 spent; nothing was signed",
                eth_amount(growth),
                eth_amount(spendable.0)
            )));
        }
        let tx = prepared.tx.clone();
        let signed = self.root.with_seed(|seed| {
            EthKey::from_seed(seed)
                .map_err(eth_err)
                .and_then(|key| tx.sign(&key).map_err(eth_err))
        })?;
        let before = old.hash;
        let version = EthSentVersion {
            hash: signed.hash,
            cancel: prepared.kind == EthReplace::Cancel,
            max_fee: u128::from(prepared.tx.gas_limit).saturating_mul(prepared.tx.max_fee_per_gas),
        };
        old.replaced.push(before);
        old.hash = signed.hash;
        old.raw = signed.bytes.clone();
        old.eth_out = old.eth_out.max(prepared.eth_out.0);
        old.max_fee_per_gas = prepared.tx.max_fee_per_gas;
        old.tip = prepared.tx.max_priority_fee_per_gas;
        old.gas_limit = prepared.tx.gas_limit;
        old.cancelled |= prepared.kind == EthReplace::Cancel;
        // A new transaction: a fresh 15 minutes before it may be dropped.
        old.signed_at = now();
        // One payment, one history row: the new version joins it.
        if let Some(sent) = safety.usd.eth_sent_mut(&before) {
            if !sent.has(&version.hash) {
                sent.versions.push(version);
            }
        }
        self.save_safety(&safety)?;
        prepared.signed = true;
        Ok(signed)
    }

    /// A replacement went out: its extra fee is marked paid.
    pub fn eth_replace_sent(&self, prepared: PreparedEthReplace) -> Result<(), WalletError> {
        self.usd_mark_paid(prepared.spend_id)
    }

    /// A replacement never signed: its count is given back. Refused for one
    /// that was signed: it may be out.
    pub fn eth_replace_not_sent(&self, prepared: PreparedEthReplace) -> Result<(), WalletError> {
        if prepared.signed {
            return Err(eth_err("a signed replacement may be out; its count stays"));
        }
        self.usd_release(prepared.spend_id)
    }
}

const CONTRACT_REFUSAL: &str = "that address is a contract, or handed to one, not a plain \
     wallet: sending ETH to contracts isn't supported yet";

const TOO_MANY_WAITING: &str = "too many Ethereum payments are still on their way; \
     wait a few minutes for them to be final";

/// The kept payments as they come off the spendable amounts.
fn own_sends(pending: &[EthPending]) -> Vec<OwnSend> {
    pending
        .iter()
        .map(|p| OwnSend {
            nonce: p.nonce,
            eth_out: Wei(p.eth_out),
            usdc_out: keystead_eth::UsdcUnits(p.usdc_out),
        })
        .collect()
}

/// Whether the account can pay `payment` with its most possible fee now,
/// with the wallet's own payments not final yet (`own`) taken off.
fn check_room(
    payment: &Payment,
    fees: &Fees,
    account: &EthAccount<'_>,
    own: &[OwnSend],
) -> Result<(), WalletError> {
    let spendable_eth = account.balances.spendable_eth_after(own);
    let eth_out = payment.eth_out(fees);
    match payment.asset() {
        Asset::Eth if eth_out > spendable_eth => Err(eth_err(format!(
            "not enough spendable ETH: {} needed with the network fee, {} can be spent now \
             (ETH received is spendable once final, about 13 minutes)",
            eth_amount(eth_out.0),
            eth_amount(spendable_eth.0)
        ))),
        Asset::Eth => Ok(()),
        Asset::Usdc => {
            let usdc = account
                .balances
                .spendable_usdc_after(own)
                .ok_or_else(|| eth_err("the USDC balance couldn't be read just now"))?;
            if payment.usdc_out() > usdc {
                return Err(eth_err(format!(
                    "not enough spendable USDC: {} can be spent now \
                     (USDC received is spendable once final, about 13 minutes)",
                    usdc_amount(usdc.0)
                )));
            }
            if eth_out > spendable_eth {
                return Err(eth_err(format!(
                    "you need a little ETH to send USDC: its network fee could be up to {}, \
                     and {} can be spent now",
                    eth_amount(eth_out.0),
                    eth_amount(spendable_eth.0)
                )));
            }
            Ok(())
        }
    }
}

/// Wei in gwei, rounded up, as the dollar bucket counts ETH.
fn gwei_up(wei: u128) -> u64 {
    u64::try_from(wei.div_ceil(WEI_PER_GWEI)).unwrap_or(u64::MAX)
}

/// Wei as ETH ("0.0021 ETH").
fn eth_amount(wei: u128) -> String {
    let whole = wei / 1_000_000_000_000_000_000;
    let frac = wei % 1_000_000_000_000_000_000;
    if frac == 0 {
        return format!("{whole} ETH");
    }
    let digits = format!("{frac:018}");
    format!("{whole}.{} ETH", digits.trim_end_matches('0'))
}

/// USDC units as USDC ("2.5 USDC").
fn usdc_amount(units: u64) -> String {
    let whole = units / 1_000_000;
    let frac = units % 1_000_000;
    if frac == 0 {
        return format!("{whole} USDC");
    }
    let digits = format!("{frac:06}");
    format!("{whole}.{} USDC", digits.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use keystead_btc::HighFee;
    use keystead_consensus::Network;
    use keystead_eth::{Asset, Balances, Block, EthKey, Fees, OwnSend, UsdcUnits, Wei};

    use super::{EthAccount, EthReplace, EthSendRequest, PreparedEthSend, ETH, USDC};
    use crate::keystore::KdfParams;
    use crate::phrase::RecoveryPhrase;
    use crate::safety::{MicroUsd, SafetyError, SafetyState};
    use crate::wallet::{now, WalletError};
    use crate::Wallet;

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };
    const ETH_COIN: u128 = 1_000_000_000_000_000_000;
    const USDC_COIN: u128 = 1_000_000;

    /// The BIP-39 test phrase gives MetaMask's first account
    /// (`tests/vectors/eth_bip44.json`), the same on every test network;
    /// mainnet is refused.
    #[test]
    fn the_first_account_comes_from_the_recovery_phrase() {
        // "abandon ... about": all-zero entropy.
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        for network in [Network::Testnet, Network::Regtest] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = Wallet::restore(dir.path(), network, &phrase, "a password", FAST).unwrap();
            assert_eq!(
                wallet.eth_address().unwrap().to_string(),
                "0x9858EfFD232B4033E47d90003D41EC34EcaEda94"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let wallet =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert!(wallet.eth_address().is_err());
    }

    /// A wallet synced (by the safety clock), ETH at `eth` dollars and USDC
    /// at `usdc_micro` millionths of a dollar (none if zero).
    fn priced(eth: u64, usdc_micro: u64) -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let (wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        let mut state: SafetyState = wallet.load_safety().unwrap();
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        if eth > 0 {
            wallet.observe_usd_price(ETH, eth * 1_000_000).unwrap();
        }
        if usdc_micro > 0 {
            wallet.observe_usd_price(USDC, usdc_micro).unwrap();
        }
        (dir, wallet)
    }

    fn someone() -> String {
        EthKey::from_seed(&[5; 64]).unwrap().address().to_string()
    }

    fn rich() -> Balances {
        Balances {
            block: Block {
                number: 1,
                hash: [1; 32],
            },
            eth: Wei(10 * ETH_COIN),
            usdc: Ok(UsdcUnits(10_000 * USDC_COIN as u64)),
            eth_now: None,
            usdc_now: None,
            nonce: 4,
            nonce_now: None,
            nonce_high: None,
            sent_since_final: false,
            agreeing: 2,
            disagreement: false,
        }
    }

    fn account(balances: &Balances) -> EthAccount<'_> {
        EthAccount {
            balances,
            recipient_is_contract: false,
        }
    }

    /// 1 gwei per gas: 21,000 gwei for ETH, 100,000 gwei for USDC.
    fn cheap() -> Fees {
        Fees::new(1_000_000_000, 1_000_000).unwrap()
    }

    fn eth(to: &str, amount: u128) -> EthSendRequest<'_> {
        EthSendRequest {
            asset: Asset::Eth,
            to,
            amount,
            fees: cheap(),
            high_fee: HighFee::Refuse,
        }
    }

    fn usdc(to: &str, amount: u128) -> EthSendRequest<'_> {
        EthSendRequest {
            asset: Asset::Usdc,
            ..eth(to, amount)
        }
    }

    fn left(wallet: &Wallet) -> MicroUsd {
        wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap()
    }

    #[test]
    fn an_eth_payment_is_counted_then_signed_once_by_this_wallet() {
        let (_d, wallet) = priced(0, 0);
        let b = rich();
        let to = someone();
        // No price: nothing counted, nothing signed.
        assert!(matches!(
            wallet.prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[]),
            Err(WalletError::Safety(SafetyError::NoPrice))
        ));

        let (_d, wallet) = priced(2_000, 1_000_000);
        let before = left(&wallet);
        // 0.01 ETH at $2,000: $20, plus the fee (21,000 gwei: $0.042).
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        let spent = before.0 - left(&wallet).0;
        assert_eq!(spent, 20_042_000);
        assert!(p.new_recipient() && p.counted_at().unwrap().is_fresh());

        let signed = wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        assert_eq!(signed.nonce, 4);
        // Kept in the safety file, off the spendable amount until final.
        assert_eq!(
            wallet.eth_own_sends().unwrap(),
            vec![OwnSend {
                nonce: 4,
                eth_out: Wei(ETH_COIN / 100 + 21_000 * 1_000_000_000),
                usdc_out: UsdcUnits(0),
            }]
        );
        let waiting = wallet.eth_waiting().unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].0, signed);
        assert!(waiting[0].1 >= now() - 5, "signed just now");
        // Exactly the payment, signed by this wallet's own key.
        let mine = wallet.eth_address().unwrap();
        let key = wallet.root.with_seed(|s| EthKey::from_seed(s).unwrap());
        assert_eq!(key.address(), mine);
        let want = keystead_eth::Payment::new(
            keystead_eth::EthChain::Sepolia,
            Asset::Eth,
            p.to(),
            ETH_COIN / 100,
        )
        .unwrap()
        .transaction(keystead_eth::EthChain::Sepolia, 4, &cheap())
        .sign(&key)
        .unwrap();
        assert_eq!(signed, want);
        // One sign-off, one signature; signed, it may be out.
        assert!(wallet.sign_eth_send(&mut p, &account(&b)).is_err());
        assert!(wallet.eth_not_sent(p).is_err());

        // One never signed is given back.
        let after = left(&wallet);
        let unsigned = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        wallet.eth_not_sent(unsigned).unwrap();
        assert_eq!(left(&wallet), after);
    }

    #[test]
    fn the_next_payment_waits_its_turn_behind_the_wallets_own() {
        let (dir, wallet) = priced(2_000, 1_000_000);
        // 0.1 ETH ($200), nonce 4 at the finalized block.
        let b = Balances {
            eth: Wei(ETH_COIN / 10),
            ..rich()
        };
        let to = someone();
        let mut first = wallet
            .prepare_eth_send(&eth(&to, 6 * ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        assert_eq!(
            wallet
                .sign_eth_send(&mut first, &account(&b))
                .unwrap()
                .nonce,
            4
        );
        wallet.eth_sent(first).unwrap();

        // Opened again (a restart): the first is still off the balance,
        // and its nonce is never reused.
        drop(wallet);
        let wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        // 0.1 less 0.06 and its fee: 0.05 doesn't fit, 0.01 does.
        assert!(wallet
            .prepare_eth_send(&eth(&to, 5 * ETH_COIN / 100), &account(&b), &[])
            .is_err());
        let mut second = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        assert_eq!(
            wallet
                .sign_eth_send(&mut second, &account(&b))
                .unwrap()
                .nonce,
            5
        );
        assert_eq!(wallet.eth_waiting().unwrap().len(), 2);

        // Once the finalized block counts the first (nonce 5 there), it is
        // forgotten; the second still counts.
        let later = Balances {
            nonce: 5,
            eth: Wei(ETH_COIN / 10 - 6 * ETH_COIN / 100),
            ..rich()
        };
        wallet.eth_forget_final(&later).unwrap();
        let own = wallet.eth_own_sends().unwrap();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].nonce, 5);
    }

    #[test]
    fn a_full_record_of_waiting_payments_holds_the_next_one() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        for _ in 0..crate::safety::MAX_ETH_PENDING {
            let mut p = wallet
                .prepare_eth_send(&eth(&to, ETH_COIN / 10_000), &account(&b), &[])
                .unwrap();
            wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        }
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 10_000), &account(&b), &[])
            .unwrap();
        let err = wallet.sign_eth_send(&mut p, &account(&b)).unwrap_err();
        assert!(err.to_string().contains("still on their way"), "{err}");
        // Not signed, so its count can be given back.
        wallet.eth_not_sent(p).unwrap();
    }

    #[test]
    fn the_contract_check_is_made_again_when_signing() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        let now_a_contract = EthAccount {
            recipient_is_contract: true,
            ..account(&b)
        };
        assert!(wallet.sign_eth_send(&mut p, &now_a_contract).is_err());
        assert!(wallet.eth_own_sends().unwrap().is_empty());
    }

    #[test]
    fn usdc_is_counted_at_a_dollar_or_more_and_needs_eth_for_gas() {
        // USDC's price dropped to $0.50: still counted at $1.
        let (_d, wallet) = priced(2_000, 500_000);
        let b = rich();
        let to = someone();
        let before = left(&wallet);
        let p = wallet
            .prepare_eth_send(&usdc(&to, 10 * USDC_COIN), &account(&b), &[])
            .unwrap();
        // $10 plus the fee: 100,000 gwei at $2,000 = $0.20.
        assert_eq!(before.0 - left(&wallet).0, 10_200_000);
        assert_eq!(p.asset(), Asset::Usdc);
        assert_eq!(p.max_fee(), Wei(100_000 * 1_000_000_000));

        // No ETH for the fee.
        let poor = Balances {
            eth: Wei(1_000),
            ..rich()
        };
        let err = wallet
            .prepare_eth_send(&usdc(&to, USDC_COIN), &account(&poor), &[])
            .unwrap_err();
        assert!(err.to_string().contains("a little ETH"), "{err}");
        // USDC that couldn't be read.
        let unread = Balances {
            usdc: Err(keystead_eth::BalanceError::Disagree),
            ..rich()
        };
        assert!(wallet
            .prepare_eth_send(&usdc(&to, USDC_COIN), &account(&unread), &[])
            .is_err());
        // Without ETH's price the fee can't be valued: refused.
        let (_d, unpriced) = wallet_with_only_usdc();
        assert!(matches!(
            unpriced.prepare_eth_send(&usdc(&to, USDC_COIN), &account(&b), &[]),
            Err(WalletError::Safety(SafetyError::NoPrice))
        ));
    }

    fn wallet_with_only_usdc() -> (tempfile::TempDir, Wallet) {
        priced(0, 1_000_000)
    }

    #[test]
    fn a_large_payment_is_scheduled_and_kept_to_its_terms() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        // $600 to a new address: it waits.
        assert!(matches!(
            wallet.prepare_eth_send(&usdc(&to, 600 * USDC_COIN), &account(&b), &[]),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
        let s = wallet
            .schedule_eth_send(&usdc(&to, 600 * USDC_COIN), &account(&b), &[])
            .unwrap();
        assert_eq!((s.asset.as_str(), s.amount_units), (USDC, 600_000_000));
        assert!(wallet
            .prepare_scheduled_eth_send(s.id, cheap(), HighFee::Refuse, &account(&b), &[])
            .is_err());
        let mut state = wallet.load_safety().unwrap();
        for item in state.usd.scheduled.iter_mut() {
            item.ready_at = now().saturating_sub(10);
        }
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        let made: PreparedEthSend = wallet
            .prepare_scheduled_eth_send(s.id, cheap(), HighFee::Refuse, &account(&b), &[])
            .unwrap();
        assert_eq!(
            (made.asset(), made.amount()),
            (Asset::Usdc, 600 * USDC_COIN)
        );
        assert_eq!(made.to().to_string(), to);
        wallet.eth_not_sent(made).unwrap();
        assert!(wallet
            .load_safety()
            .unwrap()
            .usd
            .scheduled
            .iter()
            .any(|x| x.id == s.id));

        // ETH is scheduled in gwei and made for exactly its wei (the $600
        // still scheduled leaves room for $200 more today).
        let s = wallet
            .schedule_eth_send(&eth(&to, ETH_COIN / 10), &account(&b), &[])
            .unwrap();
        assert_eq!((s.asset.as_str(), s.amount_units), (ETH, 100_000_000));
        let mut state = wallet.load_safety().unwrap();
        for item in state.usd.scheduled.iter_mut() {
            item.ready_at = now().saturating_sub(10);
        }
        wallet.save_safety(&state).unwrap();
        let made = wallet
            .prepare_scheduled_eth_send(s.id, cheap(), HighFee::Refuse, &account(&b), &[])
            .unwrap();
        assert_eq!((made.asset(), made.amount()), (Asset::Eth, ETH_COIN / 10));
    }

    /// A waiting payment is sped up at its nonce for 25% more (its extra
    /// fee counted), signed once, and kept in its place; a cancel pays this
    /// wallet nothing at the same nonce, its whole fee counted, and keeps
    /// the payment's amount off (either may be mined); one final can't be
    /// replaced.
    #[test]
    fn a_waiting_payment_is_sped_up_or_cancelled_at_its_nonce() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        let first = wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        wallet.eth_sent(p).unwrap();
        let before = left(&wallet);

        // The going rate is lower than what was offered: 25% more, plus 1.
        let going = Fees::new(1, 1).unwrap();
        let mut up = wallet
            .prepare_eth_replace(
                &first.hash,
                EthReplace::SpeedUp,
                going,
                HighFee::Refuse,
                &account(&b),
                &[],
            )
            .unwrap();
        assert_eq!(up.fees(), (1_250_000_001, 1_250_001));
        // 21,000 gas × 250,000,001 wei more: 5,251 gwei at $2,000.
        assert_eq!(up.extra_fee(), Wei(21_000 * 250_000_001));
        assert_eq!(before.0 - left(&wallet).0, 10_502);
        let sped = wallet.sign_eth_replace(&mut up, &account(&b)).unwrap();
        assert_eq!(sped.nonce, 4);
        assert!(
            wallet.sign_eth_replace(&mut up, &account(&b)).is_err(),
            "once only"
        );
        assert!(
            wallet.eth_replace_not_sent(up).is_err(),
            "signed: it may be out"
        );
        // The same payment at the new fees, signed by this wallet.
        let key = wallet.root.with_seed(|s| EthKey::from_seed(s).unwrap());
        let want = keystead_eth::Payment::new(
            keystead_eth::EthChain::Sepolia,
            Asset::Eth,
            keystead_eth::parse_address(&to).unwrap().address,
            ETH_COIN / 100,
        )
        .unwrap()
        .transaction(
            keystead_eth::EthChain::Sepolia,
            4,
            &Fees::new(1_250_000_001, 1_250_001).unwrap(),
        )
        .sign(&key)
        .unwrap();
        assert_eq!(sped, want);
        let list = wallet.eth_pending_list().unwrap();
        assert_eq!(list.len(), 1, "kept in its place");
        assert_eq!((list[0].hash, list[0].nonce), (sped.hash, 4));
        // The version it replaced is remembered: either may be mined.
        assert_eq!(
            list[0].versions().copied().collect::<Vec<_>>(),
            vec![first.hash, sped.hash]
        );
        // The old one is no longer waiting.
        assert!(wallet
            .prepare_eth_replace(
                &first.hash,
                EthReplace::SpeedUp,
                going,
                HighFee::Refuse,
                &account(&b),
                &[]
            )
            .is_err());

        // Cancelled: 0 ETH to this wallet at nonce 4, the whole fee counted.
        let before = left(&wallet);
        let mut c = wallet
            .prepare_eth_replace(
                &sped.hash,
                EthReplace::Cancel,
                going,
                HighFee::Refuse,
                &account(&b),
                &[],
            )
            .unwrap();
        assert_eq!(c.extra_fee(), c.max_fee());
        assert!(before.0 - left(&wallet).0 > 0);
        let cancelled = wallet.sign_eth_replace(&mut c, &account(&b)).unwrap();
        assert_eq!(cancelled.nonce, 4);
        let list = wallet.eth_pending_list().unwrap();
        assert!(list[0].cancelled);
        assert!(
            list[0].eth_out >= ETH_COIN / 100,
            "the payment may still be the one mined"
        );
        // Speeding up a cancelled payment speeds up its cancel.
        let again = wallet
            .prepare_eth_replace(
                &cancelled.hash,
                EthReplace::SpeedUp,
                going,
                HighFee::Refuse,
                &account(&b),
                &[],
            )
            .unwrap();
        assert_eq!(again.kind(), EthReplace::Cancel);
        wallet.eth_replace_not_sent(again).unwrap();

        // Final at the finalized block: nothing to replace.
        let later = Balances { nonce: 5, ..rich() };
        assert!(wallet
            .prepare_eth_replace(
                &cancelled.hash,
                EthReplace::Cancel,
                going,
                HighFee::Refuse,
                &account(&later),
                &[]
            )
            .is_err());
    }

    /// Review of 4b: the room is checked again when signing; a payment in
    /// a block already, or at the highest fee allowed, isn't replaced; a
    /// speed-up may double the approved fee without confirming.
    #[test]
    fn a_replacement_is_checked_again_and_bounded() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        let going = Fees::new(1, 1).unwrap();
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        let first = wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        let prepare = |hash: &[u8; 32], bal: &Balances| {
            wallet.prepare_eth_replace(
                hash,
                EthReplace::SpeedUp,
                going,
                HighFee::Refuse,
                &account(bal),
                &[],
            )
        };
        let mut up = prepare(&first.hash, &b).unwrap();
        // Since prepared, the balance went: nothing is signed.
        let poor = Balances {
            eth: Wei(ETH_COIN / 100),
            ..rich()
        };
        let err = wallet
            .sign_eth_replace(&mut up, &account(&poor))
            .unwrap_err();
        assert!(err.to_string().contains("nothing was signed"), "{err}");
        // Mined at the newest heads: not replaced.
        let mined = Balances {
            nonce_high: Some(5),
            ..rich()
        };
        assert!(wallet.sign_eth_replace(&mut up, &account(&mined)).is_err());
        assert!(prepare(&first.hash, &mined).is_err());
        wallet.eth_replace_not_sent(up).unwrap();

        // A fee spike: the going rate 1.9 times the old fee is no high fee
        // (within twice what was approved), without confirming.
        let spike = Fees::new(1_900_000_000, 1_900_000).unwrap();
        assert!(wallet
            .prepare_eth_replace(
                &first.hash,
                EthReplace::SpeedUp,
                spike,
                HighFee::Refuse,
                &account(&b),
                &[]
            )
            .is_ok());

        // Near the highest fee allowed there's no room for 10% more.
        let dear = Fees::new(keystead_eth::MAX_FEE_PER_GAS - 1, 1).unwrap();
        let mut p = wallet
            .prepare_eth_send(
                &EthSendRequest {
                    fees: dear,
                    high_fee: HighFee::Allow,
                    ..eth(&to, ETH_COIN / 100)
                },
                &account(&b),
                &[],
            )
            .unwrap();
        let top = wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        let err = wallet
            .prepare_eth_replace(
                &top.hash,
                EthReplace::Cancel,
                going,
                HighFee::Allow,
                &account(&b),
                &[],
            )
            .unwrap_err();
        assert!(err.to_string().contains("highest fee allowed"), "{err}");
    }

    /// The history (2026-11-01, "own sends + USDC"): every payment signed
    /// here is kept past final; a speed-up or cancel stays one row; the fee
    /// paid comes in once mined, never more than was offered.
    #[test]
    fn a_payment_sent_is_kept_as_one_row_with_its_fee_once_mined() {
        let (dir, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        let mut p = wallet
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .unwrap();
        let first = wallet.sign_eth_send(&mut p, &account(&b)).unwrap();
        wallet.eth_sent(p).unwrap();
        let sent = wallet.eth_sent_payments().unwrap();
        assert_eq!(sent.len(), 1);
        let row = &sent[0];
        assert_eq!(
            (row.nonce, row.asset.as_str(), row.amount),
            (4, ETH, ETH_COIN / 100)
        );
        assert_eq!(
            row.recipient,
            *keystead_eth::parse_address(&to).unwrap().address.as_bytes()
        );
        assert_eq!(row.versions.len(), 1);
        assert_eq!(row.versions[0].hash, first.hash);
        // Until mined, its fee is at most what it offered.
        assert_eq!(row.versions[0].max_fee, 21_000 * 1_000_000_000);
        assert!(row.mined.is_none() && !row.settled());

        // Sped up, then cancelled: still one row, three versions.
        let going = Fees::new(1, 1).unwrap();
        let mut up = wallet
            .prepare_eth_replace(
                &first.hash,
                EthReplace::SpeedUp,
                going,
                HighFee::Refuse,
                &account(&b),
                &[],
            )
            .unwrap();
        let sped = wallet.sign_eth_replace(&mut up, &account(&b)).unwrap();
        let mut c = wallet
            .prepare_eth_replace(
                &sped.hash,
                EthReplace::Cancel,
                going,
                HighFee::Refuse,
                &account(&b),
                &[],
            )
            .unwrap();
        let cancel = wallet.sign_eth_replace(&mut c, &account(&b)).unwrap();
        let sent = wallet.eth_sent_payments().unwrap();
        assert_eq!(sent.len(), 1, "one payment, one row");
        assert_eq!(
            sent[0]
                .versions
                .iter()
                .map(|v| (v.hash, v.cancel))
                .collect::<Vec<_>>(),
            vec![(first.hash, false), (sped.hash, false), (cancel.hash, true)]
        );

        // Final, the sped-up version mined: its actual fee is kept. A fee
        // above what it offered, or a hash not signed here, is refused.
        let offered = sent[0].versions[1].max_fee;
        assert!(wallet
            .eth_sent_mined(&sped.hash, 50, offered + 1, true)
            .is_err());
        assert!(wallet.eth_sent_mined(&[9; 32], 50, 1, true).is_err());
        assert!(wallet
            .eth_sent_mined(&sped.hash, 50, 21_000 * 900_000_000, true)
            .unwrap());
        assert!(!wallet
            .eth_sent_mined(&sped.hash, 50, 21_000 * 900_000_000, true)
            .unwrap());
        let later = Balances { nonce: 5, ..rich() };
        wallet.eth_forget_final(&later).unwrap();
        assert!(wallet.eth_pending_list().unwrap().is_empty());
        // Kept past final, and across a restart.
        drop(wallet);
        let wallet = Wallet::open(dir.path(), Network::Regtest, "a password").unwrap();
        let sent = wallet.eth_sent_payments().unwrap();
        assert_eq!(sent.len(), 1);
        let mined = sent[0].mined.unwrap();
        assert_eq!(
            (mined.hash, mined.block, mined.fee, mined.success),
            (sped.hash, 50, 21_000 * 900_000_000, true)
        );
        assert!(!sent[0].mined_version().unwrap().cancel);

        // A payment no server had is dropped from the waiting list and
        // said so in its row.
        let mut p = wallet
            .prepare_eth_send(&usdc(&to, USDC_COIN), &account(&later), &[])
            .unwrap();
        let lost = wallet.sign_eth_send(&mut p, &account(&later)).unwrap();
        wallet.eth_maybe_sent(p);
        wallet.eth_forget_unsent(&lost.hash).unwrap();
        let sent = wallet.eth_sent_payments().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!((sent[0].asset.as_str(), sent[0].dropped), (USDC, true));
        // Its nonce used by another wallet's payment: taken over.
        wallet.eth_sent_taken_over(&lost.hash).unwrap();
        assert!(wallet.eth_sent_payments().unwrap()[0].taken_over);
    }

    #[test]
    fn the_kept_history_is_bounded_and_lets_settled_ones_go_first() {
        use crate::safety::{EthSent, EthSentVersion, UsdBucket, MAX_ETH_SENT};
        let row = |n: u64, settled: bool| EthSent {
            nonce: n,
            asset: ETH.into(),
            recipient: [1; 20],
            amount: 1,
            signed_at: n,
            versions: vec![EthSentVersion {
                hash: {
                    let mut h = [0u8; 32];
                    h[..8].copy_from_slice(&n.to_le_bytes());
                    h
                },
                cancel: false,
                max_fee: 1,
            }],
            mined: None,
            dropped: settled,
            taken_over: false,
        };
        let mut usd = UsdBucket::default();
        // The oldest one still waiting is kept over settled ones.
        usd.keep_eth_sent(row(0, false));
        for n in 1..=MAX_ETH_SENT as u64 {
            usd.keep_eth_sent(row(n, true));
        }
        assert_eq!(usd.eth_sent().len(), MAX_ETH_SENT);
        assert_eq!(usd.eth_sent()[0].nonce, 0);
        assert_eq!(usd.eth_sent()[1].nonce, 2, "the oldest settled went");
        // The same payment twice is one row.
        usd.keep_eth_sent(row(0, false));
        assert_eq!(usd.eth_sent().len(), MAX_ETH_SENT);
    }

    #[test]
    fn what_an_eth_payment_cant_be() {
        let (_d, wallet) = priced(2_000, 1_000_000);
        let b = rich();
        let to = someone();
        let mine = wallet.eth_address().unwrap().to_string();
        let before = left(&wallet);
        let contract = EthAccount {
            recipient_is_contract: true,
            ..account(&b)
        };
        let usdc_contract = keystead_eth::EthChain::Sepolia.usdc_contract().to_string();
        let tries: Vec<(EthSendRequest, EthAccount)> = vec![
            // Not whole gwei.
            (eth(&to, ETH_COIN / 100 + 1), account(&b)),
            // Ourselves.
            (eth(&mine, ETH_COIN / 100), account(&b)),
            // A precompile: no code, and money sent there is lost.
            (
                eth("0x0000000000000000000000000000000000000001", ETH_COIN / 100),
                account(&b),
            ),
            // A contract, for ETH.
            (eth(&to, ETH_COIN / 100), contract),
            // The USDC contract itself.
            (usdc(&usdc_contract, USDC_COIN), account(&b)),
            // Another chain's address; zero.
            (
                eth("bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu", 1),
                account(&b),
            ),
            (eth(&to, 0), account(&b)),
            // More than there is with the fee.
            (eth(&to, 10 * ETH_COIN), account(&b)),
            (usdc(&to, 10_001 * USDC_COIN), account(&b)),
        ];
        for (request, acct) in &tries {
            assert!(
                wallet.prepare_eth_send(request, acct, &[]).is_err(),
                "{request:?}"
            );
        }
        // A fee more than the payment: refused unless confirmed.
        let dear = EthSendRequest {
            fees: Fees::new(1_000 * 1_000_000_000, 1).unwrap(),
            ..eth(&to, 1_000_000_000)
        };
        let err = wallet
            .prepare_eth_send(&dear, &account(&b), &[])
            .unwrap_err();
        assert!(err.to_string().contains("fee could be up to"), "{err}");
        // $1 of USDC with a $42 fee (100,000 gas at 210 gwei): refused.
        let dear_usdc = EthSendRequest {
            fees: Fees::new(210 * 1_000_000_000, 1).unwrap(),
            ..usdc(&to, USDC_COIN)
        };
        assert!(wallet
            .prepare_eth_send(&dear_usdc, &account(&b), &[])
            .is_err());
        assert_eq!(left(&wallet), before, "nothing refused was counted");
        // Confirmed by the user: allowed.
        let allowed = EthSendRequest {
            high_fee: HighFee::Allow,
            ..dear
        };
        assert!(wallet.prepare_eth_send(&allowed, &account(&b), &[]).is_ok());

        // Mainnet: refused outright.
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let main =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert!(main
            .prepare_eth_send(&eth(&to, ETH_COIN / 100), &account(&b), &[])
            .is_err());
    }
}
