//! The processor's L3 cache, for a RandomX thread count to suggest: each
//! RandomX thread works in a 2 MB scratchpad, and threads beyond what the
//! L3 cache holds mostly wait on memory. Only ever a suggestion shown to
//! the user; the miner never changes its thread count by itself.

use std::sync::OnceLock;

/// RandomX's scratchpad per thread: 2 MiB.
pub const RANDOMX_SCRATCHPAD_BYTES: u64 = 2 << 20;

/// The RandomX threads an L3 cache of `l3` bytes holds, one scratchpad
/// each, but never more than the `available` threads and at least one.
pub fn randomx_threads_for(l3: u64, available: usize) -> usize {
    let fits = usize::try_from(l3 / RANDOMX_SCRATCHPAD_BYTES).unwrap_or(usize::MAX);
    fits.min(available).max(1)
}

/// The thread count to suggest for RandomX on this machine, or `None` when
/// the L3 cache's size isn't known (no suggestion is better than a guess).
pub fn suggested_randomx_threads() -> Option<usize> {
    l3_cache_bytes().map(|l3| randomx_threads_for(l3, crate::engine::available_threads()))
}

/// The processor's L3 cache in bytes, all of its instances together (a
/// processor with two chiplets has two). Read once: it doesn't change.
pub fn l3_cache_bytes() -> Option<u64> {
    static L3: OnceLock<Option<u64>> = OnceLock::new();
    *L3.get_or_init(|| read_l3().filter(|&bytes| bytes > 0))
}

/// A cache size as Linux's sysfs writes it ("32768K", "8M", "512").
pub fn parse_cache_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((at, _)) => text.split_at(at),
        None => (text, ""),
    };
    let number: u64 = digits.parse().ok()?;
    let scale: u64 = match unit.trim() {
        "" => 1,
        "K" | "KB" | "k" => 1 << 10,
        "M" | "MB" => 1 << 20,
        "G" | "GB" => 1 << 30,
        _ => return None,
    };
    number.checked_mul(scale)
}

/// Total L3 from sysfs cache entries, each `(level, size, shared_cpu_list)`:
/// every CPU lists the caches it uses, so one instance shows once per CPU
/// sharing it and is counted once, by the CPUs it is shared with.
pub fn total_l3<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> Option<u64> {
    let mut seen = std::collections::BTreeSet::new();
    let mut total: Option<u64> = None;
    for (level, size, shared) in entries {
        if level.trim() != "3" || !seen.insert(shared.trim().to_string()) {
            continue;
        }
        if let Some(bytes) = parse_cache_size(size) {
            total = Some(total.unwrap_or(0).saturating_add(bytes));
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn read_l3() -> Option<u64> {
    use std::fs;
    let mut entries = Vec::new();
    for cpu in fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let name = cpu.file_name();
        let name = name.to_string_lossy();
        if !name
            .strip_prefix("cpu")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let Ok(caches) = fs::read_dir(cpu.path().join("cache")) else {
            continue;
        };
        for index in caches.flatten() {
            let path = index.path();
            let read = |file: &str| fs::read_to_string(path.join(file)).ok();
            if let (Some(level), Some(size), Some(shared)) =
                (read("level"), read("size"), read("shared_cpu_list"))
            {
                entries.push((level, size, shared));
            }
        }
    }
    total_l3(
        entries
            .iter()
            .map(|(l, s, c)| (l.as_str(), s.as_str(), c.as_str())),
    )
}

#[cfg(target_os = "macos")]
fn read_l3() -> Option<u64> {
    // Absent on Apple silicon, which has no L3: then no suggestion.
    let out = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "hw.l3cachesize"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Byte layout of the records `GetLogicalProcessorInformationEx` returns
/// (`SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX`, then for a cache record a
/// `CACHE_RELATIONSHIP`). Plain offsets so the walk below reads only the
/// few fields it needs, each bounds-checked, and can be tested on any
/// platform; on Windows they are checked against the real types at compile
/// time.
mod layout {
    /// `Relationship`, a u32 at the record's start.
    pub const RELATIONSHIP: usize = 0;
    /// `Size`, a u32: the whole record's length in bytes.
    pub const SIZE: usize = 4;
    /// Where the record's union (here a `CACHE_RELATIONSHIP`) starts.
    pub const BODY: usize = 8;
    /// `CACHE_RELATIONSHIP::Level`, a u8 from the body's start.
    pub const LEVEL: usize = 0;
    /// `CACHE_RELATIONSHIP::CacheSize`, a u32 from the body's start.
    pub const CACHE_SIZE: usize = 4;
    /// `RelationCache`.
    pub const RELATION_CACHE: u32 = 2;
}

#[cfg(windows)]
const _: () = {
    use std::mem::offset_of;
    use windows_sys::Win32::System::SystemInformation::{
        RelationCache, CACHE_RELATIONSHIP, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX as Record,
    };
    assert!(offset_of!(Record, Relationship) == layout::RELATIONSHIP);
    assert!(offset_of!(Record, Size) == layout::SIZE);
    assert!(offset_of!(Record, Anonymous) == layout::BODY);
    assert!(offset_of!(CACHE_RELATIONSHIP, Level) == layout::LEVEL);
    assert!(offset_of!(CACHE_RELATIONSHIP, CacheSize) == layout::CACHE_SIZE);
    assert!(RelationCache as u32 == layout::RELATION_CACHE);
};

/// Total L3 from the system's cache records, packed back to back, each
/// saying its own size: one record per cache instance. Reads nothing past
/// `records`; a record whose size doesn't fit stops the walk.
pub fn l3_from_records(records: &[u8]) -> u64 {
    let u32_at = |at: usize| -> Option<u32> {
        let bytes = records.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    // The smallest record holding the fields read: header, level, size.
    let least = layout::BODY + layout::CACHE_SIZE + 4;
    let mut total: u64 = 0;
    let mut offset = 0usize;
    while let (Some(relationship), Some(size)) = (
        u32_at(offset + layout::RELATIONSHIP),
        u32_at(offset + layout::SIZE),
    ) {
        let size = size as usize;
        let Some(end) = offset.checked_add(size) else {
            break;
        };
        if size < least || end > records.len() {
            break;
        }
        if relationship == layout::RELATION_CACHE {
            let body = offset + layout::BODY;
            let level = records[body + layout::LEVEL];
            if level == 3 {
                if let Some(bytes) = u32_at(body + layout::CACHE_SIZE) {
                    total = total.saturating_add(u64::from(bytes));
                }
            }
        }
        offset = end;
    }
    total
}

#[cfg(windows)]
fn read_l3() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    // Far more than any machine's cache list; a bound all the same.
    const MAX_BYTES: u32 = 1 << 20;
    let mut length: u32 = 0;
    // SAFETY: a null buffer with length 0 only asks for the size needed;
    // the call writes `length` and nothing else.
    unsafe {
        GetLogicalProcessorInformationEx(RelationCache, std::ptr::null_mut(), &mut length);
    }
    if length == 0 || length > MAX_BYTES {
        return None;
    }
    // u64s, so the buffer is aligned for the records the system writes.
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    // SAFETY: `buffer` holds at least `length` bytes, the size the system
    // asked for, and outlives the call; the system writes at most `length`
    // bytes and updates `length` to what it wrote.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationCache,
            buffer
                .as_mut_ptr()
                .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>(),
            &mut length,
        )
    };
    if ok == 0 {
        return None;
    }
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let length = (length as usize).min(bytes.len());
    Some(l3_from_records(&bytes[..length]))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn read_l3() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_thread_per_two_megabytes_of_l3_within_the_threads_there_are() {
        let mb = 1 << 20;
        // A 32 MB L3 holds 16 scratchpads.
        assert_eq!(randomx_threads_for(32 * mb, 32), 16);
        // Never more than the threads the processor has.
        assert_eq!(randomx_threads_for(32 * mb, 12), 12);
        // Never fewer than one, even with a tiny or empty cache.
        assert_eq!(randomx_threads_for(mb, 8), 1);
        assert_eq!(randomx_threads_for(0, 8), 1);
        assert_eq!(randomx_threads_for(0, 0), 1);
        // Odd sizes round down: 9 MB holds 4.
        assert_eq!(randomx_threads_for(9 * mb, 16), 4);
        assert_eq!(randomx_threads_for(u64::MAX, 64), 64);
    }

    /// This machine's own reading, where the platform gives one: a size a
    /// real L3 has (1 MB to 4 GB), never a garbled one.
    #[test]
    fn this_machines_l3_reads_as_a_real_size() {
        if let Some(bytes) = l3_cache_bytes() {
            assert!((1 << 20..=4 << 30).contains(&bytes), "{bytes}");
            println!(
                "L3: {} MB, suggested threads: {:?}",
                bytes >> 20,
                suggested_randomx_threads()
            );
        }
    }

    /// One record: relationship, size, then a cache body (level at 0,
    /// size at 4), padded to `size` bytes.
    fn record(relationship: u32, size: u32, level: u8, cache: u32) -> Vec<u8> {
        let mut r = vec![0u8; size as usize];
        r[0..4].copy_from_slice(&relationship.to_le_bytes());
        r[4..8].copy_from_slice(&size.to_le_bytes());
        if size >= 16 {
            r[8] = level;
            r[12..16].copy_from_slice(&cache.to_le_bytes());
        }
        r
    }

    /// The walk reads only within the buffer: a last record exactly its
    /// own size (shorter than Windows' whole record type, as real cache
    /// records are) is read, and a record claiming more than is left, or
    /// too little to hold the fields, stops the walk.
    #[test]
    fn the_record_walk_stays_inside_the_buffer() {
        let mut records = record(2, 48, 2, 1 << 20);
        records.extend(record(2, 48, 3, 32 << 20));
        records.extend(record(0, 32, 0, 0));
        records.extend(record(2, 48, 3, 32 << 20));
        assert_eq!(l3_from_records(&records), 64 << 20);
        // Cut a byte off the end: the last record no longer fits.
        assert_eq!(l3_from_records(&records[..records.len() - 1]), 32 << 20);
        // A header with no room for the fields, a zero size, a huge size.
        assert_eq!(l3_from_records(&record(2, 12, 3, 0)), 0);
        assert_eq!(l3_from_records(&[]), 0);
        let mut zero = record(2, 48, 3, 8 << 20);
        zero[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(l3_from_records(&zero), 0);
        let mut huge = record(2, 48, 3, 8 << 20);
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(l3_from_records(&huge), 0);
        assert_eq!(l3_from_records(&[2, 0, 0]), 0);
    }

    #[test]
    fn sysfs_sizes_are_read_in_their_units() {
        assert_eq!(parse_cache_size("32768K\n"), Some(32 << 20));
        assert_eq!(parse_cache_size("8M"), Some(8 << 20));
        assert_eq!(parse_cache_size("512"), Some(512));
        assert_eq!(parse_cache_size(""), None);
        assert_eq!(parse_cache_size("lots"), None);
        assert_eq!(parse_cache_size("12Q"), None);
    }

    /// Two chiplets, each with its own 32 MB L3 seen by eight CPUs: 64 MB,
    /// not 32 (cpu0's alone) or 512 (once per CPU). Other levels ignored.
    #[test]
    fn each_l3_instance_counts_once() {
        let mut entries = Vec::new();
        for cpu in 0..16 {
            let shared = if cpu < 8 { "0-7" } else { "8-15" };
            entries.push(("1", "32K", "0"));
            entries.push(("2", "512K", "0"));
            entries.push(("3", "32768K", shared));
        }
        assert_eq!(total_l3(entries), Some(64 << 20));
        assert_eq!(total_l3([("2", "1M", "0")]), None);
    }
}
