//! The daily limit on what `kstd-pool pay` sends (owner 2026-12-20: 5,500
//! KSTD in any 24 hours, an alert past 80%).
//!
//! The record of what was sent is its own file beside the payout key, not
//! part of the ledger (review of the cap, M1): the pool server's account
//! writes the ledger, so a server taken over could rewrite it and clear the
//! record. The key's folder is the payout account's alone, outside the
//! pool's (`tools/seed-node/mainnet-pool.sh`), so the limit holds even
//! then: whoever can rewrite this file could read the key anyway.
//!
//! A payment is recorded before it is sent and stays counted for a day even
//! if it is later found never to have gone through (as `kstd-payout` does,
//! its review H2): a person who has checked can pay it with a one-off
//! `--daily-limit`.

use std::io::Read;
use std::path::{Path, PathBuf};

use keystead_common::COIN;
use serde::{Deserialize, Serialize};

/// The most sent in any 24 hours, by default: about a day of the whole
/// chain's PoW reward.
pub const DAILY_LIMIT: u64 = 5_500 * COIN;
/// Past this share of the limit, in percent, each payment is alerted.
pub const ALERT_PERCENT: u64 = 80;
/// The window the limit counts over, in seconds.
pub const DAY_SECS: u64 = 24 * 60 * 60;
/// A record stamped further than this past the clock means the clock was
/// wrong, then or now: refused for a person to look at (review, L1).
pub const CLOCK_SLACK_SECS: u64 = 10 * 60;
/// Records kept, at most: one batch waits to be mined before the next, so
/// a day holds far fewer.
pub const MAX_RECORDS: usize = 10_000;
/// The largest file read back.
const MAX_FILE: u64 = 4 * 1024 * 1024;

/// A batch sent: its plan, when (Unix seconds), and what left the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRecord {
    pub plan: u64,
    pub at: u64,
    pub amount: u64,
}

/// What was sent in about the last day, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendLog {
    pub sends: Vec<SendRecord>,
}

/// Why a payment is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// It would take the last day's sends over the limit; room comes back
    /// as older sends age out.
    #[error(
        "ALERT: daily limit reached: this batch ({}) would take the last 24 hours' sends from {} to over {}; refused. It is paid once the last day's sends make room.",
        kstd(*amount), kstd(*sent), kstd(*limit)
    )]
    OverLimit { sent: u64, amount: u64, limit: u64 },
    /// The batch alone is over the limit: no wait makes room.
    #[error(
        "ALERT: daily limit reached: this batch ({}) alone is over the limit of {}; refused. It needs a person: pay it once with --daily-limit after checking it.",
        kstd(*amount), kstd(*limit)
    )]
    AloneOverLimit { amount: u64, limit: u64 },
    /// A send is stamped in the future: the clock is wrong, then or now.
    #[error(
        "ALERT: daily limit reached: a send is recorded at {at}, after this computer's clock ({now}); refused. It needs a person: check the clock (timedatectl) and the send record."
    )]
    ClockWrong { at: u64, now: u64 },
}

/// Base units as KSTD text.
pub fn kstd(units: u64) -> String {
    format!("{}.{:08} KSTD", units / COIN, units % COIN)
}

impl SendLog {
    /// The record beside a payout key: `<key>.sends.json`.
    pub fn path_for_key(key: &Path) -> PathBuf {
        let mut name = key.file_name().unwrap_or_default().to_os_string();
        name.push(".sends.json");
        key.with_file_name(name)
    }

    /// Read from `path`; none yet is an empty record. Bounded and checked.
    pub fn load(path: &Path) -> Result<SendLog, String> {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(SendLog::default()),
            Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
        };
        let mut text = String::new();
        file.take(MAX_FILE + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
        if text.len() as u64 > MAX_FILE {
            return Err(format!("{} is too large", path.display()));
        }
        let log: SendLog = serde_json::from_str(&text)
            .map_err(|e| format!("{} is malformed: {e}", path.display()))?;
        if log.sends.len() > MAX_RECORDS {
            return Err(format!("{} is malformed: too many records", path.display()));
        }
        Ok(log)
    }

    /// Held while a payment is checked, recorded and sent (re-review, L-8):
    /// a lock beside the record, in the key's folder, so two `pay` runs at
    /// once can't both pass the check, whatever happens to the ledger's
    /// lock (in the pool's folder, which the pool's account can replace).
    pub fn lock(path: &Path) -> Result<std::fs::File, String> {
        let mut name = path.as_os_str().to_os_string();
        name.push(".lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(PathBuf::from(name))
            .map_err(|e| format!("couldn't open the send record's lock: {e}"))?;
        file.try_lock()
            .map_err(|_| "another payment is being sent: try again once it ends".to_string())?;
        Ok(file)
    }

    /// Saved to `path` as the ledger is: a new file (never through a link),
    /// flushed, then renamed over the old one, and the folder flushed too,
    /// so a power cut can't roll the record back once the batch is sent
    /// (re-review, L-8); readable by its owner only.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        if let Some(dir) = path.parent() {
            let dir = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            };
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    }

    /// What was sent in the 24 hours before `now`. A record stamped after
    /// `now` counts too.
    pub fn sent_in_last_day(&self, now: u64) -> u64 {
        let since = now.saturating_sub(DAY_SECS);
        self.sends
            .iter()
            .filter(|s| s.at > since)
            .fold(0u64, |t, s| t.saturating_add(s.amount))
    }

    /// Whether `amount` may be sent at `now` within `limit` for the last
    /// 24 hours.
    pub fn check(&self, now: u64, amount: u64, limit: u64) -> Result<(), Refusal> {
        if let Some(s) = self
            .sends
            .iter()
            .find(|s| s.at > now.saturating_add(CLOCK_SLACK_SECS))
        {
            return Err(Refusal::ClockWrong { at: s.at, now });
        }
        if amount > limit {
            return Err(Refusal::AloneOverLimit { amount, limit });
        }
        let sent = self.sent_in_last_day(now);
        if sent.saturating_add(amount) > limit {
            return Err(Refusal::OverLimit {
                sent,
                amount,
                limit,
            });
        }
        Ok(())
    }

    /// Plan `plan`'s batch of `amount`, sent at `now`; records over a day
    /// old are dropped.
    pub fn record(&mut self, plan: u64, now: u64, amount: u64) {
        let since = now.saturating_sub(DAY_SECS);
        self.sends.retain(|s| s.at > since);
        self.sends.push(SendRecord {
            plan,
            at: now,
            amount,
        });
        if self.sends.len() > MAX_RECORDS {
            // The oldest by time, whatever order a hand-edited file has.
            if let Some(i) = self
                .sends
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.at)
                .map(|(i, _)| i)
            {
                self.sends.remove(i);
            }
        }
    }

    /// Whether the last day's sends are at or past [`ALERT_PERCENT`] of
    /// `limit`.
    pub fn alert_due(&self, now: u64, limit: u64) -> bool {
        u128::from(self.sent_in_last_day(now)) * 100
            >= u128::from(limit) * u128::from(ALERT_PERCENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000;

    /// The window counts the last 24 hours exactly, the batch alone over
    /// the limit and a clock gone wrong need a person, and the refusals
    /// carry the words `payout-auto.sh` looks for.
    #[test]
    fn the_daily_limit_counts_the_last_24_hours() {
        assert_eq!(DAILY_LIMIT, 5_500 * COIN);
        let limit = DAILY_LIMIT;
        let mut log = SendLog::default();
        assert_eq!(log.check(T, limit, limit), Ok(()));
        log.record(1, T, 3_000 * COIN);
        log.record(2, T + 3_600, 2_000 * COIN);
        assert_eq!(log.sent_in_last_day(T + 3_600), 5_000 * COIN);
        assert_eq!(log.check(T + 3_600, 500 * COIN, limit), Ok(()));
        let over = log.check(T + 3_600, 500 * COIN + 1, limit).unwrap_err();
        assert_eq!(
            over,
            Refusal::OverLimit {
                sent: 5_000 * COIN,
                amount: 500 * COIN + 1,
                limit
            }
        );
        let text = over.to_string();
        assert!(text.contains("daily limit reached") && !text.contains("needs a person"));
        // A second before a day has passed it still counts; at a day, not.
        assert_eq!(log.sent_in_last_day(T + DAY_SECS - 1), 5_000 * COIN);
        assert_eq!(log.sent_in_last_day(T + DAY_SECS), 2_000 * COIN);
        // Alone over the limit: no wait helps.
        let alone = log.check(T + 10 * DAY_SECS, limit + 1, limit).unwrap_err();
        assert!(matches!(alone, Refusal::AloneOverLimit { .. }));
        let text = alone.to_string();
        assert!(text.contains("daily limit reached") && text.contains("needs a person"));
        // The clock went back past the slack: refused for a person.
        let wrong = log.check(T - CLOCK_SLACK_SECS, COIN, limit).unwrap_err();
        assert!(matches!(wrong, Refusal::ClockWrong { .. }));
        assert!(wrong.to_string().contains("needs a person"));
        // Within the slack, it counts as sent.
        assert_eq!(
            log.check(T + 3_600 - CLOCK_SLACK_SECS, 500 * COIN, limit),
            Ok(())
        );
        // Recording drops what is over a day old.
        log.record(3, T + DAY_SECS + 10, COIN);
        assert_eq!(
            log.sends.iter().map(|s| s.plan).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }

    /// The alert starts at exactly 80% of the limit.
    #[test]
    fn the_alert_starts_at_80_percent() {
        let limit = 1_000;
        let mut log = SendLog::default();
        log.record(0, T, 799);
        assert!(!log.alert_due(T, limit));
        log.record(1, T, 1);
        assert!(log.alert_due(T, limit));
        assert!(SendLog::default().alert_due(T, 0));
    }

    /// Saved and read back; none yet reads as empty; an oversized record
    /// is refused; it sits beside the key.
    #[test]
    fn the_record_survives_a_save_and_is_checked_when_read() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("payout.key");
        let path = SendLog::path_for_key(&key);
        assert_eq!(path, dir.path().join("payout.key.sends.json"));
        assert_eq!(SendLog::load(&path).unwrap(), SendLog::default());
        let mut log = SendLog::default();
        log.record(7, T, 42 * COIN);
        log.save(&path).unwrap();
        log.save(&path).unwrap();
        assert_eq!(SendLog::load(&path).unwrap(), log);
        // One payment at a time.
        let held = SendLog::lock(&path).unwrap();
        assert!(SendLog::lock(&path).is_err());
        drop(held);
        assert!(SendLog::lock(&path).is_ok());
        let big = SendLog {
            sends: vec![
                SendRecord {
                    plan: 0,
                    at: T,
                    amount: 1
                };
                MAX_RECORDS + 1
            ],
        };
        big.save(&path).unwrap();
        assert!(SendLog::load(&path).is_err());
        std::fs::write(&path, "not json").unwrap();
        assert!(SendLog::load(&path).is_err());
    }

    /// Past the most kept, the oldest by time goes, whatever the order.
    #[test]
    fn the_oldest_record_goes_first() {
        let mut log = SendLog {
            sends: (0..MAX_RECORDS as u64)
                .map(|i| SendRecord {
                    plan: i,
                    at: T + 1_000 - (i % 1_000),
                    amount: 1,
                })
                .collect(),
        };
        log.sends[5].at = T - 5;
        log.record(99_999, T + 2_000, 1);
        assert_eq!(log.sends.len(), MAX_RECORDS);
        assert!(log.sends.iter().all(|s| s.plan != 5));
    }
}
