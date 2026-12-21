//! A seed server's day file as the API host reads it (another machine's
//! bytes; docs/design/network-stats.md): `DayCounts::from_bytes`, then the
//! published report, and merging it into another day's counts.
//!
//! Property: nothing panics or allocates past the input; whatever reads
//! re-encodes to the same bytes' meaning, and the report keeps its
//! promises (countries at least 3 or "other", shares within 100%).
#![no_main]

use keystead_common::hll::Sketch;
use keystead_common::netstats::{DayCounts, MIN_COUNTRY, OTHER};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = Sketch::from_bytes(data);
    let Ok(counts) = DayCounts::from_bytes(data) else {
        return;
    };
    let back = DayCounts::from_bytes(&counts.to_bytes()).expect("what reads re-encodes");
    assert_eq!(back, counts);
    let report = counts.report();
    for (code, n) in &report.countries {
        assert!(code == OTHER || *n >= MIN_COUNTRY, "{code} {n}");
    }
    assert!(report.releases.iter().map(|r| u64::from(r.1)).sum::<u64>() <= 10_000);
    let mut merged = DayCounts::new(counts.day);
    merged.merge(&counts);
    merged.merge(&counts);
    assert_eq!(merged.report().nodes, report.nodes, "merging twice counts once");
});
