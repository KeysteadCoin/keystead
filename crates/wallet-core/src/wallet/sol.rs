//! Solana through the wallet (ADR 0091; phase 8, S2 and S3): the standard
//! account's address, and its payments. Spending safety lives here, as for
//! Bitcoin: a payment is counted against the one dollar limit, at SOL's own
//! price, before anything is signed, and a large one to a new address
//! waits 24 hours. A signature is made only for a payment signed off here
//! ([`PreparedSolSend`] can't be made elsewhere), and only once a fresh
//! blockhash is in hand, after the user's approval; the seed never leaves
//! this crate.
//!
//! What this wallet can't know, it doesn't claim: the balance comes from
//! servers (the caller passes what two agreed on), and SOL has no history
//! here yet, so no address counts as paid before (the first-send warning
//! and the wait always apply) and only the other coins' histories raise the
//! limit's floor.

use keystead_btc::BtcWallet;
use keystead_sol::{
    cluster_for, parse_address, SignedTransfer, SolAddress, SolKeypair, Transfer, FEE_PER_SIGNATURE,
};

use super::{now, Wallet, WalletError};
use crate::safety::{SafetyError, UsdPrice, UsdScheduledSend, UsdSend};

/// The dollar bucket's name for SOL (ADR 0091 #5: one wallet-wide limit).
pub const SOL: &str = "SOL";
const SOL_DECIMALS: u32 = 9;

fn sol_err(e: impl std::fmt::Display) -> WalletError {
    WalletError::Sol(e.to_string())
}

/// A SOL payment signed off (counted against the dollar limit), not yet
/// signed or sent. Sign it with [`Wallet::sign_sol_send`] just before
/// sending, then hand it to [`Wallet::sol_sent`] or give it back with
/// [`Wallet::sol_not_sent`].
pub struct PreparedSolSend {
    transfer: Transfer,
    spend_id: u64,
    scheduled: Option<UsdScheduledSend>,
    counted_at: Option<UsdPrice>,
    /// Signed already: one sign-off, one payment (review of S3, L1).
    signed: bool,
}

impl std::fmt::Debug for PreparedSolSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedSolSend")
            .field("lamports", &self.transfer.lamports)
            .finish_non_exhaustive()
    }
}

impl PreparedSolSend {
    pub fn to(&self) -> SolAddress {
        self.transfer.to
    }
    pub fn lamports(&self) -> u64 {
        self.transfer.lamports
    }
    pub fn fee(&self) -> u64 {
        FEE_PER_SIGNATURE
    }
    /// Always true for now: SOL has no history here to know otherwise.
    pub fn new_recipient(&self) -> bool {
        true
    }
    /// The price the payment was counted at.
    pub fn counted_at(&self) -> Option<UsdPrice> {
        self.counted_at
    }
}

/// How a SOL payment is signed off.
enum SolSignOff {
    New,
    /// The scheduled payment `id`, whose wait is over.
    Scheduled(u64),
}

impl Wallet {
    /// The address of the standard SOL account, `m/44'/501'/0'/0'`
    /// (Phantom's), holding no private key. Refused on mainnet until SOL's
    /// review (ADR 0091 #7).
    pub fn sol_address(&self) -> Result<SolAddress, WalletError> {
        cluster_for(self.params.network).map_err(sol_err)?;
        // The keypair is wiped when dropped, at the end of the closure.
        Ok(self
            .root
            .with_seed(|seed| SolKeypair::from_seed(seed).address()))
    }

    /// Plans a payment of `lamports` to `to` and signs it off: refused when
    /// it and its fee are more than `spendable` (what the servers agreed
    /// the account can spend, rent kept back), and counted against the
    /// dollar limit. A large one to a new address is refused with
    /// [`SafetyError::NeedsWait`]: schedule it with
    /// [`Self::schedule_sol_send`]. `others`: the user's Bitcoin and
    /// Litecoin wallets, for the limit's history floor.
    pub fn prepare_sol_send(
        &self,
        to: &str,
        lamports: u64,
        spendable: u64,
        others: &[&BtcWallet],
    ) -> Result<PreparedSolSend, WalletError> {
        self.sign_off_sol(to, lamports, spendable, others, SolSignOff::New)
    }

    /// Schedules a payment to wait out 24 hours: nothing signed, its value
    /// (with the fee) held against the dollar limit.
    pub fn schedule_sol_send(
        &self,
        to: &str,
        lamports: u64,
        spendable: u64,
        others: &[&BtcWallet],
    ) -> Result<UsdScheduledSend, WalletError> {
        let transfer = self.plan_sol(to, lamports, spendable)?;
        let to_text = transfer.to.to_string();
        let send = self.sol_usd_send(&to_text, lamports, others)?;
        self.usd_schedule(&send)
    }

    /// Makes the scheduled payment `id` once its wait is over, for exactly
    /// the address and at most the amount scheduled.
    pub fn prepare_scheduled_sol_send(
        &self,
        id: u64,
        spendable: u64,
        others: &[&BtcWallet],
    ) -> Result<PreparedSolSend, WalletError> {
        let scheduled = self
            .load_safety()?
            .usd
            .scheduled
            .iter()
            .find(|s| s.id == id && s.asset == SOL)
            .cloned()
            .ok_or(SafetyError::NoSuchScheduled)?;
        self.sign_off_sol(
            &scheduled.address,
            scheduled.amount_units,
            spendable,
            others,
            SolSignOff::Scheduled(id),
        )
    }

    /// Signs `prepared` with the standard account's key, against
    /// `recent_blockhash` (fetched just now: it expires in a minute or
    /// two). Only a payment signed off here can be signed, and only once:
    /// signing it again with another blockhash would make a second payment
    /// under one count (review of S3, L1).
    pub fn sign_sol_send(
        &self,
        prepared: &mut PreparedSolSend,
        recent_blockhash: &[u8; 32],
    ) -> Result<SignedTransfer, WalletError> {
        cluster_for(self.params.network).map_err(sol_err)?;
        if prepared.signed {
            return Err(WalletError::Sol(
                "this payment was already signed; review it again to make another".into(),
            ));
        }
        let signed = self
            .root
            .with_seed(|seed| {
                prepared
                    .transfer
                    .sign(&SolKeypair::from_seed(seed), recent_blockhash)
            })
            .map_err(sol_err)?;
        prepared.signed = true;
        Ok(signed)
    }

    /// A prepared payment went out: the dollar bucket marks it paid.
    pub fn sol_sent(&self, prepared: PreparedSolSend) -> Result<(), WalletError> {
        self.usd_mark_paid(prepared.spend_id)
    }

    /// A signed payment was handed to the servers but none confirmed
    /// taking it: it may still have gone out (any server that received it
    /// can pass it on until its blockhash expires), so its count stays
    /// until it ages out, and it isn't given back (review of S3, H1).
    /// Nothing marks its address paid either.
    pub fn sol_maybe_sent(&self, prepared: PreparedSolSend) {
        drop(prepared);
    }

    /// A prepared payment never went out: its count is given back (a
    /// scheduled one goes back on the schedule). Refused for one that was
    /// signed: it may be out (use [`Self::sol_maybe_sent`]).
    pub fn sol_not_sent(&self, prepared: PreparedSolSend) -> Result<(), WalletError> {
        if prepared.signed {
            return Err(WalletError::Sol(
                "a signed payment may be out; its count stays".into(),
            ));
        }
        match prepared.scheduled {
            Some(held) => self.usd_restore_scheduled(held, prepared.spend_id),
            None => self.usd_release(prepared.spend_id),
        }
    }

    /// The payment, checked: this network, a Solana address that isn't
    /// ours, above zero, and within what can be spent with its fee.
    fn plan_sol(&self, to: &str, lamports: u64, spendable: u64) -> Result<Transfer, WalletError> {
        let from = self.sol_address()?;
        let to = parse_address(to.trim()).map_err(sol_err)?;
        let transfer = Transfer::new(from, to, lamports).map_err(sol_err)?;
        let needed = lamports.saturating_add(FEE_PER_SIGNATURE);
        if needed > spendable {
            return Err(WalletError::Sol(format!(
                "not enough spendable SOL: {} needed with the network fee, {} can be spent now \
                 (Solana's rent minimum stays in the account)",
                sol_amount(needed),
                sol_amount(spendable)
            )));
        }
        Ok(transfer)
    }

    fn sol_usd_send<'a>(
        &self,
        to_text: &'a str,
        lamports: u64,
        others: &[&BtcWallet],
    ) -> Result<UsdSend<'a>, WalletError> {
        Ok(UsdSend {
            asset: SOL,
            address: to_text,
            amount_units: lamports,
            fee_units: FEE_PER_SIGNATURE,
            decimals: SOL_DECIMALS,
            usd_value: None,
            // No SOL history here: never known from it.
            confirmed_before: false,
            history_floor: self.wallets_history_floor(others)?,
        })
    }

    fn sign_off_sol(
        &self,
        to: &str,
        lamports: u64,
        spendable: u64,
        others: &[&BtcWallet],
        how: SolSignOff,
    ) -> Result<PreparedSolSend, WalletError> {
        let transfer = self.plan_sol(to, lamports, spendable)?;
        let to_text = transfer.to.to_string();
        let send = self.sol_usd_send(&to_text, lamports, others)?;
        let counted_at = self
            .load_safety()
            .ok()
            .and_then(|s| s.usd_price(SOL, now()));
        let (spend_id, scheduled) = match how {
            SolSignOff::New => (self.usd_sign_off(&send)?, None),
            SolSignOff::Scheduled(id) => {
                let (held, spend) = self.usd_sign_off_scheduled(id, &send)?;
                (spend, Some(held))
            }
        };
        Ok(PreparedSolSend {
            transfer,
            spend_id,
            scheduled,
            counted_at,
            signed: false,
        })
    }
}

/// Lamports as SOL ("0.00065024 SOL").
fn sol_amount(lamports: u64) -> String {
    let whole = lamports / 1_000_000_000;
    let frac = lamports % 1_000_000_000;
    if frac == 0 {
        return format!("{whole} SOL");
    }
    let digits = format!("{frac:09}");
    format!("{whole}.{} SOL", digits.trim_end_matches('0'))
}

#[cfg(test)]
mod tests {
    use keystead_consensus::Network;

    use crate::keystore::KdfParams;
    use crate::phrase::RecoveryPhrase;
    use crate::Wallet;

    const FAST: KdfParams = KdfParams {
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    };

    use keystead_sol::{parse_address, SolKeypair, FEE_PER_SIGNATURE};

    use super::{PreparedSolSend, SOL};
    use crate::safety::{MicroUsd, SafetyError, SafetyState};
    use crate::wallet::{now, WalletError};

    const SOL_COIN: u64 = 1_000_000_000;

    /// A wallet synced (by the safety clock), and SOL at `price` dollars
    /// (none if zero).
    fn wallet(price: u64) -> (tempfile::TempDir, Wallet) {
        let dir = tempfile::tempdir().unwrap();
        let (wallet, _) = Wallet::create(dir.path(), Network::Regtest, "a password", FAST).unwrap();
        let mut state: SafetyState = wallet.load_safety().unwrap();
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        if price > 0 {
            wallet.observe_usd_price(SOL, price * 1_000_000).unwrap();
        }
        (dir, wallet)
    }

    fn someone() -> String {
        SolKeypair::from_seed(&[5; 64]).address().to_string()
    }

    fn over(r: &Result<PreparedSolSend, WalletError>) -> bool {
        matches!(
            r,
            Err(WalletError::Safety(SafetyError::OverUsdLimit { .. }))
        )
    }

    /// Counted at SOL's own price before anything is signed: none without
    /// a price; small ones go, large ones to a new address wait; the
    /// signature verifies under this wallet's SOL address.
    #[test]
    fn a_sol_payment_is_counted_at_its_own_price_before_it_is_signed() {
        let (_d, wallet) = wallet(0);
        let plenty = 100 * SOL_COIN;
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap();
        assert!(matches!(
            wallet.prepare_sol_send(&someone(), SOL_COIN / 10, plenty, &[]),
            Err(WalletError::Safety(SafetyError::NoPrice))
        ));
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), left);

        let (_d, wallet) = wallet_priced();
        // 0.1 SOL at $100: $10, with the fee.
        let small = wallet
            .prepare_sol_send(&someone(), SOL_COIN / 10, plenty, &[])
            .unwrap();
        assert!(small.new_recipient() && small.counted_at().unwrap().is_fresh());
        assert_eq!(
            (small.lamports(), small.fee()),
            (SOL_COIN / 10, FEE_PER_SIGNATURE)
        );
        let after = wallet.usd_left_today(MicroUsd::ZERO).unwrap().unwrap();
        assert!(
            after < MicroUsd::dollars(990) && after > MicroUsd::dollars(989),
            "{after:?}"
        );
        let mut small = small;
        let signed = wallet.sign_sol_send(&mut small, &[4; 32]).unwrap();
        // One sign-off, one signature.
        assert!(wallet.sign_sol_send(&mut small, &[5; 32]).is_err());
        let from = wallet.sol_address().unwrap();
        let key = ed25519_dalek::VerifyingKey::from_bytes(from.as_bytes()).unwrap();
        let message = keystead_sol::Transfer::new(from, small.to(), small.lamports())
            .unwrap()
            .message(&[4; 32]);
        key.verify_strict(
            &message,
            &ed25519_dalek::Signature::from_bytes(&signed.signature),
        )
        .unwrap();
        // Signed: it may be out, so it is never given back.
        assert!(wallet.sol_not_sent(small).is_err());
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), Some(after));
        // One never signed is given back.
        let unsigned = wallet
            .prepare_sol_send(&someone(), SOL_COIN / 10, plenty, &[])
            .unwrap();
        wallet.sol_not_sent(unsigned).unwrap();
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), Some(after));
        // 6 SOL = $600 to a new address: it waits.
        assert!(matches!(
            wallet.prepare_sol_send(&someone(), 6 * SOL_COIN, plenty, &[]),
            Err(WalletError::Safety(SafetyError::NeedsWait))
        ));
        // 11 SOL = $1,100: over the day's limit.
        assert!(over(&wallet.prepare_sol_send(
            &someone(),
            11 * SOL_COIN,
            plenty,
            &[]
        )));
    }

    fn wallet_priced() -> (tempfile::TempDir, Wallet) {
        wallet(100)
    }

    /// A large payment waits 24 hours, holding its value; once ready it is
    /// made for exactly what was scheduled, and only as SOL.
    #[test]
    fn a_large_sol_payment_is_scheduled_and_kept_to_its_terms() {
        let (_d, wallet) = wallet_priced();
        let plenty = 100 * SOL_COIN;
        let s = wallet
            .schedule_sol_send(&someone(), 6 * SOL_COIN, plenty, &[])
            .unwrap();
        assert_eq!((s.asset.as_str(), s.amount_units), (SOL, 6 * SOL_COIN));
        assert!(s.ready_at > now());
        // Not ready yet.
        assert!(wallet
            .prepare_scheduled_sol_send(s.id, plenty, &[])
            .is_err());
        // Ready (the wall clock and the chain clock both past it).
        let mut state = wallet.load_safety().unwrap();
        for item in state.usd.scheduled.iter_mut() {
            item.ready_at = now().saturating_sub(10);
        }
        state.observe_chain(now());
        wallet.save_safety(&state).unwrap();
        let made = wallet
            .prepare_scheduled_sol_send(s.id, plenty, &[])
            .unwrap();
        assert_eq!(made.to(), parse_address(&someone()).unwrap());
        assert_eq!(made.lamports(), 6 * SOL_COIN);
        // Failing to go out puts it back on the schedule.
        wallet.sol_not_sent(made).unwrap();
        assert!(wallet
            .load_safety()
            .unwrap()
            .usd
            .scheduled
            .iter()
            .any(|x| x.id == s.id));
    }

    /// Refused before anything is counted: more than can be spent with the
    /// fee (rent kept back by the caller), another chain's address, zero,
    /// oneself; and anything on mainnet.
    #[test]
    fn what_a_sol_payment_cant_be() {
        let (_d, wallet) = wallet_priced();
        let left = wallet.usd_left_today(MicroUsd::ZERO).unwrap();
        let mine = wallet.sol_address().unwrap().to_string();
        let tries = [
            (someone(), SOL_COIN, SOL_COIN), // the fee doesn't fit
            (
                "rltc1qw508d6qejxtdg4y5r3zarvary0c5xw7k9w2y6".into(),
                1,
                SOL_COIN,
            ),
            (
                "bc1qcr8te4kr609gcawutmrza0j4xv80jy8z306fyu".into(),
                1,
                SOL_COIN,
            ),
            (someone(), 0, SOL_COIN),
            (mine, 1, SOL_COIN),
        ];
        for (to, lamports, spendable) in tries {
            let r = wallet.prepare_sol_send(&to, lamports, spendable, &[]);
            assert!(
                matches!(r, Err(WalletError::Sol(_))),
                "{to} {lamports}: {r:?}"
            );
        }
        assert_eq!(wallet.usd_left_today(MicroUsd::ZERO).unwrap(), left);
        let fits = wallet.prepare_sol_send(&someone(), SOL_COIN - FEE_PER_SIGNATURE, SOL_COIN, &[]);
        assert!(fits.is_ok());
    }

    /// The BIP-39 test phrase gives the vectors' standard address
    /// (`tests/vectors/sol_slip10.json`), the same on every test network;
    /// mainnet is refused.
    #[test]
    fn the_standard_address_comes_from_the_recovery_phrase() {
        // "abandon ... about": all-zero entropy.
        let phrase = RecoveryPhrase::from_entropy(&[0u8; 16]).unwrap();
        for network in [Network::Testnet, Network::Regtest] {
            let dir = tempfile::tempdir().unwrap();
            let wallet = Wallet::restore(dir.path(), network, &phrase, "a password", FAST).unwrap();
            assert_eq!(
                wallet.sol_address().unwrap().to_string(),
                "HAgk14JpMQLgt6rVgv7cBQFJWFto5Dqxi472uT3DKpqk"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let wallet =
            Wallet::restore(dir.path(), Network::Mainnet, &phrase, "a password", FAST).unwrap();
        assert!(wallet.sol_address().is_err());
    }
}
