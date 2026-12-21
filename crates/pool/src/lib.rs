//! The official Keystead mining pool (roadmap phase 6, the pool server;
//! ADR 0099, ADR 0055): a stratum server for the KSTD lanes, PPLNS
//! share accounting, the 1% pool fee (0.5% dev fund, 0.5% LP fund), and a
//! ledger that turns matured blocks into an **unsigned** payout plan.
//!
//! Not consensus: the chain can't tell a pool from a solo miner, so the fee
//! lives here. The pool holds no key for the funds and, in this crate, none
//! of its own: templates pay the pool's address, and the server never holds
//! its key. `kstd-pool pay` signs a reserved plan with the operator's hot
//! payout key file, on test networks only (ADR 0105,
//! `docs/plans/pool-payouts.md`).
//!
//! - [`protocol`]: the stratum lines, hostile input, bounded and fuzzed.
//! - [`share`]: jobs, and checking a share's proof of work.
//! - [`pplns`]: the share window, per lane.
//! - [`fee`]: the 1% and the miners' split, exact in base units.
//! - [`ledger`]: blocks found, maturity, orphans, balances, payout plans.
//! - [`payout`]: signing a reserved plan, checked against the ledger.
//! - [`server`]: the TCP server tying them together.

pub mod asic_protocol;
pub mod chain;
pub mod fee;
pub mod ledger;
pub mod parent;
pub mod parent_chain;
pub mod parent_ledger;
pub mod parent_payout;
pub mod payout;
pub mod payout_service;
pub mod pplns;
pub mod protocol;
pub mod send_log;
pub mod server;
pub mod share;
pub mod tls;
