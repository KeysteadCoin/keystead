//! Lists committed in chunks (`header-v4.md` §3, `delegation.md` §5,
//! `finality.md` §14; ADR 0082): a list's hash commits its count and
//! the hash of each run of [`CHUNK_ITEMS`] items, so a light client that
//! has checked the chunk hashes against a header can check every page of
//! the list as it arrives, instead of only after the last one.

use keystead_common::codec::write_vec;
use keystead_common::{Decode, DecodeError, Encode, Hash256, Reader};

/// Items in each chunk; the last chunk may hold fewer. A power of two, so
/// the drawn set's sum tree splits at the same boundaries
/// ([`crate::stake_root::chunk_tops`]).
pub const CHUNK_ITEMS: usize = 1024;

/// Chunks a decoded list may carry: 8.4 million items, more than any
/// committed list can hold (2.1 million stakes can exist).
pub const MAX_LIST_CHUNKS: usize = 8_192;

/// A list's two tags: the list's own, and its chunks'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListTags {
    pub list: &'static str,
    pub chunk: &'static str,
}

/// What a list's hash commits: its count and its chunks' hashes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkedList {
    pub count: u32,
    pub chunks: Vec<Hash256>,
}

impl ChunkedList {
    /// `Tagged(list, count:u32 | chunk hash …)`, each chunk hash
    /// `Tagged(chunk, item …)` over its items' encodings.
    pub fn hash(&self, tags: ListTags) -> Hash256 {
        let mut buf = Vec::with_capacity(4 + 32 * self.chunks.len());
        buf.extend_from_slice(&self.count.to_le_bytes());
        for chunk in &self.chunks {
            buf.extend_from_slice(chunk.as_bytes());
        }
        Hash256::tagged(tags.list, &buf)
    }

    /// Whether it has exactly one chunk per [`CHUNK_ITEMS`] items, the last
    /// one partly filled.
    pub fn well_formed(&self) -> bool {
        self.chunks.len() == (self.count as usize).div_ceil(CHUNK_ITEMS)
    }

    /// The list of `items`' encodings, in the order given.
    pub fn of<I: AsRef<[u8]>>(tags: ListTags, items: impl IntoIterator<Item = I>) -> ChunkedList {
        let mut hasher = ListHasher::new(tags);
        for item in items {
            hasher.push(item.as_ref());
        }
        hasher.finish()
    }
}

impl Encode for ChunkedList {
    fn encode(&self, out: &mut Vec<u8>) {
        self.count.encode(out);
        write_vec(out, &self.chunks);
    }
}

impl Decode for ChunkedList {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let list = ChunkedList {
            count: r.u32()?,
            chunks: r.vec(MAX_LIST_CHUNKS)?,
        };
        if !list.well_formed() {
            return Err(DecodeError::Invalid("chunk count"));
        }
        Ok(list)
    }
}

/// Builds a [`ChunkedList`] item by item, giving each chunk's hash as it
/// completes: the node commits with it, and a light client checks pages
/// with it.
#[derive(Clone, Debug)]
pub struct ListHasher {
    tags: ListTags,
    count: u32,
    buf: Vec<u8>,
    in_chunk: usize,
    chunks: Vec<Hash256>,
}

impl ListHasher {
    pub fn new(tags: ListTags) -> Self {
        ListHasher {
            tags,
            count: 0,
            buf: Vec::new(),
            in_chunk: 0,
            chunks: Vec::new(),
        }
    }

    /// Items pushed so far.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Adds one item's encoding; the chunk's hash if it completed one.
    pub fn push(&mut self, item: &[u8]) -> Option<Hash256> {
        self.buf.extend_from_slice(item);
        // Far fewer than 2^32 items: every committed list is bounded by
        // the stakes that can exist.
        self.count = self.count.saturating_add(1);
        self.in_chunk += 1;
        if self.in_chunk == CHUNK_ITEMS {
            Some(self.close())
        } else {
            None
        }
    }

    /// Ends the list: the last, partly filled chunk's hash, if there is
    /// one, and the whole list.
    pub fn end(mut self) -> (Option<Hash256>, ChunkedList) {
        let last = (self.in_chunk > 0).then(|| self.close());
        (
            last,
            ChunkedList {
                count: self.count,
                chunks: self.chunks,
            },
        )
    }

    /// The whole list.
    pub fn finish(self) -> ChunkedList {
        self.end().1
    }

    fn close(&mut self) -> Hash256 {
        let hash = Hash256::tagged(self.tags.chunk, &self.buf);
        self.buf.clear();
        self.in_chunk = 0;
        self.chunks.push(hash);
        hash
    }
}

/// Checks a list's items as they arrive against the chunk hashes already
/// checked against a root: each chunk as soon as it is whole.
#[derive(Clone, Debug)]
pub struct ListChecker {
    expected: ChunkedList,
    hasher: ListHasher,
}

/// How a list's items failed their check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListError {
    /// More items than the committed count.
    TooMany,
    /// A chunk whose items don't hash to the committed chunk hash.
    WrongChunk,
    /// Fewer items than the committed count.
    Short,
}

impl ListChecker {
    pub fn new(tags: ListTags, expected: ChunkedList) -> Self {
        ListChecker {
            expected,
            hasher: ListHasher::new(tags),
        }
    }

    /// Whether every committed item has arrived.
    pub fn complete(&self) -> bool {
        self.hasher.count() >= self.expected.count
    }

    /// Adds one item's encoding, checking its chunk if it completes one
    /// (the last chunk completes at the committed count).
    pub fn push(&mut self, item: &[u8]) -> Result<(), ListError> {
        if self.complete() {
            return Err(ListError::TooMany);
        }
        let index = self.hasher.chunks.len();
        let done = match self.hasher.push(item) {
            Some(hash) => Some(hash),
            None if self.complete() => Some(self.hasher.close()),
            None => None,
        };
        match done {
            Some(hash) if self.expected.chunks.get(index) != Some(&hash) => {
                Err(ListError::WrongChunk)
            }
            _ => Ok(()),
        }
    }

    /// Ok once every committed item has arrived and checked.
    pub fn finish(&self) -> Result<(), ListError> {
        if self.complete() {
            Ok(())
        } else {
            Err(ListError::Short)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAGS: ListTags = ListTags {
        list: "KSTD/test-list/v1",
        chunk: "KSTD/test-chunk/v1",
    };

    fn items(n: u32) -> Vec<[u8; 4]> {
        (0..n).map(u32::to_le_bytes).collect()
    }

    #[test]
    fn chunks_split_at_the_boundary() {
        for n in [0u32, 1, 1023, 1024, 1025, 2048, 3000] {
            let list = ChunkedList::of(TAGS, items(n));
            assert_eq!(list.count, n);
            assert!(list.well_formed(), "{n}");
            assert_eq!(list.chunks.len(), (n as usize).div_ceil(CHUNK_ITEMS));
        }
        // The first chunk of a long list is the hash of its first 1,024.
        let long = ChunkedList::of(TAGS, items(1500));
        let first: Vec<u8> = items(1024).concat();
        assert_eq!(long.chunks[0], Hash256::tagged(TAGS.chunk, &first));
        let empty = ChunkedList::of(TAGS, items(0));
        assert_eq!(
            empty.hash(TAGS),
            Hash256::tagged(TAGS.list, &0u32.to_le_bytes())
        );
    }

    #[test]
    fn every_item_and_the_order_change_the_hash() {
        let base = ChunkedList::of(TAGS, items(2000)).hash(TAGS);
        let mut changed = items(2000);
        changed[1500][0] ^= 1;
        assert_ne!(ChunkedList::of(TAGS, changed).hash(TAGS), base);
        let mut swapped = items(2000);
        swapped.swap(3, 4);
        assert_ne!(ChunkedList::of(TAGS, swapped).hash(TAGS), base);
        assert_ne!(ChunkedList::of(TAGS, items(1999)).hash(TAGS), base);
    }

    #[test]
    fn a_checker_accepts_the_list_and_catches_a_bad_chunk_at_once() {
        for n in [0u32, 5, 1024, 2500] {
            let expected = ChunkedList::of(TAGS, items(n));
            let mut checker = ListChecker::new(TAGS, expected);
            for item in items(n) {
                checker.push(&item).unwrap();
            }
            checker.finish().unwrap();
            assert_eq!(checker.push(&[0; 4]), Err(ListError::TooMany));
        }
        // A lie in the first chunk shows at its 1,024th item.
        let expected = ChunkedList::of(TAGS, items(3000));
        let mut checker = ListChecker::new(TAGS, expected.clone());
        let mut lie = items(3000);
        lie[7][1] ^= 1;
        let failed = lie.iter().position(|i| checker.push(i).is_err());
        assert_eq!(failed, Some(1023));
        // A lie in the partial last chunk shows at the last item.
        let mut checker = ListChecker::new(TAGS, expected);
        let mut lie = items(3000);
        lie[2999][0] ^= 1;
        let failed = lie.iter().position(|i| checker.push(i).is_err());
        assert_eq!(failed, Some(2999));
        // Too few is caught at the end.
        let mut checker = ListChecker::new(TAGS, ChunkedList::of(TAGS, items(10)));
        for item in items(9) {
            checker.push(&item).unwrap();
        }
        assert_eq!(checker.finish(), Err(ListError::Short));
    }

    #[test]
    fn a_list_round_trips_and_a_wrong_chunk_count_doesnt_decode() {
        let list = ChunkedList::of(TAGS, items(2500));
        assert_eq!(ChunkedList::from_bytes(&list.to_bytes()).unwrap(), list);
        let mut short = list.clone();
        short.chunks.pop();
        assert!(ChunkedList::from_bytes(&short.to_bytes()).is_err());
        let mut long = list;
        long.count = 2048;
        assert!(ChunkedList::from_bytes(&long.to_bytes()).is_err());
    }
}
