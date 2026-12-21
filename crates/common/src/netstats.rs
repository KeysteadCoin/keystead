//! One UTC day's node counts as a seed server keeps them, and what the
//! network page publishes from them (docs/design/network-stats.md).
//!
//! A seed hashes each node's daily ID into HyperLogLog sketches: one for
//! the community's nodes, one for the project's own (founder-run, told
//! apart by their public addresses), one per country (community only) and
//! one per release (everyone). Nothing else is kept: no
//! address, no ID, no list. The API host reads each seed's file for a day,
//! merges them (a node seen by several seeds counts once) and publishes
//! totals only, with small countries folded into "other".

use std::collections::BTreeMap;

use thiserror::Error;

use crate::hll::{self, Sketch, SketchError};

/// Countries with fewer nodes than this are folded into "other".
pub const MIN_COUNTRY: u64 = 3;
/// Countries one day's file keeps; any more are counted as [`UNKNOWN`].
pub const MAX_COUNTRIES: usize = 300;
/// Releases one day's file keeps; any more are counted as [`OTHER`].
pub const MAX_RELEASES: usize = 64;
/// A country the lookup couldn't place.
pub const UNKNOWN: &str = "??";
/// A release that isn't a plain `d.d.d`, or one past [`MAX_RELEASES`].
pub const OTHER: &str = "other";

const MAGIC: &[u8; 8] = b"KSTDNS1\n";
const KIND_TOTAL: u8 = 0;
const KIND_COUNTRY: u8 = 1;
const KIND_RELEASE: u8 = 2;
const KIND_FOUNDER: u8 = 3;
const KIND_REACHABLE: u8 = 4;
/// How many notes the seed took in (an 8-byte count, not a sketch).
const KIND_NOTES: u8 = 5;
/// The longest key a file holds ("0.2.4", "US", ...).
const MAX_KEY: usize = 16;

/// One UTC day's sketches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DayCounts {
    /// Days since 1970-01-01 (UTC).
    pub day: u64,
    /// The community's nodes: every node but the project's own.
    pub total: Sketch,
    /// Nodes the project runs itself (the seeds' list of its servers),
    /// shown apart and never on the map.
    pub founder: Sketch,
    /// Community nodes a seed could connect to (its dial-back worked):
    /// the "reachable public nodes" count.
    pub reachable: Sketch,
    pub countries: BTreeMap<String, Sketch>,
    pub releases: BTreeMap<String, Sketch>,
    /// How many notes the seed(s) actually took in (one per connection per
    /// day; summed over seeds). Every published estimate is capped at it
    /// (review M3, 2026-12-09): the hash isn't keyed, so IDs chosen to set
    /// high registers could otherwise inflate a sketch exponentially; with
    /// the cap a lie still costs a connection each, as the design accepts.
    /// `None`: a file from before the count, published uncapped.
    pub notes: Option<u64>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CountsError {
    #[error("not a node-count file")]
    Magic,
    #[error("the file ends early")]
    Short,
    #[error("an entry of an unknown kind")]
    Kind,
    #[error("a key that isn't a country or a release")]
    Key,
    #[error("more entries than a day's file holds")]
    TooMany,
    #[error("the same entry twice")]
    Repeated,
    #[error(transparent)]
    Sketch(#[from] SketchError),
}

/// A release as reported, or [`OTHER`]: only `d.d.d` with up to three
/// digits each is kept as it is.
pub fn release_key(release: &[u8]) -> String {
    let text = match std::str::from_utf8(release) {
        Ok(t) => t,
        Err(_) => return OTHER.into(),
    };
    let parts: Vec<&str> = text.split('.').collect();
    let plain = parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()));
    if plain {
        text.to_string()
    } else {
        OTHER.into()
    }
}

/// A country code as looked up, or [`UNKNOWN`]: two ASCII letters only.
pub fn country_key(code: Option<&str>) -> String {
    match code {
        Some(c) if c.len() == 2 && c.bytes().all(|b| b.is_ascii_alphabetic()) => {
            c.to_ascii_uppercase()
        }
        _ => UNKNOWN.into(),
    }
}

impl DayCounts {
    pub fn new(day: u64) -> DayCounts {
        DayCounts {
            day,
            notes: Some(0),
            ..DayCounts::default()
        }
    }

    fn noted(&mut self) {
        if let Some(n) = &mut self.notes {
            *n = n.saturating_add(1);
        }
    }

    /// A sketch's estimate, never more than the notes taken in.
    fn capped(&self, sketch: &Sketch) -> u64 {
        let n = sketch.estimate();
        self.notes.map_or(n, |cap| n.min(cap))
    }

    /// Notes one node's daily ID, from `country` running `release` (both
    /// already passed through [`country_key`] and [`release_key`]).
    pub fn record(&mut self, day_id: &[u8; 16], country: &str, release: &str) {
        self.noted();
        self.total.insert(day_id);
        let country =
            if self.countries.contains_key(country) || self.countries.len() < MAX_COUNTRIES {
                country
            } else {
                UNKNOWN
            };
        self.countries
            .entry(country.to_string())
            .or_default()
            .insert(day_id);
        self.add_release(day_id, release);
    }

    /// Notes one of the project's own nodes: counted apart, in no country.
    pub fn record_founder(&mut self, day_id: &[u8; 16], release: &str) {
        self.noted();
        self.founder.insert(day_id);
        self.add_release(day_id, release);
    }

    /// Notes that a community node's dial-back worked.
    pub fn record_reachable(&mut self, day_id: &[u8; 16]) {
        self.reachable.insert(day_id);
    }

    fn add_release(&mut self, day_id: &[u8; 16], release: &str) {
        let release = if self.releases.contains_key(release) || self.releases.len() < MAX_RELEASES {
            release
        } else {
            OTHER
        };
        self.releases
            .entry(release.to_string())
            .or_default()
            .insert(day_id);
    }

    /// Folds another seed's counts for the same day in: a node both saw
    /// counts once.
    pub fn merge(&mut self, other: &DayCounts) {
        self.total.merge(&other.total);
        self.founder.merge(&other.founder);
        self.reachable.merge(&other.reachable);
        self.notes = match (self.notes, other.notes) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            _ => None,
        };
        for (key, sketch) in &other.countries {
            self.countries.entry(key.clone()).or_default().merge(sketch);
        }
        for (key, sketch) in &other.releases {
            self.releases.entry(key.clone()).or_default().merge(sketch);
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.day.to_le_bytes());
        let entries =
            3 + usize::from(self.notes.is_some()) + self.countries.len() + self.releases.len();
        out.extend_from_slice(&(entries as u32).to_le_bytes());
        let mut entry = |kind: u8, key: &str, sketch: &Sketch| {
            out.push(kind);
            out.push(key.len() as u8);
            out.extend_from_slice(key.as_bytes());
            out.extend_from_slice(&sketch.to_bytes());
        };
        entry(KIND_TOTAL, "", &self.total);
        entry(KIND_FOUNDER, "", &self.founder);
        entry(KIND_REACHABLE, "", &self.reachable);
        for (key, sketch) in &self.countries {
            entry(KIND_COUNTRY, key, sketch);
        }
        for (key, sketch) in &self.releases {
            entry(KIND_RELEASE, key, sketch);
        }
        if let Some(n) = self.notes {
            out.push(KIND_NOTES);
            out.push(0);
            out.extend_from_slice(&n.to_le_bytes());
        }
        out
    }

    /// Reads a seed's file, checking everything: the API host takes it
    /// from another machine.
    pub fn from_bytes(bytes: &[u8]) -> Result<DayCounts, CountsError> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Result<&[u8], CountsError> {
            let end = at.checked_add(n).ok_or(CountsError::Short)?;
            let slice = bytes.get(at..end).ok_or(CountsError::Short)?;
            at = end;
            Ok(slice)
        };
        if take(MAGIC.len())? != MAGIC {
            return Err(CountsError::Magic);
        }
        let day = u64::from_le_bytes(take(8)?.try_into().map_err(|_| CountsError::Short)?);
        let entries = u32::from_le_bytes(take(4)?.try_into().map_err(|_| CountsError::Short)?);
        if entries as usize > 4 + MAX_COUNTRIES + MAX_RELEASES {
            return Err(CountsError::TooMany);
        }
        let mut counts = DayCounts::new(day);
        counts.notes = None;
        let mut saw_total = false;
        let mut saw_founder = false;
        let mut saw_reachable = false;
        for _ in 0..entries {
            let kind = take(1)?[0];
            let len = take(1)?[0] as usize;
            if len > MAX_KEY {
                return Err(CountsError::Key);
            }
            let key = std::str::from_utf8(take(len)?)
                .map_err(|_| CountsError::Key)?
                .to_string();
            if kind == KIND_NOTES {
                if !key.is_empty() {
                    return Err(CountsError::Key);
                }
                let n = u64::from_le_bytes(take(8)?.try_into().map_err(|_| CountsError::Short)?);
                if counts.notes.replace(n).is_some() {
                    return Err(CountsError::Repeated);
                }
                continue;
            }
            let sketch = Sketch::from_bytes(take(hll::ENCODED_LEN)?)?;
            let fresh = match kind {
                KIND_TOTAL if key.is_empty() => !std::mem::replace(&mut saw_total, true),
                KIND_FOUNDER if key.is_empty() => !std::mem::replace(&mut saw_founder, true),
                KIND_REACHABLE if key.is_empty() => !std::mem::replace(&mut saw_reachable, true),
                KIND_COUNTRY if country_key(Some(&key)) == key || key == UNKNOWN => {
                    counts.countries.insert(key, sketch.clone()).is_none()
                }
                KIND_RELEASE if release_key(key.as_bytes()) == key => {
                    counts.releases.insert(key, sketch.clone()).is_none()
                }
                KIND_TOTAL | KIND_FOUNDER | KIND_REACHABLE | KIND_COUNTRY | KIND_RELEASE => {
                    return Err(CountsError::Key)
                }
                _ => return Err(CountsError::Kind),
            };
            if !fresh {
                return Err(CountsError::Repeated);
            }
            if kind == KIND_TOTAL {
                counts.total = sketch;
            } else if kind == KIND_FOUNDER {
                counts.founder = sketch;
            } else if kind == KIND_REACHABLE {
                counts.reachable = sketch;
            }
        }
        if at != bytes.len() {
            return Err(CountsError::Short);
        }
        Ok(counts)
    }

    /// What is published: totals only.
    pub fn report(&self) -> Report {
        let mut countries = Vec::new();
        let mut other = 0u64;
        for (code, sketch) in &self.countries {
            let n = self.capped(sketch);
            if code == UNKNOWN || n < MIN_COUNTRY {
                other = other.saturating_add(n);
            } else {
                countries.push((code.clone(), n));
            }
        }
        countries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if other > 0 {
            countries.push((OTHER.to_string(), other));
        }
        let estimates: Vec<(String, u64)> = self
            .releases
            .iter()
            .map(|(r, s)| (r.clone(), self.capped(s)))
            .collect();
        let sum: u128 = estimates.iter().map(|(_, n)| u128::from(*n)).sum();
        let mut releases: Vec<(String, u32)> = estimates
            .into_iter()
            .filter(|(_, n)| *n > 0)
            // n <= sum, so the share is at most 10,000 and fits.
            .map(|(r, n)| (r, (u128::from(n) * 10_000 / sum.max(1)) as u32))
            .collect();
        releases.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Report {
            day: self.day,
            nodes: self.capped(&self.total),
            founder: self.capped(&self.founder),
            reachable: self.capped(&self.reachable),
            countries,
            releases,
        }
    }
}

/// The published counts for one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub day: u64,
    /// The community's nodes.
    pub nodes: u64,
    /// The project's own nodes, apart.
    pub founder: u64,
    /// Community nodes a seed could connect to from outside.
    pub reachable: u64,
    /// Community nodes only. Biggest first, every one at least [`MIN_COUNTRY`]; the rest as one
    /// [`OTHER`] entry, last.
    pub countries: Vec<(String, u64)>,
    /// Each release's share of the counted nodes, in basis points.
    pub releases: Vec<(String, u32)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> [u8; 16] {
        let mut id = [0u8; 16];
        id[..4].copy_from_slice(&n.to_be_bytes());
        id
    }

    #[test]
    fn releases_and_countries_are_checked() {
        assert_eq!(release_key(b"0.2.4"), "0.2.4");
        assert_eq!(release_key(b"10.20.300"), "10.20.300");
        for bad in [
            &b"0.2"[..],
            b"0.2.4.1",
            b"0.2.x",
            b"<b>",
            b"1234.0.0",
            b"",
            &[0xff, 0xfe],
        ] {
            assert_eq!(release_key(bad), OTHER, "{bad:?}");
        }
        assert_eq!(country_key(Some("us")), "US");
        assert_eq!(country_key(Some("USA")), UNKNOWN);
        assert_eq!(country_key(Some("1A")), UNKNOWN);
        assert_eq!(country_key(None), UNKNOWN);
    }

    /// A node seen by two seeds, from two addresses (two countries even),
    /// counts once in the total.
    #[test]
    fn a_node_seen_by_several_seeds_counts_once() {
        let mut seed1 = DayCounts::new(20_000);
        let mut seed2 = DayCounts::new(20_000);
        for n in 0..40 {
            seed1.record(&id(n), "US", "0.2.4");
        }
        for n in 20..60 {
            seed2.record(&id(n), "US", "0.2.4");
        }
        // Node 7 also reached seed 2 from a German address.
        seed2.record(&id(7), "DE", "0.2.4");
        seed1.merge(&seed2);
        // Exactly what one seed seeing all 60 nodes once would hold.
        let mut once = DayCounts::new(20_000);
        for n in 0..60 {
            once.record(&id(n), "US", "0.2.4");
        }
        assert_eq!(seed1.total, once.total);
        assert_eq!(seed1.countries["US"], once.countries["US"]);
        assert_eq!(seed1.releases, once.releases);
        let report = seed1.report();
        assert!(report.nodes.abs_diff(60) <= 2, "{}", report.nodes);
        assert_eq!(report.countries[0].0, "US");
        assert_eq!(report.releases, vec![("0.2.4".to_string(), 10_000)]);
    }

    #[test]
    fn small_countries_and_unknown_fold_into_other() {
        let mut day = DayCounts::new(1);
        let mut n = 0;
        let mut add = |day: &mut DayCounts, country: &str, count: u32| {
            for _ in 0..count {
                day.record(&id(n), country, "0.2.4");
                n += 1;
            }
        };
        add(&mut day, "US", 5);
        add(&mut day, "JP", 3);
        add(&mut day, "NZ", 2);
        add(&mut day, "IS", 1);
        add(&mut day, UNKNOWN, 4);
        let report = day.report();
        assert_eq!(
            report.countries,
            vec![
                ("US".to_string(), 5),
                ("JP".to_string(), 3),
                (OTHER.to_string(), 7)
            ]
        );
        assert!(report
            .countries
            .iter()
            .all(|(c, n)| c == OTHER || *n >= MIN_COUNTRY));
    }

    /// The project's own nodes are counted apart, in no country (no map
    /// dot), but in the release shares.
    #[test]
    fn founder_run_nodes_are_counted_apart() {
        let mut day = DayCounts::new(1);
        for n in 0..5 {
            day.record(&id(n), "US", "0.2.4");
        }
        for n in 100..103 {
            day.record_founder(&id(n), "0.2.4");
        }
        let report = day.report();
        assert_eq!((report.nodes, report.founder), (5, 3));
        assert_eq!(report.countries, vec![("US".to_string(), 5)]);
        assert_eq!(report.releases, vec![("0.2.4".to_string(), 10_000)]);
        day.record_reachable(&id(0));
        day.record_reachable(&id(1));
        assert_eq!(day.report().reachable, 2);
        let back = DayCounts::from_bytes(&day.to_bytes()).unwrap();
        assert_eq!(back, day);
        let mut other_seed = DayCounts::new(1);
        other_seed.record_founder(&id(100), "0.2.4");
        other_seed.merge(&day);
        assert_eq!(other_seed.report().founder, 3);
    }

    #[test]
    fn release_shares_add_up() {
        let mut day = DayCounts::new(1);
        for n in 0..60 {
            day.record(&id(n), "US", "0.2.4");
        }
        for n in 60..100 {
            day.record(&id(n), "US", "0.2.3");
        }
        let report = day.report();
        assert_eq!(report.releases[0].0, "0.2.4");
        assert_eq!(report.releases[1].0, "0.2.3");
        // Estimates: within a percentage point of 60/40, and never more
        // than 100% together (rounded down).
        assert!(
            report.releases[0].1.abs_diff(6_000) <= 100,
            "{:?}",
            report.releases
        );
        assert!(
            report.releases[1].1.abs_diff(4_000) <= 100,
            "{:?}",
            report.releases
        );
        assert!(report.releases.iter().map(|r| r.1).sum::<u32>() <= 10_000);
    }

    #[test]
    fn caps_hold_and_spill_into_unknown_and_other() {
        let mut day = DayCounts::new(1);
        for n in 0..(MAX_COUNTRIES as u32 + 10) {
            let code = format!(
                "{}{}",
                (b'A' + (n / 26 % 26) as u8) as char,
                (b'A' + (n % 26) as u8) as char
            );
            let release = format!("0.{}.0", n % 200);
            day.record(&id(n), &code, &release);
        }
        assert!(day.countries.len() <= MAX_COUNTRIES + 1);
        assert!(day.releases.len() <= MAX_RELEASES + 1);
        assert!(day.releases.contains_key(OTHER));
    }

    #[test]
    fn the_file_round_trips_and_refuses_anything_else() {
        let mut day = DayCounts::new(20_431);
        for n in 0..50 {
            day.record(&id(n), if n % 2 == 0 { "US" } else { "FR" }, "0.2.4");
        }
        let bytes = day.to_bytes();
        assert_eq!(DayCounts::from_bytes(&bytes).unwrap(), day);
        assert_eq!(
            DayCounts::from_bytes(&bytes[..bytes.len() - 1]),
            Err(CountsError::Short)
        );
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(DayCounts::from_bytes(&longer), Err(CountsError::Short));
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert_eq!(DayCounts::from_bytes(&bad), Err(CountsError::Magic));
        // A key that isn't a country: refused, never shown.
        let mut evil = DayCounts::new(1);
        evil.countries.insert("<b>".into(), Sketch::default());
        assert_eq!(
            DayCounts::from_bytes(&evil.to_bytes()),
            Err(CountsError::Key)
        );
        // An absurd entry count is refused before anything is read.
        let mut many = bytes;
        many[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(DayCounts::from_bytes(&many), Err(CountsError::TooMany));
    }

    /// No daily ID is kept in the file a seed writes.
    #[test]
    fn the_file_holds_no_id() {
        let mut day = DayCounts::new(1);
        let ids: Vec<[u8; 16]> = (0..20).map(|n| [n as u8 ^ 0x5a; 16]).collect();
        for i in &ids {
            day.record(i, "US", "0.2.4");
        }
        let bytes = day.to_bytes();
        for i in &ids {
            assert!(!bytes.windows(16).any(|w| w == i));
        }
    }

    /// Review M3: a sketch whose registers were pushed high by chosen IDs
    /// publishes no more than the notes the seeds took in, and never
    /// overflows.
    #[test]
    fn estimates_are_capped_at_the_notes_taken_in() {
        let mut high = vec![1u8, 12];
        high.extend(std::iter::repeat_n(52u8, hll::ENCODED_LEN - 2));
        let forged = Sketch::from_bytes(&high).unwrap();
        let mut day = DayCounts::new(9);
        for n in 0..5u32 {
            day.record(&id(n), "US", "0.2.4");
        }
        day.total.merge(&forged);
        day.reachable.merge(&forged);
        day.countries.get_mut("US").unwrap().merge(&forged);
        day.releases.get_mut("0.2.4").unwrap().merge(&forged);
        let mut other = DayCounts::new(9);
        other.record(&id(9), "DE", "0.2.3");
        other.releases.get_mut("0.2.3").unwrap().merge(&forged);
        day.merge(&other);
        let back = DayCounts::from_bytes(&day.to_bytes()).unwrap();
        assert_eq!(back.notes, Some(6));
        let r = back.report();
        assert_eq!(r.nodes, 6);
        assert_eq!(r.reachable, 6);
        assert!(r.countries.iter().all(|(_, n)| *n <= 6));
        assert!(r.releases.iter().all(|(_, bp)| *bp <= 10_000));
    }

    /// A file written before the count was kept still reads (uncapped).
    #[test]
    fn a_file_without_the_count_still_reads() {
        let mut day = DayCounts::new(3);
        day.record(&id(1), "US", "0.2.4");
        day.notes = None;
        let back = DayCounts::from_bytes(&day.to_bytes()).unwrap();
        assert_eq!(back.notes, None);
        assert_eq!(back.report().nodes, 1);
        let mut twice = DayCounts::new(3).to_bytes();
        twice[16..20].copy_from_slice(&5u32.to_le_bytes());
        twice.extend_from_slice(&[KIND_NOTES, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(DayCounts::from_bytes(&twice), Err(CountsError::Repeated));
    }
}
