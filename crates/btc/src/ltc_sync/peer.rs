//! One connection to a Litecoin peer: framing, the version handshake, and
//! the few requests a compact-filter light client makes (ADR 0092).
//!
//! Litecoin speaks Bitcoin's P2P protocol with its own network magic, so
//! messages are rust-bitcoin's. Everything a peer sends is hostile input
//! (engineering-rules.md, Security): a frame is refused before its payload
//! is read if it is longer than Litecoin's own limit, every request has a
//! deadline, and a peer that keeps talking about other things while we
//! wait is dropped.
//! Blocks are asked for without MWEB data, which this wallet never needs.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use bdk_kyoto::bip157::tokio;
use bitcoin::block::Header;
use bitcoin::consensus::encode::{deserialize, serialize};
use bitcoin::hashes::Hash;
use bitcoin::p2p::address::Address;
use bitcoin::p2p::message::{NetworkMessage, RawNetworkMessage};
use bitcoin::p2p::message_blockdata::{GetHeadersMessage, Inventory};
use bitcoin::p2p::message_filter::{CFHeaders, CFilter, GetCFHeaders, GetCFilters};
use bitcoin::p2p::message_network::VersionMessage;
use bitcoin::p2p::{Magic, ServiceFlags};
use bitcoin::{Block, BlockHash, Transaction};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::litecoin::LitecoinNetwork;

/// The protocol version we speak: BIP339's, which Litecoin Core 0.21 has.
pub const PROTOCOL_VERSION: u32 = 70_016;
/// Litecoin Core's `MAX_PROTOCOL_MESSAGE_LENGTH`: no honest frame is longer
/// (a block without its MWEB data fits).
pub const MAX_PAYLOAD: u32 = 4_000_000;
/// How long one request may take before the peer is given up on.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Messages about other things a peer may send while we wait for an
/// answer (pings, addresses, announcements) before it is dropped.
const MAX_UNRELATED: usize = 1_000;
/// BIP158's basic filter, the only kind Litecoin Core serves.
pub const BASIC_FILTER: u8 = 0;
/// Most filters per `getcfilters` request (BIP157).
pub const MAX_CFILTERS: u32 = 1_000;
/// Most filter hashes per `getcfheaders` request (BIP157).
pub const MAX_CFHEADERS: u32 = 2_000;

/// What a peer must serve: full blocks (not only recent ones), SegWit
/// data, and compact filters.
pub fn filter_services() -> ServiceFlags {
    ServiceFlags::NETWORK | ServiceFlags::WITNESS | ServiceFlags::COMPACT_FILTERS
}

impl LitecoinNetwork {
    /// The network magic, from Litecoin Core's `chainparams.cpp`.
    pub fn magic(self) -> Magic {
        Magic::from_bytes(match self {
            LitecoinNetwork::Mainnet => [0xfb, 0xc0, 0xb6, 0xdb],
            LitecoinNetwork::Testnet => [0xfd, 0xd2, 0xc8, 0xf1],
            LitecoinNetwork::Regtest => [0xfa, 0xbf, 0xb5, 0xda],
        })
    }

    /// The default P2P port.
    pub fn port(self) -> u16 {
        match self {
            LitecoinNetwork::Mainnet => 9333,
            LitecoinNetwork::Testnet => 19335,
            LitecoinNetwork::Regtest => 19444,
        }
    }

    /// DNS seeds, from Litecoin Core's `chainparams.cpp` (three of the
    /// mainnet five still resolved on 2026-10-27; dead ones cost a lookup).
    pub fn dns_seeds(self) -> &'static [&'static str] {
        match self {
            LitecoinNetwork::Mainnet => &[
                "seed-a.litecoin.loshan.co.uk",
                "dnsseed.thrasher.io",
                "dnsseed.litecointools.com",
                "dnsseed.litecoinpool.org",
                "dnsseed.koin-project.com",
            ],
            LitecoinNetwork::Testnet => &[
                "testnet-seed.litecointools.com",
                "seed-b.litecoin.loshan.co.uk",
                "dnsseed-testnet.thrasher.io",
            ],
            LitecoinNetwork::Regtest => &[],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    #[error("connection: {0}")]
    Io(#[from] io::Error),
    #[error("the peer took too long")]
    Timeout,
    #[error("the peer is on another network")]
    WrongNetwork,
    #[error("the peer sent a message longer than allowed")]
    TooBig,
    #[error("the peer sent a message that could not be read")]
    Malformed,
    #[error("the peer doesn't serve compact block filters")]
    NoFilters,
    #[error("the peer kept sending unrelated messages")]
    Chatty,
    #[error("the peer doesn't have that block")]
    NotFound,
    #[error("the peer answered something other than what was asked")]
    WrongAnswer,
}

impl PeerError {
    /// Whether the peer broke the protocol (as opposed to being slow,
    /// gone, or not the kind of peer we need).
    pub fn is_misbehaviour(&self) -> bool {
        matches!(
            self,
            PeerError::WrongNetwork
                | PeerError::TooBig
                | PeerError::Malformed
                | PeerError::Chatty
                | PeerError::WrongAnswer
        )
    }
}

/// Frames messages over any byte stream (a TCP connection, or a test's
/// in-memory pipe).
struct Wire<S> {
    stream: S,
    magic: Magic,
    /// The longest one write may take: a peer that stops reading can't
    /// hold the client up (review of L3, H3).
    timeout: Duration,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Wire<S> {
    async fn send(&mut self, msg: NetworkMessage) -> Result<(), PeerError> {
        let bytes = serialize(&RawNetworkMessage::new(self.magic, msg));
        tokio::time::timeout(self.timeout, async {
            self.stream.write_all(&bytes).await?;
            self.stream.flush().await
        })
        .await
        .map_err(|_| PeerError::Timeout)??;
        Ok(())
    }

    async fn recv(&mut self) -> Result<NetworkMessage, PeerError> {
        let mut head = [0u8; 24];
        self.stream.read_exact(&mut head).await?;
        if head[..4] != self.magic.to_bytes() {
            return Err(PeerError::WrongNetwork);
        }
        let len = u32::from_le_bytes([head[16], head[17], head[18], head[19]]);
        if len > MAX_PAYLOAD {
            return Err(PeerError::TooBig);
        }
        let mut frame = Vec::with_capacity(24 + len as usize);
        frame.extend_from_slice(&head);
        frame.resize(24 + len as usize, 0);
        self.stream.read_exact(&mut frame[24..]).await?;
        decode_frame(self.magic, &frame)
    }
}

/// One whole frame as a peer sent it: the magic, a length within
/// [`MAX_PAYLOAD`] that matches, the checksum, then the message by its
/// command. Unknown commands (Litecoin's own, like MWEB's) come back as
/// `Unknown`. Fuzzed (`fuzz/fuzz_targets/ltc_peer.rs`).
pub fn decode_frame(magic: Magic, frame: &[u8]) -> Result<NetworkMessage, PeerError> {
    if frame.len() < 24 || frame[..4] != magic.to_bytes() {
        return Err(PeerError::WrongNetwork);
    }
    let len = u32::from_le_bytes([frame[16], frame[17], frame[18], frame[19]]);
    if len > MAX_PAYLOAD || frame.len() != 24 + len as usize {
        return Err(PeerError::TooBig);
    }
    let raw: RawNetworkMessage = deserialize(frame).map_err(|_| PeerError::Malformed)?;
    Ok(raw.into_payload())
}

/// A peer after the handshake.
pub struct Peer<S> {
    wire: Wire<S>,
    /// What the peer says it serves.
    pub services: ServiceFlags,
    /// The height the peer said it had when we connected (its word only).
    pub start_height: i32,
    /// The lowest fee rate it relays (BIP133), in litoshis per 1,000
    /// virtual bytes, if it said.
    pub fee_filter: Option<i64>,
    timeout: Duration,
}

impl<S> std::fmt::Debug for Peer<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("services", &self.services)
            .field("start_height", &self.start_height)
            .finish_non_exhaustive()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    /// Says hello on `stream` and waits for the peer's version and verack.
    /// We serve nothing, ask not to be sent transactions, and send no
    /// address of ours. A peer without compact filters is refused.
    pub async fn handshake(
        stream: S,
        network: LitecoinNetwork,
        now: i64,
        nonce: u64,
        timeout: Duration,
    ) -> Result<Peer<S>, PeerError> {
        let mut peer = Peer {
            wire: Wire {
                stream,
                magic: network.magic(),
                timeout,
            },
            services: ServiceFlags::NONE,
            start_height: 0,
            fee_filter: None,
            timeout,
        };
        let nowhere = Address::new(
            &std::net::SocketAddr::from(([0, 0, 0, 0], 0)),
            ServiceFlags::NONE,
        );
        let mut version = VersionMessage::new(
            ServiceFlags::NONE,
            now,
            nowhere.clone(),
            nowhere,
            nonce,
            "/keystead:0.1/".into(),
            0,
        );
        version.version = PROTOCOL_VERSION;
        version.relay = false;
        peer.wire.send(NetworkMessage::Version(version)).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let (mut got_version, mut got_verack) = (false, false);
        let mut unrelated = 0;
        while !(got_version && got_verack) {
            let msg = tokio::time::timeout_at(deadline, peer.wire.recv())
                .await
                .map_err(|_| PeerError::Timeout)??;
            match msg {
                NetworkMessage::Version(v) if !got_version => {
                    got_version = true;
                    peer.services = v.services;
                    peer.start_height = v.start_height;
                    if !v.services.has(filter_services()) {
                        return Err(PeerError::NoFilters);
                    }
                    peer.wire.send(NetworkMessage::Verack).await?;
                }
                NetworkMessage::Verack => got_verack = true,
                other => peer.unrelated(other, &mut unrelated).await?,
            }
        }
        Ok(peer)
    }

    /// Handles a message that isn't the answer we wait for.
    async fn unrelated(&mut self, msg: NetworkMessage, count: &mut usize) -> Result<(), PeerError> {
        *count += 1;
        if *count > MAX_UNRELATED {
            return Err(PeerError::Chatty);
        }
        match msg {
            NetworkMessage::Ping(n) => self.wire.send(NetworkMessage::Pong(n)).await?,
            NetworkMessage::FeeFilter(rate) if rate >= 0 => self.fee_filter = Some(rate),
            _ => {}
        }
        Ok(())
    }

    /// Sends `msg`, then reads until `pick` takes a message as the answer.
    async fn request<T>(
        &mut self,
        msg: NetworkMessage,
        mut pick: impl FnMut(NetworkMessage) -> Pick<T>,
    ) -> Result<T, PeerError> {
        self.wire.send(msg).await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut unrelated = 0;
        loop {
            let msg = tokio::time::timeout_at(deadline, self.wire.recv())
                .await
                .map_err(|_| PeerError::Timeout)??;
            match pick(msg) {
                Pick::Answer(answer) => return Ok(answer),
                Pick::Refused(e) => return Err(e),
                // An answer to some other request is wrong, not chatter: we
                // ask one thing at a time.
                Pick::Other(other) if is_answer_like(&other) => return Err(PeerError::WrongAnswer),
                Pick::Other(other) => self.unrelated(other, &mut unrelated).await?,
            }
        }
    }

    /// Up to 2,000 headers after the first `locator` hash the peer knows.
    pub async fn get_headers(&mut self, locator: Vec<BlockHash>) -> Result<Vec<Header>, PeerError> {
        let msg = NetworkMessage::GetHeaders(GetHeadersMessage {
            version: PROTOCOL_VERSION,
            locator_hashes: locator,
            stop_hash: BlockHash::all_zeros(),
        });
        self.request(msg, |m| match m {
            NetworkMessage::Headers(h) => Pick::Answer(h),
            other => Pick::Other(other),
        })
        .await
    }

    /// The filter hashes of blocks `start_height` to `stop` (at most
    /// 2,000), and the filter header before them.
    pub async fn get_cfheaders(
        &mut self,
        start_height: u32,
        stop: BlockHash,
    ) -> Result<CFHeaders, PeerError> {
        let msg = NetworkMessage::GetCFHeaders(GetCFHeaders {
            filter_type: BASIC_FILTER,
            start_height,
            stop_hash: stop,
        });
        self.request(msg, |m| match m {
            NetworkMessage::CFHeaders(h)
                if h.filter_type == BASIC_FILTER && h.stop_hash == stop =>
            {
                Pick::Answer(h)
            }
            other => Pick::Other(other),
        })
        .await
    }

    /// The filters of `hashes` (the blocks `start_height` up to the last of
    /// `hashes`, at most 1,000), in order. Each must be for the block asked
    /// at its place; checking it against its filter header is the caller's.
    pub async fn get_cfilters(
        &mut self,
        start_height: u32,
        hashes: &[BlockHash],
    ) -> Result<Vec<CFilter>, PeerError> {
        let Some(stop) = hashes.last().copied() else {
            return Ok(Vec::new());
        };
        if hashes.len() > MAX_CFILTERS as usize {
            return Err(PeerError::WrongAnswer);
        }
        let msg = NetworkMessage::GetCFilters(GetCFilters {
            filter_type: BASIC_FILTER,
            start_height,
            stop_hash: stop,
        });
        self.wire.send(msg).await?;
        let deadline = tokio::time::Instant::now() + self.timeout;
        let mut out = Vec::with_capacity(hashes.len());
        let mut unrelated = 0;
        while out.len() < hashes.len() {
            let msg = tokio::time::timeout_at(deadline, self.wire.recv())
                .await
                .map_err(|_| PeerError::Timeout)??;
            match msg {
                NetworkMessage::CFilter(f) => {
                    if f.filter_type != BASIC_FILTER || f.block_hash != hashes[out.len()] {
                        return Err(PeerError::WrongAnswer);
                    }
                    out.push(f);
                }
                other => self.unrelated(other, &mut unrelated).await?,
            }
        }
        Ok(out)
    }

    /// The block `hash`, without MWEB data. Its header and merkle root are
    /// checked here against the hash asked for.
    pub async fn get_block(&mut self, hash: BlockHash) -> Result<Block, PeerError> {
        let msg = NetworkMessage::GetData(vec![Inventory::WitnessBlock(hash)]);
        self.request(msg, |m| match m {
            // The header hashes to what we asked, and the transactions are
            // the ones it commits to.
            NetworkMessage::Block(b) if b.block_hash() == hash => {
                if b.check_merkle_root() && b.check_witness_commitment() {
                    Pick::Answer(b)
                } else {
                    Pick::Refused(PeerError::WrongAnswer)
                }
            }
            NetworkMessage::NotFound(_) => Pick::Refused(PeerError::NotFound),
            other => Pick::Other(other),
        })
        .await
    }

    /// Hands `tx` to the peer. Litecoin Core takes a transaction sent
    /// without being asked; a refusal (if any) isn't waited for.
    pub async fn send_tx(&mut self, tx: &Transaction) -> Result<(), PeerError> {
        self.wire.send(NetworkMessage::Tx(tx.clone())).await
    }
}

/// Addresses from `network`'s DNS seeds, shuffled is the caller's.
/// Seeds that don't resolve are skipped.
pub async fn seed_addresses(network: LitecoinNetwork) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for seed in network.dns_seeds() {
        let lookup = tokio::net::lookup_host((*seed, network.port()));
        if let Ok(Ok(addrs)) = tokio::time::timeout(REQUEST_TIMEOUT, lookup).await {
            out.extend(addrs);
        }
    }
    out
}

/// Opens a TCP connection to `addr` and does the handshake.
pub async fn connect(
    addr: SocketAddr,
    network: LitecoinNetwork,
    now: i64,
    nonce: u64,
    timeout: Duration,
) -> Result<Peer<TcpStream>, PeerError> {
    let stream = tokio::time::timeout(timeout, TcpStream::connect(addr))
        .await
        .map_err(|_| PeerError::Timeout)??;
    Peer::handshake(stream, network, now, nonce, timeout).await
}

/// How a message read while waiting stands to the request.
enum Pick<T> {
    Answer(T),
    /// The answer, but unusable.
    Refused(PeerError),
    Other(NetworkMessage),
}

/// Answers to requests of ours: one arriving while we wait for another is
/// wrong, not chatter.
fn is_answer_like(msg: &NetworkMessage) -> bool {
    matches!(
        msg,
        NetworkMessage::Headers(_)
            | NetworkMessage::CFHeaders(_)
            | NetworkMessage::CFilter(_)
            | NetworkMessage::Block(_)
            | NetworkMessage::NotFound(_)
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use bitcoin::p2p::message_blockdata::Inventory;
    use tokio::io::DuplexStream;

    use super::*;

    const NET: LitecoinNetwork = LitecoinNetwork::Testnet;
    const SHORT: Duration = Duration::from_secs(2);

    pub(crate) fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    /// The far end of a test connection, speaking as a Litecoin node.
    pub(crate) struct Remote<S = DuplexStream>(Wire<S>);

    impl<S: AsyncRead + AsyncWrite + Unpin> Remote<S> {
        /// A node on `stream` (a test's own TCP listener, say).
        pub(crate) fn over(stream: S, net: LitecoinNetwork) -> Remote<S> {
            Self::over_waiting(stream, net, SHORT)
        }
        /// As [`Remote::over`], waiting up to `timeout` for each message.
        pub(crate) fn over_waiting(
            stream: S,
            net: LitecoinNetwork,
            timeout: Duration,
        ) -> Remote<S> {
            Remote(Wire {
                stream,
                magic: net.magic(),
                timeout,
            })
        }
        /// The next message, or `None` once the connection is gone.
        pub(crate) async fn next(&mut self) -> Option<NetworkMessage> {
            self.0.recv().await.ok()
        }
        pub(crate) async fn send(&mut self, msg: NetworkMessage) {
            self.0.send(msg).await.unwrap();
        }
        pub(crate) async fn recv(&mut self) -> NetworkMessage {
            self.0.recv().await.unwrap()
        }
        pub(crate) async fn raw(&mut self, bytes: &[u8]) {
            self.0.stream.write_all(bytes).await.unwrap();
        }
        /// Answers our version with one offering `services`.
        pub(crate) async fn accept(&mut self, services: ServiceFlags) {
            assert!(matches!(self.recv().await, NetworkMessage::Version(v)
                if v.version == PROTOCOL_VERSION && !v.relay && v.services == ServiceFlags::NONE));
            let nowhere = Address::new(&std::net::SocketAddr::from(([0, 0, 0, 0], 0)), services);
            let v = VersionMessage::new(services, 0, nowhere.clone(), nowhere, 1, "/x/".into(), 9);
            self.send(NetworkMessage::Version(v)).await;
            self.send(NetworkMessage::Verack).await;
        }
    }

    pub(crate) fn pipe(net: LitecoinNetwork) -> (DuplexStream, Remote) {
        let (ours, theirs) = tokio::io::duplex(8 << 20);
        (
            ours,
            Remote(Wire {
                stream: theirs,
                magic: net.magic(),
                timeout: SHORT,
            }),
        )
    }

    pub(crate) async fn connected(
        net: LitecoinNetwork,
        remote: &mut Remote,
        ours: DuplexStream,
    ) -> Peer<DuplexStream> {
        let (peer, ()) = tokio::join!(
            Peer::handshake(ours, net, 0, 7, SHORT),
            remote.accept(filter_services())
        );
        let peer = peer.unwrap();
        // Our verack.
        assert!(matches!(remote.recv().await, NetworkMessage::Verack));
        peer
    }

    #[test]
    fn a_filter_peer_is_accepted_and_one_without_filters_refused() {
        run(async {
            let (ours, mut remote) = pipe(NET);
            let peer = connected(NET, &mut remote, ours).await;
            assert_eq!(peer.start_height, 9);

            let (ours, mut remote) = pipe(NET);
            let (peer, ()) = tokio::join!(
                Peer::handshake(ours, NET, 0, 7, SHORT),
                remote.accept(ServiceFlags::NETWORK | ServiceFlags::WITNESS)
            );
            assert!(matches!(peer, Err(PeerError::NoFilters)));
        });
    }

    #[test]
    fn frames_from_another_network_too_long_or_corrupt_are_refused() {
        run(async {
            let frame =
                |magic: Magic| serialize(&RawNetworkMessage::new(magic, NetworkMessage::Verack));

            let (ours, mut remote) = pipe(NET);
            remote.raw(&frame(LitecoinNetwork::Mainnet.magic())).await;
            let got = Peer::handshake(ours, NET, 0, 7, SHORT).await;
            assert!(matches!(got, Err(PeerError::WrongNetwork)));

            // A length over the limit is refused before any payload comes.
            let (ours, mut remote) = pipe(NET);
            let mut head = frame(NET.magic());
            head[16..20].copy_from_slice(&(MAX_PAYLOAD + 1).to_le_bytes());
            remote.raw(&head).await;
            let got = Peer::handshake(ours, NET, 0, 7, SHORT).await;
            assert!(matches!(got, Err(PeerError::TooBig)));

            // A bad checksum.
            let (ours, mut remote) = pipe(NET);
            let mut bad = serialize(&RawNetworkMessage::new(
                NET.magic(),
                NetworkMessage::Ping(5),
            ));
            let last = bad.len() - 1;
            bad[last] ^= 1;
            remote.raw(&bad).await;
            let got = Peer::handshake(ours, NET, 0, 7, SHORT).await;
            assert!(matches!(got, Err(PeerError::Malformed)));
            assert!(PeerError::Malformed.is_misbehaviour());
            assert!(!PeerError::Timeout.is_misbehaviour());
        });
    }

    #[test]
    fn a_silent_or_chatty_peer_is_given_up_on() {
        run(async {
            let (ours, _remote) = pipe(NET);
            let got = Peer::handshake(ours, NET, 0, 7, Duration::from_millis(200)).await;
            assert!(matches!(got, Err(PeerError::Timeout)));

            let (ours, mut remote) = pipe(NET);
            let mut peer = connected(NET, &mut remote, ours).await;
            let (got, ()) = tokio::join!(peer.get_headers(vec![BlockHash::all_zeros()]), async {
                assert!(matches!(remote.recv().await, NetworkMessage::GetHeaders(_)));
                for _ in 0..=MAX_UNRELATED {
                    remote.send(NetworkMessage::Inv(vec![])).await;
                }
            });
            assert!(matches!(got, Err(PeerError::Chatty)));
        });
    }

    #[test]
    fn pings_are_answered_while_waiting_and_other_answers_are_wrong() {
        run(async {
            let (ours, mut remote) = pipe(NET);
            let mut peer = connected(NET, &mut remote, ours).await;
            let (got, ()) = tokio::join!(peer.get_headers(vec![BlockHash::all_zeros()]), async {
                assert!(matches!(remote.recv().await, NetworkMessage::GetHeaders(_)));
                remote.send(NetworkMessage::Ping(42)).await;
                assert!(matches!(remote.recv().await, NetworkMessage::Pong(42)));
                remote.send(NetworkMessage::FeeFilter(1_000)).await;
                remote.send(NetworkMessage::Headers(vec![])).await;
            });
            assert_eq!(got.unwrap(), vec![]);
            assert_eq!(peer.fee_filter, Some(1_000));

            // Filter headers for another stop block: wrong.
            let stop = BlockHash::from_byte_array([1; 32]);
            let (got, ()) = tokio::join!(peer.get_cfheaders(5, stop), async {
                assert!(
                    matches!(remote.recv().await, NetworkMessage::GetCFHeaders(g)
                    if g.start_height == 5 && g.stop_hash == stop && g.filter_type == 0)
                );
                remote
                    .send(NetworkMessage::CFHeaders(CFHeaders {
                        filter_type: 0,
                        stop_hash: BlockHash::all_zeros(),
                        previous_filter_header: bitcoin::bip158::FilterHeader::all_zeros(),
                        filter_hashes: vec![],
                    }))
                    .await;
            });
            assert!(matches!(got, Err(PeerError::WrongAnswer)));
        });
    }

    #[test]
    fn filters_must_come_for_the_blocks_asked_in_order() {
        run(async {
            let a = BlockHash::from_byte_array([1; 32]);
            let b = BlockHash::from_byte_array([2; 32]);
            let filter = |block_hash| {
                NetworkMessage::CFilter(CFilter {
                    filter_type: 0,
                    block_hash,
                    filter: vec![0],
                })
            };
            let both = [a, b];
            let (ours, mut remote) = pipe(NET);
            let mut peer = connected(NET, &mut remote, ours).await;
            let (got, ()) = tokio::join!(peer.get_cfilters(10, &both), async {
                assert!(matches!(remote.recv().await, NetworkMessage::GetCFilters(g)
                    if g.start_height == 10 && g.stop_hash == b));
                remote.send(filter(a)).await;
                remote.send(filter(b)).await;
            });
            assert_eq!(got.unwrap().len(), 2);

            let (got, ()) = tokio::join!(peer.get_cfilters(10, &both), async {
                remote.recv().await;
                remote.send(filter(b)).await;
            });
            assert!(matches!(got, Err(PeerError::WrongAnswer)));
        });
    }

    #[test]
    fn a_block_must_match_its_hash_and_merkle_root() {
        run(async {
            let block: Block = bitcoin::constants::genesis_block(bitcoin::Network::Regtest);
            let hash = block.block_hash();
            let (ours, mut remote) = pipe(NET);
            let mut peer = connected(NET, &mut remote, ours).await;
            let (got, ()) = tokio::join!(peer.get_block(hash), async {
                assert!(matches!(remote.recv().await, NetworkMessage::GetData(inv)
                    if inv == vec![Inventory::WitnessBlock(hash)]));
                remote.send(NetworkMessage::Block(block.clone())).await;
            });
            assert_eq!(got.unwrap(), block);

            // Same header, another transaction list.
            let mut forged = block.clone();
            forged.txdata[0].lock_time = bitcoin::absolute::LockTime::from_consensus(1);
            let (got, ()) = tokio::join!(peer.get_block(hash), async {
                remote.recv().await;
                remote.send(NetworkMessage::Block(forged)).await;
            });
            assert!(matches!(got, Err(PeerError::WrongAnswer)));

            let (got, ()) = tokio::join!(peer.get_block(hash), async {
                remote.recv().await;
                remote.send(NetworkMessage::NotFound(vec![])).await;
            });
            assert!(matches!(got, Err(PeerError::NotFound)));
        });
    }
}
