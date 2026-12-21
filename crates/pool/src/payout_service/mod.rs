//! `kstd-payout`: a KSTD payout service for stock pool software (payout
//! plan `docs/plans/kstd-payout-service.md` §2). A Bitcoin-compatible
//! subset of the wallet RPC (`sendmany`, `sendtoaddress`, `getbalance`,
//! `validateaddress`, `gettransaction`) over the operator's own `kstd-node`,
//! signing with the pool's one hot payout key
//! ([`keystead_wallet_core::payout_key::PayoutKey`]).

pub mod amount;
pub mod build;
pub mod follow;
pub mod journal;
pub mod node;
pub mod rpc;
