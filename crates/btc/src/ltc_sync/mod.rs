//! Litecoin's compact-filter light client (ADR 0092; phase 8, step L3).
//!
//! Bitcoin's light client (Kyoto) checks headers with Bitcoin's SHA-256
//! proof of work and can't follow Litecoin's scrypt chain, so Litecoin has
//! its own, built in steps:
//!
//! - [`rules`]: Litecoin's header rules (scrypt proof of work, retarget,
//!   test-network minimum difficulty, time rules);
//! - [`chain`]: the header chain from a release checkpoint, with fork
//!   choice by work;
//! - [`peer`]: one connection to a Litecoin peer;
//! - [`filters`]: filter headers checked across peers, and filters checked
//!   against them before matching.
//! - [`source`]: all of it as the [`crate::ChainSource`] the wallet syncs
//!   through, including a restore from before the release checkpoint;
//! - [`store`]: the chain kept between runs.

pub mod chain;
pub mod filters;
pub mod peer;
pub mod rules;
pub mod source;
pub mod store;

pub use chain::{Checkpoint, Connected, HeaderChain, HeaderError, MAX_HEADERS};
pub use peer::{Peer, PeerError};
pub use rules::LtcParams;
pub use source::{release_checkpoint, segwit_checkpoint, LitecoinSource, LtcConfig};
pub use store::HeaderStore;

use tokio::io::{AsyncRead, AsyncWrite};

use bdk_kyoto::bip157::tokio;

/// Why a header sync with one peer stopped early.
#[derive(Debug, thiserror::Error)]
pub enum HeaderSyncError {
    #[error(transparent)]
    Peer(#[from] PeerError),
    #[error(transparent)]
    Header(#[from] HeaderError),
}

impl HeaderSyncError {
    /// Whether the peer should be dropped and not asked again.
    pub fn is_misbehaviour(&self) -> bool {
        match self {
            HeaderSyncError::Peer(e) => e.is_misbehaviour(),
            HeaderSyncError::Header(e) => e.is_misbehaviour(),
        }
    }
}

/// Asks `peer` for headers after our tip until it has no more, checking
/// and adding each batch. Returns what the batches did together: a
/// reorganisation in any of them is reported from its lowest fork, so the
/// filters above it are fetched again. A branch with no more work than
/// ours ends the sync with [`Connected::NotBetter`].
pub async fn sync_headers<S: AsyncRead + AsyncWrite + Unpin>(
    chain: &mut HeaderChain,
    peer: &mut Peer<S>,
    now: u64,
) -> Result<Connected, HeaderSyncError> {
    let mut last = Connected::Nothing;
    loop {
        let headers = peer.get_headers(chain.locator()).await?;
        let full = headers.len() == MAX_HEADERS;
        match chain.connect(&headers, now)? {
            Connected::Nothing => return Ok(last),
            Connected::NotBetter => return Ok(Connected::NotBetter),
            done => {
                last = merge(last, done);
                if !full {
                    return Ok(last);
                }
            }
        }
    }
}

/// Two batches' results as one.
fn merge(before: Connected, after: Connected) -> Connected {
    let tip = match after {
        Connected::Extended { tip } | Connected::Reorganized { tip, .. } => tip,
        _ => return before,
    };
    let fork = |c: Connected| match c {
        Connected::Reorganized { fork_height, .. } => Some(fork_height),
        _ => None,
    };
    match (fork(before), fork(after)) {
        (None, None) => Connected::Extended { tip },
        (a, b) => Connected::Reorganized {
            fork_height: a.into_iter().chain(b).min().unwrap_or(tip),
            tip,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bitcoin::bip158::{BlockFilter, FilterHash};
    use bitcoin::hashes::Hash;
    use bitcoin::p2p::message::NetworkMessage;
    use bitcoin::BlockHash;
    use std::str::FromStr;

    use super::chain::tests::{real, Real};
    use super::peer::tests::{connected, pipe, run};
    use super::*;
    use crate::litecoin::LitecoinNetwork;

    /// A peer serving real headers: one partial batch, then nothing more.
    #[test]
    fn headers_sync_from_a_peer_until_it_has_no_more() {
        run(async {
            let r: Real = real("mainnet");
            let net = LitecoinNetwork::Mainnet;
            let (ours, mut remote) = pipe(net);
            let mut peer = connected(net, &mut remote, ours).await;
            let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
            let headers = r.headers.clone();
            let (got, ()) = tokio::join!(sync_headers(&mut chain, &mut peer, r.now), async {
                let NetworkMessage::GetHeaders(g) = remote.recv().await else {
                    panic!("expected getheaders");
                };
                assert_eq!(g.locator_hashes, vec![r.checkpoint.header.block_hash()]);
                remote.send(NetworkMessage::Headers(headers)).await;
            });
            let tip = r.checkpoint.height + 60;
            assert_eq!(got.unwrap(), Connected::Extended { tip });
            assert_eq!(chain.tip_hash(), *r.hashes.last().unwrap());

            // A peer sending a header with broken work is dropped.
            let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
            let mut bad = r.headers.clone();
            bad[0].nonce ^= 1;
            let (got, ()) = tokio::join!(sync_headers(&mut chain, &mut peer, r.now), async {
                remote.recv().await;
                remote.send(NetworkMessage::Headers(bad)).await;
            });
            assert!(got.unwrap_err().is_misbehaviour());
            assert_eq!(chain.tip_height(), r.checkpoint.height);
        });
    }

    #[test]
    fn batch_results_merge_to_the_lowest_fork() {
        let ext = |tip| Connected::Extended { tip };
        let reorg = |fork_height, tip| Connected::Reorganized { fork_height, tip };
        assert_eq!(merge(Connected::Nothing, ext(5)), ext(5));
        assert_eq!(merge(ext(5), ext(9)), ext(9));
        assert_eq!(merge(reorg(3, 5), ext(9)), reorg(3, 9));
        assert_eq!(merge(ext(5), reorg(4, 9)), reorg(4, 9));
        assert_eq!(merge(reorg(3, 5), reorg(4, 9)), reorg(3, 9));
        assert_eq!(merge(ext(5), Connected::Nothing), ext(5));
    }

    /// Against real Litecoin peers: headers from the vectors' checkpoint to
    /// the tip, filter headers and filters matching the vectors, and a
    /// recent block (with MWEB's integrating transaction) read without its
    /// MWEB data. Needs the internet: `cargo test -p keystead-btc --
    /// --ignored live_`.
    fn live(name: &str, net: LitecoinNetwork) {
        run(async {
            let r: Real = real(name);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let addrs = peer::seed_addresses(net).await;
            assert!(!addrs.is_empty(), "no seed resolved");
            let mut found = None;
            for addr in addrs.into_iter().take(40) {
                let timeout = Duration::from_secs(10);
                if let Ok(p) = peer::connect(addr, net, now as i64, 1, timeout).await {
                    found = Some(p);
                    break;
                }
            }
            let mut peer = found.expect("no filter peer answered");
            let mut chain = HeaderChain::new(r.params, r.checkpoint.clone());
            let got = sync_headers(&mut chain, &mut peer, now).await.unwrap();
            assert!(matches!(got, Connected::Extended { .. }), "{got:?}");
            let cp = r.checkpoint.height;
            assert!(chain.tip_height() > cp + 60);
            eprintln!("{name}: tip {} {}", chain.tip_height(), chain.tip_hash());
            for (i, hash) in r.hashes.iter().enumerate() {
                assert_eq!(chain.hash_at(cp + 1 + i as u32), Some(*hash));
            }

            // Filter headers from the checkpoint's, as the vectors have them.
            let v: serde_json::Value = serde_json::from_str(chain::tests::VECTORS).unwrap();
            let want: Vec<FilterHash> = v[name]["filter_hashes_after"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| FilterHash::from_str(h.as_str().unwrap()).unwrap())
                .collect();
            let stop = chain.hash_at(cp + 60).unwrap();
            let cf = peer.get_cfheaders(cp + 1, stop).await.unwrap();
            assert_eq!(cf.previous_filter_header, r.checkpoint.filter_header);
            assert_eq!(cf.filter_hashes, want);

            // The last ten blocks' filters hash to what the headers commit.
            let hashes: Vec<BlockHash> = (cp + 51..=cp + 60)
                .map(|h| chain.hash_at(h).unwrap())
                .collect();
            let filters = peer.get_cfilters(cp + 51, &hashes).await.unwrap();
            for (i, f) in filters.iter().enumerate() {
                let hash = FilterHash::hash(&f.filter);
                assert_eq!(hash, want[50 + i]);
            }

            // A block: its transactions match its header, the last one is
            // MWEB's integrating transaction, and the filter matches its
            // first output's script.
            let block = peer.get_block(hashes[9]).await.unwrap();
            assert!(block.txdata.len() >= 2);
            // BIP158 leaves out empty and OP_RETURN scripts.
            let first_out = &block.txdata[0]
                .output
                .iter()
                .find(|o| !o.script_pubkey.is_empty() && !o.script_pubkey.is_op_return())
                .unwrap()
                .script_pubkey;
            let filter = BlockFilter::new(&filters[9].filter);
            assert!(filter
                .match_any(&hashes[9], std::iter::once(first_out.as_bytes()))
                .unwrap());
            eprintln!(
                "{name}: block {} has {} transactions",
                hashes[9],
                block.txdata.len()
            );
        });
    }

    #[test]
    #[ignore = "needs the internet and Litecoin peers"]
    fn live_testnet() {
        live("testnet", LitecoinNetwork::Testnet);
    }

    #[test]
    #[ignore = "needs the internet and Litecoin peers"]
    fn live_mainnet() {
        live("mainnet", LitecoinNetwork::Mainnet);
    }
}
