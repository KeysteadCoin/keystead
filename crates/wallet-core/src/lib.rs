//! Keys, signing, and transaction building. No UI code.
//!
//! Layers, bottom up:
//! - [`keys`]: single keys and input signing.
//! - [`phrase`], [`hd`]: the recovery phrase and the keys derived from it.
//! - [`keystore`]: the password-encrypted wallet file.
//! - [`message`]: signed messages (proof of owning an address).
//! - [`link`]: payment links (`keystead:` requests to be paid).
//! - [`source`]: the interface to chain data (full node or light client).
//! - [`safety`]: spending limits and the 24-hour safety wait.
//! - [`slip39`]: SLIP-39 recovery pieces for family recovery.
//! - [`inheritance`]: inheritance plan notes, heir and claim codes.
//! - [`swap`], [`swap_note`]: the KSTD side of atomic swaps and the
//!   encrypted recovery note each lock transaction carries.
//! - [`sealed`]: sealed blobs beside the wallet (the app's swap records).
//! - [`wallet`]: addresses, balance, history, and sending.

// `test-util` makes first prices count as long established (the spending
// limit's test seam, `safety::test_seam`): never in an optimised build.
#[cfg(all(feature = "test-util", not(debug_assertions)))]
compile_error!("keystead-wallet-core's test-util feature is for debug test builds only");

pub mod announcement;
pub mod at_rest;
pub mod family;
pub mod ffg_signer;
pub mod finality;
pub mod hd;
pub mod inheritance;
mod key_file;
pub mod keys;
pub mod keystore;
pub mod link;
pub mod message;
pub mod payout_key;
pub mod phrase;
pub mod private_file;
pub mod rollback;
pub mod safety;
pub mod scam;
pub mod sealed;
pub mod service_key;
pub mod slip39;
pub mod source;
pub mod swap;
pub mod swap_note;
pub mod wallet;

pub use hd::{HdRoot, KeyChain};
pub use keys::{
    address_for, inheritance_policy, sign_hashlock_input, sign_input, sign_policy_input, KeyError,
    SecretKey,
};
pub use phrase::{PhraseError, RecoveryPhrase};
pub use source::{ChainSource, SourceError};
pub use wallet::{
    commission_bp, Balance, ClaimSearch, ClaimStatus, CoinState, DelegationStake, FinalitySigning,
    HelperTerms, HistoryDetail, HistoryEntry, PlanStatus, PreparedDelegation, PreparedNodeRecord,
    PreparedSend, PreparedStaking, RequestAddress, SendOptions, StakingMove, SyncReport,
    UnlockingCoin, Wallet, WalletCoin, WalletError, WalletStake, DOPPELGANGER_EPOCHS,
    DOPPELGANGER_EXTRA_MAX, FEE_PER_BYTE, MAX_CHOSEN_COINS, MAX_FEE_PER_BYTE, MIN_FEE_PER_BYTE,
};
