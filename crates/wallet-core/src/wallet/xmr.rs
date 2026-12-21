//! Monero through the wallet (ADR 0059, ADR 0098; phase 8, XMR stages 1
//! to 3): the account's primary address, following the chain with the
//! view key, and payments. The seed and the keys never leave this crate's
//! side of the app (ADR 0059 #6).
//!
//! Spending safety as for every other coin: a payment is counted against
//! the one dollar limit before anything is signed, with the most its fee
//! can be ([`MAX_FEE`]), in piconero (12 decimals); a large one to a new
//! address waits 24 hours. Monero has no history here that shows who was
//! paid, so no address counts as known. A signature is made only for a
//! payment signed off here, only once.

use keystead_btc::BtcWallet;
use keystead_xmr::{
    allow_ring_retry, give_up, least_fee, mark_pending, network_for, parse_address, sign_planned,
    spendable_in_one, ChainSource, MoneroNetwork, Plan, ScanState, SignedXmr, Step, XmrAccount,
    XmrAddress, XmrKeys, MAX_FEE,
};

use super::{now, Wallet, WalletError};
use crate::keystore::{self, KeystoreError};
use crate::safety::{PendingXmrNode, SafetyError, UsdPrice, UsdScheduledSend, UsdSend};

/// The dollar bucket's name for XMR.
pub const XMR: &str = "XMR";
/// On the test networks, a payment of this wallet's that two Monero
/// operators say they don't have, waiting or in a block, this long after
/// it was signed is given up and its money counts again: nodes keep a
/// waiting payment for days, so one none has after half an hour never
/// reached them.
pub const XMR_GIVE_UP_SECS: u64 = 30 * 60;

/// On mainnet, the wallet hands a payment not yet in a block to the nodes
/// again only this long after signing (XMR review survey, item 5).
pub const XMR_MAINNET_RESEND_SECS: u64 = 24 * 3600;

/// On mainnet, a payment is given up only this long after signing: a day
/// of handing it out, then monerod's 3 days of keeping a waiting payment
/// (`CRYPTONOTE_MEMPOOL_TX_LIVETIME`), then a day's margin. Half an hour
/// was enough for the two asked operators to drop a payment other nodes
/// still held (one they refused for a low fee, say); its money then
/// counted again, and a next payment from other outputs could pay twice
/// once the first went through anyway. After this, no node that follows
/// monerod's rules still holds it.
pub const XMR_MAINNET_GIVE_UP_SECS: u64 = 5 * 24 * 3600;
// A day of handing it out, then the 3 days nodes keep a payment.
const _: () = assert!(XMR_MAINNET_GIVE_UP_SECS >= XMR_MAINNET_RESEND_SECS + 3 * 24 * 3600);

/// On mainnet, a payment is also given up only this many Monero blocks past
/// the wallet's verified tip when it was signed: [`XMR_MAINNET_GIVE_UP_SECS`]
/// at Monero's 120 s a block, so a computer clock wrong at signing and set
/// right later can't shorten the wait (XMR review #8).
pub const XMR_MAINNET_GIVE_UP_BLOCKS: u64 = 3_600;
const _: () = assert!(XMR_MAINNET_GIVE_UP_BLOCKS * 120 == XMR_MAINNET_GIVE_UP_SECS);

/// Whether a payment signed at `signed_at`, when the wallet's verified
/// Monero tip was `signed_tip`, is old enough to give up at `now` with the
/// verified tip at `tip`, if two operators also say they don't have it.
/// On mainnet both waits must be over: [`XMR_MAINNET_GIVE_UP_SECS`] by the
/// clock and [`XMR_MAINNET_GIVE_UP_BLOCKS`] by the chain. A time after `now`
/// (the clock set back since) can't be judged: nothing is given up until
/// the clock passes it.
pub fn xmr_give_up_due(
    signed_at: u64,
    now: u64,
    signed_tip: u64,
    tip: Option<u64>,
    mainnet: bool,
) -> bool {
    let after = if mainnet {
        XMR_MAINNET_GIVE_UP_SECS
    } else {
        XMR_GIVE_UP_SECS
    };
    let blocks =
        !mainnet || tip.is_some_and(|t| t >= signed_tip.saturating_add(XMR_MAINNET_GIVE_UP_BLOCKS));
    signed_at <= now && now - signed_at >= after && blocks
}

/// Whether a payment signed at `signed_at`, not yet in a block, is still
/// handed to the nodes again at `now`: always on the test networks, for
/// [`XMR_MAINNET_RESEND_SECS`] on mainnet, so the give-up's 3 days of
/// node memory start counting.
pub fn xmr_resend_due(signed_at: u64, now: u64, mainnet: bool) -> bool {
    !mainnet || now.saturating_sub(signed_at) < XMR_MAINNET_RESEND_SECS
}
/// Piconero.
const XMR_DECIMALS: u32 = 12;

/// An XMR payment signed off (counted against the dollar limit), not yet
/// signed. Sign it with [`Wallet::sign_xmr_send`], then hand it to
/// [`Wallet::xmr_sent`], [`Wallet::xmr_maybe_sent`] or, unsigned, give it
/// back with [`Wallet::xmr_not_sent`].
pub struct PreparedXmrSend {
    network: MoneroNetwork,
    to: XmrAddress,
    amount: u64,
    spend_id: u64,
    scheduled: Option<UsdScheduledSend>,
    counted_at: Option<UsdPrice>,
    signed: bool,
}

impl std::fmt::Debug for PreparedXmrSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedXmrSend")
            .field("amount", &self.amount)
            .finish_non_exhaustive()
    }
}

impl PreparedXmrSend {
    pub fn to(&self) -> &XmrAddress {
        &self.to
    }
    /// Piconero.
    pub fn amount(&self) -> u64 {
        self.amount
    }
    /// The most the fee can be; the real one is known once signed.
    pub fn max_fee(&self) -> u64 {
        MAX_FEE
    }
    /// Always true: nothing here shows who this wallet has paid.
    pub fn new_recipient(&self) -> bool {
        true
    }
    pub fn counted_at(&self) -> Option<UsdPrice> {
        self.counted_at
    }
    pub fn scheduled_id(&self) -> Option<u64> {
        self.scheduled.as_ref().map(|s| s.id)
    }
}

enum XmrSignOff {
    New,
    Scheduled(u64),
}

/// This wallet's Monero keys for following the chain while it is unlocked
/// (ADR 0059 #6: "derived at unlock, held in a zeroizing type, wiped on
/// lock"). Nothing reads the keys out of it: it only scans. Dropping it
/// wipes them; the app drops it when the wallet locks.
pub struct XmrSession {
    keys: XmrKeys,
}

impl std::fmt::Debug for XmrSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("XmrSession")
    }
}

impl XmrSession {
    /// One step of following the Monero chain (`keystead_xmr::scan`), with
    /// no lock of the wallet held: it asks nodes over the internet. The
    /// scan's own error, so the app can tell its kinds apart.
    pub fn scan_step(
        &self,
        state: &mut ScanState,
        sources: &[&dyn ChainSource],
    ) -> Result<Step, keystead_xmr::SyncError> {
        state.step(&self.keys, sources)
    }
}

fn xmr_err(e: impl std::fmt::Display) -> WalletError {
    WalletError::Xmr(e.to_string())
}

impl Wallet {
    /// The primary address of `m/44'/128'/0'/0/0` on this network's Monero
    /// network (stagenet on Keystead's test networks). Refused on mainnet
    /// while `keystead_xmr::XMR_MAINNET_ENABLED` is off (DECISION #87).
    pub fn xmr_address(&self) -> Result<String, WalletError> {
        let network = network_for(self.params.network).map_err(xmr_err)?;
        // The account (holding the view key) is wiped when dropped.
        let account = self
            .root
            .with_seed(XmrAccount::from_seed)
            .map_err(xmr_err)?;
        Ok(account.primary_address(network))
    }

    /// The keys for following the Monero chain while the wallet is open.
    /// Refused on mainnet while `keystead_xmr::XMR_MAINNET_ENABLED` is off.
    pub fn xmr_session(&self) -> Result<XmrSession, WalletError> {
        network_for(self.params.network).map_err(xmr_err)?;
        let keys = self.root.with_seed(XmrKeys::from_seed).map_err(xmr_err)?;
        Ok(XmrSession { keys })
    }

    /// What the XMR export shows (ADR 0059, "Export and restore"): the
    /// address, network, `restore_height` and private view key; with
    /// `full`, the 25-word Monero seed and the private spend key too. The
    /// caller asks for the password first, each time (app-core). Never the
    /// raw BIP-32 key or the account's public key at or above the coin
    /// level (ADR 0059 #8): neither is reachable from here.
    pub fn xmr_export(
        &self,
        full: bool,
        restore_height: u64,
    ) -> Result<keystead_xmr::ExportContents, WalletError> {
        let network = network_for(self.params.network).map_err(xmr_err)?;
        let keys = self.root.with_seed(XmrKeys::from_seed).map_err(xmr_err)?;
        let account = self
            .root
            .with_seed(XmrAccount::from_seed)
            .map_err(xmr_err)?;
        let (spend, view) = keys.key_hex();
        let words = if full {
            Some(keys.monero_words().map_err(xmr_err)?.as_str().to_string())
        } else {
            None
        };
        Ok(keystead_xmr::ExportContents {
            network: match network {
                MoneroNetwork::Mainnet => "mainnet",
                MoneroNetwork::Stagenet => "stagenet",
                MoneroNetwork::Testnet => "testnet",
            }
            .into(),
            address: account.primary_address(network),
            restore_height,
            view_key: view.as_str().to_string(),
            words,
            spend_key: full.then(|| spend.as_str().to_string()),
        })
    }

    /// A fresh subaddress of account 0 to receive at (ADR 0059 #4), recorded
    /// in `state` as handed out: save `state` before showing it.
    pub fn xmr_receive_address(&self, state: &mut ScanState) -> Result<String, WalletError> {
        let network = network_for(self.params.network).map_err(xmr_err)?;
        let account = self
            .root
            .with_seed(XmrAccount::from_seed)
            .map_err(xmr_err)?;
        let minor = state.next_receive(now());
        Ok(account.subaddress(network, 0, minor))
    }

    /// One step of following the Monero chain with this wallet's keys
    /// (`keystead_xmr::scan`): the keys are derived for the step only and
    /// wiped after it (ADR 0059 #6); `state` holds no private key.
    pub fn xmr_scan_step(
        &self,
        state: &mut ScanState,
        sources: &[&dyn ChainSource],
    ) -> Result<Step, WalletError> {
        network_for(self.params.network).map_err(xmr_err)?;
        let keys = self.root.with_seed(XmrKeys::from_seed).map_err(xmr_err)?;
        state.step(&keys, sources).map_err(xmr_err)
    }

    /// Plans a payment of `amount` piconero to `to` and signs it off:
    /// refused when it and the most its fee can be are more than the scan
    /// shows spendable, and counted against the dollar limit. A large one
    /// to a new address is refused with [`SafetyError::NeedsWait`]:
    /// schedule it with [`Self::schedule_xmr_send`]. `others`: the user's
    /// Bitcoin and Litecoin wallets, for the limit's history floor.
    pub fn prepare_xmr_send(
        &self,
        to: &str,
        amount: u64,
        state: &ScanState,
        others: &[&BtcWallet],
    ) -> Result<PreparedXmrSend, WalletError> {
        self.sign_off_xmr(to, amount, state, others, XmrSignOff::New)
    }

    /// Schedules a payment to wait out 24 hours: nothing signed, its value
    /// (with the most its fee can be) held against the dollar limit.
    pub fn schedule_xmr_send(
        &self,
        to: &str,
        amount: u64,
        state: &ScanState,
        others: &[&BtcWallet],
    ) -> Result<UsdScheduledSend, WalletError> {
        let (_, to) = self.plan_xmr(to, amount, state)?;
        let to_text = to.to_string();
        let send = self.xmr_usd_send(&to_text, amount, others)?;
        self.usd_schedule(&send)
    }

    /// Makes the scheduled payment `id` once its wait is over, for exactly
    /// the address and amount scheduled.
    pub fn prepare_scheduled_xmr_send(
        &self,
        id: u64,
        state: &ScanState,
        others: &[&BtcWallet],
    ) -> Result<PreparedXmrSend, WalletError> {
        let scheduled = self
            .load_safety()?
            .usd
            .scheduled
            .iter()
            .find(|s| s.id == id && s.asset == XMR)
            .cloned()
            .ok_or(SafetyError::NoSuchScheduled)?;
        self.sign_off_xmr(
            &scheduled.address,
            scheduled.amount_units,
            state,
            others,
            XmrSignOff::Scheduled(id),
        )
    }

    /// Signs `prepared` from `plan` (`keystead_xmr::plan_payment`: the fee
    /// rate and the rings, from what two operators agree on, made with no
    /// lock held), with this wallet's keys, derived for the signing only.
    /// The outputs it spends are marked pending in `state` before it is
    /// returned: save `state` before handing the payment out.
    pub fn sign_xmr_send(
        &self,
        prepared: &mut PreparedXmrSend,
        state: &mut ScanState,
        plan: Plan,
    ) -> Result<SignedXmr, WalletError> {
        let network = network_for(self.params.network).map_err(xmr_err)?;
        if network != prepared.network {
            return Err(xmr_err("this payment was planned for another network"));
        }
        if prepared.signed {
            return Err(xmr_err(
                "this payment was already signed; review it again to make another",
            ));
        }
        let keys = self.root.with_seed(XmrKeys::from_seed).map_err(xmr_err)?;
        let signed = sign_planned(&keys, plan, &prepared.to, prepared.amount).map_err(xmr_err)?;
        drop(keys);
        mark_pending(state, &signed, now()).map_err(xmr_err)?;
        prepared.signed = true;
        Ok(signed)
    }

    /// A prepared payment went out: the dollar bucket marks it paid.
    pub fn xmr_sent(&self, prepared: PreparedXmrSend) -> Result<(), WalletError> {
        self.usd_mark_paid(prepared.spend_id)
    }

    /// A signed payment was handed out but no node confirmed taking it: it
    /// may still have gone out, so its count stays.
    pub fn xmr_maybe_sent(&self, prepared: PreparedXmrSend) {
        drop(prepared);
    }

    /// A prepared payment never went out: its count is given back (a
    /// scheduled one goes back on the schedule). Refused for one that was
    /// signed: it may be out.
    pub fn xmr_not_sent(&self, prepared: PreparedXmrSend) -> Result<(), WalletError> {
        if prepared.signed {
            return Err(xmr_err("a signed payment may be out; its count stays"));
        }
        match prepared.scheduled {
            Some(held) => self.usd_restore_scheduled(held, prepared.spend_id),
            None => self.usd_release(prepared.spend_id),
        }
    }

    /// Gives back the outputs of the payment `hash`, which two operators
    /// agree they don't have, long after it was signed (the app checks,
    /// XMR stage 4). Its dollar count stays. Never called when handing it
    /// out merely failed: a node that timed out may have passed it on.
    /// Signed, it could still be handed out by anyone holding it, so its
    /// outputs stay marked and the next payment spends one of them
    /// (`keystead_xmr::give_up`, XMR review #1).
    pub fn xmr_forget_unsent(&self, state: &mut ScanState, hash: &[u8; 32]) -> usize {
        give_up(state, hash)
    }

    /// The user's own Monero node in use now, and a change to another one
    /// still waiting out its 24 hours (XMR review #3). Kept sealed in the
    /// safety file, so it can't be edited unnoticed.
    pub fn xmr_own_node(&self) -> Result<(Option<String>, Option<PendingXmrNode>), WalletError> {
        let mut safety = self.load_safety()?;
        Ok(safety.xmr_own_node(now()))
    }

    /// Sets the user's own Monero node (`None`: the pinned public nodes),
    /// by the spending-safety rule (XMR review #3): back to the public
    /// nodes is stricter and applies at once; a node not in use is believed
    /// alone, so it is a loosening: it needs the password and takes effect
    /// 24 hours later, at the time returned. The address is checked
    /// (`keystead_xmr::check_own_node_url`).
    pub fn set_xmr_own_node(
        &self,
        url: Option<&str>,
        password: Option<&str>,
    ) -> Result<Option<u64>, WalletError> {
        let url = url
            .map(keystead_xmr::check_own_node_url)
            .transpose()
            .map_err(xmr_err)?;
        let mut safety = self.load_safety()?;
        if safety.xmr_own_node_loosens(url.as_deref(), now()) {
            let password = password.ok_or(KeystoreError::WrongPasswordOrCorrupt)?;
            keystore::unlock(&self.keystore_path, password, self.params.network)?;
        }
        let at = safety.set_xmr_own_node(url, now());
        self.save_safety(&safety)?;
        Ok(at)
    }

    /// The user's go-ahead to choose decoys again after
    /// [`keystead_xmr::SendError::RingRetry`]: each try shows the nodes asked
    /// a set of outputs holding the real one, so the app asks first, and
    /// offers other nodes (review of stage 3, H-A).
    pub fn xmr_allow_ring_retry(&self, state: &mut ScanState) -> usize {
        allow_ring_retry(state)
    }

    /// The payment, checked: this network, a Monero address that isn't the
    /// wallet's own primary address, above zero, and within what one
    /// payment can spend, leaving at least the least fee
    /// (`keystead_xmr::least_fee`), so one that can never be paid is
    /// refused before it is counted or shown. Whether it covers the fee at
    /// the nodes' rate is known when its inputs are chosen; the dollar
    /// limit counts the most the fee can be.
    fn plan_xmr(
        &self,
        to: &str,
        amount: u64,
        state: &ScanState,
    ) -> Result<(MoneroNetwork, XmrAddress), WalletError> {
        let network = network_for(self.params.network).map_err(xmr_err)?;
        let to = parse_address(to, network).map_err(xmr_err)?;
        let account = self
            .root
            .with_seed(XmrAccount::from_seed)
            .map_err(xmr_err)?;
        let text = to.to_string();
        let own = text == account.primary_address(network)
            || state
                .issued
                .iter()
                .any(|(minor, _)| text == account.subaddress(network, 0, *minor));
        if own {
            return Err(xmr_err("that is one of this wallet's own Monero addresses"));
        }
        if amount == 0 {
            return Err(xmr_err("the amount must be more than zero"));
        }
        let spendable = spendable_in_one(state);
        if amount.saturating_add(least_fee()) > spendable {
            return Err(xmr_err(format!(
                "not enough XMR can be spent now in one payment: {spendable} piconero, and the \
                 payment needs its amount and a network fee"
            )));
        }
        Ok((network, to))
    }

    fn xmr_usd_send<'a>(
        &self,
        to_text: &'a str,
        amount: u64,
        others: &[&BtcWallet],
    ) -> Result<UsdSend<'a>, WalletError> {
        Ok(UsdSend {
            asset: XMR,
            address: to_text,
            amount_units: amount,
            fee_units: MAX_FEE,
            decimals: XMR_DECIMALS,
            usd_value: None,
            confirmed_before: false,
            history_floor: self.wallets_history_floor(others)?,
        })
    }

    fn sign_off_xmr(
        &self,
        to: &str,
        amount: u64,
        state: &ScanState,
        others: &[&BtcWallet],
        how: XmrSignOff,
    ) -> Result<PreparedXmrSend, WalletError> {
        let (network, to) = self.plan_xmr(to, amount, state)?;
        let to_text = to.to_string();
        let send = self.xmr_usd_send(&to_text, amount, others)?;
        let counted_at = self
            .load_safety()
            .ok()
            .and_then(|s| s.usd_price(XMR, now()));
        let (spend_id, scheduled) = match how {
            XmrSignOff::New => (self.usd_sign_off(&send)?, None),
            XmrSignOff::Scheduled(id) => {
                let (held, spend) = self.usd_sign_off_scheduled(id, &send)?;
                (spend, Some(held))
            }
        };
        Ok(PreparedXmrSend {
            network,
            to,
            amount,
            spend_id,
            scheduled,
            counted_at,
            signed: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use keystead_consensus::Network;

    use keystead_xmr::scan::{Lock, Owned};
    use keystead_xmr::ScanState;

    use super::{
        now, xmr_give_up_due, xmr_resend_due, XMR, XMR_GIVE_UP_SECS, XMR_MAINNET_GIVE_UP_BLOCKS,
        XMR_MAINNET_GIVE_UP_SECS, XMR_MAINNET_RESEND_SECS,
    };
    use crate::keystore::KdfParams;
    use crate::phrase::RecoveryPhrase;
    use crate::safety::{MicroUsd, SafetyError, SafetyState};
    use crate::{Wallet, WalletError};

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    /// The BIP-39 test phrase gives ADR 0059's stagenet address on both of
    /// Keystead's test networks; mainnet is refused while its gate is off
    /// (DECISION #87).
    #[test]
    fn the_primary_address_comes_from_the_recovery_phrase() {
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        for network in [Network::Testnet, Network::Regtest] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = Wallet::restore(dir.path(), network, &phrase, "a password", FAST).unwrap();
            assert_eq!(
                wallet.xmr_address().unwrap(),
                "53ePwJoJDV5ZL81653f6b3BWpU5u6XZ2SRdAaM1MxLCGDcTq6mKi9D11ZgN2hbmCdS9j66xu8Wz3J9wgiwkYssLnEExDU4i"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let wallet =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert_eq!(
            wallet.xmr_address().is_err(),
            !keystead_xmr::XMR_MAINNET_ENABLED
        );
    }

    const XMR_COIN: u64 = 1_000_000_000_000;
    /// ADR 0059's stagenet address: another wallet's.
    const SOMEONE: &str = "53ePwJoJDV5ZL81653f6b3BWpU5u6XZ2SRdAaM1MxLCGDcTq6mKi9D11ZgN2hbmCdS9j66xu8Wz3J9wgiwkYssLnEExDU4i";

    /// A synced wallet, XMR at $100.
    fn priced() -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let (wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        let mut state: SafetyState = wallet.load_safety().unwrap();
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        wallet.observe_usd_price(XMR, 100_000_000).unwrap();
        (dir, wallet)
    }

    /// XMR review #3: an own Monero node needs the password and waits a
    /// day; back to the public nodes is at once and asks nothing; an
    /// address that doesn't check out is refused.
    #[test]
    fn an_own_monero_node_needs_the_password_and_waits() {
        let (_d, wallet) = priced();
        let node = "https://node.example:18081";
        assert!(wallet.set_xmr_own_node(Some(node), None).is_err());
        assert!(wallet.set_xmr_own_node(Some(node), Some("wrong")).is_err());
        assert_eq!(wallet.xmr_own_node().unwrap(), (None, None));
        let at = wallet
            .set_xmr_own_node(Some(node), Some("a password"))
            .unwrap()
            .unwrap();
        assert!(at >= now() + 24 * 3600 - 5);
        let (now_used, waiting) = wallet.xmr_own_node().unwrap();
        assert_eq!(now_used, None);
        assert_eq!(waiting.unwrap().url, node);
        assert!(wallet
            .set_xmr_own_node(Some("http://192.168.1.20:18081"), Some("a password"))
            .is_err());
        assert_eq!(wallet.set_xmr_own_node(None, None).unwrap(), None);
        assert_eq!(wallet.xmr_own_node().unwrap(), (None, None));
    }

    /// A scan holding `coins` whole XMR, spendable.
    fn holding(coins: u64) -> ScanState {
        let mut state = ScanState::new(100);
        state.next = 200;
        state.outputs = vec![Owned {
            tx: [1; 32],
            index: 0,
            global_index: 5,
            amount: coins * XMR_COIN,
            major: 0,
            minor: 0,
            height: 150,
            miner: false,
            lock: Lock::None,
            key: [2; 32],
            key_image: [3; 32],
            spent: None,
            wallet_output: vec![1],
            ring: None,
            pending: None,
            ring_tip: 0,
            ring_tries: 0,
            given_up: Vec::new(),
        }];
        state
    }

    #[test]
    fn a_payment_is_checked_before_it_is_counted() {
        let (_d, wallet) = priced();
        let left = || wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        let before = left();
        let state = holding(1);
        let own = wallet.xmr_address().unwrap();
        assert!(wallet
            .prepare_xmr_send(&own, XMR_COIN / 10, &state, &[])
            .is_err());
        // One of its subaddresses handed out for receiving, too; each
        // receive gets a fresh one.
        let mut state = state;
        let sub = wallet.xmr_receive_address(&mut state).unwrap();
        assert!(sub.starts_with('7'), "{sub}");
        assert!(wallet
            .prepare_xmr_send(&sub, XMR_COIN / 10, &state, &[])
            .is_err());
        assert_ne!(wallet.xmr_receive_address(&mut state).unwrap(), sub);
        assert!(wallet.prepare_xmr_send(SOMEONE, 0, &state, &[]).is_err());
        assert!(wallet
            .prepare_xmr_send("4nope", XMR_COIN / 10, &state, &[])
            .is_err());
        // All of it, or all but less than the least fee, leaves too little
        // for the fee: refused before anything is counted.
        assert!(wallet
            .prepare_xmr_send(SOMEONE, XMR_COIN, &state, &[])
            .is_err());
        assert!(wallet
            .prepare_xmr_send(SOMEONE, XMR_COIN - 1, &state, &[])
            .is_err());
        assert!(wallet
            .schedule_xmr_send(
                SOMEONE,
                XMR_COIN - keystead_xmr::least_fee() + 1,
                &state,
                &[]
            )
            .is_err());
        // Nothing was counted.
        assert_eq!(left(), before);
    }

    #[test]
    fn a_payment_is_counted_with_its_most_fee_and_given_back_if_never_signed() {
        let (_d, wallet) = priced();
        let left = || wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        let before = left();
        let state = holding(2);
        let prepared = wallet
            .prepare_xmr_send(SOMEONE, XMR_COIN, &state, &[])
            .unwrap();
        assert_eq!(prepared.amount(), XMR_COIN);
        assert!(prepared.new_recipient());
        // 1.01 XMR at the release's $180 floor, above the $100 test price
        // (Block 2 A1-a): $181.80.
        assert_eq!(before.0 - left().0, 181_800_000);
        wallet.xmr_not_sent(prepared).unwrap();
        assert_eq!(left(), before);
    }

    #[test]
    fn signing_needs_two_operators_and_leaves_an_unsigned_payment_to_give_back() {
        let (_d, wallet) = priced();
        let mut state = holding(2);
        let prepared = wallet
            .prepare_xmr_send(SOMEONE, XMR_COIN, &state, &[])
            .unwrap();
        // Planning (the network work) needs two operators: nothing to sign.
        assert!(keystead_xmr::plan_payment(
            &mut state,
            &[],
            prepared.amount(),
            keystead_xmr::Priority::Normal
        )
        .is_err());
        assert!(prepared.scheduled_id().is_none());
        assert!(state.outputs.iter().all(|o| o.pending.is_none()));
        wallet.xmr_not_sent(prepared).unwrap();
    }

    /// The export of the BIP-39 test phrase: ADR 0059's vectors exactly;
    /// view-only leaves out the spend key and the words.
    #[test]
    fn the_export_holds_the_vectors_keys() {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../tests/vectors/xmr_derivation.json"
        ))
        .unwrap();
        let v = v["vectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["mnemonic"].as_str().unwrap().split(' ').count() == 12)
            .unwrap()
            .clone();
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let wallet =
            Wallet::restore(dir.path(), Network::Testnet, &phrase, "a password", FAST).unwrap();
        let full = wallet.xmr_export(true, 7).unwrap();
        assert_eq!(full.network, "stagenet");
        assert_eq!(full.restore_height, 7);
        assert_eq!(full.address, v["address_stagenet"].as_str().unwrap());
        assert_eq!(full.view_key, v["private_view_key"].as_str().unwrap());
        assert_eq!(full.spend_key.as_deref(), v["private_spend_key"].as_str());
        assert_eq!(full.words.as_deref(), v["monero_mnemonic_25"].as_str());
        let view = wallet.xmr_export(false, 7).unwrap();
        assert!(view.spend_key.is_none() && view.words.is_none());
        assert_eq!(view.view_key, full.view_key);
        let dir = tempfile::tempdir().unwrap();
        let mainnet =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert_eq!(
            mainnet.xmr_export(false, 0).is_err(),
            !keystead_xmr::XMR_MAINNET_ENABLED
        );
    }

    #[test]
    fn a_large_payment_to_a_new_address_waits() {
        let (_d, wallet) = priced();
        let state = holding(10);
        // About $300.
        assert!(matches!(
            wallet.prepare_xmr_send(SOMEONE, 3 * XMR_COIN, &state, &[]),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
        let s = wallet
            .schedule_xmr_send(SOMEONE, 3 * XMR_COIN, &state, &[])
            .unwrap();
        assert_eq!((s.asset.as_str(), s.amount_units), (XMR, 3 * XMR_COIN));
        assert!(wallet
            .prepare_scheduled_xmr_send(s.id, &state, &[])
            .is_err());
        let mut safety = wallet.load_safety().unwrap();
        for item in safety.usd.scheduled.iter_mut() {
            item.ready_at = now().saturating_sub(10);
        }
        wallet.save_safety(&safety).unwrap();
        let prepared = wallet
            .prepare_scheduled_xmr_send(s.id, &state, &[])
            .unwrap();
        assert_eq!(prepared.scheduled_id(), Some(s.id));
        assert_eq!(prepared.to().to_string(), SOMEONE);
        // Never signed: back on the schedule.
        wallet.xmr_not_sent(prepared).unwrap();
        assert_eq!(wallet.load_safety().unwrap().usd.scheduled.len(), 1);
    }

    /// XMR review survey, item 5: on mainnet a payment is handed out for a day and
    /// given up only after nodes would have dropped it; the test networks
    /// keep their half hour.
    #[test]
    fn mainnet_gives_a_payment_up_only_after_nodes_have_dropped_it() {
        let signed = 1_000_000;
        let at = 3_000_000;
        let later = Some(at + XMR_MAINNET_GIVE_UP_BLOCKS);
        assert!(xmr_give_up_due(
            signed,
            signed + XMR_GIVE_UP_SECS,
            at,
            Some(at),
            false
        ));
        assert!(!xmr_give_up_due(
            signed,
            signed + XMR_GIVE_UP_SECS,
            at,
            later,
            true
        ));
        assert!(!xmr_give_up_due(
            signed,
            signed + XMR_MAINNET_GIVE_UP_SECS - 1,
            at,
            later,
            true
        ));
        assert!(xmr_give_up_due(
            signed,
            signed + XMR_MAINNET_GIVE_UP_SECS,
            at,
            later,
            true
        ));
        // XMR review #8: the clock alone isn't enough on mainnet; the chain
        // must have moved 3,600 blocks past the tip at signing too.
        assert!(!xmr_give_up_due(
            signed,
            signed + 30 * XMR_MAINNET_GIVE_UP_SECS,
            at,
            Some(at + XMR_MAINNET_GIVE_UP_BLOCKS - 1),
            true
        ));
        assert!(!xmr_give_up_due(
            signed,
            signed + XMR_MAINNET_GIVE_UP_SECS,
            at,
            None,
            true
        ));
        assert!(xmr_resend_due(
            signed,
            signed + XMR_MAINNET_RESEND_SECS - 1,
            true
        ));
        assert!(!xmr_resend_due(
            signed,
            signed + XMR_MAINNET_RESEND_SECS,
            true
        ));
        assert!(xmr_resend_due(
            signed,
            signed + XMR_MAINNET_GIVE_UP_SECS,
            false
        ));
        // A clock set back since signing gives nothing up.
        assert!(!xmr_give_up_due(signed, signed - 1, at, later, true));
    }
}
