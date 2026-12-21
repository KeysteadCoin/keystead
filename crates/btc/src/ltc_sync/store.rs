//! Keeping the Litecoin header chain between runs.
//!
//! Without it, every start fetched and checked the headers again from the
//! release checkpoint (about 600 a day on mainnet, so a year-old release
//! did 220,000 scrypt checks at each start). What is kept is the chain's
//! compact form: a checkpoint derived from our own verified chain about a
//! retarget period below the tip ([`HeaderChain::checkpoint_at`]), and the
//! headers after it, so a reorganisation within that window can still be
//! followed.
//!
//! **Why the file must be authenticated.** The headers are public, but the
//! derived checkpoint can't be checked again without every header below
//! it: a planted one could start the client on a made-up chain at the
//! easiest difficulty, which no honest peer's headers connect to. So a
//! [`HeaderStore`] must refuse anything it didn't write itself: the wallet
//! app seals the file with the wallet's at-rest key (as Bitcoin's birthday
//! record, BTC review B-2), and anyone able to seal already holds the
//! recovery words. Even so, what is read is checked as if a peer sent it:
//! the network, the release checkpoint it was built from (a file from
//! another release starts over), the checkpoint's own proof of work, and
//! every header after it by Litecoin's full rules. A file that is damaged
//! or not ours is set aside and the sync starts from the release
//! checkpoint, as before; a sound one from another release is only
//! replaced at the next save (review of 6.4, L-4).
//!
//! During a restore's crossing from the SegWit checkpoint the same store
//! keeps a [`ResumePoint`] instead, checked the same way, so an
//! interrupted restore carries on (review of 6.4, M-4).

use bitcoin::bip158::FilterHeader;
use bitcoin::block::Header;
use bitcoin::consensus::encode::{deserialize, serialize};
use bitcoin::hashes::Hash;
use bitcoin::BlockHash;

use super::chain::{Checkpoint, Connected, HeaderChain, MAX_HEADERS};
use super::filters::FilterHeaders;
use super::rules::{pow_ok, LtcParams};
use crate::litecoin::LitecoinNetwork;

/// Where the light client keeps its chain between runs. It must hand back
/// only bytes it saved itself (see the module docs): the app's seals them.
pub trait HeaderStore: Send + Sync + std::fmt::Debug {
    /// The bytes last saved, if there are any it can vouch for. A file it
    /// can't (damaged, planted, another wallet's) it moves aside itself
    /// and reports as none.
    fn load(&self) -> Option<Vec<u8>>;
    /// Replaces the saved bytes, atomically. A failure is the store's to
    /// note; the client carries on (it only costs the next start time).
    fn save(&self, bytes: &[u8]);
    /// The bytes loaded didn't check out: move them aside, keeping them.
    fn set_aside(&self);
}

/// Headers kept behind the tip: one retarget period (3.5 days), far deeper
/// than any reorganisation Litecoin has had.
pub const KEEP_HEADERS: u32 = 2_016;

const MAGIC: &[u8; 8] = b"KSTDLTH1";
/// Everything before the headers.
const FIXED_LEN: usize = 8 + 1 + 4 + 32 + 4 + 80 + 40 + 4 + 4 + 32 + 4;

/// Why saved bytes were refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error("not a saved Litecoin header chain")]
    Format,
    #[error("saved for another network")]
    WrongNetwork,
    #[error("saved by a release with another checkpoint")]
    OtherRelease,
    #[error("its starting block is below this release's checkpoint, or isn't it")]
    BelowRelease,
    #[error("its starting block has no valid proof of work")]
    BadStart,
    #[error("a saved header broke Litecoin's rules: {0}")]
    Header(#[from] super::chain::HeaderError),
    /// The other kind of file this store keeps: a restore's resume point
    /// where a header chain was wanted, or the reverse.
    #[error("another kind of saved Litecoin record")]
    OtherKind,
    /// A resume point for another restore (another start, or another
    /// SegWit checkpoint).
    #[error("saved for another restore")]
    OtherRestore,
}

impl StoreError {
    /// Whether the file is damaged or not ours, and so worth setting aside
    /// for a look (review of 6.4, L-4). A sound file from an older release,
    /// or one whose newest header is ahead of a clock moved back, isn't:
    /// it is left to be replaced at the next save, so such files don't
    /// pile up beside the store.
    pub fn is_damage(&self) -> bool {
        match self {
            StoreError::OtherRelease | StoreError::OtherKind | StoreError::OtherRestore => false,
            StoreError::Header(e) => e.is_misbehaviour(),
            _ => true,
        }
    }
}

fn network_byte(network: LitecoinNetwork) -> u8 {
    match network {
        LitecoinNetwork::Mainnet => 0,
        LitecoinNetwork::Testnet => 1,
        LitecoinNetwork::Regtest => 2,
    }
}

/// What every file saved for `network` by a release with checkpoint
/// `release` starts with: the bytes [`decode`] checks before the chain's
/// own (the fuzz target puts it in front of random bytes, so they reach
/// the checkpoint and header checks; review of 6.4, L-5).
pub fn preamble(network: LitecoinNetwork, release: &Checkpoint) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 1 + 4 + 32);
    out.extend_from_slice(MAGIC);
    out.push(network_byte(network));
    out.extend_from_slice(&release.height.to_le_bytes());
    out.extend_from_slice(&release.header.block_hash().to_byte_array());
    out
}

/// The chain's compact form, starting [`KEEP_HEADERS`] below the tip (or at
/// the chain's own checkpoint, if that is higher). `None` if the filter
/// header there isn't known yet. `release` is this release's checkpoint,
/// which the chain was built from.
pub fn encode(
    chain: &HeaderChain,
    fheaders: &FilterHeaders,
    release: &Checkpoint,
) -> Option<Vec<u8>> {
    let tip = chain.tip_height();
    let base = tip
        .saturating_sub(KEEP_HEADERS)
        .max(chain.checkpoint().height);
    let cp = chain.checkpoint_at(base, fheaders.get(base)?)?;
    let mut out = Vec::with_capacity(FIXED_LEN + 80 * (tip - base) as usize);
    out.extend_from_slice(&preamble(chain.params().network, release));
    out.extend_from_slice(&cp.height.to_le_bytes());
    out.extend_from_slice(&serialize(&cp.header));
    for t in cp.prev_times {
        out.extend_from_slice(&t.to_le_bytes());
    }
    out.extend_from_slice(&cp.anchor_time.to_le_bytes());
    out.extend_from_slice(&cp.walk_bits.to_le_bytes());
    out.extend_from_slice(&cp.filter_header.to_byte_array());
    out.extend_from_slice(&(tip - base).to_le_bytes());
    for height in base + 1..=tip {
        out.extend_from_slice(&serialize(chain.header_at(height)?));
    }
    Some(out)
}

/// Reads `n` bytes.
fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], StoreError> {
    if bytes.len() < n {
        return Err(StoreError::Format);
    }
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    Ok(head)
}

fn u32_of(bytes: &mut &[u8]) -> Result<u32, StoreError> {
    let b = take(bytes, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn hash32(bytes: &mut &[u8]) -> Result<[u8; 32], StoreError> {
    let mut out = [0u8; 32];
    out.copy_from_slice(take(bytes, 32)?);
    Ok(out)
}

fn header_of(bytes: &mut &[u8]) -> Result<Header, StoreError> {
    deserialize(take(bytes, 80)?).map_err(|_| StoreError::Format)
}

/// The chain saved in `bytes`, checked as described in the module docs.
/// `now` is this computer's clock (the time rules need it).
pub fn decode(
    bytes: &[u8],
    params: LtcParams,
    release: &Checkpoint,
    now: u64,
) -> Result<HeaderChain, StoreError> {
    let mut r = bytes;
    match take(&mut r, 8)? {
        m if m == MAGIC => {}
        m if m == RESUME_MAGIC => return Err(StoreError::OtherKind),
        _ => return Err(StoreError::Format),
    }
    if take(&mut r, 1)?[0] != network_byte(params.network) {
        return Err(StoreError::WrongNetwork);
    }
    let release_height = u32_of(&mut r)?;
    let release_hash = BlockHash::from_byte_array(hash32(&mut r)?);
    if release_height != release.height || release_hash != release.header.block_hash() {
        return Err(StoreError::OtherRelease);
    }
    let height = u32_of(&mut r)?;
    let header = header_of(&mut r)?;
    let mut prev_times = [0u32; 10];
    for t in &mut prev_times {
        *t = u32_of(&mut r)?;
    }
    let cp = Checkpoint {
        height,
        header,
        prev_times,
        anchor_time: u32_of(&mut r)?,
        walk_bits: u32_of(&mut r)?,
        filter_header: FilterHeader::from_byte_array(hash32(&mut r)?),
    };
    let count = u32_of(&mut r)?;
    // Exactly the headers announced: no more than are ever kept, and
    // nothing after them.
    if count > KEEP_HEADERS || r.len() != 80 * count as usize {
        return Err(StoreError::Format);
    }
    if cp.height < release.height || (cp.height == release.height && cp != *release) {
        return Err(StoreError::BelowRelease);
    }
    if cp.height > release.height && !pow_ok(&params, &cp.header) {
        return Err(StoreError::BadStart);
    }
    let headers: Vec<Header> = (0..count)
        .map(|_| header_of(&mut r))
        .collect::<Result<_, _>>()?;
    let mut chain = HeaderChain::new(params, cp);
    for batch in headers.chunks(MAX_HEADERS) {
        // Each batch follows the last: anything else would be a gap.
        match chain.connect(batch, now)? {
            Connected::Extended { .. } => {}
            _ => return Err(StoreError::Format),
        }
    }
    Ok(chain)
}

// ---- a restore's resume point (review of 6.4, M-4) ----

const RESUME_MAGIC: &[u8; 8] = b"KSTDLTX1";
/// Most blocks a resume point lists (36 bytes each): a wallet that matched
/// more gets no resume point, and an interrupted restore starts over.
pub const MAX_RESUME_BLOCKS: usize = 50_000;
/// Most of the wallet's own blocks a resume point lists.
pub const MAX_RESUME_CHECKS: usize = 10_000;

/// Where an interrupted restore crossing from the SegWit checkpoint can
/// carry on from, so closing the app mid-restore doesn't start it over.
/// It is kept in the same sealed store as the header chain, and its
/// checkpoint is one derived from the crossing's own verified headers
/// ([`HeaderChain::checkpoint_at`]), as the header chain's is. Nothing in
/// it is vouched for until the crossing lands on the release checkpoint,
/// which checks everything again by the hash links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumePoint {
    /// The restore's start: the block the scan starts after, and its hash
    /// when the wallet knows it.
    pub start: u32,
    pub start_hash: Option<BlockHash>,
    /// The last block the crossing checked, scanned and kept, with its
    /// filter header.
    pub base: Checkpoint,
    /// The blocks whose filters matched so far, in the order they were
    /// applied (applying them again in that order rebuilds what was found).
    pub matched: Vec<(u32, BlockHash)>,
    /// The wallet's own blocks below the start, each with the crossing
    /// chain's hash at its height if the crossing has passed it.
    pub checks: Vec<(u32, BlockHash, Option<BlockHash>)>,
    /// Real blocks to replace the wallet's own with (an earlier landing
    /// found them).
    pub displace: Vec<(u32, BlockHash)>,
    /// The restore's own start (and hash), when an earlier landing moved
    /// the scan's start (`start`) below it (review of 6.4, R-5): the point
    /// is still that restore's, so the next client, built from the
    /// wallet's start, carries on from it. Saved after the rest, so points
    /// saved before it existed read back unchanged.
    pub moved_from: Option<(u32, Option<BlockHash>)>,
}

fn checkpoint_bytes(out: &mut Vec<u8>, cp: &Checkpoint) {
    out.extend_from_slice(&cp.height.to_le_bytes());
    out.extend_from_slice(&serialize(&cp.header));
    for t in cp.prev_times {
        out.extend_from_slice(&t.to_le_bytes());
    }
    out.extend_from_slice(&cp.anchor_time.to_le_bytes());
    out.extend_from_slice(&cp.walk_bits.to_le_bytes());
    out.extend_from_slice(&cp.filter_header.to_byte_array());
}

fn checkpoint_of(r: &mut &[u8]) -> Result<Checkpoint, StoreError> {
    let height = u32_of(r)?;
    let header = header_of(r)?;
    let mut prev_times = [0u32; 10];
    for t in &mut prev_times {
        *t = u32_of(r)?;
    }
    Ok(Checkpoint {
        height,
        header,
        prev_times,
        anchor_time: u32_of(r)?,
        walk_bits: u32_of(r)?,
        filter_header: FilterHeader::from_byte_array(hash32(r)?),
    })
}

fn block_list(out: &mut Vec<u8>, blocks: &[(u32, BlockHash)]) {
    out.extend_from_slice(&(blocks.len() as u32).to_le_bytes());
    for (height, hash) in blocks {
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&hash.to_byte_array());
    }
}

/// A count read before its items, no more than `max` and no more than the
/// bytes left could hold.
fn count_of(r: &mut &[u8], max: usize, each: usize) -> Result<usize, StoreError> {
    let n = u32_of(r)? as usize;
    if n > max || n.saturating_mul(each) > r.len() {
        return Err(StoreError::Format);
    }
    Ok(n)
}

fn block_list_of(r: &mut &[u8], max: usize) -> Result<Vec<(u32, BlockHash)>, StoreError> {
    let n = count_of(r, max, 36)?;
    (0..n)
        .map(|_| Ok((u32_of(r)?, BlockHash::from_byte_array(hash32(r)?))))
        .collect()
}

/// What every resume point saved for `network` by a release with
/// checkpoint `release`, for restores from `segwit`, starts with (for the
/// fuzz target, as [`preamble`]).
pub fn resume_preamble(
    network: LitecoinNetwork,
    release: &Checkpoint,
    segwit: &Checkpoint,
) -> Vec<u8> {
    let mut out = preamble(network, release);
    out[..8].copy_from_slice(RESUME_MAGIC);
    out.extend_from_slice(&segwit.header.block_hash().to_byte_array());
    out
}

/// `point` as saved for `network` by a release with checkpoint `release`,
/// whose restores start from `segwit`. `None` if it lists more than is
/// ever kept.
pub fn encode_resume(
    network: LitecoinNetwork,
    release: &Checkpoint,
    segwit: &Checkpoint,
    point: &ResumePoint,
) -> Option<Vec<u8>> {
    if point.matched.len() > MAX_RESUME_BLOCKS
        || point.checks.len() > MAX_RESUME_CHECKS
        || point.displace.len() > MAX_RESUME_CHECKS
    {
        return None;
    }
    let mut out = resume_preamble(network, release, segwit);
    let start_bytes = |out: &mut Vec<u8>, start: u32, hash: Option<BlockHash>| {
        out.extend_from_slice(&start.to_le_bytes());
        match hash {
            Some(hash) => {
                out.push(1);
                out.extend_from_slice(&hash.to_byte_array());
            }
            None => out.push(0),
        }
    };
    // The restore it belongs to first: what a client is matched against.
    let (origin, origin_hash) = point.moved_from.unwrap_or((point.start, point.start_hash));
    start_bytes(&mut out, origin, origin_hash);
    checkpoint_bytes(&mut out, &point.base);
    block_list(&mut out, &point.matched);
    out.extend_from_slice(&(point.checks.len() as u32).to_le_bytes());
    for (height, hash, seen) in &point.checks {
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&hash.to_byte_array());
        match seen {
            Some(seen) => {
                out.push(1);
                out.extend_from_slice(&seen.to_byte_array());
            }
            None => out.push(0),
        }
    }
    block_list(&mut out, &point.displace);
    if point.moved_from.is_some() {
        start_bytes(&mut out, point.start, point.start_hash);
    }
    Some(out)
}

/// A start and its hash, as [`encode_resume`] writes them.
fn start_of(r: &mut &[u8]) -> Result<(u32, Option<BlockHash>), StoreError> {
    let start = u32_of(r)?;
    let hash = match take(r, 1)?[0] {
        0 => None,
        1 => Some(BlockHash::from_byte_array(hash32(r)?)),
        _ => return Err(StoreError::Format),
    };
    Ok((start, hash))
}

/// The resume point saved in `bytes` for a restore from `segwit` starting
/// after `start` (with `start_hash`), checked as a kept header chain is:
/// the network, the release and SegWit checkpoints it was made for, its
/// checkpoint's place between them and (above the SegWit checkpoint) its
/// proof of work, and every listed block's place. A resume point of
/// another restore is refused ([`StoreError::OtherRestore`]).
pub fn decode_resume(
    bytes: &[u8],
    params: LtcParams,
    release: &Checkpoint,
    segwit: &Checkpoint,
    start: u32,
    start_hash: Option<BlockHash>,
) -> Result<ResumePoint, StoreError> {
    let mut r = bytes;
    match take(&mut r, 8)? {
        m if m == RESUME_MAGIC => {}
        m if m == MAGIC => return Err(StoreError::OtherKind),
        _ => return Err(StoreError::Format),
    }
    if take(&mut r, 1)?[0] != network_byte(params.network) {
        return Err(StoreError::WrongNetwork);
    }
    let release_height = u32_of(&mut r)?;
    let release_hash = BlockHash::from_byte_array(hash32(&mut r)?);
    if release_height != release.height || release_hash != release.header.block_hash() {
        return Err(StoreError::OtherRelease);
    }
    if BlockHash::from_byte_array(hash32(&mut r)?) != segwit.header.block_hash() {
        return Err(StoreError::OtherRestore);
    }
    let (saved_start, saved_hash) = start_of(&mut r)?;
    let base = checkpoint_of(&mut r)?;
    let matched = block_list_of(&mut r, MAX_RESUME_BLOCKS)?;
    let n = count_of(&mut r, MAX_RESUME_CHECKS, 37)?;
    let mut checks = Vec::with_capacity(n);
    for _ in 0..n {
        let height = u32_of(&mut r)?;
        let hash = BlockHash::from_byte_array(hash32(&mut r)?);
        let seen = match take(&mut r, 1)?[0] {
            0 => None,
            1 => Some(BlockHash::from_byte_array(hash32(&mut r)?)),
            _ => return Err(StoreError::Format),
        };
        checks.push((height, hash, seen));
    }
    let displace = block_list_of(&mut r, MAX_RESUME_CHECKS)?;
    // The scan's start, when a landing moved it below the restore's.
    let moved = if r.is_empty() {
        None
    } else {
        Some(start_of(&mut r)?)
    };
    if !r.is_empty() {
        return Err(StoreError::Format);
    }
    if (saved_start, saved_hash) != (start, start_hash) {
        return Err(StoreError::OtherRestore);
    }
    // A moved start is lower than the restore's, and is the SegWit
    // checkpoint (no hash) or one of the wallet's blocks above it.
    let (moved_from, start, start_hash) = match moved {
        None => (None, start, start_hash),
        Some((at, hash)) => {
            let fits = at < start
                && match hash {
                    None => at == segwit.height,
                    Some(_) => at > segwit.height,
                };
            if !fits {
                return Err(StoreError::Format);
            }
            (Some((start, start_hash)), at, hash)
        }
    };
    // Between the two checkpoints: the SegWit one itself, or a block above
    // it with its own proof of work.
    if base.height < segwit.height
        || base.height >= release.height
        || (base.height == segwit.height && base != *segwit)
    {
        return Err(StoreError::BelowRelease);
    }
    if base.height > segwit.height && !pow_ok(&params, &base.header) {
        return Err(StoreError::BadStart);
    }
    // Matched blocks were scanned: after the start, up to the base. The
    // wallet's own blocks are at or below the start; replacements are
    // between the SegWit checkpoint and the release one.
    let in_range = |h: u32, low: u32, high: u32| h > low && h <= high;
    if !matched
        .iter()
        .all(|(h, _)| in_range(*h, start, base.height))
        || !checks.iter().all(|(h, _, seen)| {
            in_range(*h, segwit.height, start) && (seen.is_none() || *h <= base.height)
        })
        || !displace
            .iter()
            .all(|(h, _)| in_range(*h, segwit.height, release.height))
    {
        return Err(StoreError::Format);
    }
    Ok(ResumePoint {
        start,
        start_hash,
        base,
        matched,
        checks,
        displace,
        moved_from,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ltc_sync::chain::tests::{real, Real};

    /// A chain from the vectors' checkpoint with its 60 real headers, and
    /// made-up filter headers for them (only the base's is kept).
    fn synced(r: &Real) -> (HeaderChain, FilterHeaders) {
        let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
        chain.connect(&r.headers, r.now).unwrap();
        let mut fh = FilterHeaders::new(r.checkpoint.height, r.checkpoint.filter_header);
        fh.extend_for_tests((1..=60).map(|i| FilterHeader::from_byte_array([i as u8; 32])));
        (chain, fh)
    }

    #[test]
    fn a_saved_chain_reloads_and_carries_on() {
        for net in ["mainnet", "testnet"] {
            let r = real(net);
            let (chain, fh) = synced(&r);
            let bytes = encode(&chain, &fh, &r.checkpoint).unwrap();
            assert_eq!(bytes.len(), FIXED_LEN + 80 * 60, "{net}");
            let back = decode(&bytes, r.params, &r.checkpoint, r.now).unwrap();
            assert_eq!(back.tip_hash(), chain.tip_hash());
            assert_eq!(
                back.checkpoint(),
                &r.checkpoint,
                "under a period: from the release"
            );
            // A chain kept from a later point (as after a long run) carries
            // on as the full one does: the same headers check out from it.
            let mut short = HeaderChain::new(r.params, r.checkpoint.clone());
            short.connect(&r.headers[..30], r.now).unwrap();
            let base = r.checkpoint.height + 20;
            assert!(short.rebase(base, FilterHeader::all_zeros()));
            assert_eq!(short.held(), 11);
            assert_eq!(
                short.connect(&r.headers[30..], r.now),
                Ok(Connected::Extended {
                    tip: r.checkpoint.height + 60
                })
            );
            assert_eq!(short.tip_hash(), chain.tip_hash());
        }
    }

    #[test]
    fn a_tampered_truncated_or_foreign_file_is_refused() {
        let r = real("mainnet");
        let (chain, fh) = synced(&r);
        let bytes = encode(&chain, &fh, &r.checkpoint).unwrap();
        let load = |b: &[u8]| decode(b, r.params, &r.checkpoint, r.now);
        assert!(load(&bytes).is_ok());
        // Cut short, or with bytes after the headers.
        assert_eq!(
            load(&bytes[..bytes.len() - 1]).err(),
            Some(StoreError::Format)
        );
        assert_eq!(load(&bytes[..20]).err(), Some(StoreError::Format));
        assert_eq!(load(&[]).err(), Some(StoreError::Format));
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(load(&longer).err(), Some(StoreError::Format));
        // Not ours at all.
        let mut other = bytes.clone();
        other[0] ^= 1;
        assert_eq!(load(&other).err(), Some(StoreError::Format));
        // Another network's rules.
        let testnet = real("testnet");
        assert_eq!(
            decode(&bytes, testnet.params, &r.checkpoint, r.now).err(),
            Some(StoreError::WrongNetwork)
        );
        // Another release's checkpoint.
        assert_eq!(
            decode(&bytes, r.params, &testnet.checkpoint, r.now).err(),
            Some(StoreError::OtherRelease)
        );
        // A changed header: its rules or its link to the one before fail.
        let last = bytes.len() - 80;
        let mut changed = bytes.clone();
        changed[last + 76] ^= 1; // the nonce
        assert!(matches!(load(&changed), Err(StoreError::Header(_))));
        // The starting block changed: it is the release's, so must match.
        let mut start = bytes.clone();
        start[8 + 1 + 4 + 32 + 4 + 76] ^= 1;
        assert_eq!(load(&start).err(), Some(StoreError::BelowRelease));
        // A count past what is ever kept.
        let mut many = bytes.clone();
        many[FIXED_LEN - 4..FIXED_LEN].copy_from_slice(&(KEEP_HEADERS + 1).to_le_bytes());
        assert_eq!(load(&many).err(), Some(StoreError::Format));
    }

    /// A restore's resume point (review of 6.4, M-4): read back as saved;
    /// refused when it is for another release, network or restore, has
    /// a checkpoint outside the crossing or without its own proof of work,
    /// or lists blocks outside their places; and never taken for the
    /// header chain (nor the reverse), which isn't damage either.
    #[test]
    fn a_resume_point_reloads_and_is_checked() {
        let r = real("mainnet_segwit");
        let release = crate::ltc_sync::release_checkpoint(LitecoinNetwork::Mainnet);
        let segwit = r.checkpoint.clone();
        let mut chain = HeaderChain::new(r.params, segwit.clone());
        chain.connect(&r.headers, r.now).unwrap();
        let h = |n: u8| BlockHash::from_byte_array([n; 32]);
        let base = chain
            .checkpoint_at(segwit.height + 40, FilterHeader::from_byte_array([7; 32]))
            .unwrap();
        let start = segwit.height + 10;
        let point = ResumePoint {
            start,
            start_hash: Some(h(1)),
            base: base.clone(),
            matched: vec![(start + 5, h(2)), (start + 3, h(3))],
            checks: vec![(start, h(1), Some(h(4))), (start - 2, h(5), None)],
            displace: vec![(start, h(4))],
            moved_from: None,
        };
        let net = LitecoinNetwork::Mainnet;
        let bytes = encode_resume(net, &release, &segwit, &point).unwrap();
        let load = |b: &[u8], start: u32, hash: Option<BlockHash>| {
            decode_resume(b, r.params, &release, &segwit, start, hash)
        };
        assert_eq!(load(&bytes, start, Some(h(1))), Ok(point.clone()));
        // Another restore, release, network or kind.
        assert_eq!(load(&bytes, start, None), Err(StoreError::OtherRestore));
        assert_eq!(
            load(&bytes, start + 1, Some(h(1))),
            Err(StoreError::OtherRestore)
        );
        assert_eq!(
            decode_resume(&bytes, r.params, &segwit, &segwit, start, Some(h(1))),
            Err(StoreError::OtherRelease)
        );
        let testnet = real("testnet");
        assert_eq!(
            decode_resume(&bytes, testnet.params, &release, &segwit, start, Some(h(1))),
            Err(StoreError::WrongNetwork)
        );
        assert_eq!(
            decode(&bytes, r.params, &release, r.now).err(),
            Some(StoreError::OtherKind)
        );
        let (full, fh) = (chain, {
            let mut fh = FilterHeaders::new(segwit.height, segwit.filter_header);
            fh.extend_for_tests((1..=60).map(|i| FilterHeader::from_byte_array([i as u8; 32])));
            fh
        });
        let kept = encode(&full, &fh, &segwit).unwrap();
        assert_eq!(
            decode_resume(&kept, r.params, &segwit, &segwit, start, None),
            Err(StoreError::OtherKind)
        );
        for e in [StoreError::OtherKind, StoreError::OtherRestore] {
            assert!(!e.is_damage());
        }
        // Cut short, or longer.
        assert_eq!(
            load(&bytes[..bytes.len() - 1], start, Some(h(1))),
            Err(StoreError::Format)
        );
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(load(&longer, start, Some(h(1))), Err(StoreError::Format));
        // A checkpoint with a broken nonce, or outside the crossing.
        let edited = |p: &ResumePoint| encode_resume(net, &release, &segwit, p).unwrap();
        let mut broken = point.clone();
        broken.base.header.nonce ^= 1;
        assert_eq!(
            load(&edited(&broken), start, Some(h(1))),
            Err(StoreError::BadStart)
        );
        let mut at_segwit = point.clone();
        at_segwit.base = segwit.clone();
        at_segwit.base.walk_bits ^= 1;
        at_segwit.matched.clear();
        at_segwit.checks.clear();
        assert_eq!(
            load(&edited(&at_segwit), start, Some(h(1))),
            Err(StoreError::BelowRelease)
        );
        // Blocks outside their places: matched at or below the start, or
        // above the base; a check above the start, or seen above the base.
        for bad in [
            ResumePoint {
                matched: vec![(start, h(2))],
                ..point.clone()
            },
            ResumePoint {
                matched: vec![(base.height + 1, h(2))],
                ..point.clone()
            },
            ResumePoint {
                checks: vec![(start + 1, h(1), None)],
                ..point.clone()
            },
            ResumePoint {
                start: base.height + 5,
                checks: vec![(base.height + 1, h(1), Some(h(1)))],
                matched: Vec::new(),
                ..point.clone()
            },
        ] {
            let (s, sh) = (bad.start, bad.start_hash);
            assert_eq!(load(&edited(&bad), s, sh), Err(StoreError::Format));
        }
        // Review of 6.4, R-5: a start a landing moved lower is saved under
        // the restore's own, so a client built from that one reads it back
        // with the moved start; another restore still doesn't. A moved
        // start must be lower, and the SegWit checkpoint only without a
        // hash.
        let moved = ResumePoint {
            start: start - 2,
            start_hash: Some(h(5)),
            matched: vec![(start - 1, h(2))],
            checks: vec![(start - 2, h(5), None)],
            moved_from: Some((start, Some(h(1)))),
            ..point.clone()
        };
        assert_eq!(load(&edited(&moved), start, Some(h(1))), Ok(moved.clone()));
        assert_eq!(
            load(&edited(&moved), start - 2, Some(h(5))),
            Err(StoreError::OtherRestore)
        );
        let to_segwit = ResumePoint {
            start: segwit.height,
            start_hash: None,
            checks: Vec::new(),
            ..moved.clone()
        };
        assert_eq!(
            load(&edited(&to_segwit), start, Some(h(1))),
            Ok(to_segwit.clone())
        );
        for bad in [
            ResumePoint {
                start: start + 1,
                ..moved.clone()
            },
            ResumePoint {
                start_hash: Some(h(9)),
                ..to_segwit.clone()
            },
            ResumePoint {
                start_hash: None,
                ..moved.clone()
            },
        ] {
            assert_eq!(
                load(&edited(&bad), start, Some(h(1))),
                Err(StoreError::Format)
            );
        }

        // More than is ever listed isn't saved.
        let mut many = point.clone();
        many.matched = vec![(start + 1, h(2)); MAX_RESUME_BLOCKS + 1];
        assert!(encode_resume(net, &release, &segwit, &many).is_none());
    }

    #[test]
    fn a_start_above_the_release_needs_its_own_proof_of_work() {
        let r = real("mainnet");
        let (mut chain, mut fh) = synced(&r);
        let base = r.checkpoint.height + 30;
        assert!(chain.rebase(base, fh.get(base).unwrap()));
        assert!(fh.rebase(base));
        let bytes = encode(&chain, &fh, &r.checkpoint).unwrap();
        let back = decode(&bytes, r.params, &r.checkpoint, r.now).unwrap();
        assert_eq!(back.checkpoint().height, base);
        assert_eq!(back.tip_hash(), chain.tip_hash());
        // Its time fields edited (they can't be checked here, which is why
        // the store must be sealed); its header with a broken nonce can.
        let mut broken = bytes.clone();
        broken[8 + 1 + 4 + 32 + 4 + 76] ^= 1;
        assert_eq!(
            decode(&broken, r.params, &r.checkpoint, r.now).err(),
            Some(StoreError::BadStart)
        );
    }
}
