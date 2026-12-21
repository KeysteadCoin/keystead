//! The chat backup kept on relays (ADR 0038, M2d): the sealed backup in
//! chunks small enough for a relay, and back.
//!
//! A chunk is `"KSTDBAK" ‖ version ‖ backup ID (16) ‖ index (2) ‖ count (2)
//! ‖ MAC (32) ‖ data`. The MAC (HMAC-SHA256 under the backup's chunk key,
//! from the recovery seed) covers the ID, index, count and data, so a relay
//! (or anyone who can post to the backup's mailbox) can't make a chunk that
//! counts: chunks that don't check out are ignored before anything is put
//! together. A set is put back together only when every chunk of it is
//! there, and counts only if the whole opens under the backup key.

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::MessagingError;

/// The largest sealed backup kept on relays.
pub const MAX_BACKUP_BYTES: usize = 256 * 1024;
/// Backup bytes in one chunk at most: a chunk is one relay envelope (at
/// most 21 KiB), with room to spare.
pub const CHUNK_DATA: usize = 16 * 1024;
/// Chunks in one backup at most.
pub const MAX_CHUNKS: usize = MAX_BACKUP_BYTES / CHUNK_DATA;
/// Distinct backups put back together from one relay at most (only
/// authentic chunks count towards it).
pub const MAX_SETS: usize = 32;

const MAGIC: &[u8; 7] = b"KSTDBAK";
const VERSION: u8 = 2;
const HEADER: usize = 7 + 1 + 16 + 2 + 2 + 32;

/// A new backup in chunks, ready for the backup's mailbox.
#[derive(Clone, Debug)]
pub struct BackupChunks {
    /// The number of the chat identity it is of: a restore takes the
    /// highest, then the highest counter.
    pub identity_number: u64,
    /// That identity's Ed25519 key.
    pub identity: [u8; 32],
    /// Its counter.
    pub counter: u64,
    /// Its ID, named in every chunk.
    pub id: [u8; 16],
    pub chunks: Vec<Vec<u8>>,
    /// Groups that didn't fit in it (ADR 0045): a restore won't bring them
    /// back.
    pub groups_left_out: usize,
}

/// One chunk, read and checked.
struct Chunk<'a> {
    id: [u8; 16],
    index: u16,
    count: u16,
    data: &'a [u8],
}

/// One set of chunks being put back together.
struct Set<'a> {
    count: u16,
    parts: std::collections::BTreeMap<u16, &'a [u8]>,
}

fn mac(key: &[u8; 32], id: &[u8; 16], index: u16, count: u16, data: &[u8]) -> Hmac<Sha256> {
    // HMAC takes a key of any length, so this cannot fail.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"KSTD/chat-backup-chunk/v1");
    mac.update(id);
    mac.update(&index.to_le_bytes());
    mac.update(&count.to_le_bytes());
    mac.update(data);
    mac
}

/// Reads a chunk, and checks it is one of ours (under `key`).
fn parse<'a>(chunk: &'a [u8], key: &[u8; 32]) -> Option<Chunk<'a>> {
    if chunk.len() <= HEADER || chunk.len() > HEADER + CHUNK_DATA {
        return None;
    }
    if &chunk[..7] != MAGIC || chunk[7] != VERSION {
        return None;
    }
    let id: [u8; 16] = chunk[8..24].try_into().ok()?;
    let index = u16::from_le_bytes([chunk[24], chunk[25]]);
    let count = u16::from_le_bytes([chunk[26], chunk[27]]);
    if count == 0 || usize::from(count) > MAX_CHUNKS || index >= count {
        return None;
    }
    let data = &chunk[HEADER..];
    // Checked in constant time.
    mac(key, &id, index, count, data)
        .verify_slice(&chunk[28..60])
        .ok()?;
    Some(Chunk {
        id,
        index,
        count,
        data,
    })
}

/// The backup ID an authentic chunk (under `key`) names.
pub fn chunk_id(chunk: &[u8], key: &[u8; 32]) -> Option<[u8; 16]> {
    parse(chunk, key).map(|c| c.id)
}

/// Splits a sealed backup into chunks of about equal size (so none is too
/// small for a relay), under backup ID `id`, each authenticated under `key`.
pub fn split(sealed: &[u8], id: [u8; 16], key: &[u8; 32]) -> Result<Vec<Vec<u8>>, MessagingError> {
    if sealed.is_empty() {
        return Err(MessagingError::Corrupt("empty backup".into()));
    }
    if sealed.len() > MAX_BACKUP_BYTES {
        return Err(MessagingError::TooLong);
    }
    let count = sealed.len().div_ceil(CHUNK_DATA);
    let size = sealed.len().div_ceil(count);
    // Fits: count is at most MAX_CHUNKS (16).
    let count = u16::try_from(count).map_err(|_| MessagingError::TooLong)?;
    let mut chunks = Vec::with_capacity(usize::from(count));
    for (index, data) in (0u16..).zip(sealed.chunks(size)) {
        let mut chunk = Vec::with_capacity(HEADER + data.len());
        chunk.extend_from_slice(MAGIC);
        chunk.push(VERSION);
        chunk.extend_from_slice(&id);
        chunk.extend_from_slice(&index.to_le_bytes());
        chunk.extend_from_slice(&count.to_le_bytes());
        chunk.extend_from_slice(&mac(key, &id, index, count, data).finalize().into_bytes());
        chunk.extend_from_slice(data);
        chunks.push(chunk);
    }
    Ok(chunks)
}

/// Puts the backups in `chunks` (from one relay) back together: each set
/// with every chunk of its count, in order. Only authentic chunks (under
/// `key`) count; a repeated chunk counts once. At most [`MAX_SETS`] sets.
pub fn assemble(chunks: &[Vec<u8>], key: &[u8; 32]) -> Vec<([u8; 16], Vec<u8>)> {
    use std::collections::BTreeMap;
    let mut sets: BTreeMap<[u8; 16], Set<'_>> = BTreeMap::new();
    for chunk in chunks {
        let Some(c) = parse(chunk, key) else {
            continue;
        };
        if !sets.contains_key(&c.id) && sets.len() >= MAX_SETS {
            continue;
        }
        let set = sets.entry(c.id).or_insert_with(|| Set {
            count: c.count,
            parts: BTreeMap::new(),
        });
        // Authentic chunks of one backup all name its count; only a backup
        // we made twice under one ID could differ (never: IDs are random).
        if set.count == c.count {
            set.parts.entry(c.index).or_insert(c.data);
        }
    }
    sets.into_iter()
        .filter(|(_, set)| set.parts.len() == usize::from(set.count))
        .map(|(id, set)| (id, set.parts.into_values().flatten().copied().collect()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unlike any key the made-up chunks below use.
    const KEY: [u8; 32] = [255; 32];

    #[test]
    fn a_backup_splits_and_comes_back_together() {
        for len in [1, 100, CHUNK_DATA, CHUNK_DATA + 1, MAX_BACKUP_BYTES] {
            let sealed: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let mut chunks = split(&sealed, [1; 16], &KEY).unwrap();
            assert!(chunks.len() <= MAX_CHUNKS);
            // Every chunk fits a relay envelope and none is too small.
            for chunk in &chunks {
                assert!(chunk.len() > HEADER && chunk.len() <= 21 * 1024);
                assert_eq!(chunk_id(chunk, &KEY), Some([1; 16]));
            }
            // In any order.
            chunks.reverse();
            assert_eq!(assemble(&chunks, &KEY), vec![([1; 16], sealed)]);
        }
        assert!(matches!(
            split(&vec![0; MAX_BACKUP_BYTES + 1], [1; 16], &KEY),
            Err(MessagingError::TooLong)
        ));
    }

    #[test]
    fn only_authentic_complete_sets_come_back() {
        let a: Vec<u8> = vec![7; 3 * CHUNK_DATA];
        let b: Vec<u8> = vec![9; 100];
        let chunks_a = split(&a, [1; 16], &KEY).unwrap();
        let chunks_b = split(&b, [2; 16], &KEY).unwrap();
        // A set missing a chunk is left out; another complete one comes
        // back; a repeated chunk counts once; junk is ignored.
        let mut mixed = vec![chunks_a[0].clone(), chunks_a[2].clone()];
        mixed.extend(chunks_b.clone());
        mixed.push(chunks_b[0].clone());
        mixed.push(b"KSTDBAK junk".to_vec());
        mixed.push(vec![0; 80]);
        assert_eq!(assemble(&mixed, &KEY), vec![([2; 16], b.clone())]);
        // A chunk someone changed (its count, its data, or its place) no
        // longer checks out, and so spoils nothing: placed first, the real
        // set still comes back.
        for (at, bit) in [(26, 1u8), (24, 1), (HEADER, 1), (40, 1)] {
            let mut liar = chunks_b[0].clone();
            liar[at] ^= bit;
            assert_eq!(chunk_id(&liar, &KEY), None, "byte {at}");
            let mut found = vec![liar];
            found.extend(chunks_b.clone());
            assert_eq!(assemble(&found, &KEY), vec![([2; 16], b.clone())]);
        }
        // Under another key, nothing checks out.
        assert!(assemble(&chunks_b, &[6; 32]).is_empty());
    }

    #[test]
    fn made_up_sets_cannot_crowd_out_a_real_one() {
        // Two hundred chunks made without the key, then the real backup.
        let mut found: Vec<Vec<u8>> = (0..200u8)
            .map(|n| split(&[n; 40], [n; 16], &[n; 32]).unwrap().remove(0))
            .collect();
        found.extend(split(&[1; 500], [7; 16], &KEY).unwrap());
        assert_eq!(assemble(&found, &KEY), vec![([7; 16], vec![1; 500])]);
        // Many authentic sets are bounded too.
        let ours: Vec<Vec<u8>> = (0..100u8)
            .map(|n| split(&[n; 40], [n; 16], &KEY).unwrap().remove(0))
            .collect();
        assert_eq!(assemble(&ours, &KEY).len(), MAX_SETS);
    }
}
