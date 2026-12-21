//! The deadline gap a taker checks before locking (6.10 review S-4), with
//! the review's own cases (ADR 0115's windows).

use keystead_swap::{deadline_gap_secs, Pace, MIN_DEADLINE_GAP_SECS};

const KSTD: Pace = Pace {
    nominal_secs: 60,
    measured_secs: Some(60),
};
const BTC: Pace = Pace {
    nominal_secs: 600,
    measured_secs: None,
};
/// The most a taker's KSTD lock is allowed to wait to be mined.
const KSTD_MINING: u64 = 1_800;
const GAP: i128 = MIN_DEADLINE_GAP_SECS as i128;

fn kstd_at(secs: u64) -> Pace {
    Pace {
        measured_secs: Some(secs),
        ..KSTD
    }
}

#[test]
fn block_time_bounds_widen_by_two_standard_deviations() {
    // 144 blocks: √144 = 12, so 2σ = 24 blocks.
    assert_eq!(BTC.fastest(144), 600 * 120);
    assert_eq!(BTC.slowest(144), 600 * 168);
    assert_eq!(BTC.fastest(0), 0);
    assert_eq!(BTC.fastest(3), 0, "a handful of blocks may come at once");
    // A chain running slow is never assumed to stay slow when it helps
    // the attacker, nor fast when it doesn't.
    assert_eq!(kstd_at(120).fastest(100), 60 * 80);
    assert_eq!(kstd_at(120).slowest(100), 120 * 120);
    assert_eq!(kstd_at(30).fastest(100), 30 * 80);
    assert_eq!(kstd_at(30).slowest(100), 60 * 120);
    assert_eq!(BTC.slowest(u64::MAX), u64::MAX);
}

/// The maker gives KSTD (1,440 blocks), the taker BTC (66 blocks from
/// setup). Locking soon after setup leaves about 9 hours.
#[test]
fn a_prompt_taker_lock_against_kstd_clears_the_gap() {
    let gap = deadline_gap_secs(1_400, &KSTD, 64, &BTC, 0);
    assert!(gap >= GAP, "{gap}");
}

/// The maker gives KSTD but its chain runs twice as fast as nominal
/// (timestamp games, a hashrate burst): the maker's refund may open before
/// the taker's (S-4, case 4).
#[test]
fn a_fast_kstd_chain_is_refused() {
    let gap = deadline_gap_secs(1_400, &kstd_at(30), 64, &BTC, 0);
    assert!(gap < 0, "{gap}");
}

/// The maker gives BTC (144 blocks), the taker KSTD (660 blocks once
/// mined). Locking right after the maker's lock settles leaves about 7
/// hours; at the old 3/4 rule's limit (108 left) only about 2: refused,
/// which narrows the taker's rule in this direction (S-4).
#[test]
fn the_coin_first_direction_narrows_the_three_quarter_rule() {
    let prompt = deadline_gap_secs(140, &BTC, 660, &KSTD, KSTD_MINING);
    assert!(prompt >= GAP, "{prompt}");
    let late = deadline_gap_secs(108, &BTC, 660, &KSTD, KSTD_MINING);
    assert!(late > 0 && late < GAP, "{late}");
}

/// S-4's test: KSTD advancing at half rate stretches the taker's 660-block
/// window past the maker's BTC refund. The taker must refuse to lock.
#[test]
fn a_slow_kstd_chain_is_refused() {
    let gap = deadline_gap_secs(140, &BTC, 660, &kstd_at(120), KSTD_MINING);
    assert!(gap < 0, "{gap}");
}
