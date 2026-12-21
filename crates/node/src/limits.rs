//! Small node-wide limits on work peers can make this node do (pentest
//! 2026-10). Node policy only: none of this decides which blocks or
//! transactions are valid.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use keystead_common::Hash256;

/// RandomX caches built for seeds no block on this chain has used yet, at
/// most one per this long, whoever asks (pentest F-13). A cache costs
/// about 1.5 s of a core and 256 MB; an honest merged miner introduces a
/// new seed only when Monero changes its own (about every 68 hours), and
/// the seed rule lets a chain introduce one at most every 128 blocks.
pub const SEED_BUILD_EVERY: Duration = Duration::from_secs(60);

/// One node-wide allowance for building a RandomX cache for a seed this
/// chain has never used, which any peer can name in a block it makes up
/// (pentest F-13). Shared by every connection, so many addresses buy no
/// more builds than one.
///
/// The merge-mining listener keeps its own allowance of the same size
/// (`crate::merge_mining`): sharing this one with it would let a P2P flood
/// keep the listener from ever learning Monero's next seed (pentest F-4).
#[derive(Default)]
pub struct SeedBuildLimit {
    last: Option<Instant>,
}

impl SeedBuildLimit {
    /// Whether a build may start now; if so, it's counted.
    pub fn allow(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < SEED_BUILD_EVERY)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// Blocks put off on one connection because the new-seed allowance was
/// used up (pentest F-13): each is asked for again [`SEED_BUILD_EVERY`]
/// later, never refused for good, so a flood of made-up seeds from other
/// addresses can't keep out the block that introduces Monero's next seed.
/// Bounded: past [`MAX_RETRY_LATER`] the one due soonest is dropped (it
/// can still be fetched when announced again).
#[derive(Default)]
pub struct RetryLater {
    due: BTreeMap<Hash256, Instant>,
}

/// Blocks one connection waits to ask for again, at most.
pub const MAX_RETRY_LATER: usize = 64;

impl RetryLater {
    /// Puts `hash` off until [`SEED_BUILD_EVERY`] after `now`.
    pub fn insert(&mut self, hash: Hash256, now: Instant) {
        if self.due.len() >= MAX_RETRY_LATER && !self.due.contains_key(&hash) {
            let soonest = self
                .due
                .iter()
                .min_by_key(|(h, at)| (**at, **h))
                .map(|(h, _)| *h);
            if let Some(h) = soonest {
                self.due.remove(&h);
            }
        }
        self.due.insert(hash, now + SEED_BUILD_EVERY);
    }

    /// Whether `hash` is waiting (not to be asked for before its time).
    pub fn contains(&self, hash: &Hash256) -> bool {
        self.due.contains_key(hash)
    }

    /// The blocks whose wait is over, now forgotten here, in hash order.
    pub fn take_due(&mut self, now: Instant) -> Vec<Hash256> {
        let ready: Vec<Hash256> = self
            .due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(h, _)| *h)
            .collect();
        for h in &ready {
            self.due.remove(h);
        }
        ready
    }

    pub fn len(&self) -> usize {
        self.due.len()
    }

    pub fn is_empty(&self) -> bool {
        self.due.is_empty()
    }
}

/// Transactions refused lately, by wtxid: what peers send again costs a
/// lookup, not another check (pentest F-11, as Bitcoin Core's
/// `recentRejects`). By wtxid, not txid: the txid leaves the signatures
/// out, so a copy with a broken signature refused here must not keep the
/// properly signed one out. Kept with the tip the refusals were worked
/// out on, and cleared whenever another tip is asked about or recorded
/// against, since a refusal can depend on the chain (a missing coin, a lock
/// time): a refusal worked out on the old tip but recorded just after a new
/// tip's clear never keeps the transaction out on the new one.
pub struct RecentRejects {
    set: BTreeSet<Hash256>,
    order: VecDeque<Hash256>,
    cap: usize,
    tip: Option<Hash256>,
}

/// Refusals remembered: 32 bytes each, twice over (set and order), about
/// 3 MB with the set's overhead.
pub const MAX_RECENT_REJECTS: usize = 50_000;

impl Default for RecentRejects {
    fn default() -> Self {
        RecentRejects::with_capacity(MAX_RECENT_REJECTS)
    }
}

impl RecentRejects {
    pub fn with_capacity(cap: usize) -> Self {
        RecentRejects {
            set: BTreeSet::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
            tip: None,
        }
    }

    /// Starts afresh if the refusals held were worked out on another tip.
    fn at_tip(&mut self, tip: Hash256) {
        if self.tip != Some(tip) {
            self.clear();
            self.tip = Some(tip);
        }
    }

    /// Whether `wtxid` was refused on `tip`, the chain's tip now.
    pub fn contains(&mut self, tip: Hash256, wtxid: &Hash256) -> bool {
        self.at_tip(tip);
        self.set.contains(wtxid)
    }

    /// Remembers a refusal worked out on `tip`; past the cap the oldest is
    /// forgotten (which only costs a check again).
    pub fn insert(&mut self, tip: Hash256, wtxid: Hash256) {
        self.at_tip(tip);
        if !self.set.insert(wtxid) {
            return;
        }
        self.order.push_back(wtxid);
        while self.order.len() > self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    pub fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_unseen_seed_build_a_minute_node_wide() {
        let mut limit = SeedBuildLimit::default();
        let t = Instant::now();
        assert!(limit.allow(t));
        assert!(!limit.allow(t + Duration::from_secs(1)));
        assert!(!limit.allow(t + SEED_BUILD_EVERY - Duration::from_millis(1)));
        assert!(limit.allow(t + SEED_BUILD_EVERY));
    }

    #[test]
    fn recent_rejects_are_bounded_oldest_first() {
        let mut rejects = RecentRejects::with_capacity(2);
        let tip = Hash256::sha256(b"tip");
        let (a, b, c) = (
            Hash256::sha256(b"a"),
            Hash256::sha256(b"b"),
            Hash256::sha256(b"c"),
        );
        rejects.insert(tip, a);
        rejects.insert(tip, b);
        rejects.insert(tip, b);
        assert_eq!(rejects.len(), 2);
        rejects.insert(tip, c);
        assert!(!rejects.contains(tip, &a));
        assert!(rejects.contains(tip, &b) && rejects.contains(tip, &c));
        rejects.clear();
        assert!(rejects.is_empty());
    }

    /// Review of F-11: a refusal worked out on the old tip, recorded just
    /// after the new tip's clear, must not keep the transaction out on the
    /// new tip.
    #[test]
    fn recent_rejects_only_hold_for_the_tip_they_were_worked_out_on() {
        let mut rejects = RecentRejects::default();
        let (old_tip, new_tip) = (Hash256::sha256(b"old"), Hash256::sha256(b"new"));
        let tx = Hash256::sha256(b"tx");
        // The new tip arrives and clears; then a late refusal on the old.
        rejects.clear();
        rejects.insert(old_tip, tx);
        assert!(!rejects.contains(new_tip, &tx));
        assert!(rejects.is_empty());
        // Recorded on the new tip: it holds there.
        rejects.insert(new_tip, tx);
        assert!(rejects.contains(new_tip, &tx));
        // A late refusal on the old tip starts afresh, dropping the new
        // tip's; a lookup on the new tip then finds nothing stale.
        let other = Hash256::sha256(b"other");
        rejects.insert(old_tip, other);
        assert!(!rejects.contains(new_tip, &other));
        assert!(!rejects.contains(new_tip, &tx));
    }

    #[test]
    fn blocks_put_off_are_asked_for_again_after_the_allowance_frees() {
        let mut later = RetryLater::default();
        let t = Instant::now();
        let a = Hash256::sha256(b"a");
        later.insert(a, t);
        assert!(later.contains(&a));
        assert!(later
            .take_due(t + SEED_BUILD_EVERY - Duration::from_millis(1))
            .is_empty());
        assert_eq!(later.take_due(t + SEED_BUILD_EVERY), vec![a]);
        assert!(!later.contains(&a) && later.is_empty());
        // Bounded: the one due soonest makes way.
        for i in 0..MAX_RETRY_LATER as u64 {
            later.insert(
                Hash256::sha256(&i.to_le_bytes()),
                t + Duration::from_secs(i),
            );
        }
        later.insert(a, t + Duration::from_secs(1_000));
        assert_eq!(later.len(), MAX_RETRY_LATER);
        assert!(later.contains(&a));
        assert!(!later.contains(&Hash256::sha256(&0u64.to_le_bytes())));
    }
}
