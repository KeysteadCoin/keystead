//! One connection to a full node, speaking the P2P protocol (ADR 0034).
//!
//! A reader thread hands every message to a channel, answering pings on
//! the way; requests wait on that channel, with a deadline, for the reply
//! they expect, and set aside the node's own chatter (it asks every peer
//! for blocks and announces new ones). One request at a time per node.

use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use keystead_transport::{DeadlineReader, SecureWriter, StaticKey};
use keystead_wire::{
    announced_protocol, negotiated_protocol, version_nonce, Message, HANDSHAKE_PROTOCOL,
    MIN_PROTOCOL_VERSION, VERSION_FIELD_PROTOCOL,
};

use crate::LightError;

/// How long a connection attempt may take, and then the handshake.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a request waits for its reply.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// A version message is 20 bytes; nothing bigger is read before handshake.
const HANDSHAKE_MAX_PAYLOAD: usize = 64;
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Replies held for requests at most; a node that sends more is dropped.
/// More than one request ever needs (a `GetTxs` gets at most 500 answers).
pub const MAX_QUEUED: usize = 1_024;
/// Bytes of replies held at most (pentest F-12): two of the largest
/// messages (a 4 MB `Headers`). A count alone let one node park ~4 GB of
/// 4 MB replies. Past it the reader stops reading until the request takes
/// what is queued, so TCP holds the rest at the node, not here.
pub const MAX_QUEUED_BYTES: usize = 8_000_000;
/// How often a reader held back by [`MAX_QUEUED_BYTES`] looks again.
const QUEUE_ROOM_POLL: Duration = Duration::from_millis(5);
/// How often a reader waiting for the next message checks whether its peer
/// was closed.
const WAKE: Duration = Duration::from_secs(1);
/// A message that stops arriving for this long, part way, ends the
/// connection.
const MESSAGE_STALL: Duration = Duration::from_secs(120);

/// Waits until `socket` has data to read: `Ok(true)`. `Ok(false)` if the
/// connection ended, or `closed` was set while waiting.
fn wait_for_data(socket: &TcpStream, closed: &AtomicBool) -> std::io::Result<bool> {
    let mut byte = [0u8; 1];
    loop {
        if closed.load(Ordering::Relaxed) {
            return Ok(false);
        }
        // Winsock calls a socket's state after a receive timeout
        // "indeterminate"; a peek takes nothing off the stream, so a
        // timeout here loses no data, and a socket that misbehaves after
        // one fails the next call and ends the connection.
        socket.set_read_timeout(Some(WAKE))?;
        let peeked = socket.peek(&mut byte);
        socket.set_read_timeout(None)?;
        match peeked {
            Ok(0) => return Ok(false),
            Ok(_) => return Ok(true),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    }
}

/// Counts the bytes a message read takes off the connection, so the queue
/// can be capped in bytes without encoding each message again.
struct Counting<'a, R> {
    inner: &'a mut R,
    read: usize,
}

impl<R: std::io::Read> std::io::Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read = self.read.saturating_add(n);
        Ok(n)
    }
}

/// The replies waiting for the request in progress, each with its size,
/// and their total in bytes.
struct Inbox {
    replies: Receiver<(Message, usize)>,
    bytes: Arc<AtomicUsize>,
}

impl Inbox {
    fn take(&self, (msg, size): (Message, usize)) -> Message {
        self.bytes.fetch_sub(size, Ordering::Relaxed);
        msg
    }

    /// Drops what an earlier request left behind: stale.
    fn clear(&self) {
        while let Ok(item) = self.replies.try_recv() {
            self.take(item);
        }
    }

    fn recv_timeout(&self, wait: Duration) -> Result<Message, RecvTimeoutError> {
        self.replies.recv_timeout(wait).map(|item| self.take(item))
    }
}

/// A lock that survives a panic elsewhere: the data is still usable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct Peer {
    pub addr: SocketAddr,
    writer: Arc<Mutex<SecureWriter<TcpStream>>>,
    /// The socket itself, to end the connection without waiting for a
    /// write in progress.
    socket: TcpStream,
    /// The node's key on our encrypted connection (ADR 0040): its identity.
    node_key: [u8; 32],
    /// The connection's handshake hash: what chat relay proofs sign.
    handshake_hash: [u8; 32],
    inbox: Mutex<Inbox>,
    /// Bytes of replies queued (pentest F-12), shared with the reader.
    queued_bytes: Arc<AtomicUsize>,
    magic: [u8; 4],
    /// The P2P protocol we and the node speak: the lower of its and ours
    /// ([`negotiated_protocol`]).
    protocol: u32,
    /// The node announced a new block since this was last cleared.
    announced: Arc<AtomicBool>,
    /// The connection has ended (read error, or closed by either side).
    closed: Arc<AtomicBool>,
    /// A `GetTxs` is waiting for answers: only then are `Tx` messages kept.
    want_txs: Arc<AtomicBool>,
    /// A chat relay request is waiting for its one answer (ADR 0038): only
    /// then is one relay reply kept. Relays may be strangers' servers
    /// (named by a chat contact), so nothing they send unasked is held.
    want_relay: Arc<AtomicBool>,
    /// A request is waiting for its replies: only then are replies kept
    /// (pentest F-12), as with `want_txs` and `want_relay`. Whatever a node
    /// sends between requests is dropped as it arrives.
    waiting: Arc<AtomicBool>,
}

/// Clears `flag` when dropped, so a request that fails part way never
/// leaves the reader keeping replies.
struct Waiting<'a>(&'a AtomicBool);

impl<'a> Waiting<'a> {
    fn start(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Relaxed);
        Waiting(flag)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Peer {
    /// Connects and shakes hands as a light client. `nonce` must be
    /// random: the node uses it to notice a connection to itself.
    pub fn connect(addr: SocketAddr, magic: [u8; 4], nonce: u64) -> Result<Self, LightError> {
        Self::open(addr, magic, nonce, false)
    }

    /// [`Self::connect`] for a chat app's connection to a relay: the node
    /// counts chat connections apart from light clients' (ADR 0102 #1).
    pub fn connect_for_chat(
        addr: SocketAddr,
        magic: [u8; 4],
        nonce: u64,
    ) -> Result<Self, LightError> {
        Self::open(addr, magic, nonce, true)
    }

    fn open(addr: SocketAddr, magic: [u8; 4], nonce: u64, chat: bool) -> Result<Self, LightError> {
        let failed = |e: std::io::Error| LightError::Network(format!("{addr}: {e}"));
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(failed)?;
        stream.set_nodelay(true).map_err(failed)?;
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .map_err(failed)?;
        let socket = stream.try_clone().map_err(failed)?;
        let thread_socket = stream.try_clone().map_err(failed)?;
        // Encrypted (ADR 0040), with a key made for this connection only, so
        // nodes can't link a wallet's connections by key. One deadline for
        // the handshake and the version exchange after it.
        let key = StaticKey::generate().map_err(|e| LightError::Network(e.to_string()))?;
        let session = keystead_transport::connect(
            DeadlineReader::new(
                stream.try_clone().map_err(failed)?,
                Instant::now() + CONNECT_TIMEOUT,
            ),
            stream,
            &key,
            magic,
            // Frozen; the P2P version is agreed in the versions below.
            HANDSHAKE_PROTOCOL,
        )
        .map_err(|e| LightError::Network(format!("{addr}: {e}")))?;
        drop(key);
        let mut reader = session.reader;
        let writer = Arc::new(Mutex::new(session.writer));
        let send = |msg: &Message| {
            msg.write_to(&mut *lock(&writer), magic)
                .map_err(|e| LightError::Network(format!("{addr}: {e}")))
        };
        // A client, so the node counts us apart from its peers (ADR 0048),
        // and chat apart from light (ADR 0102 #1).
        // The field says 29 whatever we speak, as 0.1.5 nodes take no
        // other; our own protocol is marked in the nonce (ADR 0114).
        send(&Message::Version {
            protocol: VERSION_FIELD_PROTOCOL,
            height: 0,
            nonce: version_nonce(nonce),
            client: true,
            chat,
        })?;
        let wire = |e: keystead_wire::WireError| LightError::Network(format!("{addr}: {e}"));
        let protocol =
            match Message::read_limited(&mut reader, magic, HANDSHAKE_MAX_PAYLOAD).map_err(wire)? {
                Message::Version {
                    protocol, nonce, ..
                } => {
                    // A newer node is spoken to at ours; only one older
                    // than the minimum is refused (2026-12-16).
                    let announced = announced_protocol(protocol, nonce);
                    negotiated_protocol(announced).ok_or_else(|| {
                        LightError::Network(format!(
                            "{addr} speaks protocol {announced}, older than this wallet's \
                             oldest ({MIN_PROTOCOL_VERSION})"
                        ))
                    })?
                }
                _ => return Err(LightError::Invalid(format!("{addr} skipped the handshake"))),
            };
        match Message::read_limited(&mut reader, magic, HANDSHAKE_MAX_PAYLOAD).map_err(wire)? {
            Message::Verack => {}
            _ => return Err(LightError::Invalid(format!("{addr} skipped the handshake"))),
        }
        send(&Message::Verack)?;
        // From here on the reader thread waits as long as it takes; requests
        // have their own deadlines.
        reader.get_mut().clear_deadline().map_err(failed)?;

        // Bounded: a node cannot make us hold more than this many replies.
        let (sender, replies) = mpsc::sync_channel::<(Message, usize)>(MAX_QUEUED);
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let announced = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let want_txs = Arc::new(AtomicBool::new(false));
        let want_relay = Arc::new(AtomicBool::new(false));
        let waiting = Arc::new(AtomicBool::new(false));
        {
            let (writer, announced, closed, want_txs, want_relay, waiting, queued) = (
                Arc::clone(&writer),
                Arc::clone(&announced),
                Arc::clone(&closed),
                Arc::clone(&want_txs),
                Arc::clone(&want_relay),
                Arc::clone(&waiting),
                Arc::clone(&queued_bytes),
            );
            thread::Builder::new()
                .name(format!("light-peer-{addr}"))
                .spawn(move || {
                    // Waits for each message a second at a time, so a closed
                    // peer is noticed even when `shutdown` failed to end the
                    // connection (it can, on Windows): the thread then ends,
                    // and the socket closes with its last handle. Only the
                    // wait has a timeout: nothing is half read between
                    // messages (each is sent whole, and the transport reads a
                    // frame's first byte on its own), so a slow message is
                    // never cut short.
                    while let Ok(true) = wait_for_data(&thread_socket, &closed) {
                        // A message that stalls part way ends the
                        // connection (where the system shares the timeout
                        // with the reader's handle), so a peer whose
                        // `shutdown` failed can't hold the thread that way.
                        if thread_socket.set_read_timeout(Some(MESSAGE_STALL)).is_err() {
                            break;
                        }
                        let mut counted = Counting {
                            inner: &mut reader,
                            read: 0,
                        };
                        let read = Message::read_from_peer(&mut counted, magic, protocol);
                        let size = counted.read;
                        if thread_socket.set_read_timeout(None).is_err() {
                            break;
                        }
                        let Ok(msg) = read else {
                            break;
                        };
                        let keep = match &msg {
                            // Answered here, so a node never drops us for
                            // being idle between requests.
                            Message::Ping(n) => {
                                if Message::Pong(*n)
                                    .write_to(&mut *lock(&writer), magic)
                                    .is_err()
                                {
                                    break;
                                }
                                false
                            }
                            Message::Inv(_) => {
                                announced.store(true, Ordering::Relaxed);
                                false
                            }
                            // Replies to our requests are kept while a
                            // request waits for them (pentest F-12: a
                            // node's unasked 4 MB replies were all held);
                            // relayed transactions only while we are
                            // asking for some.
                            Message::Headers(_)
                            | Message::Filters { .. }
                            | Message::Votes { .. }
                            | Message::FinalityData { .. }
                            | Message::StakeDiff { .. }
                            | Message::StakeSet { .. }
                            | Message::StakeSetIndex { .. }
                            | Message::MempoolTxids(_)
                            | Message::ChainStats(_)
                            | Message::Block(_)
                            | Message::Pong(_) => waiting.load(Ordering::Relaxed),
                            // Chat relay replies (ADR 0038): one, and only
                            // when asked for.
                            Message::RelayTerms(_)
                            | Message::RelayPosted { .. }
                            | Message::RelayItems { .. } => {
                                want_relay.swap(false, Ordering::Relaxed)
                            }
                            Message::Tx(_) => want_txs.load(Ordering::Relaxed),
                            // Everything else (relayed votes, a node's own
                            // requests) is no use to a light client.
                            _ => false,
                        };
                        if !keep {
                            continue;
                        }
                        // Over the byte cap: wait for the request to take
                        // what is queued (one message always fits an empty
                        // queue). A request that ends meanwhile wanted
                        // none of it: dropped.
                        let mut room = true;
                        loop {
                            let held = queued.load(Ordering::Relaxed);
                            if held == 0 || held.saturating_add(size) <= MAX_QUEUED_BYTES {
                                break;
                            }
                            if closed.load(Ordering::Relaxed)
                                || !(waiting.load(Ordering::Relaxed)
                                    || want_relay.load(Ordering::Relaxed))
                            {
                                room = false;
                                break;
                            }
                            thread::sleep(QUEUE_ROOM_POLL);
                        }
                        if closed.load(Ordering::Relaxed) {
                            break;
                        }
                        if !room {
                            continue;
                        }
                        queued.fetch_add(size, Ordering::Relaxed);
                        match sender.try_send((msg, size)) {
                            Ok(()) => {}
                            // Flooding us, or we stopped reading: either
                            // way the connection ends.
                            Err(_) => break,
                        }
                    }
                    closed.store(true, Ordering::Relaxed);
                    let _ = thread_socket.shutdown(std::net::Shutdown::Both);
                })
                .map_err(|e| LightError::Network(e.to_string()))?;
        }
        Ok(Peer {
            addr,
            writer,
            socket,
            node_key: session.remote,
            handshake_hash: session.handshake_hash,
            inbox: Mutex::new(Inbox {
                replies,
                bytes: Arc::clone(&queued_bytes),
            }),
            queued_bytes,
            magic,
            protocol,
            announced,
            closed,
            want_txs,
            want_relay,
            waiting,
        })
    }

    /// The P2P protocol the node speaks (ADR 0114's upgrade: 29 or 30
    /// until the switch, after which a light client drops 29 nodes).
    pub fn protocol(&self) -> u32 {
        self.protocol
    }

    /// Bytes of replies held for the request in progress (pentest F-12):
    /// never more than [`MAX_QUEUED_BYTES`] plus the message being read.
    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes.load(Ordering::Relaxed)
    }

    /// The node's identity on our encrypted connection (ADR 0040).
    pub fn node_key(&self) -> [u8; 32] {
        self.node_key
    }

    /// The connection's handshake hash, the same at the node: chat relay
    /// proofs sign it (ADR 0040).
    pub fn handshake_hash(&self) -> [u8; 32] {
        self.handshake_hash
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Whether the node announced a block since last asked (and clears it).
    pub fn take_announcement(&self) -> bool {
        self.announced.swap(false, Ordering::Relaxed)
    }

    pub fn send(&self, msg: &Message) -> Result<(), LightError> {
        msg.write_for(&mut *lock(&self.writer), self.magic, self.protocol)
            .map_err(|e| {
                self.closed.store(true, Ordering::Relaxed);
                LightError::Network(format!("{}: {e}", self.addr))
            })
    }

    /// Sends `request`, then returns the first message `pick` accepts,
    /// setting aside everything else, within [`REQUEST_TIMEOUT`].
    pub fn request<T>(
        &self,
        request: &Message,
        pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<T, LightError> {
        let inbox = lock(&self.inbox);
        // Anything left over from an earlier request is stale.
        inbox.clear();
        let _waiting = Waiting::start(&self.waiting);
        self.send(request)?;
        self.wait(&inbox, pick)
    }

    /// Sends a chat relay request and waits for its one reply (ADR 0038).
    /// Only that reply is kept: a relay can't make us hold anything else.
    pub fn request_relay<T>(
        &self,
        request: &Message,
        pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<T, LightError> {
        let inbox = lock(&self.inbox);
        inbox.clear();
        self.want_relay.store(true, Ordering::Relaxed);
        let outcome = self.send(request).and_then(|()| self.wait(&inbox, pick));
        self.want_relay.store(false, Ordering::Relaxed);
        outcome
    }

    /// Sends `request`, then a ping, and collects every message `pick`
    /// accepts until the pong: for requests (`GetTxs`) whose replies have
    /// no count and no end marker. The node answers in order, so the pong
    /// comes after the last reply.
    pub fn request_all<T>(
        &self,
        request: &Message,
        nonce: u64,
        mut pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<Vec<T>, LightError> {
        let inbox = lock(&self.inbox);
        inbox.clear();
        let _waiting = Waiting::start(&self.waiting);
        // Transactions are kept by the reader only while this runs.
        self.want_txs.store(true, Ordering::Relaxed);
        let mut found = Vec::new();
        let outcome = self
            .send(request)
            .and_then(|()| self.send(&Message::Ping(nonce)))
            .and_then(|()| {
                self.wait(&inbox, |msg| match msg {
                    Message::Pong(n) if n == nonce => Some(()),
                    other => {
                        if let Some(item) = pick(other) {
                            found.push(item);
                        }
                        None
                    }
                })
            });
        self.want_txs.store(false, Ordering::Relaxed);
        outcome.map(|()| found)
    }

    /// Sends every request in `requests`, then a ping, and collects every
    /// message `pick` accepts until the pong: many requests for one round
    /// trip. The node answers in order, and a request it can't answer gets
    /// no reply, so fewer replies than requests is normal. Callers keep a
    /// batch well under [`MAX_QUEUED`].
    pub fn request_batch<T>(
        &self,
        requests: &[Message],
        nonce: u64,
        mut pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<Vec<T>, LightError> {
        let inbox = lock(&self.inbox);
        inbox.clear();
        let _waiting = Waiting::start(&self.waiting);
        for request in requests {
            self.send(request)?;
        }
        self.send(&Message::Ping(nonce))?;
        let mut found = Vec::new();
        self.wait(&inbox, |msg| match msg {
            Message::Pong(n) if n == nonce => Some(()),
            other => {
                if let Some(item) = pick(other) {
                    found.push(item);
                }
                None
            }
        })?;
        Ok(found)
    }

    fn wait<T>(
        &self,
        inbox: &Inbox,
        mut pick: impl FnMut(Message) -> Option<T>,
    ) -> Result<T, LightError> {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        loop {
            // Checked before each message, so a stream of messages that are
            // not the answer cannot keep a request going past its deadline.
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(LightError::Network(format!(
                    "{} did not answer in time",
                    self.addr
                )));
            }
            match inbox.recv_timeout(left) {
                Ok(msg) => {
                    if let Some(found) = pick(msg) {
                        return Ok(found);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(LightError::Network(format!(
                        "{} did not answer in time",
                        self.addr
                    )))
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(LightError::Network(format!("{} disconnected", self.addr)))
                }
            }
        }
    }

    /// Ends the connection (a node that lied, or one we are done with).
    /// `shutdown` sometimes fails on Windows on a live connection: it is
    /// tried once more, and if that fails too the reader thread, which
    /// checks `closed` every [`WAKE`], ends the connection by closing its
    /// handles.
    pub fn disconnect(&self) {
        self.closed.store(true, Ordering::Relaxed);
        if self.socket.shutdown(std::net::Shutdown::Both).is_err() {
            let _ = self.socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.disconnect();
    }
}
