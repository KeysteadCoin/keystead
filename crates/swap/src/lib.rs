//! The atomic-swap state machine (`docs/design/atomic-swaps.md`, ADR 0088).
//!
//! Pure: no network, no clock, no keys. The wallet tells it what it has
//! seen on both chains and what it has already sent, and it answers with
//! the one thing to do next. Keeping the decision here, apart from the
//! code that talks to chains, is what lets every timeout and failure path
//! be tested exhaustively.
//!
//! Two locks: the **first** is the maker's, on the chain of what the maker
//! gives; the **second** is the taker's, on the other chain. Heights are
//! each chain's own; deadlines are the heights from which a lock's refund
//! is valid on its chain.

/// Which side of the swap this wallet is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    /// Posted the offer: holds the secret, locks first, claims first.
    Maker,
    /// Took the offer: locks second, claims last with the revealed secret.
    Taker,
}

/// A wallet has at most this many swaps open at once (taken and not yet
/// Done or refunded) and won't take or accept another (owner, 2026-10-26,
/// ADR 0089). A rule of honest wallets, not something a counterparty can
/// check: it limits how much an ordinary user can tie up, not an attacker.
pub const MAX_OPEN_SWAPS: usize = 3;

/// The margins a swap runs with, in blocks of the chain each applies to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Margins {
    /// The taker locks only while at least this many of the first lock's
    /// blocks remain before its refund opens (first chain).
    pub taker_min_remaining: u64,
    /// The maker claims the second lock only while at least this many
    /// blocks remain before its refund opens (second chain): near the
    /// boundary the taker's refund may be seen first (ADR 0088 #12).
    pub maker_claim_margin: u64,
    /// The taker gives up if the first lock hasn't been seen by this height
    /// of the first chain (nothing of the taker's is locked yet).
    pub taker_gives_up_at: u64,
}

/// The least time, in seconds, the taker's wallet must expect between its
/// own lock's refund opening and the maker's (6.10 review S-4,
/// `htlc-pinning.md` §2). A maker that pins its claim of the taker's lock
/// must have it in mempools by the taker's refund height, or the refund is
/// mined; from then the taker needs time to see the claim (the mempool
/// check's interval), get its own claim of the first lock mined (and, on
/// KSTD, final), and slack for being offline.
// DECISION #43: 6 hours, `htlc-pinning.md` §2's proposal; tune on signet.
pub const MIN_DEADLINE_GAP_SECS: u64 = 6 * 3_600;

/// How fast a chain makes blocks, for [`deadline_gap_secs`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pace {
    /// The chain's target spacing (KSTD 60 s, BTC 600 s, LTC 150 s).
    pub nominal_secs: u64,
    /// The spacing seen recently on this chain, if measured (KSTD: from
    /// the last voter period's block timestamps).
    pub measured_secs: Option<u64>,
}

impl Pace {
    /// The shortest time `blocks` blocks may plausibly take: at the faster
    /// of the nominal and measured spacing, less two standard deviations
    /// (block times are exponential, so `n` blocks spread by `√n`).
    pub fn fastest(&self, blocks: u64) -> u64 {
        let secs = self
            .measured_secs
            .map_or(self.nominal_secs, |m| m.min(self.nominal_secs));
        secs.saturating_mul(blocks.saturating_sub(blocks.saturating_mul(4).isqrt()))
    }

    /// The longest: at the slower spacing, plus two standard deviations.
    pub fn slowest(&self, blocks: u64) -> u64 {
        let secs = self
            .measured_secs
            .map_or(self.nominal_secs, |m| m.max(self.nominal_secs));
        secs.saturating_mul(blocks.saturating_add(blocks.saturating_mul(4).isqrt()))
    }
}

/// The real gap between the two refunds, in seconds, at the moment the
/// taker would lock, taken pessimistically: the first lock's refund as soon
/// as it can plausibly open, the second's as late as it can. Negative when
/// the second refund may open after the first, which is the order a
/// maker exploits (S-4).
///
/// - `first_blocks_left`: blocks of the first chain until the maker's
///   refund opens.
/// - `second_blocks_left`: blocks of the second chain until the taker's
///   refund would open, counted from now: a Bitcoin or Litecoin lock's
///   absolute height less the tip; a KSTD lock's relative wait, since it
///   starts only once that lock is mined.
/// - `second_mining_secs`: for a relative (KSTD) second lock, the most the
///   lock may wait to be mined; 0 for an absolute one.
pub fn deadline_gap_secs(
    first_blocks_left: u64,
    first: &Pace,
    second_blocks_left: u64,
    second: &Pace,
    second_mining_secs: u64,
) -> i128 {
    i128::from(first.fastest(first_blocks_left))
        - i128::from(second.slowest(second_blocks_left))
        - i128::from(second_mining_secs)
}

/// A lock as this wallet knows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lock {
    /// Not sent by its owner (as far as this wallet knows).
    NotSent,
    /// Sent by this wallet, not yet seen on its chain. Never sent twice:
    /// the wallet re-broadcasts the same transaction instead.
    Sent,
    /// Seen on its chain.
    Seen(Seen),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Seen {
    /// Pays the agreed amount to the agreed script: hash, keys and wait
    /// (for KSTD, ADR 0088 #13). A lock that doesn't is never acted on.
    pub as_agreed: bool,
    /// Final (KSTD) or with the agreed confirmations (BTC).
    pub settled: bool,
    /// The height of its chain from which its refund is valid.
    pub refund_at: u64,
    pub spent: Option<SpentBy>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpentBy {
    Claim,
    Refund,
}

/// Everything the wallet knows, refreshed before each decision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    pub first: Lock,
    pub second: Lock,
    /// The tips of the first and second chains.
    pub first_height: u64,
    pub second_height: u64,
    /// The maker always knows it; the taker once the maker's claim of the
    /// second lock has revealed it (the wallet reads it from that spend).
    pub secret_known: bool,
    /// A claim or refund this wallet has sent and not yet seen confirmed.
    /// While one is pending the machine waits instead of sending another.
    pub spend_pending: bool,
    /// The pending spend, if any, is our claim (not a refund). A taker's
    /// refund that a pinned claim keeps out of every block must not stop
    /// it claiming the first lock once the secret shows (review F-1).
    pub claim_pending: bool,
}

/// The one thing to do next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Maker: send the first lock.
    LockFirst,
    /// Taker: send the second lock.
    LockSecond,
    /// Maker: claim the second lock, revealing the secret.
    ClaimSecond,
    /// Taker: claim the first lock with the revealed secret.
    ClaimFirst,
    /// Maker: take the first lock back.
    RefundFirst,
    /// Taker: take the second lock back.
    RefundSecond,
    /// Nothing to do yet; decide again when something changes.
    Wait,
    /// Finished; nothing of this wallet's is locked any more.
    Done(Outcome),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// We received the other coin.
    Swapped,
    /// Our coin came back.
    Refunded,
    /// Nothing of ours was ever locked.
    NothingLocked,
    /// Our coin went to the other side and we didn't collect theirs. Only
    /// reachable by missing our own deadline (the app closed too long), or
    /// by a lock that wasn't as agreed being spent; shown plainly.
    Lost,
}

/// What this wallet should do next.
pub fn next(role: Role, margins: &Margins, view: &View) -> Action {
    match role {
        Role::Maker => maker(margins, view),
        Role::Taker => taker(margins, view),
    }
}

fn maker(m: &Margins, v: &View) -> Action {
    let first = match v.first {
        // The maker decides to start by locking; before that, nothing's at
        // stake (the wallet calls `next` only for a swap it has begun).
        Lock::NotSent => return Action::LockFirst,
        Lock::Sent => return Action::Wait,
        Lock::Seen(first) => first,
    };
    // The secret is revealed only by our claim of the second lock.
    let claimed_second = matches!(v.second, Lock::Seen(s) if s.spent == Some(SpentBy::Claim));
    match first.spent {
        Some(SpentBy::Refund) => {
            return Action::Done(if claimed_second {
                Outcome::Swapped
            } else {
                Outcome::Refunded
            })
        }
        Some(SpentBy::Claim) => {
            // The taker had the secret, so our claim of the second lock is
            // out (perhaps still unconfirmed): see it through, past the
            // margin if need be, since the secret is public now.
            return match v.second {
                _ if claimed_second => Action::Done(Outcome::Swapped),
                Lock::Seen(s) if s.spent.is_none() => {
                    if v.spend_pending {
                        Action::Wait
                    } else {
                        Action::ClaimSecond
                    }
                }
                _ => Action::Done(Outcome::Lost),
            };
        }
        None => {}
    }
    if claimed_second {
        // Ours now is the second coin; the first is the taker's to claim.
        // An honest maker never refunds it, even past the deadline.
        return Action::Done(Outcome::Swapped);
    }
    if v.spend_pending {
        return Action::Wait;
    }
    if let Lock::Seen(second) = v.second {
        let in_time = v.second_height.saturating_add(m.maker_claim_margin) < second.refund_at;
        if second.as_agreed && second.settled && second.spent.is_none() && in_time {
            return Action::ClaimSecond;
        }
    }
    if v.first_height >= first.refund_at {
        return Action::RefundFirst;
    }
    Action::Wait
}

fn taker(m: &Margins, v: &View) -> Action {
    let second = match v.second {
        Lock::NotSent => {
            return match v.first {
                Lock::Seen(first)
                    if first.as_agreed
                        && first.settled
                        && first.spent.is_none()
                        && v.first_height.saturating_add(m.taker_min_remaining)
                            <= first.refund_at =>
                {
                    Action::LockSecond
                }
                // Too late to lock safely, or the maker never locked, or
                // locked something else: walk away, nothing of ours locked.
                Lock::Seen(first)
                    if !first.as_agreed
                        || first.spent.is_some()
                        || v.first_height.saturating_add(m.taker_min_remaining)
                            > first.refund_at =>
                {
                    Action::Done(Outcome::NothingLocked)
                }
                _ if v.first_height >= m.taker_gives_up_at => Action::Done(Outcome::NothingLocked),
                _ => Action::Wait,
            };
        }
        Lock::Sent => return Action::Wait,
        Lock::Seen(second) => second,
    };
    let first_claimed_by_us =
        matches!(v.first, Lock::Seen(f) if f.spent == Some(SpentBy::Claim)) && v.secret_known;
    match second.spent {
        Some(SpentBy::Refund) => return Action::Done(Outcome::Refunded),
        Some(SpentBy::Claim) => {
            // The maker claimed and so revealed the secret: claim the first
            // lock for as long as it is unspent, deadline or not (a late
            // claim can still win if the maker hasn't refunded).
            return match v.first {
                Lock::Seen(f) if f.spent.is_none() => {
                    if v.spend_pending || !v.secret_known {
                        Action::Wait
                    } else {
                        Action::ClaimFirst
                    }
                }
                _ if first_claimed_by_us => Action::Done(Outcome::Swapped),
                _ => Action::Done(Outcome::Lost),
            };
        }
        None => {
            // The secret is known before the maker's claim of our lock is
            // mined: seen in a mempool (HTLC pinning, ADR 0117 mempool watch). A
            // maker can keep that claim unmined, pinned so our refund
            // can't replace it, until its own lock's refund opens. So
            // claim the first lock now, not once the claim confirms.
            if v.secret_known {
                match v.first {
                    // Even past a pending refund of ours: it can't get past
                    // a pinned claim, and the first lock is ours to take
                    // now (review F-1). Only a claim already out waits.
                    Lock::Seen(f) if f.spent.is_none() => {
                        return if v.claim_pending {
                            Action::Wait
                        } else {
                            Action::ClaimFirst
                        };
                    }
                    // Ours is the first coin now; the second is the
                    // maker's to claim. An honest taker never refunds it.
                    _ if first_claimed_by_us => return Action::Done(Outcome::Swapped),
                    _ => {}
                }
            }
        }
    }
    if v.spend_pending {
        return Action::Wait;
    }
    if v.second_height >= second.refund_at {
        return Action::RefundSecond;
    }
    Action::Wait
}
