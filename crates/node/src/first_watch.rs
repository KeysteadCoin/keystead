//! Whether a finality key's watch may begin on this computer (ADR 0079 #3,
//! ADR 0120): the one rule the wallet app and the headless signer
//! (`--finality-seed`) both follow, so they can't drift apart.
//!
//! A key whose chain isn't confirmed here yet (its first start on this
//! computer, a restored wallet, a new signing record) begins its watch
//! only when:
//! 1. peers in [`CONFIRMING_GROUPS`] network groups confirm the tip: the
//!    usual watch; or
//! 2. [`CONFIRMING_SEEDS`] release-pinned seeds confirm it, known by the key
//!    each proved on its encrypted connection, and no dialled peer shows a
//!    conflicting branch: the long watch
//!    (`keystead_wallet_core::wallet::LONG_WATCH_EPOCHS`). A conflicting
//!    branch seen before it ends stops it; it begins again later.
//!
//! The caller remembers the confirmation (the wallet's "already passed on
//! this computer" mark, the record's flag) when path 1 passes, or when the
//! long watch has ended. Later starts then use the usual watch at once.
//!
//! Node policy, not consensus.

use crate::node::{Node, WatchGate, CONFIRMING_GROUPS, CONFIRMING_SEEDS};

/// What the caller does now ([`step`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Don't begin the watch yet.
    Wait(Waiting),
    /// Begin the usual watch.
    BeginUsual,
    /// Begin the long watch (path 2).
    BeginLong,
    /// The long watch met a conflicting branch: end it, sign nothing, and
    /// look again later.
    StopLong,
    /// The watch has begun: go on with it.
    Go,
}

/// Why a watch waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waiting {
    /// Too few confirm the tip yet: peers in `groups` network groups and
    /// `seeds` pinned seeds so far. With no seed either, the signer can't
    /// begin until it reaches some.
    Confirmations { groups: usize, seeds: usize },
    /// A dialled peer shows a conflicting branch.
    Conflict,
}

/// The step for a key: `unconfirmed` while its chain isn't confirmed on
/// this computer yet, `watching` once its watch has begun this session,
/// `long` while that watch is the long one.
pub fn step(node: &Node, unconfirmed: bool, watching: bool, long: bool) -> Step {
    if !node.confirms_before_watch() || !unconfirmed {
        return if watching { Step::Go } else { Step::BeginUsual };
    }
    if watching {
        // Only the long watch rests on the seeds' word: it ends at the
        // first sign of another branch.
        return if long && node.branch_conflict() {
            Step::StopLong
        } else {
            Step::Go
        };
    }
    match node.watch_gate() {
        WatchGate::Groups => Step::BeginUsual,
        WatchGate::Seeds => Step::BeginLong,
        WatchGate::Conflict => Step::Wait(Waiting::Conflict),
        WatchGate::Waiting { groups, seeds } => {
            Step::Wait(Waiting::Confirmations { groups, seeds })
        }
    }
}

/// The plain words for a wait, for the node log.
pub fn log_text(waiting: Waiting) -> String {
    match waiting {
        Waiting::Confirmations { groups, seeds: 0 } => format!(
            "waiting to confirm the chain before the watch: peers in {groups} of \
             {CONFIRMING_GROUPS} network groups confirm it, and no seed server is \
             reachable either (it needs {CONFIRMING_GROUPS} groups, or {CONFIRMING_SEEDS} \
             seed servers); not signing until then"
        ),
        Waiting::Confirmations { groups, seeds } => format!(
            "waiting to confirm the chain before the watch: peers in {groups} of \
             {CONFIRMING_GROUPS} network groups and {seeds} of {CONFIRMING_SEEDS} seed \
             servers confirm it; not signing until then"
        ),
        Waiting::Conflict => "waiting: a peer shows a conflicting branch of the chain; \
                              not signing until no peer does"
            .into(),
    }
}
