//! Kept peers: the ones the operator named (`kstd-node --connect`), redialled
//! whenever their connection is lost, with a backoff so a dead one isn't
//! hammered. Discovery may never pick such a peer again by itself: it uses
//! the built-in seeds only when its address book has no one else
//! (2026-11-28: the pool's node had lost its link to seed1 this way).
//!
//! This module is the schedule alone, in whole seconds; the node's thread
//! ([`crate::node::Node::keep_connected`]) checks each peer and dials.

/// The first wait before redialling, after a loss or a failed dial.
pub const FIRST_RETRY_SECS: u64 = 10;
/// The longest wait between dials of a peer that can't be reached.
pub const MAX_RETRY_SECS: u64 = 600;
/// A connection that has held this long resets the backoff: a peer that
/// keeps dropping soon after connecting backs off as one that can't be
/// reached does.
pub const STABLE_SECS: u64 = 300;

/// Where a kept peer stands when it is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// An outbound connection to it is open.
    Connected,
    /// A dial to it is under way.
    Dialling,
    /// Neither.
    Down,
}

/// What the check asks of the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Newly connected (to be said once).
    Connected,
    /// The connection was lost: the next dial is in this many seconds.
    Lost {
        retry_in: u64,
    },
    /// Dial it now; if that fails, the next dial is in this many seconds.
    Dial {
        retry_in: u64,
    },
}

/// One kept peer's schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptPeer {
    /// The wait after the next failure.
    delay: u64,
    /// No dial before this time.
    next_dial_at: u64,
    /// Since when its connection has been open, if it is.
    up_since: Option<u64>,
}

impl KeptPeer {
    /// A peer to dial at once (`now`).
    pub fn new(now: u64) -> Self {
        Self {
            delay: FIRST_RETRY_SECS,
            next_dial_at: now,
            up_since: None,
        }
    }

    /// One check at `now`, the peer as `seen`.
    pub fn check(&mut self, now: u64, seen: Seen) -> Step {
        match seen {
            Seen::Connected => match self.up_since {
                None => {
                    self.up_since = Some(now);
                    Step::Connected
                }
                Some(since) => {
                    if now.saturating_sub(since) >= STABLE_SECS {
                        self.delay = FIRST_RETRY_SECS;
                    }
                    Step::Nothing
                }
            },
            Seen::Dialling => Step::Nothing,
            Seen::Down => {
                if self.up_since.take().is_some() {
                    self.next_dial_at = now.saturating_add(self.delay);
                    return Step::Lost {
                        retry_in: self.delay,
                    };
                }
                if now < self.next_dial_at {
                    return Step::Nothing;
                }
                let retry_in = self.delay;
                self.next_dial_at = now.saturating_add(retry_in);
                self.delay = retry_in.saturating_mul(2).min(MAX_RETRY_SECS);
                Step::Dial { retry_in }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreachable_peer_is_dialled_at_once_then_ever_less_often() {
        let mut p = KeptPeer::new(1_000);
        let mut t = 1_000;
        let mut gaps = Vec::new();
        let mut last = None;
        // Down for an hour, checked every 5 s as the node does.
        while t < 1_000 + 3_600 {
            if let Step::Dial { .. } = p.check(t, Seen::Down) {
                if let Some(l) = last {
                    gaps.push(t - l);
                }
                last = Some(t);
            }
            t += 5;
        }
        assert_eq!(&gaps[..7], &[10, 20, 40, 80, 160, 320, 600]);
        assert!(gaps[7..].iter().all(|g| *g == 600), "{gaps:?}");
    }

    #[test]
    fn a_dial_under_way_is_left_alone() {
        let mut p = KeptPeer::new(0);
        assert_eq!(p.check(0, Seen::Down), Step::Dial { retry_in: 10 });
        assert_eq!(p.check(5, Seen::Dialling), Step::Nothing);
        assert_eq!(p.check(50, Seen::Dialling), Step::Nothing);
    }

    #[test]
    fn a_lost_connection_is_said_and_redialled_after_the_wait() {
        let mut p = KeptPeer::new(0);
        assert_eq!(p.check(0, Seen::Down), Step::Dial { retry_in: 10 });
        assert_eq!(p.check(1, Seen::Connected), Step::Connected);
        assert_eq!(p.check(400, Seen::Connected), Step::Nothing);
        // Held over STABLE_SECS: the wait is back to the first.
        assert_eq!(p.check(405, Seen::Down), Step::Lost { retry_in: 10 });
        assert_eq!(p.check(410, Seen::Down), Step::Nothing);
        assert_eq!(p.check(415, Seen::Down), Step::Dial { retry_in: 10 });
    }

    #[test]
    fn a_peer_that_keeps_dropping_backs_off() {
        let mut p = KeptPeer::new(0);
        let mut t = 0;
        let mut waits = Vec::new();
        for _ in 0..5 {
            // Dial, connect, drop a few seconds later.
            loop {
                if let Step::Dial { .. } = p.check(t, Seen::Down) {
                    break;
                }
                t += 1;
            }
            assert_eq!(p.check(t + 1, Seen::Connected), Step::Connected);
            match p.check(t + 3, Seen::Down) {
                Step::Lost { retry_in } => waits.push(retry_in),
                other => panic!("{other:?}"),
            }
            t += 3;
        }
        assert_eq!(waits, vec![20, 40, 80, 160, 320]);
    }
}
