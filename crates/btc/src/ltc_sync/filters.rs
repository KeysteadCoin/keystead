//! Compact block filters for the Litecoin light client (BIP157/158; ADR
//! 0092): the filter-header chain, checked across peers, and each filter
//! checked against it before it is matched.
//!
//! Filter headers chain from the release checkpoint's, which the release
//! vouches for, so a peer can't rewrite anything before it. After it, the
//! headers are taken only when the peers asked agree; if any disagree, the
//! majority's are used and the sync is marked [`SyncHealth::PeersDisagree`]
//! for the app to say plainly that the balance may be incomplete, as for
//! Bitcoin (`crate::sync`). A filter is matched only after it hashes to the
//! header chain, so a single peer can't hide a coin by sending a false
//! filter for a block.
//!
//! [`SyncHealth::PeersDisagree`]: crate::sync::SyncHealth::PeersDisagree

use std::collections::HashSet;

use bitcoin::bip158::{BlockFilter, FilterHash, FilterHeader};
use bitcoin::consensus::encode::{Decodable, VarInt};
use bitcoin::hashes::Hash;
use bitcoin::{BlockHash, ScriptBuf};

use super::chain::HeaderChain;
use super::peer::{Peer, PeerError, MAX_CFHEADERS, MAX_CFILTERS};
use bdk_kyoto::bip157::tokio::io::{AsyncRead, AsyncWrite};

/// BIP158's Golomb-Rice parameter: every element takes at least P + 1 bits.
const GCS_P: usize = 19;

/// The filter headers from the checkpoint up.
#[derive(Debug, Clone)]
pub struct FilterHeaders {
    base: u32,
    /// `headers[0]` is the checkpoint's.
    headers: Vec<FilterHeader>,
}

impl FilterHeaders {
    pub fn new(checkpoint_height: u32, checkpoint_header: FilterHeader) -> FilterHeaders {
        FilterHeaders {
            base: checkpoint_height,
            headers: vec![checkpoint_header],
        }
    }

    /// The highest block whose filter header we have.
    pub fn tip_height(&self) -> u32 {
        self.base + (self.headers.len() as u32 - 1)
    }

    /// The lowest block whose filter header we have.
    pub fn base(&self) -> u32 {
        self.base
    }

    /// Replaces the headers above the first with `chain`'s, which follow
    /// it in order (a span re-fetched and proven by a checkpoint's filter
    /// header; review of 6.4, M-2).
    pub(crate) fn replace_above_base(&mut self, chain: Vec<FilterHeader>) {
        self.headers.truncate(1);
        self.headers.extend(chain);
    }

    pub fn get(&self, height: u32) -> Option<FilterHeader> {
        let i = height.checked_sub(self.base)?;
        self.headers.get(i as usize).copied()
    }

    /// Forgets the headers above `height` (after a reorganisation there).
    /// The checkpoint's stays.
    pub fn truncate_above(&mut self, height: u32) {
        let keep = height.saturating_sub(self.base) as usize + 1;
        self.headers.truncate(keep.max(1));
    }

    #[cfg(test)]
    pub(crate) fn extend_for_tests(&mut self, more: impl IntoIterator<Item = FilterHeader>) {
        self.headers.extend(more);
    }

    /// Forgets the headers below `height`, which becomes the first (as
    /// [`HeaderChain::rebase`]). Returns whether it was held.
    pub fn rebase(&mut self, height: u32) -> bool {
        let Some(i) = height.checked_sub(self.base) else {
            return false;
        };
        if i as usize >= self.headers.len() {
            return false;
        }
        self.headers.drain(..i as usize);
        self.base = height;
        true
    }
}

/// How one round of filter headers went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterHeaderRound {
    /// Headers added.
    pub added: u32,
    /// Peers sent different headers for the same blocks.
    pub disagreement: bool,
}

/// Why filters could not be synced from the peers given.
#[derive(Debug, thiserror::Error)]
pub enum FilterError {
    #[error("not enough peers answered")]
    TooFewPeers,
    /// The peer at `peer` (an index into the slice given) broke the
    /// protocol or the filter chain; drop it.
    #[error("peer {peer} misbehaved: {error}")]
    Misbehaved { peer: usize, error: PeerError },
    /// The peer at `peer` failed for another reason (slow, gone).
    #[error("peer {peer} failed: {error}")]
    Failed { peer: usize, error: PeerError },
}

fn peer_error(peer: usize, error: PeerError) -> FilterError {
    if error.is_misbehaviour() {
        FilterError::Misbehaved { peer, error }
    } else {
        FilterError::Failed { peer, error }
    }
}

/// Brings `headers` up to `chain`'s tip, a batch of up to 2,000 at a time,
/// asking every peer in `peers` and needing `required` of them to answer.
/// A peer whose answer doesn't fit what it was asked is reported as
/// misbehaving; peers that merely differ are outvoted and flagged.
pub async fn sync_filter_headers<S: AsyncRead + AsyncWrite + Unpin>(
    chain: &HeaderChain,
    headers: &mut FilterHeaders,
    peers: &mut [Peer<S>],
    required: usize,
) -> Result<FilterHeaderRound, FilterError> {
    let mut round = FilterHeaderRound {
        added: 0,
        disagreement: false,
    };
    if peers.len() < required.max(1) {
        return Err(FilterError::TooFewPeers);
    }
    while headers.tip_height() < chain.tip_height() {
        let start = headers.tip_height() + 1;
        let end = chain.tip_height().min(start + (MAX_CFHEADERS - 1));
        // The chain has every height from the checkpoint to its tip.
        let Some(stop) = chain.hash_at(end) else {
            return Err(FilterError::TooFewPeers);
        };
        let Some(prev) = headers.get(start - 1) else {
            return Err(FilterError::TooFewPeers);
        };
        let mut answers: Vec<Vec<FilterHeader>> = Vec::with_capacity(peers.len());
        for (i, peer) in peers.iter_mut().enumerate() {
            let cf = peer
                .get_cfheaders(start, stop)
                .await
                .map_err(|e| peer_error(i, e))?;
            if cf.filter_hashes.len() != (end - start + 1) as usize {
                return Err(peer_error(i, PeerError::WrongAnswer));
            }
            // A different starting header is a disagreement about the
            // blocks before (which we already hold), not a malformed answer.
            let mut fh = cf.previous_filter_header;
            let mut out = Vec::with_capacity(cf.filter_hashes.len());
            for hash in &cf.filter_hashes {
                fh = hash.filter_header(&fh);
                out.push(fh);
            }
            if cf.previous_filter_header != prev {
                out.clear();
            }
            answers.push(out);
        }
        let (winner, votes) = majority(&answers);
        if votes < answers.len() {
            round.disagreement = true;
        }
        if votes < required.max(1) || answers[winner].is_empty() {
            // Not enough agree on any one chain from our last header.
            round.disagreement = true;
            return Ok(round);
        }
        round.added += end - start + 1;
        headers.headers.extend_from_slice(&answers[winner]);
    }
    Ok(round)
}

/// The index of the answer most peers gave (the first on a tie), and how
/// many gave it. Empty answers (a different starting header) never win
/// over a real one.
fn majority(answers: &[Vec<FilterHeader>]) -> (usize, usize) {
    let mut best = (0, 0);
    for (i, a) in answers.iter().enumerate() {
        if a.is_empty() {
            continue;
        }
        let votes = answers.iter().filter(|b| *b == a).count();
        if votes > best.1 {
            best = (i, votes);
        }
    }
    best
}

/// Whether a filter's element count could fit in its bytes. rust-bitcoin
/// multiplies the count by BIP158's M without checking for overflow, so a
/// filter claiming more elements than its bits can hold is refused here
/// first (it could never hash to an honest header anyway).
pub fn plausible_filter(content: &[u8]) -> bool {
    let mut reader = content;
    let Ok(VarInt(n)) = VarInt::consensus_decode(&mut reader) else {
        return false;
    };
    n.checked_mul(GCS_P as u64 + 1)
        .is_some_and(|bits| bits <= (reader.len() as u64) * 8)
}

/// Fetches the filters of blocks `from` to `to` (each at most 1,000 at a
/// time) from `peer`, checks each against the filter-header chain, and
/// returns the blocks whose filter matches any of `scripts`, in order.
pub async fn scan_filters<S: AsyncRead + AsyncWrite + Unpin>(
    chain: &HeaderChain,
    headers: &FilterHeaders,
    peer: &mut Peer<S>,
    from: u32,
    to: u32,
    scripts: &HashSet<ScriptBuf>,
) -> Result<Vec<(u32, BlockHash)>, PeerError> {
    let mut matched = Vec::new();
    let mut start = from;
    while start <= to {
        let end = to.min(start + (MAX_CFILTERS - 1));
        let hashes: Vec<BlockHash> = (start..=end)
            .map(|h| chain.hash_at(h).ok_or(PeerError::WrongAnswer))
            .collect::<Result<_, _>>()?;
        let filters = peer.get_cfilters(start, &hashes).await?;
        for (i, f) in filters.iter().enumerate() {
            let height = start + i as u32;
            let (Some(prev), Some(want)) = (headers.get(height - 1), headers.get(height)) else {
                return Err(PeerError::WrongAnswer);
            };
            if FilterHash::hash(&f.filter).filter_header(&prev) != want
                || !plausible_filter(&f.filter)
            {
                return Err(PeerError::WrongAnswer);
            }
            if scripts.is_empty() {
                continue;
            }
            let filter = BlockFilter::new(&f.filter);
            let query = scripts.iter().map(|s| s.as_bytes());
            if filter
                .match_any(&hashes[i], query)
                .map_err(|_| PeerError::WrongAnswer)?
            {
                matched.push((height, hashes[i]));
            }
        }
        start = end + 1;
    }
    Ok(matched)
}

#[cfg(test)]
pub(crate) mod tests {
    use bitcoin::bip158::BlockFilter;
    use bitcoin::block::Header;
    use bitcoin::p2p::message::NetworkMessage;
    use bitcoin::p2p::message_filter::{CFHeaders, CFilter};
    use bitcoin::{absolute, transaction, Amount, Block, OutPoint, Transaction, TxIn, TxOut};

    use super::*;
    use crate::litecoin::LitecoinNetwork;
    use crate::ltc_sync::chain::tests::{real, Real};
    use crate::ltc_sync::peer::tests::{connected, pipe, run, Remote};

    const NET: LitecoinNetwork = LitecoinNetwork::Mainnet;

    /// A block with the real `header` and one coinbase paying `scripts`,
    /// and its BIP158 filter. Only the filter is used: its key is the
    /// block's hash, which is the real header's.
    pub(crate) fn filter_for(header: Header, scripts: &[ScriptBuf]) -> Vec<u8> {
        let block = Block {
            header,
            txdata: vec![Transaction {
                version: transaction::Version::ONE,
                lock_time: absolute::LockTime::ZERO,
                input: vec![TxIn {
                    previous_output: OutPoint::null(),
                    ..Default::default()
                }],
                output: scripts
                    .iter()
                    .map(|s| TxOut {
                        value: Amount::from_sat(1),
                        script_pubkey: s.clone(),
                    })
                    .collect(),
            }],
        };
        BlockFilter::new_script_filter(&block, |o| {
            Err::<ScriptBuf, _>(bitcoin::bip158::Error::UtxoMissing(*o))
        })
        .unwrap()
        .content
    }

    pub(crate) fn script(n: u8) -> ScriptBuf {
        ScriptBuf::new_p2wpkh(&bitcoin::WPubkeyHash::from_byte_array([n; 20]))
    }

    /// Made-up filters for the 60 real blocks after the checkpoint: block
    /// `i` pays `script(i)`.
    pub(crate) struct Filters {
        pub(crate) r: Real,
        pub(crate) filters: Vec<Vec<u8>>,
        pub(crate) hashes: Vec<FilterHash>,
    }

    pub(crate) fn filters() -> Filters {
        let r = real("mainnet");
        let filters: Vec<Vec<u8>> = r
            .headers
            .iter()
            .enumerate()
            .map(|(i, h)| filter_for(*h, &[script(i as u8)]))
            .collect();
        let hashes = filters.iter().map(|f| FilterHash::hash(f)).collect();
        Filters { r, filters, hashes }
    }

    fn chain_of(f: &Filters) -> HeaderChain {
        let mut chain = HeaderChain::new(f.r.params, f.r.checkpoint.clone());
        chain.connect(&f.r.headers, f.r.now).unwrap();
        chain
    }

    /// Answers one `getcfheaders` with `hashes` after `prev`.
    async fn answer_cfheaders(remote: &mut Remote, prev: FilterHeader, hashes: Vec<FilterHash>) {
        let NetworkMessage::GetCFHeaders(g) = remote.recv().await else {
            panic!("expected getcfheaders");
        };
        remote
            .send(NetworkMessage::CFHeaders(CFHeaders {
                filter_type: 0,
                stop_hash: g.stop_hash,
                previous_filter_header: prev,
                filter_hashes: hashes,
            }))
            .await;
    }

    async fn three_peers() -> (Vec<Peer<tokio::io::DuplexStream>>, Vec<Remote>) {
        let mut peers = Vec::new();
        let mut remotes = Vec::new();
        for _ in 0..3 {
            let (ours, mut remote) = pipe(NET);
            peers.push(connected(NET, &mut remote, ours).await);
            remotes.push(remote);
        }
        (peers, remotes)
    }

    use bdk_kyoto::bip157::tokio;

    #[test]
    fn filter_headers_are_taken_when_peers_agree_and_flagged_when_not() {
        run(async {
            let f = filters();
            let chain = chain_of(&f);
            let cp = f.r.checkpoint.filter_header;
            let (mut peers, mut remotes) = three_peers().await;

            // All three agree.
            let mut fh = FilterHeaders::new(f.r.checkpoint.height, cp);
            let [a, b, c] = &mut remotes[..] else {
                unreachable!()
            };
            let (got, (), (), ()) = tokio::join!(
                sync_filter_headers(&chain, &mut fh, &mut peers, 2),
                answer_cfheaders(a, cp, f.hashes.clone()),
                answer_cfheaders(b, cp, f.hashes.clone()),
                answer_cfheaders(c, cp, f.hashes.clone()),
            );
            assert_eq!(
                got.unwrap(),
                FilterHeaderRound {
                    added: 60,
                    disagreement: false
                }
            );
            assert_eq!(fh.tip_height(), chain.tip_height());
            let mut want = cp;
            for (i, h) in f.hashes.iter().enumerate() {
                want = h.filter_header(&want);
                assert_eq!(fh.get(f.r.checkpoint.height + 1 + i as u32), Some(want));
            }

            // One differs: outvoted, and the round is flagged.
            let mut fh = FilterHeaders::new(f.r.checkpoint.height, cp);
            let mut lie = f.hashes.clone();
            lie[30] = FilterHash::all_zeros();
            let (got, (), (), ()) = tokio::join!(
                sync_filter_headers(&chain, &mut fh, &mut peers, 2),
                answer_cfheaders(a, cp, lie.clone()),
                answer_cfheaders(b, cp, f.hashes.clone()),
                answer_cfheaders(c, cp, f.hashes.clone()),
            );
            assert_eq!(
                got.unwrap(),
                FilterHeaderRound {
                    added: 60,
                    disagreement: true
                }
            );
            assert_eq!(
                fh.get(chain.tip_height()),
                Some(f.hashes.iter().fold(cp, |p, h| h.filter_header(&p)))
            );

            // Two of three lie together, but two must agree with each
            // other: they win, flagged (the app says the balance may be
            // incomplete). With two required and a one-one split, nothing
            // is taken.
            let mut fh = FilterHeaders::new(f.r.checkpoint.height, cp);
            let (got, (), ()) = tokio::join!(
                sync_filter_headers(&chain, &mut fh, &mut peers[..2], 2),
                answer_cfheaders(a, cp, lie.clone()),
                answer_cfheaders(b, cp, f.hashes.clone()),
            );
            assert_eq!(
                got.unwrap(),
                FilterHeaderRound {
                    added: 0,
                    disagreement: true
                }
            );
            assert_eq!(fh.tip_height(), f.r.checkpoint.height);

            // A starting header other than ours never wins.
            let other = FilterHeader::all_zeros();
            let (got, (), ()) = tokio::join!(
                sync_filter_headers(&chain, &mut fh, &mut peers[..2], 1),
                answer_cfheaders(a, other, f.hashes.clone()),
                answer_cfheaders(b, cp, f.hashes.clone()),
            );
            assert_eq!(
                got.unwrap(),
                FilterHeaderRound {
                    added: 60,
                    disagreement: true
                }
            );

            // Too few hashes for what was asked: misbehaviour.
            let mut fh = FilterHeaders::new(f.r.checkpoint.height, cp);
            let (got, ()) = tokio::join!(
                sync_filter_headers(&chain, &mut fh, &mut peers[..1], 1),
                answer_cfheaders(a, cp, f.hashes[..59].to_vec()),
            );
            assert!(matches!(got, Err(FilterError::Misbehaved { peer: 0, .. })));
            assert!(matches!(
                sync_filter_headers(&chain, &mut fh, &mut peers[..1], 2).await,
                Err(FilterError::TooFewPeers)
            ));
        });
    }

    /// Answers one `getcfilters` with `filters`, for the blocks asked.
    async fn answer_cfilters(remote: &mut Remote, chain: &HeaderChain, filters: Vec<Vec<u8>>) {
        let NetworkMessage::GetCFilters(g) = remote.recv().await else {
            panic!("expected getcfilters");
        };
        for (i, filter) in filters.into_iter().enumerate() {
            let block_hash = chain.hash_at(g.start_height + i as u32).unwrap();
            remote
                .send(NetworkMessage::CFilter(CFilter {
                    filter_type: 0,
                    block_hash,
                    filter,
                }))
                .await;
        }
    }

    #[test]
    fn filters_are_checked_against_the_header_chain_then_matched() {
        run(async {
            let f = filters();
            let chain = chain_of(&f);
            let cp = f.r.checkpoint.height;
            let mut fh = FilterHeaders::new(cp, f.r.checkpoint.filter_header);
            let mut prev = f.r.checkpoint.filter_header;
            for h in &f.hashes {
                prev = h.filter_header(&prev);
                fh.headers.push(prev);
            }
            let (ours, mut remote) = pipe(NET);
            let mut peer = connected(NET, &mut remote, ours).await;
            let wanted: HashSet<ScriptBuf> = [script(7), script(42), script(200)].into();

            let (got, ()) = tokio::join!(
                scan_filters(&chain, &fh, &mut peer, cp + 1, cp + 60, &wanted),
                answer_cfilters(&mut remote, &chain, f.filters.clone()),
            );
            assert_eq!(
                got.unwrap(),
                vec![
                    (cp + 8, chain.hash_at(cp + 8).unwrap()),
                    (cp + 43, chain.hash_at(cp + 43).unwrap())
                ]
            );

            // A filter swapped for one hiding the payment: refused.
            let mut swapped = f.filters.clone();
            swapped[7] = filter_for(f.r.headers[7], &[script(99)]);
            let (got, ()) = tokio::join!(
                scan_filters(&chain, &fh, &mut peer, cp + 1, cp + 60, &wanted),
                answer_cfilters(&mut remote, &chain, swapped),
            );
            assert!(matches!(got, Err(PeerError::WrongAnswer)));
        });
    }

    #[test]
    fn a_filter_claiming_more_elements_than_its_bits_hold_is_refused() {
        let honest = filter_for(real("mainnet").headers[0], &[script(1), script(2)]);
        assert!(plausible_filter(&honest));
        // 2^62 elements in a few bytes: rust-bitcoin's n * M would overflow.
        let mut huge = vec![0xff];
        huge.extend_from_slice(&(1u64 << 62).to_le_bytes());
        huge.extend_from_slice(&[0; 8]);
        assert!(!plausible_filter(&huge));
        assert!(!plausible_filter(&[]));
        assert!(plausible_filter(&[0]));
    }
}
