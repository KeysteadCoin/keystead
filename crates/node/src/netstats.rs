//! The network page's node count (docs/design/network-stats.md), both ends.
//!
//! - [`StatsOut`]: what a node tells its seed servers once a UTC day: an
//!   ID it picked at random for the day (from the OS's random source, new
//!   at midnight UTC) and its release. Off with `--no-stats`. The day's ID
//!   is kept in the data folder ([`DAY_ID_FILE`]) only so a restart the
//!   same day sends the same one and is counted once; a new day replaces
//!   it, and turning stats off deletes it, so nothing links one day to
//!   the next.
//! - [`SeedCounter`]: what a seed server does with it: looks the sender's
//!   address up in an offline country file (DB-IP Lite), hashes the ID into
//!   the day's sketches ([`keystead_common::netstats`]), and keeps nothing
//!   else. No address or ID is written anywhere; the day's sketches are
//!   saved every [`SAVE_EVERY_SECS`], and only today's and yesterday's
//!   files are kept.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use keystead_common::netstats::{country_key, release_key, DayCounts};

use crate::node::lock;

const DAY_SECS: u64 = 86_400;
/// The file, beside the address book, holding today's ID: the UTC day (8
/// bytes, little-endian) and the ID (16 bytes). Nothing else.
pub const DAY_ID_FILE: &str = "stats-day.dat";
/// How often a seed writes the day's sketches, so a restart loses little.
pub const SAVE_EVERY_SECS: u64 = 600;
/// The release this build reports.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");

/// The UTC day `unix` falls in.
pub fn day_of(unix: u64) -> u64 {
    unix / DAY_SECS
}

/// A sending node's side.
pub struct StatsOut {
    enabled: AtomicBool,
    state: Mutex<OutState>,
    /// Where today's ID is kept across a restart ([`DAY_ID_FILE`]); none
    /// for throwaway nodes, which pick a new one at every start.
    file: Mutex<Option<PathBuf>>,
}

struct OutState {
    day: u64,
    id: [u8; 16],
    /// The seeds told, and on which day. Each seed is told once a day, so a
    /// node that keeps connections to several is counted by each, and
    /// counted once when their counts merge.
    told: (u64, BTreeSet<SocketAddr>),
}

impl StatsOut {
    pub fn new(enabled: bool) -> StatsOut {
        StatsOut {
            enabled: AtomicBool::new(enabled),
            state: Mutex::new(OutState {
                day: u64::MAX,
                id: [0; 16],
                told: (u64::MAX, BTreeSet::new()),
            }),
            file: Mutex::new(None),
        }
    }

    /// Keeps today's ID in `path`, so a restart the same day reuses it.
    /// With stats off, an ID left there is deleted.
    pub fn keep_day_in(&self, path: PathBuf) {
        if !self.enabled() {
            let _ = std::fs::remove_file(&path);
        }
        *lock(&self.file) = Some(path);
    }

    /// "Count this node in network stats" (Advanced mode, `--no-stats`).
    /// Turned off, the kept ID is deleted (and today's forgotten), so
    /// turning it on again starts a new one.
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if !on {
            lock(&self.state).day = u64::MAX;
            if let Some(path) = lock(&self.file).as_ref() {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Whether no seed has today's note yet (a visit is due).
    pub fn due(&self, now: u64) -> bool {
        let state = lock(&self.state);
        self.enabled() && (state.told.0 != day_of(now) || state.told.1.is_empty())
    }

    /// Whether `seed` hasn't had today's note.
    pub fn due_to(&self, seed: &SocketAddr, now: u64) -> bool {
        let state = lock(&self.state);
        self.enabled() && (state.told.0 != day_of(now) || !state.told.1.contains(seed))
    }

    /// Today's ID and this release, to send to a seed; `None` when stats
    /// are off. A new ID once the UTC day changes.
    pub fn note(&self, now: u64) -> Option<([u8; 16], Vec<u8>)> {
        if !self.enabled() {
            return None;
        }
        let mut state = lock(&self.state);
        let today = day_of(now);
        if state.day != today {
            let file = lock(&self.file).clone();
            let id = match file.as_deref().and_then(|path| read_day_id(path, today)) {
                Some(kept) => kept,
                None => {
                    let mut id = [0u8; 16];
                    // No randomness, no note: an ID that isn't random could
                    // link days.
                    getrandom::getrandom(&mut id).ok()?;
                    // Not kept, a restart today counts twice: no worse.
                    if let Some(path) = &file {
                        let _ = write_day_id(path, today, &id);
                    }
                    id
                }
            };
            state.day = today;
            state.id = id;
        }
        Some((state.id, RELEASE.as_bytes().to_vec()))
    }

    /// `seed` has today's note.
    pub fn sent_to(&self, seed: SocketAddr, now: u64) {
        let mut state = lock(&self.state);
        let today = day_of(now);
        if state.told.0 != today {
            state.told = (today, BTreeSet::new());
        }
        state.told.1.insert(seed);
    }
}

/// The ID kept in `path`, if it is for `today` (any other day's is never
/// reused).
fn read_day_id(path: &Path, today: u64) -> Option<[u8; 16]> {
    if std::fs::metadata(path).ok()?.len() != 24 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let day = u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?);
    if day != today {
        return None;
    }
    bytes.get(8..24)?.try_into().ok()
}

/// Replaces `path` with `today` and `id` (written beside it, then renamed).
fn write_day_id(path: &Path, today: u64, id: &[u8; 16]) -> std::io::Result<()> {
    let mut bytes = today.to_le_bytes().to_vec();
    bytes.extend_from_slice(id);
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    std::fs::write(&temporary, &bytes)?;
    std::fs::rename(&temporary, path)
}

/// Looks a sender's address up: an ISO 3166 code, or `None`.
pub type CountryLookup = Box<dyn Fn(IpAddr) -> Option<String> + Send + Sync>;

/// The country lookup from a DB-IP Lite (or GeoLite2) country file.
pub fn country_file(path: &Path) -> Result<CountryLookup, String> {
    let reader = maxminddb::Reader::open_readfile(path)
        .map_err(|e| format!("couldn't read the country file {}: {e}", path.display()))?;
    Ok(Box::new(move |ip| {
        let found = reader.lookup(ip).ok()?;
        let country: maxminddb::geoip2::Country = found.decode().ok()??;
        country.country.iso_code.map(str::to_string)
    }))
}

/// A seed server's side.
pub struct SeedCounter {
    dir: PathBuf,
    country: CountryLookup,
    /// The project's own servers' public addresses (`--founder-addrs`):
    /// their notes are counted apart as founder-run, in no country.
    founder: BTreeSet<IpAddr>,
    today: Mutex<(DayCounts, u64)>,
}

impl SeedCounter {
    /// Counts into `dir`, picking up today's file if the seed restarted.
    pub fn new(dir: PathBuf, country: CountryLookup, now: u64) -> std::io::Result<SeedCounter> {
        std::fs::create_dir_all(&dir)?;
        let today = day_of(now);
        let counts = std::fs::read(day_file(&dir, today))
            .ok()
            .and_then(|b| DayCounts::from_bytes(&b).ok())
            .filter(|c| c.day == today)
            .unwrap_or_else(|| DayCounts::new(today));
        let counter = SeedCounter {
            dir,
            country,
            founder: BTreeSet::new(),
            today: Mutex::new((counts, now)),
        };
        counter.prune(today);
        Ok(counter)
    }

    /// Counts notes from `addrs` apart, as the project's own nodes.
    pub fn with_founder(mut self, addrs: impl IntoIterator<Item = IpAddr>) -> Self {
        self.founder = addrs.into_iter().collect();
        self
    }

    /// One node's note, from `ip`. The address is used for the country
    /// lookup and then dropped: it is in no file and no log.
    pub fn record(&self, ip: IpAddr, day_id: &[u8; 16], release: &[u8], now: u64) {
        let country = country_key((self.country)(ip).as_deref());
        let release = release_key(release);
        let today = day_of(now);
        let mut guard = lock(&self.today);
        let (counts, saved_at) = &mut *guard;
        if counts.day != today {
            // A new day: yesterday's file is finished.
            let _ = self.write(counts);
            *counts = DayCounts::new(today);
            self.prune(today);
        }
        if self.founder.contains(&ip) {
            counts.record_founder(day_id, &release);
        } else {
            counts.record(day_id, &country, &release);
        }
        if now.saturating_sub(*saved_at) >= SAVE_EVERY_SECS && self.write(counts).is_ok() {
            *saved_at = now;
        }
    }

    /// A community node from `ip` whose dial-back worked (`CheckReach`),
    /// with the day ID it sent: the "reachable public nodes" count. The
    /// project's own nodes aren't counted here; the address is dropped.
    pub fn record_reachable(&self, ip: IpAddr, day_id: &[u8; 16], now: u64) {
        if self.founder.contains(&ip) {
            return;
        }
        let mut guard = lock(&self.today);
        if guard.0.day == day_of(now) {
            guard.0.record_reachable(day_id);
        }
    }

    /// Writes today's sketches now (at shutdown, and in tests).
    pub fn save(&self) -> std::io::Result<()> {
        let guard = lock(&self.today);
        self.write(&guard.0)
    }

    fn write(&self, counts: &DayCounts) -> std::io::Result<()> {
        let path = day_file(&self.dir, counts.day);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, counts.to_bytes())?;
        std::fs::rename(&tmp, &path)
    }

    /// Only today's and yesterday's files stay.
    fn prune(&self, today: u64) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(day) = name
                .to_str()
                .and_then(|n| n.strip_prefix("day-"))
                .and_then(|n| n.strip_suffix(".counts"))
                .and_then(|n| n.parse::<u64>().ok())
            else {
                continue;
            };
            if day + 1 < today {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Where a seed keeps `day`'s sketches: `day-<days since 1970>.counts`.
pub fn day_file(dir: &Path, day: u64) -> PathBuf {
    dir.join(format!("day-{day}.counts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn stub() -> CountryLookup {
        Box::new(|ip| match ip {
            IpAddr::V4(v4) if v4.octets()[0] == 198 => Some("US".into()),
            IpAddr::V4(v4) if v4.octets()[0] == 203 => Some("jp".into()),
            _ => None,
        })
    }

    #[test]
    fn a_node_picks_a_new_id_each_day_and_says_once() {
        let out = StatsOut::new(true);
        assert!(out.due(NOW));
        let (a, release) = out.note(NOW).unwrap();
        assert_eq!(release, RELEASE.as_bytes());
        assert_eq!(out.note(NOW + 60).unwrap().0, a, "the same ID all day");
        let (s1, s2): (SocketAddr, SocketAddr) = (
            "192.0.2.1:29333".parse().unwrap(),
            "192.0.2.2:29333".parse().unwrap(),
        );
        out.sent_to(s1, NOW);
        assert!(!out.due(NOW + 60), "no visit once a seed has it");
        assert!(!out.due_to(&s1, NOW + 60), "each seed once a day");
        assert!(out.due_to(&s2, NOW + 60), "another seed still gets it");
        let next_day = (day_of(NOW) + 1) * DAY_SECS;
        assert!(out.due(next_day));
        assert!(out.due_to(&s1, next_day));
        assert_ne!(out.note(next_day).unwrap().0, a, "a new ID the next day");
        // A restart (a new StatsOut) picks another.
        assert_ne!(StatsOut::new(true).note(NOW).unwrap().0, a);
    }

    /// A restart the same day sends the same ID (counted once); the next
    /// day's is new, and the old day's is never read back.
    #[test]
    fn a_restart_the_same_day_keeps_the_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DAY_ID_FILE);

        let first = StatsOut::new(true);
        first.keep_day_in(path.clone());
        let (a, _) = first.note(NOW).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 24, "the day and the ID, nothing else");
        assert_eq!(&bytes[8..], &a);

        let restarted = StatsOut::new(true);
        restarted.keep_day_in(path.clone());
        let a2 = restarted.note(NOW + 3_600).unwrap().0;
        assert_eq!(a2, a, "same day, same ID");
        // So the seed counts it once.
        let mut counts = DayCounts::new(day_of(NOW));
        counts.record(&a, "US", "0.2.4");
        counts.record(&a2, "US", "0.2.4");
        assert_eq!(counts.report().nodes, 1, "a restart counts once");

        let next_day = (day_of(NOW) + 1) * DAY_SECS;
        let tomorrow = StatsOut::new(true);
        tomorrow.keep_day_in(path.clone());
        let b = tomorrow.note(next_day).unwrap().0;
        assert_ne!(b, a, "a new ID the next day");
        assert_eq!(
            &std::fs::read(&path).unwrap()[8..],
            &b,
            "yesterday's is replaced"
        );

        // A file from another day is never used, even if the clock goes back.
        let back = StatsOut::new(true);
        back.keep_day_in(path.clone());
        assert_ne!(back.note(NOW).unwrap().0, a);

        // Turning stats off deletes it; on again, a new ID.
        back.set_enabled(false);
        assert!(!path.exists(), "stats off leaves no ID behind");
        back.set_enabled(true);
        assert_ne!(back.note(NOW).unwrap().0, a);

        // Starting with stats off deletes one left behind.
        let off = StatsOut::new(false);
        off.keep_day_in(path.clone());
        assert!(!path.exists());
    }

    #[test]
    fn no_stats_sends_nothing() {
        let out = StatsOut::new(false);
        assert!(!out.due(NOW));
        assert!(out.note(NOW).is_none());
        out.set_enabled(true);
        assert!(out.note(NOW).is_some());
    }

    /// What a seed writes holds no address and no ID, and only two days'
    /// files are kept.
    #[test]
    fn a_seed_keeps_no_address_or_id_and_only_two_days() {
        let dir = tempfile::tempdir().unwrap();
        let counter = SeedCounter::new(dir.path().to_path_buf(), stub(), NOW).unwrap();
        let addrs: Vec<IpAddr> = vec![
            "198.51.100.23".parse().unwrap(),
            "203.0.113.77".parse().unwrap(),
            "2001:db8::4242".parse().unwrap(),
        ];
        let ids: Vec<[u8; 16]> = (0..3).map(|n| [0x40 + n as u8; 16]).collect();
        for (ip, id) in addrs.iter().zip(&ids) {
            counter.record(*ip, id, b"0.2.4", NOW);
        }
        counter.save().unwrap();
        let today = day_of(NOW);
        let bytes = std::fs::read(day_file(dir.path(), today)).unwrap();
        for ip in &addrs {
            let raw: Vec<u8> = match ip {
                IpAddr::V4(v) => v.octets().to_vec(),
                IpAddr::V6(v) => v.octets().to_vec(),
            };
            assert!(
                !bytes.windows(raw.len()).any(|w| w == raw.as_slice()),
                "{ip}"
            );
            assert!(
                !String::from_utf8_lossy(&bytes).contains(&ip.to_string()),
                "{ip}"
            );
        }
        for id in &ids {
            assert!(!bytes.windows(16).any(|w| w == id));
        }
        let counts = DayCounts::from_bytes(&bytes).unwrap();
        assert_eq!(
            counts.countries.keys().collect::<Vec<_>>(),
            ["??", "JP", "US"]
        );

        // Two days on: the first day's file is gone, yesterday's stays.
        let later = NOW + 2 * DAY_SECS;
        counter.record(addrs[0], &ids[0], b"0.2.4", NOW + DAY_SECS);
        counter.record(addrs[0], &ids[0], b"0.2.4", later);
        counter.save().unwrap();
        assert!(!day_file(dir.path(), today).exists());
        assert!(day_file(dir.path(), today + 1).exists());
        assert!(day_file(dir.path(), today + 2).exists());
    }

    #[test]
    fn the_projects_own_nodes_are_counted_apart() {
        let dir = tempfile::tempdir().unwrap();
        let ours: IpAddr = "198.51.100.9".parse().unwrap();
        let counter = SeedCounter::new(dir.path().to_path_buf(), stub(), NOW)
            .unwrap()
            .with_founder([ours]);
        counter.record(ours, &[1; 16], b"0.2.4", NOW);
        counter.record("198.51.100.10".parse().unwrap(), &[2; 16], b"0.2.4", NOW);
        counter.save().unwrap();
        let report =
            DayCounts::from_bytes(&std::fs::read(day_file(dir.path(), day_of(NOW))).unwrap())
                .unwrap()
                .report();
        assert_eq!((report.nodes, report.founder), (1, 1));
        assert_eq!(
            report.countries,
            vec![("other".to_string(), 1)],
            "under 3: folded into other, no country shown"
        );
    }

    #[test]
    fn a_restarted_seed_carries_on_with_the_day() {
        let dir = tempfile::tempdir().unwrap();
        let counter = SeedCounter::new(dir.path().to_path_buf(), stub(), NOW).unwrap();
        counter.record("198.51.100.1".parse().unwrap(), &[1; 16], b"0.2.4", NOW);
        counter.save().unwrap();
        drop(counter);
        let again = SeedCounter::new(dir.path().to_path_buf(), stub(), NOW + 60).unwrap();
        again.record(
            "198.51.100.1".parse().unwrap(),
            &[1; 16],
            b"0.2.4",
            NOW + 60,
        );
        again.save().unwrap();
        let counts =
            DayCounts::from_bytes(&std::fs::read(day_file(dir.path(), day_of(NOW))).unwrap())
                .unwrap();
        assert_eq!(counts.report().nodes, 1);
    }
}
