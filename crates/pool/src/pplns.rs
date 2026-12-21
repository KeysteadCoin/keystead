//! Pay-per-last-N-shares (ADR 0099): a block's reward goes to
//! the shares that came before it, as far back as the window reaches,
//! weighted by the work each share proves. One window per coin and lane:
//! RandomX and KawPow shares prove work on different scales, so a block of
//! one algorithm pays only that algorithm's shares.
//!
//! A share's weight is its difficulty: the algorithm's easiest target
//! divided by the share's target. The window reaches back
//! `window_factor` × the block's own difficulty (2, ADR 0099 #1).

use std::collections::{BTreeMap, VecDeque};

use primitive_types::U256;

/// The most shares a window keeps, whatever their weight: bounds memory
/// against a flood of easy shares.
pub const MAX_SHARES: usize = 200_000;

/// Difficulty of `target` against `limit` (the algorithm's easiest
/// target): at least 1, at most `u64::MAX`.
pub fn difficulty(limit: U256, target: U256) -> u64 {
    if target.is_zero() {
        return u64::MAX;
    }
    let d = limit / target;
    if d > U256::from(u64::MAX) {
        u64::MAX
    } else {
        d.low_u64().max(1)
    }
}

/// A window's [`Window::fingerprint`]: kept weight, total, length, changes.
pub type Fingerprint = (u128, u128, usize, u64);

/// One lane's recent shares, oldest first.
#[derive(Debug)]
pub struct Window<K: Ord + Clone> {
    shares: VecDeque<(K, u64)>,
    total: u128,
    /// Older shares beyond this much weight are dropped as new ones come.
    keep_weight: u128,
    /// Counts every change: a full window that takes one share and drops
    /// one of the same weight keeps its total and length, but not this
    /// (re-review of M4, High: the fingerprint missed those changes).
    changes: u64,
}

impl<K: Ord + Clone> Window<K> {
    /// A window keeping at most `keep_weight` of share weight (and
    /// [`MAX_SHARES`] shares).
    pub fn new(keep_weight: u128) -> Self {
        Window {
            shares: VecDeque::new(),
            total: 0,
            keep_weight: keep_weight.max(1),
            changes: 0,
        }
    }

    /// Raises (never lowers) how much weight is kept, as blocks get harder.
    pub fn keep_at_least(&mut self, weight: u128) {
        if weight > self.keep_weight {
            self.keep_weight = weight;
            self.changes = self.changes.wrapping_add(1);
        }
    }

    pub fn push(&mut self, miner: K, weight: u64) {
        if weight == 0 {
            return;
        }
        self.shares.push_back((miner, weight));
        self.total += u128::from(weight);
        self.changes = self.changes.wrapping_add(1);
        while self.shares.len() > MAX_SHARES
            || (self.shares.len() > 1
                && self.total - self.shares.front().map_or(0, |s| u128::from(s.1))
                    >= self.keep_weight)
        {
            match self.shares.pop_front() {
                Some((_, w)) => self.total -= u128::from(w),
                None => break,
            }
        }
    }

    /// How much weight is kept, and the shares, oldest first: what a
    /// restart needs to carry the window over (review of the mainnet ASIC
    /// lanes, M4: every payout round stops the pool).
    pub fn parts(&self) -> (u128, impl Iterator<Item = &(K, u64)>) {
        (self.keep_weight, self.shares.iter())
    }

    /// Changes whenever a share is added (and so whenever one is dropped)
    /// or the kept weight rises: whether the window needs saving again.
    /// Compared within one run only: a restored window starts counting
    /// again from 0.
    pub fn fingerprint(&self) -> Fingerprint {
        (
            self.keep_weight,
            self.total,
            self.shares.len(),
            self.changes,
        )
    }

    /// The window [`Window::parts`] described: the same shares pushed again
    /// in order, so every bound holds as it did (an over-long or
    /// over-heavy list is trimmed from the front, as it would have been).
    pub fn restore(keep_weight: u128, shares: impl IntoIterator<Item = (K, u64)>) -> Self {
        let mut w = Window::new(keep_weight);
        for (miner, weight) in shares {
            w.push(miner, weight);
        }
        w
    }

    pub fn len(&self) -> usize {
        self.shares.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shares.is_empty()
    }

    /// Each miner's weight in the newest `reach` of share weight, the
    /// oldest share counted only in part if it crosses the edge.
    pub fn credits(&self, reach: u128) -> BTreeMap<K, u64> {
        let mut out: BTreeMap<K, u128> = BTreeMap::new();
        let mut left = reach;
        for (miner, w) in self.shares.iter().rev() {
            if left == 0 {
                break;
            }
            let take = u128::from(*w).min(left);
            *out.entry(miner.clone()).or_insert(0) += take;
            left -= take;
        }
        out.into_iter()
            .map(|(k, v)| (k, u64::try_from(v).unwrap_or(u64::MAX)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window saved and restored is the same window: the same credits for
    /// any block, the same fingerprint, the same trimming afterwards.
    #[test]
    fn a_restored_window_is_the_same_window() {
        let mut w: Window<u8> = Window::new(50);
        for (i, weight) in [7u64, 3, 9, 1, 12, 5, 8, 2].iter().enumerate() {
            w.push((i % 3) as u8, *weight);
        }
        w.keep_at_least(40);
        let (keep, shares) = w.parts();
        let back = Window::restore(keep, shares.cloned().collect::<Vec<_>>());
        assert_eq!(back.fingerprint().0, w.fingerprint().0, "the kept weight");
        assert_eq!(
            back.parts().1.collect::<Vec<_>>(),
            w.parts().1.collect::<Vec<_>>()
        );
        for reach in [1u128, 10, 25, 40, 1_000] {
            assert_eq!(back.credits(reach), w.credits(reach), "reach {reach}");
        }
        let (mut a, mut b) = (w, back);
        a.push(9, 30);
        b.push(9, 30);
        assert_eq!(
            a.parts().1.collect::<Vec<_>>(),
            b.parts().1.collect::<Vec<_>>()
        );
        assert_eq!(a.credits(100), b.credits(100));
    }

    /// Re-review of M4 (High): a full window taking a share of the weight it
    /// drops keeps its total and length; its fingerprint must still change,
    /// or the change is never saved.
    #[test]
    fn a_full_window_turning_over_still_changes_its_fingerprint() {
        let mut w: Window<u8> = Window::new(30);
        for i in 0..3u8 {
            w.push(i, 10);
        }
        let mut seen = vec![w.fingerprint()];
        for i in 3..10u8 {
            w.push(i, 10);
            let (keep, total, len, _) = w.fingerprint();
            assert_eq!((keep, total, len), (30, 30, 3), "steady state");
            assert!(
                !seen.contains(&w.fingerprint()),
                "push {i} left the fingerprint unchanged"
            );
            seen.push(w.fingerprint());
        }
        // A kept weight that doesn't rise changes nothing; one that does, does.
        let before = w.fingerprint();
        w.keep_at_least(10);
        assert_eq!(w.fingerprint(), before);
        w.keep_at_least(40);
        assert_ne!(w.fingerprint(), before);
    }

    #[test]
    fn difficulty_is_the_limit_over_the_target() {
        let limit = U256::from(1_000_000u64);
        assert_eq!(difficulty(limit, U256::from(1_000u64)), 1_000);
        assert_eq!(difficulty(limit, limit), 1);
        // Easier than the limit still counts 1; zero is the hardest.
        assert_eq!(difficulty(limit, limit * 2), 1);
        assert_eq!(difficulty(limit, U256::zero()), u64::MAX);
        assert_eq!(difficulty(U256::MAX, U256::one()), u64::MAX);
    }

    #[test]
    fn a_block_pays_the_newest_shares_as_far_as_its_reach() {
        let mut w = Window::new(1_000);
        for (m, weight) in [("old", 10), ("a", 5), ("b", 5), ("a", 5)] {
            w.push(m, weight);
        }
        // Reach 12: a 5, b 5, then 2 of a's first share; "old" not reached.
        let c = w.credits(12);
        assert_eq!(c.get("a"), Some(&7));
        assert_eq!(c.get("b"), Some(&5));
        assert_eq!(c.get("old"), None);
        // A reach past everything counts everything.
        assert_eq!(w.credits(1_000).values().sum::<u64>(), 25);
    }

    #[test]
    fn old_shares_are_dropped_past_the_weight_kept() {
        let mut w = Window::new(20);
        for _ in 0..10 {
            w.push("a", 5);
        }
        // At most 20 kept beyond the newest share's own weight.
        assert!(w.len() <= 5, "{}", w.len());
        assert!(w.credits(u128::MAX).values().sum::<u64>() >= 20);
        // Zero-weight shares are ignored.
        w.push("b", 0);
        assert_eq!(w.credits(u128::MAX).get("b"), None);
    }

    #[test]
    fn the_window_never_holds_more_than_its_share_cap() {
        let mut w = Window::new(u128::MAX);
        for i in 0..(MAX_SHARES + 10) {
            w.push(i % 7, 1);
        }
        assert_eq!(w.len(), MAX_SHARES);
    }
}
