//! Watching how far the chain's block times trail real time (ADR 0070's
//! addendum, owner 2026-10-22). Under the escape's literal wording with
//! option A, honest templates stamp at most 599 s after their parent, so an
//! attacker who stamps its blocks as early as the rules allow can hold the
//! chain's clock back while blocks keep coming. Nothing in consensus can
//! see that (the timestamps are all valid); a node can, by comparing when
//! each new tip reached it with the time it claims. Node policy only.

use std::collections::VecDeque;

/// Tips judged together.
pub const WINDOW: usize = 6;
/// How far behind real time every one of them must be for a warning: 30
/// minutes (owner).
pub const LAG_LIMIT_SECS: u64 = 1_800;
/// All of them must have reached this node within this long: a quiet chain
/// (no new blocks) is not a lagging one.
pub const FRESH_SECS: u64 = 7_200;
/// Slack when deciding whether the lag is shrinking (a node catching up on
/// old blocks sees it fall block after block; that isn't the attack).
const SHRINK_SLACK_SECS: u64 = 60;

/// The last few tips: when each reached this node, and the time it claims.
#[derive(Debug, Default)]
pub struct ClockWatch {
    tips: VecDeque<(u64, u64)>,
    warned: bool,
}

/// What a new tip changed about the warning.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    /// The chain's clock now trails real time by this many seconds.
    Started(u64),
    /// It no longer does.
    Cleared,
    Unchanged,
}

impl ClockWatch {
    /// A tip reached this node at `received`, stamped `stamp`.
    pub fn note(&mut self, received: u64, stamp: u64) -> Change {
        self.tips.push_back((received, stamp));
        if self.tips.len() > WINDOW {
            self.tips.pop_front();
        }
        let lag = self.lag(received);
        match (lag, self.warned) {
            (Some(lag), false) => {
                self.warned = true;
                Change::Started(lag)
            }
            (None, true) => {
                self.warned = false;
                Change::Cleared
            }
            _ => Change::Unchanged,
        }
    }

    /// How far the chain's clock trails real time at `now`, if it does by
    /// more than [`LAG_LIMIT_SECS`]: the least lag among the last
    /// [`WINDOW`] tips, all of them fresh, and not shrinking.
    pub fn lag(&self, now: u64) -> Option<u64> {
        if self.tips.len() < WINDOW {
            return None;
        }
        let lags: Vec<u64> = self
            .tips
            .iter()
            .map(|(received, stamp)| received.saturating_sub(*stamp))
            .collect();
        let fresh = self
            .tips
            .iter()
            .all(|(received, _)| now.saturating_sub(*received) <= FRESH_SECS);
        let (first, last) = (lags[0], lags[lags.len() - 1]);
        let shrinking = last.saturating_add(SHRINK_SLACK_SECS) < first;
        let least = lags.iter().copied().min().unwrap_or(0);
        (fresh && !shrinking && least > LAG_LIMIT_SECS).then_some(least)
    }
}

/// The warning shown for a lag, in plain words.
pub fn warning(lag_secs: u64) -> String {
    format!(
        "block times trail real time by {} minutes: someone may be stamping blocks early to hold the chain's clock back (ADR 0070)",
        lag_secs / 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds tips a minute apart from `start`, each `lag` behind.
    fn feed(watch: &mut ClockWatch, start: u64, count: u64, lag: u64) -> Vec<Change> {
        (0..count)
            .map(|i| {
                let received = start + 60 * i;
                watch.note(received, received - lag)
            })
            .collect()
    }

    #[test]
    fn a_chain_on_time_never_warns() {
        let mut watch = ClockWatch::default();
        let changes = feed(&mut watch, 100_000, 20, 30);
        assert!(changes.iter().all(|c| *c == Change::Unchanged));
        assert_eq!(watch.lag(100_000 + 60 * 20), None);
    }

    #[test]
    fn a_steady_lag_past_the_limit_warns_once_then_clears() {
        let mut watch = ClockWatch::default();
        let changes = feed(&mut watch, 100_000, 8, LAG_LIMIT_SECS + 300);
        // Only once the window is full.
        assert!(changes[..WINDOW - 1]
            .iter()
            .all(|c| *c == Change::Unchanged));
        assert_eq!(changes[WINDOW - 1], Change::Started(LAG_LIMIT_SECS + 300));
        assert!(changes[WINDOW..].iter().all(|c| *c == Change::Unchanged));
        // Back on time: cleared as soon as one tip in the window isn't
        // behind.
        let received = 100_000 + 60 * 8;
        assert_eq!(watch.note(received, received - 10), Change::Cleared);
    }

    #[test]
    fn a_lag_at_or_under_the_limit_doesnt_warn() {
        let mut watch = ClockWatch::default();
        let changes = feed(&mut watch, 100_000, 10, LAG_LIMIT_SECS);
        assert!(changes.iter().all(|c| *c == Change::Unchanged));
    }

    #[test]
    fn one_honest_tip_on_time_holds_the_warning_off() {
        let mut watch = ClockWatch::default();
        feed(&mut watch, 100_000, WINDOW as u64 - 1, 4_000);
        let received = 100_000 + 60 * (WINDOW as u64 - 1);
        assert_eq!(watch.note(received, received - 5), Change::Unchanged);
    }

    #[test]
    fn a_node_catching_up_on_old_blocks_doesnt_warn() {
        // Initial sync: old blocks arrive faster than they were mined, so
        // the lag falls block after block, however large it is.
        let mut watch = ClockWatch::default();
        let mut changes = Vec::new();
        for i in 0..20u64 {
            let received = 100_000 + 2 * i;
            let stamp = 10_000 + 60 * i;
            changes.push(watch.note(received, stamp));
        }
        assert!(changes.iter().all(|c| *c == Change::Unchanged));
    }

    #[test]
    fn a_quiet_chain_isnt_a_lagging_one() {
        let mut watch = ClockWatch::default();
        feed(&mut watch, 100_000, WINDOW as u64, 4_000);
        let last = 100_000 + 60 * (WINDOW as u64 - 1);
        assert!(watch.lag(last).is_some());
        // Hours later, with no new block, the window isn't fresh.
        assert_eq!(watch.lag(last + FRESH_SECS + 60 * WINDOW as u64), None);
    }

    #[test]
    fn a_growing_lag_still_warns() {
        let mut watch = ClockWatch::default();
        let mut started = None;
        for i in 0..10u64 {
            let received = 100_000 + 240 * i;
            let stamp = 100_000 - 2_000 + 60 * i;
            if let Change::Started(lag) = watch.note(received, stamp) {
                started = Some(lag);
            }
        }
        assert!(started.is_some_and(|lag| lag > LAG_LIMIT_SECS));
    }
}
