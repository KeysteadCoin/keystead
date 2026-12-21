//! The Litecoin header chain the light client follows, from a checkpoint
//! shipped with each release (ADR 0092).
//!
//! Every header past the checkpoint is checked by Litecoin's rules
//! ([`super::rules`]) before it is kept, and the branch with the most work
//! wins; on equal work the first seen stays. Nothing below the checkpoint
//! can be replaced.
//!
//! A competing branch is weighed within one reply of up to
//! [`MAX_HEADERS`] headers: a fork deeper than that whose first part has
//! less work than ours is not followed. Litecoin has never reorganised
//! anywhere near that deep.

use std::collections::HashMap;

use bitcoin::bip158::FilterHeader;
use bitcoin::block::Header;
use bitcoin::BlockHash;
use primitive_types::U256;

use super::rules::{
    pow_ok, retarget, work, LtcParams, INTERVAL, MAX_FUTURE_SECS, MEDIAN_WINDOW, SPACING,
};

/// Most headers in one `headers` message, as in the P2P protocol.
pub const MAX_HEADERS: usize = 2_000;

/// Where the chain starts: a block the release trusts, and what checking
/// the blocks after it needs from before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub height: u32,
    pub header: Header,
    /// The times of the 10 blocks before it, oldest first (median time
    /// past).
    pub prev_times: [u32; 10],
    /// The time of block `height - height % 2016 - 1`, which the next
    /// retarget looks back to.
    pub anchor_time: u32,
    /// The bits the test network's walk back over minimum-difficulty blocks
    /// ends on from here (the header's own bits on mainnet).
    pub walk_bits: u32,
    /// The BIP157 basic filter header at this block.
    pub filter_header: FilterHeader,
}

impl Checkpoint {
    fn anchor_height(&self) -> u32 {
        // The checkpoint is far past the first period, so this can't
        // underflow; saturate anyway.
        (self.height - self.height % INTERVAL).saturating_sub(1)
    }
}

/// Why a batch of headers was refused. Nothing in it is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HeaderError {
    #[error("more than {MAX_HEADERS} headers at once")]
    TooMany,
    /// The first header's parent isn't on our chain (a branch we dropped,
    /// or a peer on another chain). Not misbehaviour by itself.
    #[error("these headers don't connect to the chain")]
    NotConnected,
    #[error("header {height} doesn't follow the one before it")]
    NotContinuous { height: u32 },
    #[error("header {height} has an outdated version")]
    BadVersion { height: u32 },
    #[error("header {height} has the wrong difficulty")]
    BadBits { height: u32 },
    #[error("header {height} is stamped too early")]
    TimeTooOld { height: u32 },
    /// More than two hours ahead of this computer's clock: it may become
    /// valid later, so it isn't held against the peer.
    #[error("header {height} is stamped too far in the future")]
    TimeTooNew { height: u32 },
    #[error("header {height} has no valid proof of work")]
    BadPow { height: u32 },
}

impl HeaderError {
    /// Whether the peer sent something no honest Litecoin node would.
    pub fn is_misbehaviour(&self) -> bool {
        !matches!(
            self,
            HeaderError::NotConnected | HeaderError::TimeTooNew { .. }
        )
    }
}

/// What a batch of headers did to the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connected {
    /// All already known, or none sent.
    Nothing,
    /// Added on top of the tip.
    Extended { tip: u32 },
    /// A branch with more work replaced ours above `fork_height`.
    Reorganized { fork_height: u32, tip: u32 },
    /// A valid branch with no more work than ours: not followed.
    NotBetter,
}

#[derive(Clone, Debug)]
struct Entry {
    header: Header,
    hash: BlockHash,
    /// Work from the checkpoint (excluded) to this block.
    work: U256,
    walk_bits: u32,
}

/// Our chain: the checkpoint, then every header after it.
#[derive(Debug)]
pub struct HeaderChain {
    params: LtcParams,
    checkpoint: Checkpoint,
    /// `entries[0]` is the checkpoint.
    entries: Vec<Entry>,
    heights: HashMap<BlockHash, u32>,
    /// The lowest height a reorganisation replaced blocks above, since
    /// [`HeaderChain::take_fork`] last asked (review of L3, H2).
    fork: Option<u32>,
}

impl HeaderChain {
    pub fn new(params: LtcParams, checkpoint: Checkpoint) -> HeaderChain {
        let hash = checkpoint.header.block_hash();
        HeaderChain {
            params,
            entries: vec![Entry {
                header: checkpoint.header,
                hash,
                work: U256::zero(),
                walk_bits: checkpoint.walk_bits,
            }],
            heights: HashMap::from([(hash, checkpoint.height)]),
            fork: None,
            checkpoint,
        }
    }

    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }

    pub fn tip_height(&self) -> u32 {
        // entries holds at most one per height above a u32 checkpoint.
        self.checkpoint.height + (self.entries.len() as u32 - 1)
    }

    pub fn tip_hash(&self) -> BlockHash {
        self.last().hash
    }

    /// Work from the checkpoint to the tip.
    pub fn tip_work(&self) -> U256 {
        self.last().work
    }

    pub fn hash_at(&self, height: u32) -> Option<BlockHash> {
        self.entry(height).map(|e| e.hash)
    }

    pub fn header_at(&self, height: u32) -> Option<&Header> {
        self.entry(height).map(|e| &e.header)
    }

    /// The height of a block on our chain.
    pub fn height_of(&self, hash: &BlockHash) -> Option<u32> {
        self.heights.get(hash).copied()
    }

    /// A `getheaders` locator: the tip, then back one, two, four... blocks,
    /// ending with the checkpoint.
    pub fn locator(&self) -> Vec<BlockHash> {
        let mut out = Vec::new();
        let mut height = self.tip_height();
        let mut step = 1u32;
        while height > self.checkpoint.height {
            if let Some(hash) = self.hash_at(height) {
                out.push(hash);
            }
            if out.len() >= 10 {
                step = step.saturating_mul(2);
            }
            height = height.saturating_sub(step).max(self.checkpoint.height);
        }
        out.push(self.entries[0].hash);
        out
    }

    fn last(&self) -> &Entry {
        // Never empty: entries[0] is the checkpoint, and nothing removes it.
        &self.entries[self.entries.len() - 1]
    }

    fn entry(&self, height: u32) -> Option<&Entry> {
        let i = height.checked_sub(self.checkpoint.height)?;
        self.entries.get(i as usize)
    }

    /// Checks `headers` (each following the one before) and adds them if
    /// they make the best chain. `now` is this computer's clock, in Unix
    /// seconds. Nothing is kept if any header is refused.
    pub fn connect(&mut self, headers: &[Header], now: u64) -> Result<Connected, HeaderError> {
        if headers.len() > MAX_HEADERS {
            return Err(HeaderError::TooMany);
        }
        let Some(first) = headers.first() else {
            return Ok(Connected::Nothing);
        };
        let mut parent = self
            .height_of(&first.prev_blockhash)
            .ok_or(HeaderError::NotConnected)?;
        // Skip the ones we already have.
        let mut rest = headers;
        while let Some(h) = rest.first() {
            match self.entry(parent + 1) {
                Some(e) if e.hash == h.block_hash() => {
                    parent += 1;
                    rest = &rest[1..];
                }
                _ => break,
            }
        }
        if rest.is_empty() {
            return Ok(Connected::Nothing);
        }
        let mut branch: Vec<Entry> = Vec::with_capacity(rest.len());
        for header in rest {
            let height = parent + 1 + branch.len() as u32;
            let view = View {
                chain: self,
                fork: parent,
                branch: &branch,
            };
            let prev = view.get(height - 1);
            if header.prev_blockhash != prev.hash {
                return Err(HeaderError::NotContinuous { height });
            }
            let walk_bits = view.check(height, header, now)?;
            branch.push(Entry {
                header: *header,
                hash: header.block_hash(),
                work: prev.work + work(header.bits.to_consensus()),
                walk_bits,
            });
        }
        let tip = parent + branch.len() as u32;
        let branch_work = branch[branch.len() - 1].work;
        if parent == self.tip_height() {
            self.append(branch);
            return Ok(Connected::Extended { tip });
        }
        if branch_work <= self.tip_work() {
            return Ok(Connected::NotBetter);
        }
        self.fork = Some(self.fork.map_or(parent, |f| f.min(parent)));
        let keep = (parent - self.checkpoint.height + 1) as usize;
        for dropped in self.entries.drain(keep..) {
            self.heights.remove(&dropped.hash);
        }
        self.append(branch);
        Ok(Connected::Reorganized {
            fork_height: parent,
            tip,
        })
    }

    /// The lowest height above which blocks were replaced since the last
    /// call, if any: what was built on them (filter headers, the scan)
    /// must be redone from there, whatever else happened since.
    pub fn take_fork(&mut self) -> Option<u32> {
        self.fork.take()
    }

    pub fn params(&self) -> &LtcParams {
        &self.params
    }

    /// What starting a chain at `height`, a block on ours, needs: its
    /// checkpoint, with `filter_header` as its filter header. Checking the
    /// blocks after it from there gives what checking them here does: the
    /// times before it, the retarget's anchor and the walk bits all come
    /// from this chain.
    pub fn checkpoint_at(&self, height: u32, filter_header: FilterHeader) -> Option<Checkpoint> {
        let entry = self.entry(height)?;
        let view = View {
            chain: self,
            fork: self.tip_height(),
            branch: &[],
        };
        // Every time asked is at most 10 below a block at or above our
        // checkpoint, or the next retarget's anchor, which is at or above
        // our checkpoint or is our checkpoint's own anchor (both known).
        let prev_times = core::array::from_fn(|i| {
            height
                .checked_sub(10 - i as u32)
                .map_or(0, |back| view.time(back))
        });
        let anchor = (height - height % INTERVAL).saturating_sub(1);
        Some(Checkpoint {
            height,
            header: entry.header,
            prev_times,
            anchor_time: view.time(anchor),
            walk_bits: entry.walk_bits,
            filter_header,
        })
    }

    /// Starts the chain at `height` (a block on ours) instead, forgetting
    /// what is below it: like the checkpoint, it can no longer be replaced.
    /// Keeps a restore's memory to a batch, and a long run's to a window.
    /// Returns whether `height` was on the chain.
    pub fn rebase(&mut self, height: u32, filter_header: FilterHeader) -> bool {
        let Some(checkpoint) = self.checkpoint_at(height, filter_header) else {
            return false;
        };
        let skip = (height - self.checkpoint.height) as usize;
        let base_work = self.entries[skip].work;
        for dropped in self.entries.drain(..skip) {
            self.heights.remove(&dropped.hash);
        }
        // Work only grows along the chain.
        for e in &mut self.entries {
            e.work = e.work.saturating_sub(base_work);
        }
        self.fork = self.fork.map(|f| f.max(height));
        self.checkpoint = checkpoint;
        true
    }

    /// How many headers are held, the checkpoint's included.
    pub fn held(&self) -> usize {
        self.entries.len()
    }

    fn append(&mut self, branch: Vec<Entry>) {
        for e in branch {
            let height = self.tip_height() + 1;
            self.heights.insert(e.hash, height);
            self.entries.push(e);
        }
    }
}

/// Our chain up to `fork`, then a branch being checked.
struct View<'a> {
    chain: &'a HeaderChain,
    fork: u32,
    branch: &'a [Entry],
}

impl View<'_> {
    /// The block at `height`, which is at or above the checkpoint and below
    /// the header being checked.
    fn get(&self, height: u32) -> &Entry {
        if height <= self.fork {
            // fork is on our chain, and height at or above the checkpoint.
            &self.chain.entries[(height - self.chain.checkpoint.height) as usize]
        } else {
            &self.branch[(height - self.fork - 1) as usize]
        }
    }

    /// The time of the block at `height`, which may be just below the
    /// checkpoint (from what it carries).
    fn time(&self, height: u32) -> u32 {
        let cp = &self.chain.checkpoint;
        if height >= cp.height {
            self.get(height).header.time
        } else if height == cp.anchor_height() {
            cp.anchor_time
        } else {
            // Callers ask at most 11 back from a block past the checkpoint,
            // or for the retarget anchor; before genesis there is nothing
            // (a checkpoint at genesis carries zeros, which every time
            // passes).
            let back = (cp.height - height) as usize;
            cp.prev_times
                .get(10usize.wrapping_sub(back))
                .copied()
                .unwrap_or(0)
        }
    }

    /// Checks `header` at `height` against the blocks before it, and
    /// returns its walk bits. Cheap checks first, scrypt last.
    fn check(&self, height: u32, header: &Header, now: u64) -> Result<u32, HeaderError> {
        let params = &self.chain.params;
        if header.version.to_consensus() < params.min_version {
            return Err(HeaderError::BadVersion { height });
        }
        let prev = self.get(height - 1);
        let limit = params.pow_limit_bits();
        let bits = header.bits.to_consensus();
        let expected = if height.is_multiple_of(INTERVAL) {
            if params.no_retargeting {
                prev.header.bits.to_consensus()
            } else {
                // Litecoin goes back a full period, except at the first
                // retarget, which goes back to genesis.
                let first = if height == INTERVAL {
                    0
                } else {
                    height - 1 - INTERVAL
                };
                retarget(
                    params,
                    prev.header.bits.to_consensus(),
                    self.time(first),
                    prev.header.time,
                )
            }
        } else if params.allow_min_difficulty {
            if u64::from(header.time) > u64::from(prev.header.time) + 2 * u64::from(SPACING) {
                limit
            } else {
                prev.walk_bits
            }
        } else {
            prev.header.bits.to_consensus()
        };
        if bits != expected {
            return Err(HeaderError::BadBits { height });
        }
        // Fewer than 11 just after genesis, as in GetMedianTimePast.
        let mut times: Vec<u32> = (1..=height.min(MEDIAN_WINDOW as u32))
            .map(|back| self.time(height - back))
            .collect();
        times.sort_unstable();
        if header.time <= times[times.len() / 2] {
            return Err(HeaderError::TimeTooOld { height });
        }
        if u64::from(header.time) > now.saturating_add(MAX_FUTURE_SECS) {
            return Err(HeaderError::TimeTooNew { height });
        }
        if !pow_ok(params, header) {
            return Err(HeaderError::BadPow { height });
        }
        // The test network's walk (GetNextWorkRequired) passes over
        // minimum-difficulty blocks inside a period.
        Ok(
            if params.allow_min_difficulty && !height.is_multiple_of(INTERVAL) && bits == limit {
                prev.walk_bits
            } else {
                bits
            },
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::str::FromStr;

    use bitcoin::block::Version;
    use bitcoin::consensus::encode::deserialize;
    use bitcoin::hashes::Hash;
    use bitcoin::{CompactTarget, TxMerkleNode};

    use super::*;
    use crate::litecoin::LitecoinNetwork;

    pub(crate) const VECTORS: &str = include_str!("../../../../tests/vectors/ltc_headers.json");

    fn header(hex: &str) -> Header {
        let bytes: [u8; 80] = bitcoin::hex::FromHex::from_hex(hex).unwrap();
        deserialize(&bytes).unwrap()
    }

    pub(crate) fn vector_checkpoint(v: &serde_json::Value) -> Checkpoint {
        let cp = &v["checkpoint"];
        let times: Vec<u32> = cp["prev_times"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_u64().unwrap() as u32)
            .collect();
        Checkpoint {
            height: cp["height"].as_u64().unwrap() as u32,
            header: header(cp["header"].as_str().unwrap()),
            prev_times: times.try_into().unwrap(),
            anchor_time: cp["anchor_time"].as_u64().unwrap() as u32,
            walk_bits: cp["walk_bits"].as_u64().unwrap() as u32,
            filter_header: FilterHeader::from_str(cp["filter_header"].as_str().unwrap()).unwrap(),
        }
    }

    pub(crate) struct Real {
        pub(crate) params: LtcParams,
        pub(crate) checkpoint: Checkpoint,
        pub(crate) headers: Vec<Header>,
        pub(crate) hashes: Vec<BlockHash>,
        pub(crate) now: u64,
    }

    pub(crate) fn real(net: &str) -> Real {
        let v: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let v = &v[net];
        let network = if net.starts_with("mainnet") {
            LitecoinNetwork::Mainnet
        } else {
            LitecoinNetwork::Testnet
        };
        let headers: Vec<Header> = v["headers_after"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| header(h.as_str().unwrap()))
            .collect();
        let hashes = v["hashes_after"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| BlockHash::from_str(h.as_str().unwrap()).unwrap())
            .collect();
        let now = u64::from(headers.last().unwrap().time) + 600;
        Real {
            params: LtcParams::for_network(network),
            checkpoint: vector_checkpoint(v),
            headers,
            hashes,
            now,
        }
    }

    /// Real Litecoin headers across a retarget, at once and one at a time.
    #[test]
    fn real_headers_across_a_retarget_are_accepted() {
        // The release checkpoints and the SegWit ones (2017's
        // headers, the testnet one a minimum-difficulty block).
        for net in ["mainnet", "testnet", "mainnet_segwit", "testnet_segwit"] {
            let r = real(net);
            assert_eq!(r.checkpoint.height % INTERVAL, INTERVAL - 1, "{net}");
            assert_eq!(r.headers.len(), 60);
            let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
            let tip = r.checkpoint.height + 60;
            assert_eq!(
                chain.connect(&r.headers, r.now),
                Ok(Connected::Extended { tip })
            );
            assert_eq!(chain.tip_hash(), *r.hashes.last().unwrap());
            for (i, hash) in r.hashes.iter().enumerate() {
                let height = r.checkpoint.height + 1 + i as u32;
                assert_eq!(chain.hash_at(height), Some(*hash));
                assert_eq!(chain.height_of(hash), Some(height));
            }
            // Sent again: nothing changes.
            assert_eq!(chain.connect(&r.headers, r.now), Ok(Connected::Nothing));

            let mut one_by_one = HeaderChain::new(r.params, r.checkpoint.clone());
            for h in &r.headers {
                assert!(matches!(
                    one_by_one.connect(std::slice::from_ref(h), r.now),
                    Ok(Connected::Extended { .. })
                ));
            }
            assert_eq!(one_by_one.tip_work(), chain.tip_work());
            let locator = chain.locator();
            assert_eq!(locator[0], chain.tip_hash());
            assert_eq!(*locator.last().unwrap(), r.checkpoint.header.block_hash());
        }
    }

    /// Each rule, broken once on real headers (each must fail without its
    /// check: the changed header is otherwise what a peer could send).
    #[test]
    fn real_headers_with_a_rule_broken_are_refused() {
        // The release checkpoints and the SegWit ones (2017's
        // headers, the testnet one a minimum-difficulty block).
        for net in ["mainnet", "testnet", "mainnet_segwit", "testnet_segwit"] {
            let r = real(net);
            let cp = r.checkpoint.height;
            let fresh = || HeaderChain::new(r.params, r.checkpoint.clone());
            let refused = |headers: &[Header], now: u64, want: HeaderError| {
                let mut chain = fresh();
                assert_eq!(chain.connect(headers, now), Err(want), "{net}");
                assert_eq!(chain.tip_height(), cp, "nothing kept");
            };

            // The retarget's block keeps the old difficulty.
            let mut h = r.headers.clone();
            h[0].bits = r.checkpoint.header.bits;
            refused(&h, r.now, HeaderError::BadBits { height: cp + 1 });
            // A later block changes it.
            let mut h = r.headers.clone();
            h[5].bits = r.checkpoint.header.bits;
            h[5].prev_blockhash = h[4].block_hash();
            refused(&h[..6], r.now, HeaderError::BadBits { height: cp + 6 });
            // Stamped at the median of the 11 before.
            let mut h = r.headers.clone();
            let mut window: Vec<u32> = r.checkpoint.prev_times.to_vec();
            window.push(r.checkpoint.header.time);
            window.sort_unstable();
            h[0].time = window[5];
            refused(&h[..1], r.now, HeaderError::TimeTooOld { height: cp + 1 });
            // More than two hours past our clock.
            let early = u64::from(r.headers[0].time) - MAX_FUTURE_SECS - 1;
            refused(
                &r.headers[..1],
                early,
                HeaderError::TimeTooNew { height: cp + 1 },
            );
            // A changed nonce: the scrypt hash misses the target.
            let mut h = r.headers.clone();
            h[0].nonce ^= 1;
            refused(&h[..1], r.now, HeaderError::BadPow { height: cp + 1 });
            // An old version.
            let mut h = r.headers.clone();
            h[0].version = Version::from_consensus(3);
            refused(&h[..1], r.now, HeaderError::BadVersion { height: cp + 1 });
            // A gap.
            let h = [r.headers[0], r.headers[2]];
            refused(&h, r.now, HeaderError::NotContinuous { height: cp + 2 });
            // Starting from a block we don't have.
            refused(&r.headers[1..], r.now, HeaderError::NotConnected);
            assert!(!HeaderError::NotConnected.is_misbehaviour());
            assert!(!HeaderError::TimeTooNew { height: 0 }.is_misbehaviour());
            assert!(HeaderError::BadPow { height: 0 }.is_misbehaviour());
            // Too many at once.
            let many = vec![r.headers[0]; MAX_HEADERS + 1];
            refused(&many, r.now, HeaderError::TooMany);
        }
    }

    // ---- made-up chains, with an easy limit so tests can mine ----------

    /// Testnet's rules with regtest's easy limit; real blocks use bits
    /// `NORMAL` (about 1 in 128 hashes).
    fn easy(no_retargeting: bool) -> LtcParams {
        LtcParams {
            pow_limit: (U256::one() << 255) - 1,
            no_retargeting,
            ..LtcParams::for_network(LitecoinNetwork::Testnet)
        }
    }
    const NORMAL: u32 = 0x2000_ffff;
    const T0: u32 = 1_800_000_000;

    fn made_up_checkpoint() -> Checkpoint {
        Checkpoint {
            // A period's last block, so the next retarget is far away.
            height: 2 * INTERVAL + 10,
            header: Header {
                version: Version::from_consensus(0x2000_0000),
                prev_blockhash: BlockHash::all_zeros(),
                merkle_root: TxMerkleNode::all_zeros(),
                time: T0,
                bits: CompactTarget::from_consensus(NORMAL),
                nonce: 0,
            },
            prev_times: core::array::from_fn(|i| T0 - 150 * (10 - i as u32)),
            anchor_time: T0 - 150 * 20,
            walk_bits: NORMAL,
            filter_header: FilterHeader::all_zeros(),
        }
    }

    fn mine(params: &LtcParams, prev: BlockHash, time: u32, bits: u32, salt: u8) -> Header {
        let mut h = Header {
            version: Version::from_consensus(0x2000_0000),
            prev_blockhash: prev,
            merkle_root: TxMerkleNode::from_byte_array([salt; 32]),
            time,
            bits: CompactTarget::from_consensus(bits),
            nonce: 0,
        };
        while !pow_ok(params, &h) {
            h.nonce += 1;
        }
        h
    }

    /// `n` blocks after `prev`, 150 s apart from `time`.
    fn branch(params: &LtcParams, prev: BlockHash, time: u32, n: usize, salt: u8) -> Vec<Header> {
        let mut out: Vec<Header> = Vec::new();
        for i in 0..n {
            let parent = out.last().map_or(prev, |h| h.block_hash());
            out.push(mine(params, parent, time + 150 * i as u32, NORMAL, salt));
        }
        out
    }

    #[test]
    fn the_branch_with_more_work_wins_and_ties_stay_with_the_first() {
        let params = easy(true);
        let cp = made_up_checkpoint();
        let base = cp.height;
        let now = u64::from(T0) + 100_000;
        let mut chain = HeaderChain::new(params, cp.clone());
        let a = branch(&params, cp.header.block_hash(), T0 + 150, 5, 1);
        assert_eq!(
            chain.connect(&a, now),
            Ok(Connected::Extended { tip: base + 5 })
        );

        // From block 2: three more makes five again, a tie: ours stays.
        let tie = branch(&params, a[1].block_hash(), T0 + 600, 3, 2);
        assert_eq!(chain.connect(&tie, now), Ok(Connected::NotBetter));
        assert_eq!(chain.tip_hash(), a[4].block_hash());

        // Four more makes six: it wins, and our blocks 3 to 5 go.
        let b = branch(&params, a[1].block_hash(), T0 + 600, 4, 3);
        assert_eq!(
            chain.connect(&b, now),
            Ok(Connected::Reorganized {
                fork_height: base + 2,
                tip: base + 6
            })
        );
        assert_eq!(chain.tip_hash(), b[3].block_hash());
        // The fork is kept until taken, whatever came after (review H2).
        let more = branch(&params, b[3].block_hash(), T0 + 1_100, 1, 4);
        assert!(matches!(
            chain.connect(&more, now),
            Ok(Connected::Extended { .. })
        ));
        assert_eq!(chain.take_fork(), Some(base + 2));
        assert_eq!(chain.take_fork(), None);
        assert_eq!(chain.hash_at(base + 2), Some(a[1].block_hash()));
        assert_eq!(chain.height_of(&a[2].block_hash()), None);
        assert_eq!(chain.height_of(&b[0].block_hash()), Some(base + 3));
        // The old branch no longer connects past the fork.
        assert_eq!(chain.connect(&a[3..], now), Err(HeaderError::NotConnected));
        // Sent with the shared part first, the known part is skipped.
        let mut again = a[..2].to_vec();
        again.extend_from_slice(&b);
        assert_eq!(chain.connect(&again, now), Ok(Connected::Nothing));
    }

    /// The test network's minimum-difficulty blocks: allowed (and then
    /// required) only after two spacings, and the walk back skips them.
    #[test]
    fn minimum_difficulty_blocks_follow_the_test_network_rule() {
        let params = easy(false);
        let limit = params.pow_limit_bits();
        let cp = made_up_checkpoint();
        let now = u64::from(T0) + 100_000;
        let tip = cp.header.block_hash();

        // 301 s later: the limit is required, the normal bits refused.
        let slow = mine(&params, tip, T0 + 301, limit, 1);
        let mut chain = HeaderChain::new(params, cp.clone());
        assert!(matches!(
            chain.connect(&[slow], now),
            Ok(Connected::Extended { .. })
        ));
        let mut c2 = HeaderChain::new(params, cp.clone());
        let wrong = mine(&params, tip, T0 + 301, NORMAL, 2);
        assert_eq!(
            c2.connect(&[wrong], now),
            Err(HeaderError::BadBits {
                height: cp.height + 1
            })
        );
        // Exactly 300 s later: the normal bits.
        let on_time = mine(&params, tip, T0 + 300, limit, 3);
        assert_eq!(
            c2.connect(&[on_time], now),
            Err(HeaderError::BadBits {
                height: cp.height + 1
            })
        );

        // After a minimum-difficulty block, a quick one walks back past it
        // to the normal bits.
        let quick_easy = mine(&params, slow.block_hash(), T0 + 400, limit, 4);
        assert_eq!(
            chain.connect(&[quick_easy], now),
            Err(HeaderError::BadBits {
                height: cp.height + 2
            })
        );
        let quick = mine(&params, slow.block_hash(), T0 + 400, NORMAL, 5);
        assert!(matches!(
            chain.connect(&[quick], now),
            Ok(Connected::Extended { .. })
        ));
    }
}
